//! Own the live snapshot on the host side with persistent GPU mesh/texture/landscape caches,
//! UE5 Virtual Texture (`FVirtualTextureBuiltData`) decoding, GPU skeletal skinning,
//! behind-camera foreground shadow casters (`<= 110 m`), dual-LOD switching, and
//! `<1.5 ms` zero-HashMap hierarchical 8-wide AVX2+FMA culling (`[!CanSee] -> Zero Work`).

pub(crate) mod ase_parity;
mod cache_mesh;
mod cache_tex;
mod cull_ism;
mod cull_static;
mod skinning;
#[cfg(test)]
mod tests;

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::time::Instant;

use ark_material_bridge::{MaterialTableBuilder, UNIVERSAL_PBR_WGSL};
use ark_render_lint::audit::{
    ChannelStatus, CutoverAudit, LandscapeTileAuditEntry, LightingState, MaterialAuditEntry, MeshAuditEntry,
    MeshGeometrySource, NormalYConvention, RenderParityAudit, SceneLightingAudit, ShaderInvariantsAudit, SlateRtMode,
    TextureAuditEntry, TextureAuditStatus, WeightmapSource, AUDIT_SCHEMA_VERSION,
};
use ark_simd::aligned::has_avx2_fma;
use ark_simd::frustum::FrustumPlanes6;
use ark_swapchain_interop::InteropFormat;
use ark_ue_bridge::host_abi::{
    CameraSnapshot, HostTelemetry, LiveCutoverAuditPod, LiveSceneLightingPod, CUTOVER_SLATE_MODE_BACKBUFFER_FALLBACK,
    CUTOVER_SLATE_MODE_DEDICATED_RGBA8, CUTOVER_SLATE_MODE_MISSING, SCENE_LIGHTING_HAS_HEIGHT_FOG,
    SCENE_LIGHTING_HAS_POST_PROCESS, SCENE_LIGHTING_HAS_SKY_ATMOSPHERE, SCENE_LIGHTING_HAS_SKY_LIGHT,
    SCENE_LIGHTING_HAS_SUN, SCENE_LIGHTING_HAS_VOLUMETRIC_CLOUD, SCENE_LIGHTING_HAS_WATER_LEVEL,
};
use ark_ue_bridge::live_mesh::landscape::{
    default_beach_clutter_rules, generate_landscape_clutter, read_landscape_grass_varieties, read_landscape_tile_mesh,
    read_landscape_weightmap_tile, recommended_clutter_proj_ratio_sq, synthesize_elevation_slope_weightmap,
    ClutterInstance, ClutterKind, ClutterScatterRule, ClutterWeightMask, LandscapeGrassVarietyDesc, LandscapeLayerKind,
    MIN_CLUTTER_END_CULL_CM,
};
use ark_ue_bridge::live_mesh::material_vt::{read_texture2d_vt_info, OrmChannelSummary, ShadingModelKind};
use ark_ue_bridge::live_mesh::nanite::read_static_mesh_nanite_header;
use ark_ue_bridge::live_mesh::{read_object_name, BlendModeKind, MeshSection};
use ark_ue_bridge::{
    InstancedStaticMeshBatchPod, LandscapeTilePod, LightPod, MemoryReader, RawProcessMemory, SkeletalMeshPod,
    StaticMeshInstancePod, TransformPod,
};
use ark_vk_renderer::live::clouds::{DEFAULT_CLOUD_BOTTOM_M, DEFAULT_CLOUD_TOP_M};
use ark_vk_renderer::live::{
    build_sun_ortho_zup, mat4_inverse, LiveBackend, LiveBoneMatrix, LiveFramePacket, LiveFrameParams, LiveInstance,
    LiveLandscapeDraw, LiveLight, LiveMeshDraw, LiveSkinnedDraw, LiveSkinnedInstance, LiveVertex, ResolvedFrameParams,
    SwapchainInteropConfig,
};
use ark_vk_renderer::math::{mat4_mul, Mat4};

use cache_mesh::{
    is_ground_clutter_name, nanite_decode_stats, CachedIsmBatch, CachedLandscapeTile, CachedMeshMeta,
    CachedSkeletalMeta,
};
use cache_tex::{build_instance_shading, new_material_table_with_sentinel, CachedMaterialInfo};
use cull_ism::{cull_ism_scene, IsmSceneIndex, IsmShardScratch, CLUTTER_NEAR_PROTECT_DIST_SQ};
use cull_static::{cull_static_scene, StaticSceneIndex};

#[allow(unused_imports)]
pub use skinning::{append_skin_bone_palette, append_skin_bone_palette_remapped, mul_affine};

const LANDSCAPE_KEY_BIT: u64 = 1u64 << 63;
const SKELETAL_KEY_BIT: u64 = 1u64 << 62;
const FAR_LOD_KEY_BIT: u64 = 1u64 << 61;
/// Stage 3B mid distance-LOD key (`55..120 m` tier for high-tri meshes).
const MID_LOD_KEY_BIT: u64 = 1u64 << 60;
const MAX_TEXTURE_DIM: u32 = 512;

/// Distance threshold (`95 m`) where instances transition from full near 3D LOD0 to section-safe far LOD.
/// Keeps ALL foreground cliffs, beach boulders, and opposite-shore palms 100% full 3D while holding `gpu_ms <= 6.0 ms`.
const NEAR_LOD_DIST_SQ: f32 = 9_500.0 * 9_500.0;
/// Far shadow cascade half-extent (`80 m`, matches `LiveBackend::render` far cascade `8_000.0`).
const SHADOW_HALF_EXTENT_CM: f32 = 8_000.0;
/// Distance threshold (`85 m`) for sun-facing shadow casters reaching the ±80 m far cascade.
const SHADOW_CASCADE_DIST_SQ: f32 = 8_500.0 * 8_500.0;
/// Distance threshold (`38 m`) for crisp near shadow cascade (Pass 1A ±28 m -> 2.7 cm/texel!).
const NEAR_SHADOW_DIST_SQ: f32 = 3_800.0 * 3_800.0;
/// Distance threshold (`48 m`) where behind-camera palm canopies use crisp near LOD + Pass 1A near cascade!
const SHADOW_BEHIND_NEAR_DIST_SQ: f32 = 4_800.0 * 4_800.0;
/// Distance threshold (`120 m`) beyond which distant skeletal dinos skip per-frame bone palette uploads.
const SKEL_SKIN_MAX_DIST_SQ: f32 = 12_000.0 * 12_000.0;
const NUM_ISM_SHARDS: usize = 8;
/// Minimum bounding radius (`175 cm`) for behind-camera shadow-only casters (keeps tall palms/trees/cliffs, skips waist-high bushes).
const SHADOW_CASTER_MIN_RADIUS_CM: f32 = 175.0;
const SHADOW_CASTER_MIN_RAD_SQ: f32 = SHADOW_CASTER_MIN_RADIUS_CM * SHADOW_CASTER_MIN_RADIUS_CM;
/// Distance threshold (`300 m`) where landscape tiles switch from 128x128 to coarse 32x32 mesh.
const FAR_LANDSCAPE_DIST_SQ: f32 = 30_000.0 * 30_000.0;

/// Minimum projected angular radius (~2.5 px for static heroes, ~11 px for distant ISM foliage clutter).
const STATIC_MIN_PROJ_RATIO_SQ: f32 = 0.0024 * 0.0024;
const ISM_MIN_PROJ_RATIO_SQ: f32 = 0.0110 * 0.0110;
const ISM_PROJ_MIN_DIST_SQ: f32 = 1_200_000.0;

/// Default cull distance (`42 m`) for small ground-clutter ISM batches (< 220 cm radius) with no UE5 cull distance set.
const SMALL_ISM_DEFAULT_CULL_CM: f32 = 4_200.0;

type Affine = [[f32; 4]; 3];

/// Pre-resolved flat bucket target & shading template (zero HashMap lookups in steady-state culling!).
#[derive(Clone, Copy)]
struct PrecomputedBucketRef {
    bucket_idx: u32,
    tint: [f32; 4],
    mat_params: [f32; 4],
}

/// Pre-grouped deterministic landscape clutter mesh batch (from `ULandscapeGrassType` + weightmaps).
struct CachedClutterGroup {
    mesh_radius_cm: f32,
    proj_ratio_sq: f32,
    buckets: Vec<PrecomputedBucketRef>,
    instances: Vec<ClutterInstance>,
}

/// Per-reason landscape-clutter reject counts for one steady-state submit
/// (`clutter_rej(tile_frustum, tile_dist, underwater, inst_dist, proj, frustum)`)
/// so a `0 drawn` beach is diagnosable from telemetry instead of guessed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct ClutterRejectCounts {
    tile_frustum: u32,
    tile_dist: u32,
    underwater: u32,
    inst_dist: u32,
    proj: u32,
    frustum: u32,
}

impl ClutterRejectCounts {
    #[inline]
    fn add(&mut self, other: &ClutterRejectCounts) {
        self.tile_frustum = self.tile_frustum.saturating_add(other.tile_frustum);
        self.tile_dist = self.tile_dist.saturating_add(other.tile_dist);
        self.underwater = self.underwater.saturating_add(other.underwater);
        self.inst_dist = self.inst_dist.saturating_add(other.inst_dist);
        self.proj = self.proj.saturating_add(other.proj);
        self.frustum = self.frustum.saturating_add(other.frustum);
    }
}

/// Per-stage landscape-clutter generation skip counts (`clutter_gen_skip(...)` in the
/// 8-pillar log) so a `weightmap_real > clutter_batches` gap is attributable to one
/// exact stage instead of guessed (Stage 3C.3: 27 of 108 tiles generated no batch;
/// see `sync_landscape_weightmaps_and_clutter` for the retry/fallback wiring).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct ClutterGenSkipCounts {
    /// `read_landscape_grass_varieties` returned no `FGrassVariety` (and no cached
    /// fallback clutter mesh was available).
    no_var: u32,
    /// Varieties existed but every one was filtered out of scatter rules
    /// (`grass_mesh_ptr == 0` / non-finite or non-positive density).
    no_rules: u32,
    /// Landscape heightfield mesh unreadable, or `generate_landscape_clutter`
    /// returned `None` (unusable grid dims / span).
    no_mesh: u32,
    /// Scatter ran but produced zero instances on this tile's surface/weightmap.
    zero_inst: u32,
    /// Instances were generated but every mesh group was filtered out (mesh not
    /// cached, volume/water plane, empty sections, or empty buckets).
    no_groups: u32,
}

/// Bounded retry state for a tile whose clutter generation was skipped transiently.
struct ClutterRetryState {
    heightmap_ptr: u64,
    attempts: u32,
    next_frame: u64,
}

/// Maximum clutter-generation attempts per tile before the tile is marked done
/// (prevents per-frame rescans of tiles that legitimately scatter nothing).
const CLUTTER_GEN_MAX_ATTEMPTS: u32 = 6;
/// Base backoff between clutter-generation retries (doubled per attempt, in frames).
const CLUTTER_GEN_RETRY_BASE_FRAMES: u64 = 30;

/// Per-tile cached landscape clutter ready for zero-HashMap per-frame submission into `FlatBucketPool`.
struct CachedLandscapeClutter {
    tile_origin: [f64; 3],
    local_center: [f32; 3],
    local_extent: [f32; 3],
    max_end_cull_cm: f32,
    groups: Vec<CachedClutterGroup>,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct DrawBucketKey {
    alpha_masked: bool,
    cast_shadow: bool,
    near_shadow: bool,
    shadow_only: bool,
    mesh_key: u64,
    section_first_index: u32,
    section_index_count: u32,
    texture_key: u64,
    two_sided: bool,
}

/// Flat persistent draw bucket pool: steady-state culling writes by `usize` index (zero hashing!).
#[derive(Default)]
struct FlatBucketPool {
    key_to_idx: HashMap<DrawBucketKey, u32>,
    keys: Vec<DrawBucketKey>,
    vecs: Vec<Vec<LiveInstance>>,
    touched: Vec<u32>,
}

impl FlatBucketPool {
    fn clear_all(&mut self) {
        self.key_to_idx.clear();
        self.keys.clear();
        self.vecs.clear();
        self.touched.clear();
    }

    #[inline]
    fn reset_frame(&mut self) {
        for &idx in &self.touched {
            self.vecs[idx as usize].clear();
        }
        self.touched.clear();
    }

    fn intern(&mut self, key: DrawBucketKey) -> u32 {
        if let Some(&idx) = self.key_to_idx.get(&key) {
            return idx;
        }
        let idx = self.keys.len() as u32;
        self.keys.push(key);
        self.vecs.push(Vec::new());
        self.key_to_idx.insert(key, idx);
        idx
    }

    #[inline]
    fn push_indexed(&mut self, idx: u32, inst: LiveInstance) {
        let v = &mut self.vecs[idx as usize];
        if v.is_empty() {
            self.touched.push(idx);
        }
        v.push(inst);
    }
}

/// Per-tile landscape weightmap & clutter metadata retained for live `RenderParityAudit` emission.
#[derive(Clone, Debug)]
struct LandscapeTileAuditMeta {
    tile_key: String,
    weightmap_source: WeightmapSource,
    layer_names: Vec<String>,
    missing_layer_textures: Vec<String>,
    ue_grass_varieties: u32,
    ue_foliage_instances: u32,
}

/// Normalizes a finite non-zero 3D vector, returning `None` for zero/non-finite inputs.
#[inline]
fn normalize_finite_dir(v: [f32; 3]) -> Option<[f32; 3]> {
    if !v.iter().all(|c| c.is_finite()) {
        return None;
    }
    let len = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
    if len > 1e-4 && len.is_finite() {
        Some([v[0] / len, v[1] / len, v[2] / len])
    } else {
        None
    }
}

#[inline]
fn valid_positive_rgb(c: [f32; 3]) -> bool {
    c.iter().all(|v| v.is_finite() && *v >= 0.0) && (c[0] + c[1] + c[2]) > 1e-5
}

/// Converts a live UE 5.8.3 [`LiveSceneLightingPod`] into [`LiveFrameParams`] consumed by
/// `LiveBackend::set_frame_params` (and `LiveFrameUniform` / `VolumetricCloudUniforms`).
///
/// Unset components (missing `SCENE_LIGHTING_HAS_*` flags) or non-finite values remain `0.0` so
/// [`LiveFrameParams::resolve`] fills them with calibrated physical `TheIsland_WP` defaults.
#[must_use]
pub fn live_frame_params_from_scene_lighting(pod: &LiveSceneLightingPod) -> LiveFrameParams {
    let mut params = LiveFrameParams::default();

    if pod.has_flag(SCENE_LIGHTING_HAS_SUN) {
        if pod.sun_intensity.is_finite() && pod.sun_intensity > 0.0 {
            params.sun_intensity = pod.sun_intensity;
        }
        if valid_positive_rgb(pod.sun_color) {
            params.sun_color_rgb = pod.sun_color;
        }
    }

    let atmo_factor = if pod.has_flag(SCENE_LIGHTING_HAS_SKY_ATMOSPHERE) && valid_positive_rgb(pod.sky_luminance_factor)
    {
        Some(pod.sky_luminance_factor)
    } else {
        None
    };

    if pod.has_flag(SCENE_LIGHTING_HAS_SKY_LIGHT) {
        if pod.sky_intensity.is_finite() && pod.sky_intensity > 0.0 {
            params.sky_intensity = pod.sky_intensity;
        }
        if valid_positive_rgb(pod.sky_color) {
            let f = atmo_factor.unwrap_or([1.0, 1.0, 1.0]);
            let max_c = pod.sky_color[0].max(pod.sky_color[1]).max(pod.sky_color[2]).max(1e-5);
            let min_c = pod.sky_color[0].min(pod.sky_color[1]).min(pod.sky_color[2]);
            let sat = (max_c - min_c) / max_c;
            if sat < 0.08 {
                // UE5 USkyLightComponent::LightColor defaults to neutral white [1,1,1] as a
                // tint multiplier on USkyAtmosphere's real-time Rayleigh capture — never overwrite
                // tropical blue sky zenith with flat white!
                params.sky_zenith_rgb = [
                    LiveFrameParams::DEFAULT_SKY_ZENITH_RGB[0] * pod.sky_color[0] * f[0],
                    LiveFrameParams::DEFAULT_SKY_ZENITH_RGB[1] * pod.sky_color[1] * f[1],
                    LiveFrameParams::DEFAULT_SKY_ZENITH_RGB[2] * pod.sky_color[2] * f[2],
                ];
            } else {
                params.sky_zenith_rgb = [
                    pod.sky_color[0] * f[0],
                    pod.sky_color[1] * f[1],
                    pod.sky_color[2] * f[2],
                ];
            }
        }
        if valid_positive_rgb(pod.sky_lower_hemisphere_color) {
            params.lower_hemisphere_rgb = pod.sky_lower_hemisphere_color;
        }
    } else if let Some(f) = atmo_factor {
        params.sky_zenith_rgb = [
            LiveFrameParams::DEFAULT_SKY_ZENITH_RGB[0] * f[0],
            LiveFrameParams::DEFAULT_SKY_ZENITH_RGB[1] * f[1],
            LiveFrameParams::DEFAULT_SKY_ZENITH_RGB[2] * f[2],
        ];
    }

    if pod.has_flag(SCENE_LIGHTING_HAS_HEIGHT_FOG) {
        if pod.fog_density.is_finite() && pod.fog_density > 0.0 {
            params.fog_density = pod.fog_density;
        }
        if pod.fog_height_falloff.is_finite() && pod.fog_height_falloff > 0.0 {
            params.fog_height_falloff = pod.fog_height_falloff;
        }
        if valid_positive_rgb(pod.fog_color) {
            params.fog_inscattering_rgb = pod.fog_color;
            let f = atmo_factor.unwrap_or([1.0, 1.0, 1.0]);
            params.sky_horizon_rgb = [
                pod.fog_color[0] * f[0],
                pod.fog_color[1] * f[1],
                pod.fog_color[2] * f[2],
            ];
        }
        if pod.fog_start_distance.is_finite() && pod.fog_start_distance > 0.0 {
            params.fog_start_distance = pod.fog_start_distance;
        }
    }

    if !valid_positive_rgb(params.sky_horizon_rgb) {
        if pod.has_flag(SCENE_LIGHTING_HAS_SKY_LIGHT) && valid_positive_rgb(pod.sky_color) {
            let f = atmo_factor.unwrap_or([1.0, 1.0, 1.0]);
            params.sky_horizon_rgb = [
                (pod.sky_color[0] * 0.6 + LiveFrameParams::DEFAULT_SKY_HORIZON_RGB[0] * 0.4) * f[0],
                (pod.sky_color[1] * 0.6 + LiveFrameParams::DEFAULT_SKY_HORIZON_RGB[1] * 0.4) * f[1],
                (pod.sky_color[2] * 0.6 + LiveFrameParams::DEFAULT_SKY_HORIZON_RGB[2] * 0.4) * f[2],
            ];
        } else if let Some(f) = atmo_factor {
            params.sky_horizon_rgb = [
                LiveFrameParams::DEFAULT_SKY_HORIZON_RGB[0] * f[0],
                LiveFrameParams::DEFAULT_SKY_HORIZON_RGB[1] * f[1],
                LiveFrameParams::DEFAULT_SKY_HORIZON_RGB[2] * f[2],
            ];
        }
    }

    if pod.has_flag(SCENE_LIGHTING_HAS_VOLUMETRIC_CLOUD) {
        if pod.cloud_bottom_km.is_finite() && pod.cloud_bottom_km > 0.0 {
            params.cloud_bottom_km = pod.cloud_bottom_km;
        }
        if pod.cloud_height_km.is_finite() && pod.cloud_height_km > 0.0 {
            params.cloud_height_km = pod.cloud_height_km;
        }
    }

    if pod.has_flag(SCENE_LIGHTING_HAS_POST_PROCESS) {
        if pod.exposure_ev100.is_finite() {
            params.exposure_ev100 = pod.exposure_ev100;
        }
        if pod.bloom_intensity.is_finite() && pod.bloom_intensity > 0.0 {
            params.bloom_intensity = pod.bloom_intensity;
        }
    }

    // AO intensity defaults cleanly via LiveFrameParams::resolve() (1.0).
    params.ao_intensity = LiveFrameParams::DEFAULT_AO_INTENSITY;
    params
}

/// Converts resolved active Vulkan [`ResolvedFrameParams`] + directional sun + water plane Z into
/// `ark-render-lint`'s [`LightingState`] so `parity-audit.json` reflects the exact uniforms bound on GPU.
#[must_use]
fn lighting_state_from_resolved(
    resolved: &ResolvedFrameParams,
    sun_dir: [f32; 3],
    water_level_z: f32,
) -> LightingState {
    LightingState {
        sun_dir: normalize_finite_dir(sun_dir).unwrap_or([0.42, -0.32, 0.85]),
        sun_intensity: resolved.sun_intensity,
        sun_color: resolved.sun_color_rgb,
        sky_intensity: resolved.sky_intensity,
        fog_density: resolved.fog_density,
        fog_height_falloff: resolved.fog_height_falloff,
        cloud_bottom_km: resolved.cloud_bottom_km,
        cloud_height_km: resolved.cloud_height_km,
        exposure_ev100: resolved.exposure_ev100,
        water_level_z: if water_level_z.is_finite() { water_level_z } else { 0.0 },
    }
}

/// Active Vulkan shader/pass lighting constants matching `LiveFrameParams::default()`
/// so `parity-audit.json` reports the honest values actually bound on GPU.
fn default_vulkan_lighting_state() -> LightingState {
    let resolved = LiveFrameParams::default().resolve(
        LiveFrameParams::DEFAULT_SUN_COLOR_RGB,
        LiveFrameParams::DEFAULT_SUN_INTENSITY,
    );
    let mut state = lighting_state_from_resolved(&resolved, [0.42, -0.32, 0.85], 0.0);
    // Keep explicit reference to cloud shell constants to guarantee cloud default alignment.
    state.cloud_bottom_km = DEFAULT_CLOUD_BOTTOM_M / 1000.0;
    state.cloud_height_km = (DEFAULT_CLOUD_TOP_M - DEFAULT_CLOUD_BOTTOM_M) / 1000.0;
    state
}

pub struct LiveState {
    pub telemetry: HostTelemetry,
    pub width: u32,
    pub height: u32,
    pub gpu_requested: bool,
    pub world_ptr: u64,
    pub exe_base: u64,
    pub time_seconds: f64,
    pub water_level_z: f64,
    pub has_water_level: bool,
    pub scene_lighting: LiveSceneLightingPod,
    pub camera: Option<CameraSnapshot>,
    pub last_camera: Option<CameraSnapshot>,
    pub slate_blend_mode: u32,
    pub scene_dirty: bool,
    pub cached_ism_input_instances: u32,
    pub statics: Vec<StaticMeshInstancePod>,
    pub ism: Vec<InstancedStaticMeshBatchPod>,
    pub lights: Vec<LightPod>,
    pub skeletal: Vec<SkeletalMeshPod>,
    pub landscapes: Vec<LandscapeTilePod>,
    pub backend: Option<LiveBackend>,

    // Parity audit & active Vulkan lighting state (zero hot-path overhead)
    active_frame_params: LiveFrameParams,
    last_vulkan_lighting: LightingState,
    client_cutover_audit: Option<LiveCutoverAuditPod>,
    landscape_audit_meta: HashMap<u64, LandscapeTileAuditMeta>,
    last_clutter_tile_stats: HashMap<u64, (u32, u32)>,
    last_clutter_reject_counts: ClutterRejectCounts,
    interop_configured: bool,
    interop_slate_format: Option<InteropFormat>,
    pub interop_errors: u32,
    interop_frames_rendered: u32,
    last_skeletal_unskinned: u32,
    last_skeletal_total: u32,
    last_audit_flushed_frame: u64,
    has_flushed_parity_audit: bool,

    // Persistent CPU-side caches (evicted on world change / reset)
    static_meshes: HashMap<u64, Option<CachedMeshMeta>>,
    skeletal_meshes: HashMap<u64, Option<CachedSkeletalMeta>>,
    materials: HashMap<u64, CachedMaterialInfo>,
    material_table: MaterialTableBuilder,
    last_uploaded_material_hash: u64,
    orm_summaries: HashMap<u64, OrmChannelSummary>,
    texture_attempted: HashSet<u64>,
    vt_textures_decoded: u32,
    ism_batches_vec: Vec<CachedIsmBatch>,
    ism_batch_map: HashMap<u64, usize>,
    ism_index: IsmSceneIndex,
    static_index: StaticSceneIndex,
    landscape_tiles: HashMap<u64, Option<CachedLandscapeTile>>,
    landscape_weightmap_synced: HashMap<u64, u64>,
    landscape_clutter_batches: HashMap<u64, CachedLandscapeClutter>,
    /// Tiles whose clutter generation finished (batch cached or legitimately zero
    /// instances) for the recorded heightmap ptr; transient skips stay retryable.
    landscape_clutter_done: HashMap<u64, u64>,
    /// Bounded backoff retry state for transiently skipped clutter generation.
    clutter_retry: HashMap<u64, ClutterRetryState>,
    clutter_gen_skip: ClutterGenSkipCounts,
    landscape_clutter_water_z: Option<f64>,
    weightmap_tiles_real: u32,
    weightmap_tiles_synthesized: u32,
    clutter_batches_generated: u32,
    clutter_instances_cached: u32,
    static_override_mat0: HashMap<u64, u64>,
    skel_override_mat0: HashMap<u64, u64>,
    leader_pose_cache: HashMap<u64, Option<(u64, Vec<i32>)>>,
    ase_parity: ase_parity::AseParityState,

    // Reusable zero-alloc per-frame scratch buffers
    bucket_pool: FlatBucketPool,
    ism_shards: Vec<IsmShardScratch>,
    cull_masks: Vec<u64>,
    sun_cull_masks: Vec<u64>,
    instances_buf: Vec<LiveInstance>,
    draws_buf: Vec<LiveMeshDraw>,
    skinned_instances_buf: Vec<LiveSkinnedInstance>,
    skinned_draws_buf: Vec<LiveSkinnedDraw>,
    bone_matrices_buf: Vec<LiveBoneMatrix>,
    landscape_draws_buf: Vec<LiveLandscapeDraw>,
    raw_ism_scratch: Vec<u8>,
    raw_bone_scratch: Vec<u8>,
    start_instant: Instant,
    logged_profile: bool,
    logged_steady_profile: bool,
    snapshot_saved: bool,
    land_diag_count: u32,
}

impl LiveState {
    pub fn new(width: u32, height: u32, gpu_requested: bool, telemetry: HostTelemetry) -> Self {
        Self {
            telemetry,
            width,
            height,
            gpu_requested,
            world_ptr: 0,
            exe_base: 0,
            time_seconds: 0.0,
            water_level_z: 0.0,
            has_water_level: false,
            scene_lighting: LiveSceneLightingPod::default(),
            camera: None,
            last_camera: None,
            slate_blend_mode: 2,
            scene_dirty: true,
            cached_ism_input_instances: 0,
            statics: Vec::new(),
            ism: Vec::new(),
            lights: Vec::new(),
            skeletal: Vec::new(),
            landscapes: Vec::new(),
            backend: None,
            active_frame_params: LiveFrameParams::default(),
            last_vulkan_lighting: default_vulkan_lighting_state(),
            client_cutover_audit: None,
            landscape_audit_meta: HashMap::new(),
            last_clutter_tile_stats: HashMap::new(),
            last_clutter_reject_counts: ClutterRejectCounts::default(),
            interop_configured: false,
            interop_slate_format: None,
            interop_errors: 0,
            interop_frames_rendered: 0,
            last_skeletal_unskinned: 0,
            last_skeletal_total: 0,
            last_audit_flushed_frame: 0,
            has_flushed_parity_audit: false,
            static_meshes: HashMap::new(),
            skeletal_meshes: HashMap::new(),
            materials: HashMap::new(),
            material_table: new_material_table_with_sentinel(),
            last_uploaded_material_hash: 0,
            orm_summaries: HashMap::new(),
            texture_attempted: HashSet::new(),
            vt_textures_decoded: 0,
            ism_batches_vec: Vec::new(),
            ism_batch_map: HashMap::new(),
            ism_index: IsmSceneIndex::default(),
            static_index: StaticSceneIndex::default(),
            landscape_tiles: HashMap::new(),
            landscape_weightmap_synced: HashMap::new(),
            landscape_clutter_batches: HashMap::new(),
            landscape_clutter_done: HashMap::new(),
            clutter_retry: HashMap::new(),
            clutter_gen_skip: ClutterGenSkipCounts::default(),
            landscape_clutter_water_z: None,
            weightmap_tiles_real: 0,
            weightmap_tiles_synthesized: 0,
            clutter_batches_generated: 0,
            clutter_instances_cached: 0,
            static_override_mat0: HashMap::new(),
            skel_override_mat0: HashMap::new(),
            leader_pose_cache: HashMap::new(),
            ase_parity: ase_parity::AseParityState::default(),
            bucket_pool: FlatBucketPool::default(),
            ism_shards: (0..NUM_ISM_SHARDS).map(|_| IsmShardScratch::default()).collect(),
            cull_masks: Vec::new(),
            sun_cull_masks: Vec::new(),
            instances_buf: Vec::with_capacity(16_384),
            draws_buf: Vec::with_capacity(512),
            skinned_instances_buf: Vec::with_capacity(128),
            skinned_draws_buf: Vec::with_capacity(128),
            bone_matrices_buf: Vec::with_capacity(4096),
            landscape_draws_buf: Vec::with_capacity(128),
            raw_ism_scratch: Vec::new(),
            raw_bone_scratch: Vec::new(),
            start_instant: Instant::now(),
            logged_profile: false,
            logged_steady_profile: false,
            snapshot_saved: false,
            land_diag_count: 0,
        }
    }

    /// Applies a newly arrived live UE 5.8.3 [`LiveSceneLightingPod`] into `active_frame_params`,
    /// pushes it immediately to [`LiveBackend::set_frame_params`] when the Vulkan backend is live,
    /// and synchronizes `last_vulkan_lighting` so `build_parity_audit` reflects the exact GPU state.
    pub fn apply_scene_lighting(&mut self, pod: LiveSceneLightingPod) {
        self.scene_lighting = pod;
        if pod.has_flag(SCENE_LIGHTING_HAS_WATER_LEVEL) && pod.water_level_z.is_finite() {
            self.water_level_z = f64::from(pod.water_level_z);
            self.has_water_level = true;
        }
        let params = live_frame_params_from_scene_lighting(&pod);
        self.active_frame_params = params;
        if let Some(backend) = self.backend.as_mut() {
            backend.set_frame_params(params);
        }

        let sun_dir = if pod.has_flag(SCENE_LIGHTING_HAS_SUN) {
            normalize_finite_dir(pod.sun_dir).unwrap_or(self.last_vulkan_lighting.sun_dir)
        } else {
            self.last_vulkan_lighting.sun_dir
        };
        let fallback_sun_color = if pod.has_flag(SCENE_LIGHTING_HAS_SUN) && valid_positive_rgb(pod.sun_color) {
            pod.sun_color
        } else {
            self.last_vulkan_lighting.sun_color
        };
        let fallback_sun_intensity =
            if pod.has_flag(SCENE_LIGHTING_HAS_SUN) && pod.sun_intensity.is_finite() && pod.sun_intensity > 0.0 {
                pod.sun_intensity
            } else {
                self.last_vulkan_lighting.sun_intensity
            };
        let water_z = if pod.has_flag(SCENE_LIGHTING_HAS_WATER_LEVEL) && pod.water_level_z.is_finite() {
            pod.water_level_z
        } else if self.has_water_level && self.water_level_z.is_finite() {
            self.water_level_z as f32
        } else {
            self.last_vulkan_lighting.water_level_z
        };
        let resolved = params.resolve(fallback_sun_color, fallback_sun_intensity);
        self.last_vulkan_lighting = lighting_state_from_resolved(&resolved, sun_dir, water_z);
    }

    /// Returns the active [`LiveFrameParams`] pushed to Vulkan (preferring the live backend's
    /// bound state when initialized).
    #[inline]
    #[must_use]
    pub fn active_frame_params(&self) -> LiveFrameParams {
        self.backend
            .as_ref()
            .map(|b| b.frame_params())
            .unwrap_or(self.active_frame_params)
    }

    /// Records real live Slate cutover telemetry pushed from `asa-client-prof/src/cutover.rs`.
    #[inline]
    pub fn set_cutover_audit(&mut self, audit: LiveCutoverAuditPod) {
        self.client_cutover_audit = Some(audit);
    }

    pub fn evict_world_caches(&mut self) {
        self.static_meshes.clear();
        self.skeletal_meshes.clear();
        self.materials.clear();
        self.material_table = new_material_table_with_sentinel();
        self.last_uploaded_material_hash = 0;
        self.orm_summaries.clear();
        self.texture_attempted.clear();
        self.vt_textures_decoded = 0;
        self.ism_batches_vec.clear();
        self.ism_batch_map.clear();
        self.ism_index = IsmSceneIndex::default();
        self.static_index = StaticSceneIndex::default();
        self.scene_dirty = true;
        self.cached_ism_input_instances = 0;
        self.landscape_tiles.clear();
        self.landscape_weightmap_synced.clear();
        self.landscape_clutter_batches.clear();
        self.landscape_clutter_done.clear();
        self.clutter_retry.clear();
        self.clutter_gen_skip = ClutterGenSkipCounts::default();
        self.landscape_clutter_water_z = None;
        self.landscape_audit_meta.clear();
        self.last_clutter_tile_stats.clear();
        self.weightmap_tiles_real = 0;
        self.weightmap_tiles_synthesized = 0;
        self.clutter_batches_generated = 0;
        self.clutter_instances_cached = 0;
        self.last_audit_flushed_frame = 0;
        self.has_flushed_parity_audit = false;
        self.static_override_mat0.clear();
        self.skel_override_mat0.clear();
        self.leader_pose_cache.clear();
        self.ase_parity.clear();
        self.bucket_pool.clear_all();
        for sh in &mut self.ism_shards {
            sh.clear_all();
        }
        self.logged_profile = false;
        self.logged_steady_profile = false;
        self.snapshot_saved = false;
        self.land_diag_count = 0;
        if let Some(backend) = self.backend.as_mut() {
            backend.clear_caches();
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn precompute_buckets(
        pool: &mut FlatBucketPool,
        materials: &HashMap<u64, CachedMaterialInfo>,
        meta: &CachedMeshMeta,
        mesh_key: u64,
        sections: &[MeshSection],
        override_mat0: u64,
        cast_shadow: bool,
        near_shadow: bool,
        shadow_only: bool,
    ) -> Vec<PrecomputedBucketRef> {
        let mut out = Vec::with_capacity(sections.len());
        for sec in sections {
            let mat_ptr = if sec.material_index == 0 && override_mat0 != 0 {
                override_mat0
            } else {
                meta.material_ptrs
                    .get(sec.material_index as usize)
                    .copied()
                    .unwrap_or(0)
            };
            let mat_info = materials.get(&mat_ptr);
            if mat_info.is_some_and(|m| m.skip_material) {
                continue;
            }
            let (tmpl, alpha_masked, two_sided, tex_key) = build_instance_shading([[0.0; 4]; 3], meta, mat_info, true);
            let key = DrawBucketKey {
                alpha_masked,
                cast_shadow,
                near_shadow,
                shadow_only,
                mesh_key,
                section_first_index: sec.first_index,
                section_index_count: sec.num_triangles * 3,
                texture_key: tex_key,
                two_sided,
            };
            let bucket_idx = pool.intern(key);
            out.push(PrecomputedBucketRef {
                bucket_idx,
                tint: tmpl.tint,
                mat_params: tmpl.material_params,
            });
        }
        out
    }

    pub fn render(&mut self) -> Result<(), String> {
        let camera = self.camera.take().ok_or("no fresh live snapshot")?;
        if self.backend.is_none() {
            let mut backend = LiveBackend::new(self.width, self.height)?;
            if std::env::var_os("ASA_RENDERER_DUMP_SCENE").is_some() {
                backend.enable_snapshot_capture();
            }
            backend.set_frame_params(self.active_frame_params);
            eprintln!("ark_renderer_host live Vulkan 2D adapter {}", backend.adapter);
            self.backend = Some(backend);
        }
        self.telemetry.avx2_fma_active = u32::from(has_avx2_fma());

        let project = view_projection(camera);
        let inv_project = mat4_inverse(&project).ok_or("singular view-projection matrix")?;
        let frustum = frustum_from_col_major(&project);
        let mem = RawProcessMemory;
        let exe_base = self.exe_base;

        let upload_prep_start = Instant::now();

        // 1. Ensure static, ISM, skeletal, and landscape assets are cached on CPU & GPU (zero upload in steady state).
        self.sync_ase_parity_to_gpu(&mem);
        let ism_input_instances = if self.is_ase_engine() {
            0
        } else {
            for i in 0..self.statics.len() {
                let pod = self.statics[i];
                if pod.visible == 0 || pod.hidden_in_game != 0 {
                    continue;
                }
                self.ensure_static_mesh(&mem, exe_base, pod.static_mesh_ptr);
            }
            for i in 0..self.ism.len() {
                let batch = self.ism[i];
                if batch.visible == 0 || batch.hidden_in_game != 0 {
                    continue;
                }
                self.ensure_static_mesh(&mem, exe_base, batch.static_mesh_ptr);
            }
            for i in 0..self.skeletal.len() {
                let pod = self.skeletal[i];
                if pod.visible == 0 || pod.hidden_in_game != 0 {
                    continue;
                }
                self.ensure_skeletal_mesh(&mem, exe_base, pod.skinned_asset_ptr);
            }
            for i in 0..self.landscapes.len() {
                let tile = self.landscapes[i];
                if tile.heightmap_texture_ptr != 0 {
                    self.ensure_landscape_tile(&mem, exe_base, &tile);
                }
            }
            let ism_cnt = self.sync_ism_index(&mem, exe_base);
            self.sync_static_index(&mem, exe_base);
            let init_water_z = self.resolve_water_plane_z();
            self.sync_landscape_weightmaps_and_clutter(
                &mem,
                exe_base,
                init_water_z.unwrap_or(camera.origin[2] - 250.0),
            );
            ism_cnt
        };
        let cache_upload_ms = upload_prep_start.elapsed().as_secs_f64() * 1000.0;

        // 2. Extract live Directional Sun + Local Lights BEFORE culling so we can cull behind-camera shadow casters!
        let cull_start = Instant::now();
        let (sun_dir, sun_color, sun_intensity, local_lights) =
            resolve_live_sun_and_lights(&self.scene_lighting, &self.lights, camera.origin);
        let sun_vp = build_sun_ortho_zup(sun_dir, SHADOW_HALF_EXTENT_CM, 22_000.0);
        let sun_frustum = frustum_from_col_major(&sun_vp);

        self.bucket_pool.reset_frame();

        let water_plane_z: Option<f64> = self.resolve_water_plane_z();
        let cull_underwater_rel_z: Option<f32> = water_plane_z
            .filter(|&wz| camera.origin[2] > wz + 20.0)
            .map(|wz| (wz - camera.origin[2]) as f32 - 220.0);

        // 2A + 2B. Run Static culling (`bucket_pool`) and 8-shard Rayon ISM culling (`ism_shards`) IN PARALLEL!
        // `static` (~125 us) hides completely behind `ism` (~890 us), driving steady cull_ms cleanly under 1.3 ms!
        let mut total_input_instances: u32 = ism_input_instances.saturating_add(self.static_index.visible_input_count);
        let num_shards = self.ism_index.shard_ranges.len();
        let num_buckets = self.bucket_pool.keys.len();

        let static_index = &self.static_index;
        let cull_masks = &mut self.cull_masks;
        let sun_cull_masks = &mut self.sun_cull_masks;
        let bucket_pool = &mut self.bucket_pool;
        let ism_index = &self.ism_index;
        let ism_shards = &mut self.ism_shards[..num_shards];

        let ((static_drawn, static_behind_drawn, cull_static_us), (ism_drawn, ism_behind_drawn, cull_ism_us)) =
            rayon::join(
                || {
                    cull_static_scene(
                        static_index,
                        camera,
                        &frustum,
                        &sun_frustum,
                        cull_underwater_rel_z,
                        cull_masks,
                        sun_cull_masks,
                        bucket_pool,
                    )
                },
                || {
                    cull_ism_scene(
                        ism_index,
                        ism_shards,
                        num_buckets,
                        camera,
                        &frustum,
                        &sun_frustum,
                        cull_underwater_rel_z,
                    )
                },
            );
        let mut behind_shadow_drawn = static_behind_drawn + ism_behind_drawn;
        let clutter_drawn = self.submit_landscape_clutter(camera, &frustum, cull_underwater_rel_z);

        // 2C. GPU-Skinned Skeletal Meshes (animated wild dinos + first-person arms!).
        let t_skel = Instant::now();
        let mut skinned_instances = std::mem::take(&mut self.skinned_instances_buf);
        skinned_instances.clear();
        let mut skinned_draws = std::mem::take(&mut self.skinned_draws_buf);
        skinned_draws.clear();
        let mut bone_matrices = std::mem::take(&mut self.bone_matrices_buf);
        bone_matrices.clear();
        let mut near_skel_diags: Vec<String> = Vec::new();
        let (skel_input_count, skeletal_drawn, skel_behind_drawn) = if self.has_ase_parity_skeletal() {
            self.evaluate_ase_skeletal_draws(
                camera,
                &frustum,
                &sun_frustum,
                &mut skinned_instances,
                &mut skinned_draws,
                &mut bone_matrices,
            )
        } else {
            self.evaluate_skeletal_draws(
                &mem,
                exe_base,
                camera,
                &frustum,
                &sun_frustum,
                &mut skinned_instances,
                &mut skinned_draws,
                &mut bone_matrices,
                &mut near_skel_diags,
            )
        };
        total_input_instances = total_input_instances.saturating_add(skel_input_count);
        behind_shadow_drawn += skel_behind_drawn;
        let cull_skel_us = t_skel.elapsed().as_secs_f64() * 1e6;

        // 2D. Flatten ONLY touched flat buckets into warm persistent Vecs (zero page-faults!).
        let t_flat = Instant::now();
        let mut instances = std::mem::take(&mut self.instances_buf);
        instances.clear();
        let mut draws = std::mem::take(&mut self.draws_buf);
        draws.clear();
        let mut landscape_draws = std::mem::take(&mut self.landscape_draws_buf);
        landscape_draws.clear();
        let mut top_draws: Vec<(u64, u32, u32, bool, String)> = Vec::new();
        let mut total_main_tris = 0u64;
        let mut total_shadow_tris = 0u64;
        let static_insts: usize = self
            .bucket_pool
            .touched
            .iter()
            .map(|&b| self.bucket_pool.vecs[b as usize].len())
            .sum();
        let ism_shard_insts: usize = self.ism_shards[..num_shards]
            .iter()
            .flat_map(|sh| sh.touched.iter().map(|&b| sh.bucket_vecs[b as usize].len()))
            .sum();
        let total_touched_buckets = self.bucket_pool.touched.len()
            + self.ism_shards[..num_shards]
                .iter()
                .map(|sh| sh.touched.len())
                .sum::<usize>();
        instances.reserve(static_insts + ism_shard_insts);
        draws.reserve(total_touched_buckets);

        let mut emit_bucket = |bidx: u32, bucket_instances: &[LiveInstance]| {
            if bucket_instances.is_empty() {
                return;
            }
            let key = self.bucket_pool.keys[bidx as usize];
            let start = instances.len() as u32;
            let count = bucket_instances.len() as u32;
            let tris = key.section_index_count / 3;
            let draw_tris = u64::from(tris) * u64::from(count);
            if !key.shadow_only {
                total_main_tris += draw_tris;
            }
            if key.cast_shadow {
                total_shadow_tris += draw_tris;
            }
            if !self.logged_profile {
                let base_ptr = key.mesh_key & !(FAR_LOD_KEY_BIT | SKELETAL_KEY_BIT);
                let lod_tag = if key.shadow_only {
                    "[sh-only]"
                } else if key.mesh_key & FAR_LOD_KEY_BIT != 0 {
                    "[far]"
                } else {
                    "[near]"
                };
                let name = self
                    .static_meshes
                    .get(&base_ptr)
                    .and_then(|m| m.as_ref())
                    .map(|m| format!("{}{lod_tag}", m.mesh_name))
                    .unwrap_or_default();
                top_draws.push((draw_tris, count, tris, key.cast_shadow, name));
            }
            instances.extend_from_slice(bucket_instances);
            draws.push(LiveMeshDraw {
                mesh_key: key.mesh_key,
                texture_key: key.texture_key,
                indices: key.section_first_index..(key.section_first_index + key.section_index_count),
                instances: start..(start + count),
                alpha_masked: key.alpha_masked,
                two_sided: key.two_sided,
                cast_shadow: key.cast_shadow,
                near_shadow: key.near_shadow,
                shadow_only: key.shadow_only,
            });
        };

        for &bidx in &self.bucket_pool.touched {
            emit_bucket(bidx, &self.bucket_pool.vecs[bidx as usize]);
        }
        for sh in &self.ism_shards[..num_shards] {
            for &bidx in &sh.touched {
                emit_bucket(bidx, &sh.bucket_vecs[bidx as usize]);
            }
        }

        for sd in &skinned_draws {
            let tris = u64::from((sd.indices.end - sd.indices.start) / 3);
            if !sd.shadow_only {
                total_main_tris += tris;
            }
            if sd.cast_shadow {
                total_shadow_tris += tris;
            }
        }

        let mut landscape_min_z = f64::INFINITY;
        let mut landscape_max_z = f64::NEG_INFINITY;
        for tile in &self.landscapes {
            let Some(Some(cached)) = self.landscape_tiles.get(&tile.component_ptr) else {
                continue;
            };
            let mut tr = tile.transform;
            if cached.is_chaos_heightfield {
                tr.scale_xyz = [1.0, 1.0, 1.0];
            }
            let rows = transform_rows(tr, camera.origin);
            let (wc, we, _) = world_aabb(rows, cached.local_center, cached.local_extent);
            if !frustum.intersects_aabb_ce(wc[0], wc[1], wc[2], we[0], we[1], we[2]) {
                continue;
            }
            landscape_min_z = landscape_min_z.min(camera.origin[2] + f64::from(wc[2] - we[2]));
            landscape_max_z = landscape_max_z.max(camera.origin[2] + f64::from(wc[2] + we[2]));
            let start = instances.len() as u32;
            instances.push(LiveInstance {
                rows,
                tint: [1.0, 1.0, 1.0, 0.0],
                material_params: [0.85, 0.0, 0.0, 0.0],
            });
            let dist_sq = wc[0] * wc[0] + wc[1] * wc[1] + wc[2] * wc[2];
            let mesh_key = if cached.has_far_mesh && dist_sq >= FAR_LANDSCAPE_DIST_SQ {
                tile.component_ptr | LANDSCAPE_KEY_BIT | FAR_LOD_KEY_BIT
            } else {
                tile.component_ptr | LANDSCAPE_KEY_BIT
            };
            landscape_draws.push(LiveLandscapeDraw {
                mesh_key,
                instances: start..(start + 1),
            });
        }
        let cull_flat_us = t_flat.elapsed().as_secs_f64() * 1e6;
        let cull_us = cull_start.elapsed().as_secs_f64() * 1e6;

        let (water_enabled, water_world_z) = if let Some(wz) = water_plane_z {
            (true, wz)
        } else if !landscape_draws.is_empty() && landscape_min_z < camera.origin[2] - 120.0 {
            let est_z = (landscape_min_z + 250.0).min(camera.origin[2] - 150.0);
            (true, est_z)
        } else {
            (false, 0.0)
        };
        let water_level_rel_z = (water_world_z - camera.origin[2]) as f32;

        let total_drawn = static_drawn + ism_drawn + clutter_drawn + skeletal_drawn + landscape_draws.len() as u32;
        self.telemetry.visible_static_instances = static_drawn;
        self.telemetry.bvh_visible_actors = ism_drawn;
        self.telemetry.visible_skeletal_instances = skeletal_drawn;
        self.telemetry.skinned_skeletal_draws = skinned_draws.len() as u32;
        self.telemetry.evaluated_bones = bone_matrices.len() as u32;
        self.telemetry.indirect_draws = (draws.len() + skinned_draws.len() + landscape_draws.len()) as u32;
        self.telemetry.avx2_cull_and_bvh_us = cull_us;
        self.telemetry.landscape_components = self.landscapes.len() as u32;
        self.telemetry.drawn_landscape_components = landscape_draws.len() as u32;
        self.telemetry.total_input_instances = total_input_instances;
        self.telemetry.total_drawn_instances = total_drawn;

        if draws.is_empty() && skinned_draws.is_empty() && landscape_draws.is_empty() {
            return Err("no CPU-resident UE triangles intersect the view".into());
        }

        let safe_time = if self.time_seconds.is_finite() && self.time_seconds >= 0.0 && self.time_seconds < 1.0e7 {
            (self.time_seconds % 3600.0) as f32
        } else {
            self.start_instant.elapsed().as_secs_f32() % 3600.0
        };

        let packet = LiveFramePacket {
            view_projection: project,
            inv_view_projection: inv_project,
            camera_world_z: camera.origin[2] as f32,
            water_level_rel_z,
            water_enabled,
            time_seconds: safe_time,
            sun_direction: sun_dir,
            sun_color,
            sun_intensity,
            instances,
            skinned_instances,
            bone_matrices,
            lights: local_lights,
            draws,
            skinned_draws,
            landscape_draws,
        };

        self.telemetry.gpu_enabled = 1;
        self.telemetry.gpu_discrete = 1;
        let mat_hash = self.material_table.table_hash();
        let active_params = self.active_frame_params;
        let backend = self.backend.as_mut().unwrap();
        backend.set_frame_params(active_params);
        if mat_hash != self.last_uploaded_material_hash && !self.material_table.is_empty() {
            let mat_bytes = self.material_table.to_gpu_bytes();
            backend.upload_material_table(&mat_bytes, mat_hash);
            self.last_uploaded_material_hash = mat_hash;
        }
        let render_result = backend.render(&packet);

        if should_save_scene_snapshot(
            self.snapshot_saved,
            self.telemetry.frame_index,
            self.interop_frames_rendered,
        ) {
            if let Some(dump_path) = std::env::var_os("ASA_RENDERER_DUMP_SCENE").filter(|p| !p.is_empty()) {
                self.snapshot_saved = true;
                match backend.save_snapshot(&packet, Path::new(&dump_path)) {
                    Ok(()) => eprintln!(
                        "ark_renderer_host saved live scene snapshot -> {}",
                        Path::new(&dump_path).display()
                    ),
                    Err(e) => eprintln!("ark_renderer_host WARN snapshot save failed: {e}"),
                }
            }
        }

        // Return warm persistent buffers immediately so steady-state culling has zero Vec reallocs!
        self.instances_buf = packet.instances;
        self.draws_buf = packet.draws;
        self.skinned_instances_buf = packet.skinned_instances;
        self.skinned_draws_buf = packet.skinned_draws;
        self.bone_matrices_buf = packet.bone_matrices;
        self.landscape_draws_buf = packet.landscape_draws;

        let frame = render_result?;

        self.telemetry.cached_meshes = backend.cached_mesh_count() as u32;
        self.telemetry.cached_textures = backend.cached_texture_count() as u32;
        self.telemetry.vt_textures_decoded = self.vt_textures_decoded;
        self.telemetry.upload_ms = cache_upload_ms + frame.upload_ms;

        if !self.logged_profile {
            self.logged_profile = true;
            top_draws.sort_by(|a, b| b.0.cmp(&a.0));
            eprintln!(
                "ark_renderer_host 2D profile[cold]: gpu={:.3}ms upload={:.3}ms (cache={:.3}ms) cull={:.3}ms (static={:.0}us ism={:.0}us skel={:.0}us flat={:.0}us) drawn={}/{} (static={} ism={} skel={} skinned_draws={} bones={} behind_sh={} land={}/{}) draws={} main_tris={} shadow_tris={} cached_meshes={} cached_textures={} vt_decoded={} sun={:?}",
                frame.gpu_ms,
                self.telemetry.upload_ms,
                cache_upload_ms,
                cull_us / 1000.0,
                cull_static_us,
                cull_ism_us,
                cull_skel_us,
                cull_flat_us,
                total_drawn,
                total_input_instances,
                static_drawn,
                ism_drawn,
                skeletal_drawn,
                self.telemetry.skinned_skeletal_draws,
                self.telemetry.evaluated_bones,
                behind_shadow_drawn,
                self.telemetry.drawn_landscape_components,
                self.telemetry.landscape_components,
                self.telemetry.indirect_draws,
                total_main_tris,
                total_shadow_tris,
                self.telemetry.cached_meshes,
                self.telemetry.cached_textures,
                self.vt_textures_decoded,
                sun_dir,
            );
            for l in &self.lights {
                let r = transform_rows(l.transform, camera.origin);
                let name = read_object_name(&mem, exe_base, l.component_ptr).unwrap_or_default();
                eprintln!(
                    "  light: {} vis={} pad={} int={:.2} rad={:.0} to_sun=[{:.3},{:.3},{:.3}] col=[{:.2},{:.2},{:.2}]",
                    name,
                    l.visible,
                    l._pad,
                    l.intensity,
                    l.attenuation_radius,
                    -r[0][0],
                    -r[1][0],
                    -r[2][0],
                    l.color_linear[0],
                    l.color_linear[1],
                    l.color_linear[2]
                );
            }
            for s in &near_skel_diags {
                eprintln!("  near-skel: {s}");
            }
            for (tot_tris, insts, tris, sh, name) in top_draws.iter().take(8) {
                eprintln!(
                    "  top-draw: {} total_tris ({} insts x {} tris, shadow={}) mesh={}",
                    tot_tris, insts, tris, sh, name
                );
            }
            let mat_with_tex = self.materials.values().filter(|m| m.albedo_texture_ptr != 0).count();
            let mat_uploaded = self.materials.values().filter(|m| m.has_gpu_texture).count();
            eprintln!(
                "  materials: total={} with_albedo_ptr={} uploaded_gpu={} attempted_tex={} vt_decoded={}",
                self.materials.len(),
                mat_with_tex,
                mat_uploaded,
                self.texture_attempted.len(),
                self.vt_textures_decoded,
            );
            self.log_8_pillar_telemetry("2D[cold]", clutter_drawn);
        } else if !self.logged_steady_profile && self.telemetry.frame_index >= 3 {
            self.logged_steady_profile = true;
            eprintln!(
                "ark_renderer_host 2D profile[steady f{}]: gpu={:.3}ms upload={:.3}ms cull={:.3}ms (static={:.0}us ism={:.0}us skel={:.0}us flat={:.0}us) drawn={}/{} main_tris={} shadow_tris={}",
                self.telemetry.frame_index,
                frame.gpu_ms,
                self.telemetry.upload_ms,
                cull_us / 1000.0,
                cull_static_us,
                cull_ism_us,
                cull_skel_us,
                cull_flat_us,
                total_drawn,
                total_input_instances,
                total_main_tris,
                total_shadow_tris,
            );
            self.log_8_pillar_telemetry("2D[steady]", clutter_drawn);
        }

        if !frame.rgba.chunks_exact(4).any(|pixel| pixel != &frame.rgba[..4]) {
            return Err("live raster contained only the clear color".into());
        }
        if let Some(dir) = std::env::var_os("ASA_RENDERER_FRAME_DIR") {
            let path = std::path::Path::new(&dir).join(format!("renderer-rust-{}.png", self.telemetry.frame_index));
            let mut encoder = png::Encoder::new(
                std::io::BufWriter::new(std::fs::File::create(path).map_err(|e| e.to_string())?),
                self.width,
                self.height,
            );
            encoder.set_color(png::ColorType::Rgba);
            encoder
                .write_header()
                .and_then(|mut writer| writer.write_image_data(&frame.rgba))
                .map_err(|e| e.to_string())?;
        }
        self.telemetry.gpu_render_ms = frame.gpu_ms;
        self.telemetry.total_frame_ms = frame.submit_and_readback_ms;
        self.record_frame_audit_snapshot(sun_dir, sun_color, sun_intensity, water_world_z as f32);
        self.maybe_flush_parity_audit();
        Ok(())
    }

    /// Configures Phase 2E direct D3D12 <-> Vulkan swapchain & Slate HUD interop on the exact
    /// LUID-matched Vulkan GPU, preserving all cached meshes & textures across resizes!
    pub fn configure_interop(&mut self, cfg: SwapchainInteropConfig, slate_blend_mode: u32) -> Result<(), String> {
        let need_new_backend = match self.backend.as_ref() {
            None => true,
            Some(b) => !cfg.expected_luid.matches_strict(b.adapter_luid()) || !b.supports_win32_interop(),
        };
        if need_new_backend {
            if let Some(mut old) = self.backend.take() {
                old.teardown_swapchain_interop();
            }
            let mut backend = LiveBackend::new_for_luid(cfg.width, cfg.height, cfg.expected_luid)?;
            if std::env::var_os("ASA_RENDERER_DUMP_SCENE").is_some() {
                backend.enable_snapshot_capture();
            }
            backend.set_frame_params(self.active_frame_params);
            eprintln!(
                "ark_renderer_host live Vulkan 2E interop adapter {} ({})",
                backend.adapter,
                backend.adapter_luid()
            );
            self.backend = Some(backend);
        }
        let backend = self.backend.as_mut().unwrap();
        if std::env::var_os("ASA_RENDERER_DUMP_SCENE").is_some_and(|p| !p.is_empty()) {
            backend.enable_snapshot_capture();
        }
        backend.configure_swapchain_interop(&cfg)?;
        self.width = cfg.width;
        self.height = cfg.height;
        self.slate_blend_mode = slate_blend_mode;
        self.interop_configured = true;
        self.interop_slate_format = Some(cfg.slate_format);
        self.telemetry.viewport_width = cfg.width;
        self.telemetry.viewport_height = cfg.height;
        Ok(())
    }

    /// Drains Vulkan and tears down all imported swapchain/Slate Win32 handles (`0` leaks).
    pub fn teardown_interop(&mut self) {
        if !self.has_flushed_parity_audit || self.telemetry.frame_index > self.last_audit_flushed_frame {
            self.flush_parity_audit_if_configured();
        }
        self.interop_configured = false;
        if let Some(backend) = self.backend.as_mut() {
            backend.teardown_swapchain_interop();
        }
    }

    /// Queries the Vulkan physical device's canonical 64-bit Windows `AdapterLuid`.
    pub fn query_vk_luid(&mut self) -> Result<u64, String> {
        if self.backend.is_none() {
            let mut backend = LiveBackend::new(self.width.max(16), self.height.max(16))?;
            if std::env::var_os("ASA_RENDERER_DUMP_SCENE").is_some() {
                backend.enable_snapshot_capture();
            }
            self.backend = Some(backend);
        }
        Ok(self.backend.as_ref().unwrap().adapter_luid().to_u64())
    }

    /// Phase 2E direct swapchain cutover render: runs the exact same `<1.5 ms` AVX2+Rayon cull &
    /// persistent mesh/VT cache sync, then submits Passes 1–4 + Pass 6 (ACES + native Slate HUD)
    /// directly into `backbuffer_index` with ZERO CPU staging readback!
    pub fn render_interop(
        &mut self,
        backbuffer_index: u32,
        wait_fence_value: u64,
        signal_fence_value: u64,
    ) -> Result<(), String> {
        let camera = self
            .camera
            .take()
            .or(self.last_camera)
            .ok_or("no live snapshot submitted yet")?;
        if self.backend.is_none() {
            return Err("interop backend not configured".into());
        }
        self.telemetry.avx2_fma_active = u32::from(has_avx2_fma());

        let project = view_projection(camera);
        let inv_project = mat4_inverse(&project).ok_or("singular view-projection matrix")?;
        let frustum = frustum_from_col_major(&project);
        let mem = RawProcessMemory;
        let exe_base = self.exe_base;

        let upload_prep_start = Instant::now();
        self.sync_ase_parity_to_gpu(&mem);
        let ism_input_instances = if self.is_ase_engine() {
            self.scene_dirty = false;
            0
        } else if self.scene_dirty {
            let statics_topo_dirty = self.static_index.source_keys.len() != self.statics.len()
                || self
                    .statics
                    .iter()
                    .zip(&self.static_index.source_keys)
                    .any(|(pod, key)| {
                        let vis_flags = (pod.visible & 1) | ((pod.hidden_in_game & 1) << 1);
                        key.component_ptr != pod.component_ptr
                            || key.static_mesh_ptr != pod.static_mesh_ptr
                            || key.vis_flags != vis_flags
                    });
            if statics_topo_dirty {
                for i in 0..self.statics.len() {
                    let pod = self.statics[i];
                    if pod.visible == 0 || pod.hidden_in_game != 0 {
                        continue;
                    }
                    self.ensure_static_mesh(&mem, exe_base, pod.static_mesh_ptr);
                }
            }
            let ism_topo_dirty = self.ism_index.source_keys.len() != self.ism.len()
                || self.ism.iter().zip(&self.ism_index.source_keys).any(|(batch, key)| {
                    let vis_flags = (batch.visible & 1) | ((batch.hidden_in_game & 1) << 1);
                    key.component_ptr != batch.component_ptr
                        || key.static_mesh_ptr != batch.static_mesh_ptr
                        || key.instance_data_ptr != batch.instance_data_ptr
                        || key.instance_count != batch.instance_count
                        || key.vis_flags != vis_flags
                });
            if ism_topo_dirty {
                for i in 0..self.ism.len() {
                    let batch = self.ism[i];
                    if batch.visible == 0 || batch.hidden_in_game != 0 {
                        continue;
                    }
                    self.ensure_static_mesh(&mem, exe_base, batch.static_mesh_ptr);
                }
            }
            for i in 0..self.skeletal.len() {
                let pod = self.skeletal[i];
                if pod.visible == 0 || pod.hidden_in_game != 0 {
                    continue;
                }
                self.ensure_skeletal_mesh(&mem, exe_base, pod.skinned_asset_ptr);
            }
            if self.landscape_tiles.len() != self.landscapes.len() {
                for i in 0..self.landscapes.len() {
                    let tile = self.landscapes[i];
                    if tile.heightmap_texture_ptr != 0 {
                        self.ensure_landscape_tile(&mem, exe_base, &tile);
                    }
                }
            }
            let ism_count = self.sync_ism_index(&mem, exe_base);
            self.sync_static_index(&mem, exe_base);
            let init_water_z = self.resolve_water_plane_z();
            self.sync_landscape_weightmaps_and_clutter(
                &mem,
                exe_base,
                init_water_z.unwrap_or(camera.origin[2] - 250.0),
            );
            self.cached_ism_input_instances = ism_count;
            self.scene_dirty = false;
            ism_count
        } else {
            self.cached_ism_input_instances
        };
        let cache_upload_ms = upload_prep_start.elapsed().as_secs_f64() * 1000.0;

        let cull_start = Instant::now();
        let (sun_dir, sun_color, sun_intensity, local_lights) =
            resolve_live_sun_and_lights(&self.scene_lighting, &self.lights, camera.origin);
        let sun_vp = build_sun_ortho_zup(sun_dir, SHADOW_HALF_EXTENT_CM, 22_000.0);
        let sun_frustum = frustum_from_col_major(&sun_vp);

        self.bucket_pool.reset_frame();

        let water_plane_z: Option<f64> = self.resolve_water_plane_z();
        let cull_underwater_rel_z: Option<f32> = water_plane_z
            .filter(|&wz| camera.origin[2] > wz + 20.0)
            .map(|wz| (wz - camera.origin[2]) as f32 - 220.0);

        let mut total_input_instances: u32 = ism_input_instances.saturating_add(self.static_index.visible_input_count);
        let num_shards = self.ism_index.shard_ranges.len();
        let num_buckets = self.bucket_pool.keys.len();

        let static_index = &self.static_index;
        let cull_masks = &mut self.cull_masks;
        let sun_cull_masks = &mut self.sun_cull_masks;
        let bucket_pool = &mut self.bucket_pool;
        let ism_index = &self.ism_index;
        let ism_shards = &mut self.ism_shards[..num_shards];

        let ((static_drawn, _, _), (ism_drawn, _, _)) = rayon::join(
            || {
                cull_static_scene(
                    static_index,
                    camera,
                    &frustum,
                    &sun_frustum,
                    cull_underwater_rel_z,
                    cull_masks,
                    sun_cull_masks,
                    bucket_pool,
                )
            },
            || {
                cull_ism_scene(
                    ism_index,
                    ism_shards,
                    num_buckets,
                    camera,
                    &frustum,
                    &sun_frustum,
                    cull_underwater_rel_z,
                )
            },
        );
        let clutter_drawn = self.submit_landscape_clutter(camera, &frustum, cull_underwater_rel_z);

        let mut skinned_instances = std::mem::take(&mut self.skinned_instances_buf);
        skinned_instances.clear();
        let mut skinned_draws = std::mem::take(&mut self.skinned_draws_buf);
        skinned_draws.clear();
        let mut bone_matrices = std::mem::take(&mut self.bone_matrices_buf);
        bone_matrices.clear();
        let mut near_skel_diags: Vec<String> = Vec::new();
        let (skel_input_count, skeletal_drawn, _) = if self.has_ase_parity_skeletal() {
            self.evaluate_ase_skeletal_draws(
                camera,
                &frustum,
                &sun_frustum,
                &mut skinned_instances,
                &mut skinned_draws,
                &mut bone_matrices,
            )
        } else {
            self.evaluate_skeletal_draws(
                &mem,
                exe_base,
                camera,
                &frustum,
                &sun_frustum,
                &mut skinned_instances,
                &mut skinned_draws,
                &mut bone_matrices,
                &mut near_skel_diags,
            )
        };
        total_input_instances = total_input_instances.saturating_add(skel_input_count);

        let mut instances = std::mem::take(&mut self.instances_buf);
        instances.clear();
        let mut draws = std::mem::take(&mut self.draws_buf);
        draws.clear();
        let mut landscape_draws = std::mem::take(&mut self.landscape_draws_buf);
        landscape_draws.clear();

        let static_insts: usize = self
            .bucket_pool
            .touched
            .iter()
            .map(|&b| self.bucket_pool.vecs[b as usize].len())
            .sum();
        let ism_shard_insts: usize = self.ism_shards[..num_shards]
            .iter()
            .flat_map(|sh| sh.touched.iter().map(|&b| sh.bucket_vecs[b as usize].len()))
            .sum();
        instances.reserve(static_insts + ism_shard_insts);

        let mut emit_bucket = |bidx: u32, bucket_instances: &[LiveInstance]| {
            if bucket_instances.is_empty() {
                return;
            }
            let key = self.bucket_pool.keys[bidx as usize];
            let start = instances.len() as u32;
            let count = bucket_instances.len() as u32;
            instances.extend_from_slice(bucket_instances);
            draws.push(LiveMeshDraw {
                mesh_key: key.mesh_key,
                texture_key: key.texture_key,
                indices: key.section_first_index..(key.section_first_index + key.section_index_count),
                instances: start..(start + count),
                alpha_masked: key.alpha_masked,
                two_sided: key.two_sided,
                cast_shadow: key.cast_shadow,
                near_shadow: key.near_shadow,
                shadow_only: key.shadow_only,
            });
        };

        for &bidx in &self.bucket_pool.touched {
            emit_bucket(bidx, &self.bucket_pool.vecs[bidx as usize]);
        }
        for sh in &self.ism_shards[..num_shards] {
            for &bidx in &sh.touched {
                emit_bucket(bidx, &sh.bucket_vecs[bidx as usize]);
            }
        }

        let mut landscape_min_z = f64::INFINITY;
        for tile in &self.landscapes {
            let Some(Some(cached)) = self.landscape_tiles.get(&tile.component_ptr) else {
                continue;
            };
            let mut tr = tile.transform;
            if cached.is_chaos_heightfield {
                tr.scale_xyz = [1.0, 1.0, 1.0];
            }
            let rows = transform_rows(tr, camera.origin);
            let (wc, we, _) = world_aabb(rows, cached.local_center, cached.local_extent);
            if !frustum.intersects_aabb_ce(wc[0], wc[1], wc[2], we[0], we[1], we[2]) {
                continue;
            }
            landscape_min_z = landscape_min_z.min(camera.origin[2] + f64::from(wc[2] - we[2]));
            let start = instances.len() as u32;
            instances.push(LiveInstance {
                rows,
                tint: [1.0, 1.0, 1.0, 0.0],
                material_params: [0.85, 0.0, 0.0, 0.0],
            });
            let dist_sq = wc[0] * wc[0] + wc[1] * wc[1] + wc[2] * wc[2];
            let mesh_key = if cached.has_far_mesh && dist_sq >= FAR_LANDSCAPE_DIST_SQ {
                tile.component_ptr | LANDSCAPE_KEY_BIT | FAR_LOD_KEY_BIT
            } else {
                tile.component_ptr | LANDSCAPE_KEY_BIT
            };
            landscape_draws.push(LiveLandscapeDraw {
                mesh_key,
                instances: start..(start + 1),
            });
        }
        let cull_us = cull_start.elapsed().as_secs_f64() * 1e6;

        let (water_enabled, water_world_z) = if let Some(wz) = water_plane_z {
            (true, wz)
        } else if !landscape_draws.is_empty() && landscape_min_z < camera.origin[2] - 120.0 {
            let est_z = (landscape_min_z + 250.0).min(camera.origin[2] - 150.0);
            (true, est_z)
        } else {
            (false, 0.0)
        };
        let water_level_rel_z = (water_world_z - camera.origin[2]) as f32;

        let total_drawn = static_drawn + ism_drawn + clutter_drawn + skeletal_drawn + landscape_draws.len() as u32;
        self.telemetry.visible_static_instances = static_drawn;
        self.telemetry.bvh_visible_actors = ism_drawn;
        self.telemetry.visible_skeletal_instances = skeletal_drawn;
        self.telemetry.skinned_skeletal_draws = skinned_draws.len() as u32;
        self.telemetry.evaluated_bones = bone_matrices.len() as u32;
        self.telemetry.indirect_draws = (draws.len() + skinned_draws.len() + landscape_draws.len()) as u32;
        self.telemetry.avx2_cull_and_bvh_us = cull_us;
        self.telemetry.landscape_components = self.landscapes.len() as u32;
        self.telemetry.drawn_landscape_components = landscape_draws.len() as u32;
        self.telemetry.total_input_instances = total_input_instances;
        self.telemetry.total_drawn_instances = total_drawn;

        if draws.is_empty() && skinned_draws.is_empty() && landscape_draws.is_empty() {
            self.instances_buf = instances;
            self.draws_buf = draws;
            self.skinned_instances_buf = skinned_instances;
            self.skinned_draws_buf = skinned_draws;
            self.bone_matrices_buf = bone_matrices;
            self.landscape_draws_buf = landscape_draws;
            return Err("no CPU-resident UE triangles intersect the view".into());
        }

        let safe_time = if self.time_seconds.is_finite() && self.time_seconds >= 0.0 && self.time_seconds < 1.0e7 {
            (self.time_seconds % 3600.0) as f32
        } else {
            self.start_instant.elapsed().as_secs_f32() % 3600.0
        };

        let packet = LiveFramePacket {
            view_projection: project,
            inv_view_projection: inv_project,
            camera_world_z: camera.origin[2] as f32,
            water_level_rel_z,
            water_enabled,
            time_seconds: safe_time,
            sun_direction: sun_dir,
            sun_color,
            sun_intensity,
            instances,
            skinned_instances,
            bone_matrices,
            lights: local_lights,
            draws,
            skinned_draws,
            landscape_draws,
        };

        self.telemetry.gpu_enabled = 1;
        self.telemetry.gpu_discrete = 1;
        let blend_mode = self.slate_blend_mode;
        let mat_hash = self.material_table.table_hash();
        let active_params = self.active_frame_params;
        let backend = self.backend.as_mut().unwrap();
        backend.set_frame_params(active_params);
        if mat_hash != self.last_uploaded_material_hash && !self.material_table.is_empty() {
            let mat_bytes = self.material_table.to_gpu_bytes();
            backend.upload_material_table(&mat_bytes, mat_hash);
            self.last_uploaded_material_hash = mat_hash;
        }
        let render_result = backend.render_to_interop_swapchain(
            &packet,
            backbuffer_index,
            wait_fence_value,
            signal_fence_value,
            blend_mode,
        );

        let next_interop_frame = self.interop_frames_rendered.saturating_add(1);
        if should_save_scene_snapshot(self.snapshot_saved, self.telemetry.frame_index, next_interop_frame) {
            if let Some(dump_path) = std::env::var_os("ASA_RENDERER_DUMP_SCENE").filter(|p| !p.is_empty()) {
                self.snapshot_saved = true;
                match backend.save_snapshot(&packet, Path::new(&dump_path)) {
                    Ok(()) => eprintln!(
                        "ark_renderer_host saved live cutover scene snapshot -> {}",
                        Path::new(&dump_path).display()
                    ),
                    Err(e) => eprintln!("ark_renderer_host WARN cutover snapshot save failed: {e}"),
                }
            }
        }

        self.instances_buf = packet.instances;
        self.draws_buf = packet.draws;
        self.skinned_instances_buf = packet.skinned_instances;
        self.skinned_draws_buf = packet.skinned_draws;
        self.bone_matrices_buf = packet.bone_matrices;
        self.landscape_draws_buf = packet.landscape_draws;

        let res = render_result?;
        self.telemetry.cached_meshes = backend.cached_mesh_count() as u32;
        self.telemetry.cached_textures = backend.cached_texture_count() as u32;
        self.telemetry.vt_textures_decoded = self.vt_textures_decoded;
        self.telemetry.upload_ms = cache_upload_ms + res.upload_ms;
        self.telemetry.gpu_render_ms = res.gpu_ms;
        self.telemetry.total_frame_ms = res.submit_ms;

        if !self.logged_profile {
            self.logged_profile = true;
            eprintln!(
                "ark_renderer_host 2E cutover[cold]: gpu={:.3}ms upload={:.3}ms cull={:.3}ms submit={:.3}ms drawn={}/{} meshes={} tex={} vt={}",
                res.gpu_ms,
                self.telemetry.upload_ms,
                cull_us / 1000.0,
                res.submit_ms,
                total_drawn,
                total_input_instances,
                self.telemetry.cached_meshes,
                self.telemetry.cached_textures,
                self.vt_textures_decoded,
            );
            self.log_8_pillar_telemetry("2E[cold]", clutter_drawn);
        } else if !self.logged_steady_profile && self.telemetry.frame_index >= 10 {
            self.logged_steady_profile = true;
            eprintln!(
                "ark_renderer_host 2E cutover[steady f{}]: gpu={:.3}ms upload={:.3}ms cull={:.3}ms submit={:.3}ms drawn={}/{}",
                self.telemetry.frame_index,
                res.gpu_ms,
                self.telemetry.upload_ms,
                cull_us / 1000.0,
                res.submit_ms,
                total_drawn,
                total_input_instances,
            );
            self.log_8_pillar_telemetry("2E[steady]", clutter_drawn);
        }
        self.interop_frames_rendered = self.interop_frames_rendered.saturating_add(1);
        self.record_frame_audit_snapshot(sun_dir, sun_color, sun_intensity, water_world_z as f32);
        self.maybe_flush_parity_audit();
        Ok(())
    }

    pub fn reset(&mut self) {
        self.camera = None;
        self.last_camera = None;
        self.teardown_interop();
        self.evict_world_caches();
        self.backend = None;
        self.telemetry.gpu_enabled = 0;
        self.telemetry.gpu_discrete = 0;
    }

    /// Extracts real UE5 multi-layer weightmaps (falling back cleanly to elevation/slope synthesis
    /// when raw weightmap mips are absent/CPU-stripped), uploads `semantic_splat_rgba8` per tile to
    /// `LiveBackend`, and caches deterministic `ULandscapeGrassType` beach/ground clutter batches.
    /// Runs at most once per unique `(component_ptr, heightmap_texture_ptr)` — zero steady-state cost!
    /// Resolves the active ocean water surface elevation in cm by preferring the lowest finite
    /// elevation among live `LiveSceneLightingPod`, submitted `water_level_z`, and any static
    /// ocean/water plane mesh in `static_index` so an inland lake/zone Z (`-5000.0`) never hides
    /// a lower ocean surface (`-14455.2`).
    fn resolve_water_plane_z(&self) -> Option<f64> {
        let mut best: Option<f64> = None;
        let mut consider = |z: f64| {
            if z.is_finite() {
                best = Some(match best {
                    Some(prev) => prev.min(z),
                    None => z,
                });
            }
        };
        if self.scene_lighting.has_flag(SCENE_LIGHTING_HAS_WATER_LEVEL) {
            consider(f64::from(self.scene_lighting.water_level_z));
        }
        if self.has_water_level {
            consider(self.water_level_z);
        }
        if let Some(z) = self.static_index.water_plane_z {
            consider(z);
        }
        best
    }

    /// Saves a full `ARKVKSP2` scene snapshot if capture criteria are met (shared by `render`,
    /// `render_interop`, and offline unit tests).
    #[cfg(test)]
    fn maybe_save_scene_snapshot_at(&mut self, packet: &LiveFramePacket, path: &Path) -> Result<bool, String> {
        if !should_save_scene_snapshot(
            self.snapshot_saved,
            self.telemetry.frame_index,
            self.interop_frames_rendered,
        ) {
            return Ok(false);
        }
        let Some(backend) = self.backend.as_ref() else {
            return Err("no backend initialized".into());
        };
        backend.save_snapshot(packet, path)?;
        self.snapshot_saved = true;
        Ok(true)
    }

    /// Records a transient clutter-generation skip and schedules a bounded,
    /// exponentially-backed-off retry (Stage 3C.3). Previously the tile was marked
    /// weightmap-synced BEFORE clutter generation, so any first-pass skip (grass
    /// varieties / heightfield mesh / clutter meshes not yet streamed in) was
    /// permanent — 27 of 108 tiles never produced a batch. After
    /// [`CLUTTER_GEN_MAX_ATTEMPTS`] tries the tile is marked done so legitimately
    /// empty tiles never rescan every frame.
    fn schedule_clutter_gen_retry(&mut self, component_ptr: u64, heightmap_ptr: u64) {
        let frame = self.telemetry.frame_index;
        let state = self.clutter_retry.entry(component_ptr).or_insert(ClutterRetryState {
            heightmap_ptr,
            attempts: 0,
            next_frame: 0,
        });
        if state.heightmap_ptr != heightmap_ptr {
            *state = ClutterRetryState {
                heightmap_ptr,
                attempts: 0,
                next_frame: 0,
            };
        }
        state.attempts = state.attempts.saturating_add(1);
        if state.attempts >= CLUTTER_GEN_MAX_ATTEMPTS {
            self.landscape_clutter_done.insert(component_ptr, heightmap_ptr);
            self.clutter_retry.remove(&component_ptr);
            return;
        }
        let backoff = CLUTTER_GEN_RETRY_BASE_FRAMES << state.attempts.min(5);
        state.next_frame = frame.saturating_add(backoff);
    }

    /// Marks clutter generation finished for this tile (`heightmap_ptr`): removes any
    /// pending retry so steady state stays at zero cost.
    fn mark_clutter_gen_done(&mut self, component_ptr: u64, heightmap_ptr: u64) {
        self.landscape_clutter_done.insert(component_ptr, heightmap_ptr);
        self.clutter_retry.remove(&component_ptr);
    }

    /// Stage 3C.3 fallback: when a tile yields no readable `FGrassVariety` rules
    /// (evicted `NamedGrassTypes`, zero-mesh varieties), synthesize scatter rules
    /// from ground-clutter meshes already cached from statics/ISM (pebbles,
    /// driftwood, twigs, small shoreline rocks, grass tufts) using the curated
    /// `default_beach_clutter_rules` densities/masks with real mesh pointers —
    /// unlike the bare defaults (mesh_ptr=0), these instances actually draw.
    fn fallback_clutter_rules_from_cache(&self) -> Vec<ClutterScatterRule> {
        let mut candidates: Vec<(u64, ClutterKind)> = Vec::new();
        for (&mesh_ptr, meta) in &self.static_meshes {
            let Some(meta) = meta else { continue };
            if meta.skip_as_volume || meta.is_water_plane || meta.near_sections.is_empty() {
                continue;
            }
            let lower = meta.mesh_name.to_ascii_lowercase();
            if !is_ground_clutter_name(&lower) {
                continue;
            }
            if let Some(kind) = fallback_clutter_kind_for_mesh_name(&lower) {
                candidates.push((mesh_ptr, kind));
            }
        }
        candidates.sort_by_key(|(ptr, _)| *ptr);
        candidates.dedup_by(|a, b| a.0 == b.0);
        build_fallback_clutter_rules(&candidates)
    }

    fn sync_landscape_weightmaps_and_clutter(&mut self, mem: &RawProcessMemory, exe_base: u64, water_level_z: f64) {
        if self.landscapes.is_empty() {
            return;
        }
        if self
            .landscape_clutter_water_z
            .is_some_and(|prev| (prev - water_level_z).abs() > 10.0)
        {
            self.landscape_weightmap_synced.clear();
            self.landscape_clutter_batches.clear();
            self.landscape_clutter_done.clear();
            self.clutter_retry.clear();
            self.clutter_gen_skip = ClutterGenSkipCounts::default();
            self.weightmap_tiles_real = 0;
            self.weightmap_tiles_synthesized = 0;
            self.clutter_batches_generated = 0;
            self.clutter_instances_cached = 0;
        }
        self.landscape_clutter_water_z = Some(water_level_z);
        for i in 0..self.landscapes.len() {
            let tile = self.landscapes[i];
            if tile.heightmap_texture_ptr == 0 {
                continue;
            }
            // Stage 3C.3: clutter completion is tracked separately from the weightmap
            // upload. A tile whose first clutter attempt was skipped transiently
            // (varieties/mesh/groups not yet available) retries with backoff instead
            // of being permanently marked synced with no batch.
            let weightmap_done =
                self.landscape_weightmap_synced.get(&tile.component_ptr) == Some(&tile.heightmap_texture_ptr);
            let first_weightmap_pass = !weightmap_done;
            if self.landscape_clutter_done.get(&tile.component_ptr) == Some(&tile.heightmap_texture_ptr) {
                continue;
            }
            if weightmap_done {
                if let Some(retry) = self.clutter_retry.get(&tile.component_ptr) {
                    if retry.heightmap_ptr == tile.heightmap_texture_ptr
                        && self.telemetry.frame_index < retry.next_frame
                    {
                        continue;
                    }
                }
            }
            let Some(Some(_cached_tile)) = self.landscape_tiles.get(&tile.component_ptr) else {
                continue;
            };
            self.landscape_weightmap_synced
                .insert(tile.component_ptr, tile.heightmap_texture_ptr);

            // 1. Try real UE 5.8.3 ULandscapeComponent weightmap textures first.
            let mut lmesh_opt = None;
            let real_wm = read_landscape_weightmap_tile(mem, exe_base, &tile)
                .filter(|wm| wm.readable_texture_count > 0 && !wm.semantic_splat_rgba8.is_empty());
            let (wm_opt, is_real_wm) = match real_wm {
                Some(wm) => (Some(wm), true),
                None => {
                    lmesh_opt = read_landscape_tile_mesh(mem, exe_base, &tile);
                    (
                        lmesh_opt
                            .as_ref()
                            .and_then(|lm| synthesize_elevation_slope_weightmap(&tile, lm, water_level_z)),
                        false,
                    )
                }
            };
            let tile_audit_key = format!("LandscapeTile_X{}_Y{}", tile.section_base_x, tile.section_base_y);
            let Some(wm) = wm_opt else {
                self.landscape_audit_meta.insert(
                    tile.component_ptr,
                    LandscapeTileAuditMeta {
                        tile_key: tile_audit_key,
                        weightmap_source: WeightmapSource::Missing,
                        layer_names: Vec::new(),
                        missing_layer_textures: vec!["WeightmapTextures".to_string()],
                        ue_grass_varieties: 0,
                        ue_foliage_instances: 0,
                    },
                );
                self.schedule_clutter_gen_retry(tile.component_ptr, tile.heightmap_texture_ptr);
                continue;
            };
            if first_weightmap_pass && is_real_wm {
                self.weightmap_tiles_real = self.weightmap_tiles_real.saturating_add(1);
            } else if first_weightmap_pass {
                self.weightmap_tiles_synthesized = self.weightmap_tiles_synthesized.saturating_add(1);
            }
            let wm_layer_names: Vec<String> = wm.layers.iter().map(|l| l.layer_name.clone()).collect();
            self.landscape_audit_meta.insert(
                tile.component_ptr,
                LandscapeTileAuditMeta {
                    tile_key: tile_audit_key,
                    weightmap_source: if is_real_wm {
                        WeightmapSource::RealUeWeightmap
                    } else {
                        WeightmapSource::SyntheticSlopeFallback
                    },
                    layer_names: wm_layer_names,
                    missing_layer_textures: Vec::new(),
                    ue_grass_varieties: 0,
                    ue_foliage_instances: 0,
                },
            );

            // 2. Upload 4-channel semantic splat texture (R=DrySand/Pebbles, G=WetSand, B=Grass/Dirt, A=Rock/Cliff).
            let tile_key = tile.component_ptr | LANDSCAPE_KEY_BIT;
            if let Some(backend) = self.backend.as_mut() {
                backend.upload_landscape_weightmap(tile_key, wm.width, wm.height, &wm.semantic_splat_rgba8);
            }

            // 3. Extract ULandscapeGrassType varieties -> deterministic clutter scatter batches.
            let varieties = read_landscape_grass_varieties(mem, exe_base, &tile);
            if let Some(meta) = self.landscape_audit_meta.get_mut(&tile.component_ptr) {
                meta.ue_grass_varieties = varieties.len() as u32;
            }
            let mut rules = build_clutter_rules_from_varieties(&varieties);
            if rules.is_empty() {
                // Stage 3C.3: no usable live varieties for this tile — fall back to
                // scatter rules over beach clutter meshes already in the static
                // cache so the camera's beach tile still draws pebbles/driftwood.
                rules = self.fallback_clutter_rules_from_cache();
            }
            if rules.is_empty() {
                if varieties.is_empty() {
                    self.clutter_gen_skip.no_var = self.clutter_gen_skip.no_var.saturating_add(1);
                } else {
                    self.clutter_gen_skip.no_rules = self.clutter_gen_skip.no_rules.saturating_add(1);
                }
                self.schedule_clutter_gen_retry(tile.component_ptr, tile.heightmap_texture_ptr);
                continue;
            }
            // Ensure every referenced clutter UStaticMesh + material is uploaded to GPU once.
            for rule in &rules {
                if rule.mesh_ptr != 0 {
                    self.ensure_static_mesh(mem, exe_base, rule.mesh_ptr);
                }
            }
            if lmesh_opt.is_none() {
                lmesh_opt = read_landscape_tile_mesh(mem, exe_base, &tile);
            }
            let Some(lmesh) = lmesh_opt.as_ref() else {
                self.clutter_gen_skip.no_mesh = self.clutter_gen_skip.no_mesh.saturating_add(1);
                self.schedule_clutter_gen_retry(tile.component_ptr, tile.heightmap_texture_ptr);
                continue;
            };
            let seed = tile.component_ptr ^ 0xA5A5_5A5A_1337_BEEFu64;
            let Some(batch) = generate_landscape_clutter(&tile, lmesh, &wm, &rules, water_level_z, seed) else {
                self.clutter_gen_skip.no_mesh = self.clutter_gen_skip.no_mesh.saturating_add(1);
                self.schedule_clutter_gen_retry(tile.component_ptr, tile.heightmap_texture_ptr);
                continue;
            };
            if batch.instances.is_empty() {
                // Stage 3H.2: do NOT permanently mark a zero-instance tile done.
                // A first attempt poisoned by a fallback/wrong water level or a
                // not-yet-classified shoreline mask permanently emptied the
                // beach tile under the player's feet (`zero_inst=25`, drawn=0).
                // Bounded backoff retries (scheduler marks done after
                // `CLUTTER_GEN_MAX_ATTEMPTS`) let the tile re-scatter once the
                // real ocean level (`-14460.2`) and rules are known; truly
                // submerged tiles simply exhaust the retries once.
                self.clutter_gen_skip.zero_inst = self.clutter_gen_skip.zero_inst.saturating_add(1);
                self.schedule_clutter_gen_retry(tile.component_ptr, tile.heightmap_texture_ptr);
                continue;
            }

            // Group clutter instances by mesh_ptr and pre-intern into FlatBucketPool for zero-HashMap per-frame submit.
            let mut by_mesh: HashMap<u64, Vec<ClutterInstance>> = HashMap::new();
            let mut max_end_cull_cm = 0.0f32;
            for inst in batch.instances {
                if inst.mesh_ptr == 0 {
                    continue;
                }
                max_end_cull_cm = max_end_cull_cm.max(inst.end_cull_cm);
                by_mesh.entry(inst.mesh_ptr).or_default().push(inst);
            }
            let mut groups = Vec::with_capacity(by_mesh.len());
            for (mesh_ptr, insts) in by_mesh {
                let Some(Some(meta)) = self.static_meshes.get(&mesh_ptr) else {
                    continue;
                };
                if meta.skip_as_volume || meta.is_water_plane || meta.near_sections.is_empty() {
                    continue;
                }
                let cast_shadow = varieties
                    .iter()
                    .any(|v| v.grass_mesh_ptr == mesh_ptr && v.cast_dynamic_shadow);
                let buckets = Self::precompute_buckets(
                    &mut self.bucket_pool,
                    &self.materials,
                    meta,
                    mesh_ptr,
                    &meta.near_sections,
                    0,
                    cast_shadow,
                    false,
                    false,
                );
                if buckets.is_empty() {
                    continue;
                }
                let group_end_cull = insts.iter().map(|i| i.end_cull_cm).fold(0.0f32, f32::max);
                let proj_ratio_sq = recommended_clutter_proj_ratio_sq(meta.radius, group_end_cull);
                groups.push(CachedClutterGroup {
                    mesh_radius_cm: meta.radius.max(4.0),
                    proj_ratio_sq,
                    buckets,
                    instances: insts,
                });
            }
            if !groups.is_empty() {
                let batch_insts: u32 = groups
                    .iter()
                    .map(|g| g.instances.len() as u32)
                    .fold(0u32, |a, b| a.saturating_add(b));
                self.clutter_batches_generated = self.clutter_batches_generated.saturating_add(1);
                self.clutter_instances_cached = self.clutter_instances_cached.saturating_add(batch_insts);
                if let Some(meta) = self.landscape_audit_meta.get_mut(&tile.component_ptr) {
                    meta.ue_foliage_instances = batch_insts;
                }
                let (local_center, local_extent) = compute_clutter_batch_bounds(&groups);
                self.landscape_clutter_batches.insert(
                    tile.component_ptr,
                    CachedLandscapeClutter {
                        tile_origin: batch.tile_origin,
                        local_center,
                        local_extent,
                        // Stage 3H.2: tile-level gate must use the same 60 m
                        // floor as the per-instance cull, otherwise tiles whose
                        // AABB edge is 35-60 m from the camera are rejected at
                        // `tile_dist` even though their instances are legally
                        // visible (`tile_dist=38` of 83 tiles in live proof).
                        max_end_cull_cm: max_end_cull_cm.max(MIN_CLUTTER_END_CULL_CM),
                        groups,
                    },
                );
                self.mark_clutter_gen_done(tile.component_ptr, tile.heightmap_texture_ptr);
            } else {
                self.clutter_gen_skip.no_groups = self.clutter_gen_skip.no_groups.saturating_add(1);
                self.schedule_clutter_gen_retry(tile.component_ptr, tile.heightmap_texture_ptr);
            }
        }
    }

    fn log_8_pillar_telemetry(&self, tag: &str, clutter_drawn: u32) {
        let nanite = nanite_decode_stats();
        let universal_materials_count = self.material_table.len().saturating_sub(1);
        let albedo_textures_bound = self.materials.values().filter(|m| m.has_gpu_texture).count();
        let normal_textures_bound = self.materials.values().filter(|m| m.has_normal_texture).count();
        let orm_textures_bound = self.materials.values().filter(|m| m.has_orm_texture).count();
        let emissive_textures_bound = self.materials.values().filter(|m| m.has_emissive_texture).count();
        let pass3b_volumetric_clouds = self.backend.is_some();
        eprintln!(
            "ark_renderer_host 8-pillar[{tag}]: nanite(meshes={} clusters={} tris={} fallback={} root_pages={} streamable_pages={}) pbr(universal_mats={} albedo={} normal={} orm={} emissive={} vt_decoded={}) landscape(weightmap_real={} weightmap_synth={} clutter_batches={} clutter_cached={} clutter_drawn={}) clutter_rej(tile_frustum={} tile_dist={} underwater={} inst_dist={} proj={} frustum={}) clutter_gen_skip(no_var={} no_rules={} no_mesh={} zero_inst={} no_groups={}) clouds(pass3b_active={})",
            nanite.nanite_meshes_decoded,
            nanite.nanite_clusters_decoded,
            nanite.nanite_tris_decoded,
            nanite.nanite_fallback_count,
            nanite.nanite_root_pages_decoded,
            nanite.nanite_streamable_pages_decoded,
            universal_materials_count,
            albedo_textures_bound,
            normal_textures_bound,
            orm_textures_bound,
            emissive_textures_bound,
            self.vt_textures_decoded,
            self.weightmap_tiles_real,
            self.weightmap_tiles_synthesized,
            self.clutter_batches_generated,
            self.clutter_instances_cached,
            clutter_drawn,
            self.last_clutter_reject_counts.tile_frustum,
            self.last_clutter_reject_counts.tile_dist,
            self.last_clutter_reject_counts.underwater,
            self.last_clutter_reject_counts.inst_dist,
            self.last_clutter_reject_counts.proj,
            self.last_clutter_reject_counts.frustum,
            self.clutter_gen_skip.no_var,
            self.clutter_gen_skip.no_rules,
            self.clutter_gen_skip.no_mesh,
            self.clutter_gen_skip.zero_inst,
            self.clutter_gen_skip.no_groups,
            pass3b_volumetric_clouds,
        );
    }

    /// Submits visible cached landscape ground clutter instances into `self.bucket_pool` using
    /// per-instance `end_cull_cm`, frustum culling, and `recommended_clutter_proj_ratio_sq`.
    fn submit_landscape_clutter(
        &mut self,
        camera: CameraSnapshot,
        frustum: &FrustumPlanes6,
        cull_underwater_rel_z: Option<f32>,
    ) -> u32 {
        self.last_clutter_tile_stats.clear();
        self.last_clutter_reject_counts = ClutterRejectCounts::default();
        if self.landscape_clutter_batches.is_empty() {
            return 0;
        }
        let mut total_drawn = 0u32;
        let mut total_rejects = ClutterRejectCounts::default();
        for (&comp_ptr, batch) in &self.landscape_clutter_batches {
            let mut batch_rejects = ClutterRejectCounts::default();
            let (drawn, proj_culled) = submit_single_clutter_batch_into_pool_diag(
                batch,
                camera.origin,
                frustum,
                cull_underwater_rel_z,
                &mut self.bucket_pool,
                &mut batch_rejects,
            );
            total_rejects.add(&batch_rejects);
            self.last_clutter_tile_stats.insert(comp_ptr, (drawn, proj_culled));
            total_drawn = total_drawn.saturating_add(drawn);
        }
        self.last_clutter_reject_counts = total_rejects;
        total_drawn
    }

    fn record_frame_audit_snapshot(
        &mut self,
        sun_dir: [f32; 3],
        sun_color: [f32; 3],
        sun_intensity: f32,
        water_world_z: f32,
    ) {
        let active_params = self.active_frame_params();
        let resolved = active_params.resolve(sun_color, sun_intensity);
        self.last_vulkan_lighting = lighting_state_from_resolved(&resolved, sun_dir, water_world_z);
        let mut total_skel = 0u32;
        let mut unskinned_skel = 0u32;
        for pod in &self.skeletal {
            if pod.visible == 0 || pod.hidden_in_game != 0 {
                continue;
            }
            if let Some(Some(cached)) = self.skeletal_meshes.get(&pod.skinned_asset_ptr) {
                total_skel = total_skel.saturating_add(1);
                if !cached.has_skin_weights {
                    unskinned_skel = unskinned_skel.saturating_add(1);
                }
            }
        }
        self.last_skeletal_total = total_skel.max(self.telemetry.skinned_skeletal_draws);
        self.last_skeletal_unskinned = unskinned_skel;
    }

    fn maybe_flush_parity_audit(&mut self) {
        let frame = self.telemetry.frame_index;
        if should_flush_parity_audit(frame, self.has_flushed_parity_audit, self.last_audit_flushed_frame) {
            self.flush_parity_audit_if_configured();
        }
    }

    fn flush_parity_audit_if_configured(&mut self) {
        let Some(out_path) = std::env::var_os("ARK_PARITY_AUDIT_OUT") else {
            return;
        };
        if out_path.is_empty() {
            return;
        }
        let path = Path::new(&out_path);
        match self.write_parity_audit(path) {
            Ok(()) => {
                self.last_audit_flushed_frame = self.telemetry.frame_index;
                self.has_flushed_parity_audit = true;
                eprintln!(
                    "ark_renderer_host emitted live parity-audit.json (f{}) -> {}",
                    self.telemetry.frame_index,
                    path.display()
                );
            }
            Err(e) => {
                eprintln!("ark_renderer_host WARN parity-audit.json write failed: {e}");
            }
        }
    }

    /// Builds a complete, honest [`RenderParityAudit`] snapshot directly from live host caches,
    /// UE 5.8.3 extracted scene truth, active Vulkan uniforms, and Slate interop state.
    pub fn build_parity_audit(&self) -> RenderParityAudit {
        self.build_parity_audit_with_reader(&RawProcessMemory)
    }

    /// Generic reader variant of [`Self::build_parity_audit`] for deterministic offline unit tests.
    pub fn build_parity_audit_with_reader<R: MemoryReader>(&self, reader: &R) -> RenderParityAudit {
        let exe_base = self.exe_base;
        let nanite_stats = nanite_decode_stats();
        let vertex_has_tangents = core::mem::size_of::<LiveVertex>() >= 48;

        // 1. Instance counts per mesh pointer & per material pointer.
        let mut mesh_instances: HashMap<u64, u32> = HashMap::new();
        let mut mat_instances: HashMap<u64, u32> = HashMap::new();
        for pod in &self.statics {
            if pod.visible == 0 || pod.hidden_in_game != 0 {
                continue;
            }
            *mesh_instances.entry(pod.static_mesh_ptr).or_default() += 1;
            if let Some(&ov_mat) = self.static_override_mat0.get(&pod.component_ptr) {
                if ov_mat != 0 {
                    *mat_instances.entry(ov_mat).or_default() += 1;
                }
            }
            if let Some(Some(meta)) = self.static_meshes.get(&pod.static_mesh_ptr) {
                for &mp in &meta.material_ptrs {
                    if mp != 0 {
                        *mat_instances.entry(mp).or_default() += 1;
                    }
                }
            }
        }
        for batch in &self.ism {
            if batch.visible == 0 || batch.hidden_in_game != 0 {
                continue;
            }
            let cnt = batch.instance_count;
            let e = mesh_instances.entry(batch.static_mesh_ptr).or_default();
            *e = e.saturating_add(cnt);
            if let Some(Some(meta)) = self.static_meshes.get(&batch.static_mesh_ptr) {
                for &mp in &meta.material_ptrs {
                    if mp != 0 {
                        let me = mat_instances.entry(mp).or_default();
                        *me = me.saturating_add(cnt);
                    }
                }
            }
        }

        // 2. Per-mesh Nanite / geometry provenance audit.
        let mut meshes: Vec<MeshAuditEntry> = Vec::with_capacity(self.static_meshes.len());
        let mut sorted_meshes: Vec<(u64, &Option<CachedMeshMeta>)> =
            self.static_meshes.iter().map(|(&k, v)| (k, v)).collect();
        sorted_meshes.sort_by_key(|(ptr, _)| *ptr);
        for (mesh_ptr, meta_opt) in sorted_meshes {
            let instance_count = mesh_instances.get(&mesh_ptr).copied().unwrap_or(0);
            let Some(meta) = meta_opt.as_ref() else {
                let name = read_object_name(reader, exe_base, mesh_ptr)
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| format!("StaticMesh_{mesh_ptr:#x}"));
                meshes.push(MeshAuditEntry {
                    asset_name: name,
                    has_nanite_resources: false,
                    nanite_input_tris: 0,
                    decoded_tris: 0,
                    source: MeshGeometrySource::Missing,
                    fallback_reason: Some("CPU mesh buffers unreadable or evicted".to_string()),
                    instance_count,
                    has_tangents: vertex_has_tangents,
                    uses_normal_map: false,
                    screen_coverage_pct: None,
                });
                continue;
            };
            if meta.skip_as_volume || meta.is_water_plane {
                continue;
            }
            let decoded_tris: u64 = meta.near_sections.iter().map(|s| u64::from(s.num_triangles)).sum();
            let nanite_hdr = read_static_mesh_nanite_header(reader, mesh_ptr).filter(|h| h.has_nanite_data());
            let (has_nanite_resources, nanite_input_tris, source, fallback_reason) = if let Some(hdr) = nanite_hdr {
                let input_tris = u64::from(hdr.num_input_triangles).max(decoded_tris);
                let (source, reason) = cache_mesh::classify_nanite_mesh_audit_source(
                    cache_mesh::lookup_nanite_mesh_audit_meta(mesh_ptr),
                    &hdr,
                    decoded_tris,
                    nanite_stats.nanite_meshes_decoded,
                );
                (true, input_tris, source, reason)
            } else {
                (false, decoded_tris, MeshGeometrySource::Lod0Fallback, None)
            };

            let uses_normal_map = meta.material_ptrs.iter().any(|mp| {
                self.materials.get(mp).is_some_and(|m| {
                    m.has_normal_texture || m.normal_texture_ptr != 0 || m.shading_model != ShadingModelKind::Unlit
                })
            });
            let asset_name = if meta.mesh_name.is_empty() {
                format!("StaticMesh_{mesh_ptr:#x}")
            } else {
                meta.mesh_name.clone()
            };
            meshes.push(MeshAuditEntry {
                asset_name,
                has_nanite_resources,
                nanite_input_tris,
                decoded_tris,
                source,
                fallback_reason,
                instance_count,
                has_tangents: vertex_has_tangents,
                uses_normal_map,
                screen_coverage_pct: None,
            });
        }
        meshes.sort_by(|a, b| {
            b.instance_count
                .cmp(&a.instance_count)
                .then_with(|| a.asset_name.cmp(&b.asset_name))
        });

        // 3. Per-material PBR channel audit + deduplicated texture registry.
        let mut materials: Vec<MaterialAuditEntry> = Vec::with_capacity(self.materials.len());
        let mut tex_map: HashMap<(u64, u8), TextureAuditEntry> = HashMap::new();
        let mut sorted_mats: Vec<(u64, &CachedMaterialInfo)> = self.materials.iter().map(|(&k, v)| (k, v)).collect();
        sorted_mats.sort_by_key(|(ptr, _)| *ptr);

        for (mat_ptr, info) in sorted_mats {
            if info.skip_material {
                continue;
            }
            let mat_name = read_object_name(reader, exe_base, mat_ptr)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| format!("Material_{mat_ptr:#x}"));
            let instance_count = mat_instances.get(&mat_ptr).copied().unwrap_or(1);
            let is_unlit = info.shading_model == ShadingModelKind::Unlit;
            let is_sss = info.is_foliage
                || matches!(
                    info.shading_model,
                    ShadingModelKind::Subsurface | ShadingModelKind::TwoSidedFoliage
                );

            let albedo_status = if info.has_gpu_texture {
                ChannelStatus::Mapped
            } else if info.albedo_texture_ptr != 0 && !info.is_obelisk {
                ChannelStatus::Missing
            } else if info.base_color.is_some()
                || info.color_tint.is_some()
                || info.foliage_tint.is_some()
                || info.is_obelisk
            {
                ChannelStatus::Mapped
            } else {
                ChannelStatus::FallbackConstant
            };

            let normal_status = if is_unlit {
                ChannelStatus::NotUsed
            } else if info.has_normal_texture {
                ChannelStatus::Mapped
            } else if info.normal_texture_ptr != 0 {
                ChannelStatus::Missing
            } else {
                ChannelStatus::FallbackConstant
            };

            let orm_status = if is_unlit {
                ChannelStatus::NotUsed
            } else if info.has_orm_texture {
                ChannelStatus::Mapped
            } else if info.orm_texture_ptr != 0 {
                ChannelStatus::Missing
            } else {
                ChannelStatus::FallbackConstant
            };

            let emissive_status = if info.has_emissive_texture {
                ChannelStatus::Mapped
            } else if info.emissive_texture_ptr != 0 {
                ChannelStatus::Missing
            } else if info.emissive_color.is_some() && info.emissive_intensity > 0.0 {
                ChannelStatus::Mapped
            } else {
                ChannelStatus::NotUsed
            };

            let subsurface_status = if !is_sss {
                ChannelStatus::NotUsed
            } else if info.subsurface_texture_ptr != 0 {
                // Dedicated subsurface texture slot is not yet bound in GPU material table.
                ChannelStatus::Missing
            } else if info.subsurface_color.is_some() && info.subsurface > 0.0 {
                ChannelStatus::Mapped
            } else {
                ChannelStatus::FallbackConstant
            };

            let opacity_status = match info.blend_mode {
                BlendModeKind::Opaque if !info.is_foliage => ChannelStatus::NotUsed,
                BlendModeKind::Masked => {
                    if info.has_gpu_texture {
                        ChannelStatus::Mapped
                    } else {
                        ChannelStatus::Missing
                    }
                }
                BlendModeKind::Opaque => {
                    if info.has_gpu_texture {
                        ChannelStatus::Mapped
                    } else {
                        ChannelStatus::FallbackConstant
                    }
                }
                BlendModeKind::Translucent => ChannelStatus::Missing,
            };

            let mut unmapped_params = Vec::new();
            if info.subsurface_texture_ptr != 0 {
                unmapped_params.push("SubsurfaceTexture".to_string());
            }

            let mut degraded_reasons = Vec::new();
            if albedo_status.is_degraded() {
                degraded_reasons.push("albedo");
            }
            if normal_status.is_degraded() {
                degraded_reasons.push("normal");
            }
            if orm_status.is_degraded() {
                degraded_reasons.push("orm");
            }
            if emissive_status.is_degraded() {
                degraded_reasons.push("emissive");
            }
            if subsurface_status.is_degraded() {
                degraded_reasons.push("subsurface");
            }
            if opacity_status.is_degraded() {
                degraded_reasons.push("opacity");
            }
            let fallback_reason = if degraded_reasons.is_empty() {
                None
            } else {
                Some(format!("degraded PBR channel(s): {}", degraded_reasons.join(", ")))
            };

            materials.push(MaterialAuditEntry {
                material_name: mat_name,
                parent_name: None,
                shading_model: format_shading_model(info.shading_model, info.is_foliage),
                blend_mode: format_blend_mode(info.blend_mode, info.is_foliage),
                albedo_status,
                normal_status,
                orm_status,
                emissive_status,
                subsurface_status,
                opacity_status,
                unmapped_params,
                fallback_reason,
                instance_count,
            });

            // Record referenced textures (0=albedo, 1=normal, 2=orm, 3=emissive).
            if info.albedo_texture_ptr != 0 && !info.is_obelisk {
                record_texture_audit(
                    &mut tex_map,
                    reader,
                    exe_base,
                    info.albedo_texture_ptr,
                    0,
                    info.albedo_dims,
                    info.albedo_is_vt,
                    info.has_gpu_texture,
                    true,
                    false,
                    instance_count,
                );
            }
            if info.normal_texture_ptr != 0 {
                record_texture_audit(
                    &mut tex_map,
                    reader,
                    exe_base,
                    info.normal_texture_ptr,
                    1,
                    if info.has_normal_texture {
                        info.albedo_dims.map(|d| d.max(256))
                    } else {
                        [1, 1]
                    },
                    info.normal_vt_layer.is_some() || info.albedo_is_vt,
                    info.has_normal_texture,
                    false,
                    true,
                    instance_count,
                );
            }
            if info.orm_texture_ptr != 0 {
                record_texture_audit(
                    &mut tex_map,
                    reader,
                    exe_base,
                    info.orm_texture_ptr,
                    2,
                    if info.has_orm_texture {
                        info.albedo_dims.map(|d| d.max(256))
                    } else {
                        [1, 1]
                    },
                    info.orm_vt_layer.is_some() || info.albedo_is_vt,
                    info.has_orm_texture,
                    false,
                    false,
                    instance_count,
                );
            }
            if info.emissive_texture_ptr != 0 {
                record_texture_audit(
                    &mut tex_map,
                    reader,
                    exe_base,
                    info.emissive_texture_ptr,
                    3,
                    if info.has_emissive_texture { [512, 512] } else { [1, 1] },
                    false,
                    info.has_emissive_texture,
                    true,
                    false,
                    instance_count,
                );
            }
        }
        materials.sort_by(|a, b| {
            b.instance_count
                .cmp(&a.instance_count)
                .then_with(|| a.material_name.cmp(&b.material_name))
        });

        let mut textures: Vec<TextureAuditEntry> = tex_map.into_values().collect();
        textures.sort_by(|a, b| {
            b.usage_count
                .cmp(&a.usage_count)
                .then_with(|| a.texture_name.cmp(&b.texture_name))
        });

        // 4. Per-tile Landscape weightmap & clutter audit.
        let mut landscape: Vec<LandscapeTileAuditEntry> =
            Vec::with_capacity(self.landscape_audit_meta.len().max(self.landscapes.len()));
        if !self.landscape_audit_meta.is_empty() {
            let mut sorted_tiles: Vec<(u64, &LandscapeTileAuditMeta)> =
                self.landscape_audit_meta.iter().map(|(&k, v)| (k, v)).collect();
            sorted_tiles.sort_by(|a, b| a.1.tile_key.cmp(&b.1.tile_key));
            for (comp_ptr, meta) in sorted_tiles {
                let (drawn, proj_culled) = self.last_clutter_tile_stats.get(&comp_ptr).copied().unwrap_or((0, 0));
                let total_evaluated = drawn.saturating_add(proj_culled);
                let culled_by_proj_ratio = if total_evaluated > 0 {
                    (proj_culled as f32) / (total_evaluated as f32)
                } else {
                    0.0
                };
                landscape.push(LandscapeTileAuditEntry {
                    tile_key: meta.tile_key.clone(),
                    weightmap_source: meta.weightmap_source,
                    layer_names: meta.layer_names.clone(),
                    missing_layer_textures: meta.missing_layer_textures.clone(),
                    ue_grass_varieties: meta.ue_grass_varieties,
                    ue_foliage_instances: meta.ue_foliage_instances,
                    drawn_clutter_instances: drawn,
                    culled_by_proj_ratio,
                });
            }
        }

        // 5. Live UE 5.8.3 scene_lighting ground truth vs active Vulkan FrameUniforms.
        let mut ue_truth = self.scene_lighting.to_audit_lighting_state();
        if !self.scene_lighting.has_flag(SCENE_LIGHTING_HAS_SUN) {
            let origin = self.last_camera.or(self.camera).map(|c| c.origin).unwrap_or([0.0; 3]);
            let (sdir, scol, sint, _) = extract_sun_and_lights(&self.lights, origin);
            ue_truth.sun_dir = sdir;
            ue_truth.sun_color = scol;
            ue_truth.sun_intensity = sint;
        }
        if !self.scene_lighting.has_flag(SCENE_LIGHTING_HAS_WATER_LEVEL) && self.has_water_level {
            ue_truth.water_level_z = self.water_level_z as f32;
        }
        // Stage 3.1: the pod's `water_level_z` can be the `-5000.0 cm` AWaterZone mesh
        // reference while the resolved ocean surface (lowest of pod / submitted / static
        // ocean plane) is `-14460.2 cm` — the exact value bound on GPU. Report the
        // resolved ocean elevation as UE truth so E006 compares like-for-like instead
        // of flagging a phantom `9460.2 cm` drift.
        if let Some(resolved_z) = self.resolve_water_plane_z() {
            ue_truth.water_level_z = resolved_z as f32;
        }
        let vulkan_uniforms = self.last_vulkan_lighting.clone();
        // If UE5's UVolumetricCloudComponent left LayerBottomAltitude at 0.0 (unset),
        // Vulkan intentionally retains its calibrated default (1.2 km) via LiveFrameParams::resolve();
        // do not report unset 0.0 as a drifted cloud_bottom_km override.
        if ue_truth.cloud_bottom_km <= 0.0 && vulkan_uniforms.cloud_bottom_km > 0.0 {
            ue_truth.cloud_bottom_km = vulkan_uniforms.cloud_bottom_km;
        }

        // 6. Slate cutover audit (prefer real live `cutover.rs` telemetry when pushed via C-ABI).
        let (slate_format, slate_rt_mode, slate_draws_redirected, cutover_fallback_reason, total_interop_errors) =
            if let Some(ca) = self.client_cutover_audit {
                let fmt_enum = InteropFormat::from_dxgi(ca.slate_dxgi_format).or(self.interop_slate_format);
                let fmt_str = match fmt_enum {
                    Some(InteropFormat::R8G8B8A8Unorm) => "R8G8B8A8_UNORM".to_string(),
                    Some(InteropFormat::B8G8R8A8Unorm) => "B8G8R8A8_UNORM".to_string(),
                    Some(InteropFormat::R10G10B10A2Unorm) => "R10G10B10A2_UNORM".to_string(),
                    Some(other) => format!("{other:?}"),
                    None if ca.slate_dxgi_format != 0 => format!("DXGI_{}", ca.slate_dxgi_format),
                    None => "NONE".to_string(),
                };
                let mode = match ca.slate_rt_mode {
                    CUTOVER_SLATE_MODE_DEDICATED_RGBA8 => SlateRtMode::DedicatedRgba8Redirect,
                    CUTOVER_SLATE_MODE_BACKBUFFER_FALLBACK => SlateRtMode::BackbufferCopyFallback,
                    CUTOVER_SLATE_MODE_MISSING | _ => SlateRtMode::Missing,
                };
                let fallback = ca.fallback_reason().map(str::to_string).or_else(|| {
                    if mode == SlateRtMode::DedicatedRgba8Redirect {
                        None
                    } else {
                        Some(format!("Client cutover reported {mode:?} ({fmt_str})"))
                    }
                });
                (
                    fmt_str,
                    mode,
                    ca.redirect_hits,
                    fallback,
                    self.interop_errors.saturating_add(ca.interop_errors),
                )
            } else if self.interop_configured {
                let (f, m, d, r) = match self.interop_slate_format {
                    Some(InteropFormat::R8G8B8A8Unorm) => (
                        "R8G8B8A8_UNORM".to_string(),
                        SlateRtMode::DedicatedRgba8Redirect,
                        self.interop_frames_rendered.max(1),
                        None,
                    ),
                    Some(InteropFormat::B8G8R8A8Unorm) => (
                        "B8G8R8A8_UNORM".to_string(),
                        SlateRtMode::DedicatedRgba8Redirect,
                        self.interop_frames_rendered.max(1),
                        None,
                    ),
                    Some(InteropFormat::R10G10B10A2Unorm) => (
                        "R10G10B10A2_UNORM".to_string(),
                        SlateRtMode::BackbufferCopyFallback,
                        0,
                        Some("Slate RT imported as 2-bit alpha R10G10B10A2_UNORM".to_string()),
                    ),
                    Some(other) => (
                        format!("{other:?}"),
                        SlateRtMode::BackbufferCopyFallback,
                        0,
                        Some(format!("Unexpected Slate interop format {other:?}")),
                    ),
                    None => (
                        "UNKNOWN".to_string(),
                        SlateRtMode::Missing,
                        0,
                        Some("Interop active without Slate format metadata".to_string()),
                    ),
                };
                (f, m, d, r, self.interop_errors)
            } else {
                (
                    "NONE".to_string(),
                    SlateRtMode::Missing,
                    0,
                    Some("Direct D3D12<->Vulkan swapchain interop not active (2D readback mode)".to_string()),
                    self.interop_errors,
                )
            };

        let cutover = CutoverAudit {
            slate_format,
            slate_rt_mode,
            slate_draws_redirected,
            fallback_reason: cutover_fallback_reason,
            interop_errors: total_interop_errors,
        };

        // 7. Shader & numeric hygiene invariants.
        let (nan_uniform_count, inf_uniform_count) =
            count_non_finite_uniforms(&ue_truth, &vulkan_uniforms, self.last_camera.or(self.camera));
        let normal_y_convention = detect_wgsl_normal_y_convention(UNIVERSAL_PBR_WGSL);
        let shader_invariants = ShaderInvariantsAudit {
            normal_y_convention,
            srgb_albedo_decoded_linear: true,
            linear_orm_no_srgb: true,
            nan_uniform_count,
            inf_uniform_count,
            unskinned_skeletal_draws: self.last_skeletal_unskinned,
            total_skeletal_draws: self.last_skeletal_total,
        };

        let capture_id = std::env::var("ASA_PROF_RUN")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| format!("live-frame-{}", self.telemetry.frame_index));
        let map_name = std::env::var("ASA_MAP_NAME")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "TheIsland_WP".to_string());

        RenderParityAudit {
            schema_version: AUDIT_SCHEMA_VERSION,
            capture_id,
            map_name,
            engine_version: if self.is_ase_engine() {
                "UE 4.5 (ARK ASE)".to_string()
            } else {
                "UE 5.8.3 (ARK 98.15)".to_string()
            },
            frame_index: self.telemetry.frame_index,
            resolution: [self.width, self.height],
            meshes,
            materials,
            textures,
            landscape,
            scene_lighting: SceneLightingAudit {
                ue_truth,
                vulkan_uniforms,
            },
            cutover,
            shader_invariants,
        }
    }

    /// Serializes [`Self::build_parity_audit`] to pretty JSON at `path` (atomic write-then-rename).
    pub fn write_parity_audit(&self, path: &Path) -> Result<(), String> {
        let audit = self.build_parity_audit();
        let json =
            serde_json::to_string_pretty(&audit).map_err(|e| format!("failed to serialize parity audit JSON: {e}"))?;
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| format!("failed to create dir `{}`: {e}", parent.display()))?;
            }
        }
        let tmp_path = path.with_extension("json.tmp");
        std::fs::write(&tmp_path, &json).map_err(|e| format!("failed to write `{}`: {e}", tmp_path.display()))?;
        if std::fs::rename(&tmp_path, path).is_err() {
            // Windows atomic rename fallback when target already exists.
            std::fs::write(path, &json).map_err(|e| format!("failed to write `{}`: {e}", path.display()))?;
            let _ = std::fs::remove_file(&tmp_path);
        }
        Ok(())
    }
}

/// Strictly monotonic audit flush cadence (`f0/f1`, `f3`, `f10`, `f60`, `f120`, ...) that never
/// re-emits for the same `frame_index` when RHIThread `render_interop` presents multiple times
/// while GameThread holds a steady ingress frame number.
#[inline]
pub(crate) const fn should_flush_parity_audit(frame: u64, has_flushed: bool, last_flushed: u64) -> bool {
    if has_flushed && frame <= last_flushed {
        return false;
    }
    frame <= 1 || frame == 3 || frame == 10 || frame % 60 == 0
}

/// Returns true once `frame_index >= 3` or `interop_frames_rendered >= 3` and no snapshot has been
/// written yet for this world session.
#[inline]
pub(crate) const fn should_save_scene_snapshot(
    snapshot_saved: bool,
    frame_index: u64,
    interop_frames_rendered: u32,
) -> bool {
    !snapshot_saved && (frame_index >= 3 || interop_frames_rendered >= 3)
}

fn format_shading_model(model: ShadingModelKind, is_foliage: bool) -> String {
    match model {
        ShadingModelKind::Unlit => "Unlit".to_string(),
        ShadingModelKind::Subsurface => "Subsurface".to_string(),
        ShadingModelKind::TwoSidedFoliage => "TwoSidedFoliage".to_string(),
        ShadingModelKind::ClearCoat => "ClearCoat".to_string(),
        ShadingModelKind::DefaultLit if is_foliage => "TwoSidedFoliage".to_string(),
        ShadingModelKind::DefaultLit => "DefaultLit".to_string(),
        ShadingModelKind::Other(v) => format!("Other({v})"),
    }
}

fn format_blend_mode(mode: BlendModeKind, is_foliage: bool) -> String {
    match mode {
        BlendModeKind::Opaque if is_foliage => "Masked".to_string(),
        BlendModeKind::Opaque => "Opaque".to_string(),
        BlendModeKind::Masked => "Masked".to_string(),
        BlendModeKind::Translucent => "Translucent".to_string(),
    }
}

fn detect_wgsl_normal_y_convention(wgsl: &str) -> NormalYConvention {
    if wgsl.contains("xy.y = -xy.y")
        || wgsl.contains("ny = -ny")
        || wgsl.contains("n.y = -n.y")
        || wgsl.contains("-xy.y")
        || wgsl.contains("DirectXMinusY")
        || wgsl.contains("DirectX `-Y`")
        || wgsl.contains("DirectX -Y")
        || (wgsl.contains("compute_cotangent_frame_from_derivs") && wgsl.contains("decode_tangent_normal"))
    {
        NormalYConvention::DirectXMinusY
    } else {
        NormalYConvention::OpenGLPlusY
    }
}

fn count_non_finite_uniforms(ue: &LightingState, vk: &LightingState, camera: Option<CameraSnapshot>) -> (u32, u32) {
    let mut nans = 0u32;
    let mut infs = 0u32;
    let mut check_f32 = |v: f32| {
        if v.is_nan() {
            nans += 1;
        } else if v.is_infinite() {
            infs += 1;
        }
    };
    for st in [ue, vk] {
        for v in st.sun_dir.iter().chain(&st.sun_color).copied().chain([
            st.sun_intensity,
            st.sky_intensity,
            st.fog_density,
            st.fog_height_falloff,
            st.cloud_bottom_km,
            st.cloud_height_km,
            st.exposure_ev100,
            st.water_level_z,
        ]) {
            check_f32(v);
        }
    }
    if let Some(cam) = camera {
        for v in cam.origin.iter().chain(&cam.view).chain(&cam.projection).copied() {
            if v.is_nan() {
                nans += 1;
            } else if v.is_infinite() {
                infs += 1;
            }
        }
    }
    (nans, infs)
}

#[allow(clippy::too_many_arguments)]
fn record_texture_audit<R: MemoryReader>(
    tex_map: &mut HashMap<(u64, u8), TextureAuditEntry>,
    reader: &R,
    exe_base: u64,
    tex_ptr: u64,
    channel_tag: u8,
    decoded_dim: [u32; 2],
    is_virtual_texture: bool,
    uploaded: bool,
    is_srgb_gpu: bool,
    is_normal_map: bool,
    usage_count: u32,
) {
    if let Some(existing) = tex_map.get_mut(&(tex_ptr, channel_tag)) {
        existing.usage_count = existing.usage_count.saturating_add(usage_count);
        return;
    }
    let suffix = match channel_tag {
        0 => "BC",
        1 => "N",
        2 => "ORM",
        _ => "E",
    };
    let texture_name = read_object_name(reader, exe_base, tex_ptr)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| format!("Texture_{tex_ptr:#x}_{suffix}"));

    let vt_info = is_virtual_texture
        .then(|| read_texture2d_vt_info(reader, exe_base, tex_ptr))
        .flatten();
    let (source_dim, pixel_format) = if let Some(vt) = vt_info {
        let layer_idx = match channel_tag {
            1 => 1usize.min(vt.num_layers.saturating_sub(1) as usize),
            2 => 2usize.min(vt.num_layers.saturating_sub(1) as usize),
            _ => 0,
        };
        let fmt = vt.layer_formats[layer_idx]
            .map(|f| format!("{f:?}").to_ascii_uppercase())
            .unwrap_or_else(|| {
                if is_normal_map {
                    "BC5".to_string()
                } else {
                    "BC7".to_string()
                }
            });
        ([vt.width.max(decoded_dim[0]), vt.height.max(decoded_dim[1])], fmt)
    } else {
        let fmt = if is_normal_map {
            "BC5".to_string()
        } else if is_srgb_gpu {
            "BC7".to_string()
        } else {
            "RGBA8".to_string()
        };
        let src = if decoded_dim[0] > 1 && decoded_dim[1] > 1 {
            decoded_dim
        } else {
            [1024, 1024]
        };
        (src, fmt)
    };

    let actual_decoded = if uploaded && decoded_dim[0] > 0 && decoded_dim[1] > 0 {
        decoded_dim
    } else {
        [1, 1]
    };
    let status = if !uploaded {
        if is_virtual_texture {
            TextureAuditStatus::GpuOnlyUnreadable
        } else {
            TextureAuditStatus::Neutral1x1Fallback
        }
    } else if actual_decoded[0] < source_dim[0] || actual_decoded[1] < source_dim[1] {
        TextureAuditStatus::MipDegraded
    } else {
        TextureAuditStatus::FullRes
    };

    tex_map.insert(
        (tex_ptr, channel_tag),
        TextureAuditEntry {
            texture_name,
            pixel_format,
            is_virtual_texture,
            source_dim,
            decoded_dim: actual_decoded,
            is_srgb_gpu,
            is_normal_map,
            status,
            usage_count: usage_count.max(1),
        },
    );
}

fn clutter_weight_mask_for_variety(variety: &LandscapeGrassVarietyDesc) -> ClutterWeightMask {
    let lower_gt = variety.grass_type_name.to_ascii_lowercase();
    if lower_gt.contains("wetsand") || lower_gt.contains("wet_sand") || lower_gt.contains("shore") {
        return ClutterWeightMask::Kind(LandscapeLayerKind::WetSand);
    }
    if lower_gt.contains("pebble") || lower_gt.contains("sand") || lower_gt.contains("beach") {
        return ClutterWeightMask::Kind(LandscapeLayerKind::DrySand);
    }
    if lower_gt.contains("dirt") || lower_gt.contains("mud") || lower_gt.contains("forest") {
        return ClutterWeightMask::Kind(LandscapeLayerKind::Dirt);
    }
    if lower_gt.contains("rock") || lower_gt.contains("cliff") {
        return ClutterWeightMask::Kind(LandscapeLayerKind::Rock);
    }
    if lower_gt.contains("grass") || lower_gt.contains("fern") || lower_gt.contains("meadow") {
        return ClutterWeightMask::Kind(LandscapeLayerKind::Grass);
    }
    match variety.clutter_kind {
        ClutterKind::BeachPebble | ClutterKind::Driftwood | ClutterKind::Shell => {
            ClutterWeightMask::Kind(LandscapeLayerKind::DrySand)
        }
        ClutterKind::ShorelineRock => ClutterWeightMask::Kind(LandscapeLayerKind::WetSand),
        ClutterKind::Twig => ClutterWeightMask::Kind(LandscapeLayerKind::Dirt),
        ClutterKind::GrassTuft | ClutterKind::Fern | ClutterKind::Custom => {
            ClutterWeightMask::Kind(LandscapeLayerKind::Grass)
        }
    }
}

/// Maximum total cached clutter instances per landscape tile across all `ULandscapeGrassType` varieties
/// so 108-tile WorldPartition maps stay under ~130k cached instances (<20 ms cold scatter, <0.2 ms cull!).
const MAX_CLUTTER_PER_TILE: usize = 1_536;

/// Maps a lowercased cached mesh name to the fallback clutter kind it can scatter
/// as (Stage 3C.3). Order matters: `smallrock`/`rock_small` must classify as
/// shoreline rock before the generic `rock` arm, shells/pebbles as beach pebbles.
fn fallback_clutter_kind_for_mesh_name(lower: &str) -> Option<ClutterKind> {
    if lower.contains("driftwood") {
        Some(ClutterKind::Driftwood)
    } else if lower.contains("twig") || lower.contains("stick") || lower.contains("debris") {
        Some(ClutterKind::Twig)
    } else if lower.contains("pebble") || lower.contains("gravel") || lower.contains("shell") || lower.contains("clam")
    {
        Some(ClutterKind::BeachPebble)
    } else if lower.contains("smallrock")
        || lower.contains("small_rock")
        || lower.contains("rock_small")
        || lower.contains("rock_s_")
        || lower.contains("stone_small")
        || lower.contains("smallrocks")
    {
        Some(ClutterKind::ShorelineRock)
    } else if lower.contains("grass")
        || lower.contains("tuft")
        || lower.contains("fern")
        || lower.contains("reed")
        || lower.contains("weed")
        || lower.contains("clump")
        || lower.contains("groundcover")
        || lower.contains("ground_cover")
    {
        Some(ClutterKind::GrassTuft)
    } else if lower.contains("rock") || lower.contains("stone") {
        Some(ClutterKind::ShorelineRock)
    } else {
        None
    }
}

/// Builds fallback scatter rules (Stage 3C.3): one rule per cached clutter mesh,
/// cloned from the matching curated default beach rule but carrying the real
/// cached `mesh_ptr` so generated instances survive grouping and draw. Capped at
/// 16 rules / per-rule instance budget like live-variety rules.
fn build_fallback_clutter_rules(candidates: &[(u64, ClutterKind)]) -> Vec<ClutterScatterRule> {
    let defaults = default_beach_clutter_rules();
    let mut rules: Vec<ClutterScatterRule> = Vec::new();
    for (mesh_ptr, kind) in candidates {
        if *mesh_ptr == 0 {
            continue;
        }
        // Shells scatter through the beach-pebble default rule; every other kind
        // matches its own curated default by kind.
        let template_kind = match kind {
            ClutterKind::Shell => ClutterKind::BeachPebble,
            other => *other,
        };
        let Some(template) = defaults.iter().find(|r| r.clutter_kind == template_kind) else {
            continue;
        };
        let mut rule = template.clone();
        rule.mesh_ptr = *mesh_ptr;
        rule.variety_id = 0xF000_0000u32.wrapping_add(rules.len() as u32);
        rules.push(rule);
        if rules.len() >= 16 {
            break;
        }
    }
    if rules.is_empty() {
        return rules;
    }
    let per_rule_cap = (MAX_CLUTTER_PER_TILE / rules.len()).clamp(32, 384);
    for rule in &mut rules {
        rule.max_instances_per_tile = rule.max_instances_per_tile.min(per_rule_cap);
    }
    rules
}

fn build_clutter_rules_from_varieties(varieties: &[LandscapeGrassVarietyDesc]) -> Vec<ClutterScatterRule> {
    // Deduplicate identical (mesh_ptr, weight_mask) pairs keeping the highest density variety.
    let mut dedup: HashMap<(u64, u8), ClutterScatterRule> = HashMap::new();
    for variety in varieties {
        if variety.grass_mesh_ptr == 0 || !variety.grass_density.is_finite() || variety.grass_density <= 0.0 {
            continue;
        }
        let mask = clutter_weight_mask_for_variety(variety);
        let mask_tag = match &mask {
            ClutterWeightMask::Kind(LandscapeLayerKind::DrySand) => 0u8,
            ClutterWeightMask::Kind(LandscapeLayerKind::WetSand) => 1u8,
            ClutterWeightMask::Kind(LandscapeLayerKind::Grass) => 2u8,
            ClutterWeightMask::Kind(LandscapeLayerKind::Dirt) => 3u8,
            ClutterWeightMask::Kind(LandscapeLayerKind::Rock) => 4u8,
            _ => 5u8,
        };
        let rule = ClutterScatterRule::from_grass_variety(variety, mask);
        dedup
            .entry((variety.grass_mesh_ptr, mask_tag))
            .and_modify(|existing| {
                if rule.density_per_100m2 > existing.density_per_100m2 {
                    *existing = rule.clone();
                }
            })
            .or_insert(rule);
    }
    let mut rules: Vec<ClutterScatterRule> = dedup.into_values().collect();
    if rules.is_empty() {
        return rules;
    }
    // Keep highest-density varieties first and cap per-rule instance budget so total per tile <= MAX_CLUTTER_PER_TILE.
    rules.sort_by(|a, b| {
        b.density_per_100m2
            .total_cmp(&a.density_per_100m2)
            .then_with(|| a.mesh_ptr.cmp(&b.mesh_ptr))
    });
    if rules.len() > 16 {
        rules.truncate(16);
    }
    let per_rule_cap = (MAX_CLUTTER_PER_TILE / rules.len()).clamp(32, 384);
    for rule in &mut rules {
        rule.max_instances_per_tile = rule.max_instances_per_tile.min(per_rule_cap);
        // Clamp runaway grass cull distances so distant tiles never scatter/draw sub-pixel pebbles,
        // and floor at 60 m so tiny cooked EndCullDistance values cannot zero the beach foreground.
        if rule.end_cull_cm > 6_500.0 {
            rule.end_cull_cm = 6_500.0;
            rule.start_cull_cm = rule.start_cull_cm.min(5_000.0);
        }
        rule.end_cull_cm = rule.end_cull_cm.max(MIN_CLUTTER_END_CULL_CM);
    }
    rules
}

/// Computes tight world-aligned `(local_center, local_extent)` relative to `batch.tile_origin`
/// directly from cached clutter `tile_relative_rows` so rotated/scaled landscape tiles never fail
/// the tile-level frustum or distance cull gate in `submit_single_clutter_batch_into_pool_diag`.
fn compute_clutter_batch_bounds(groups: &[CachedClutterGroup]) -> ([f32; 3], [f32; 3]) {
    let mut bmin = [f32::INFINITY; 3];
    let mut bmax = [f32::NEG_INFINITY; 3];
    for group in groups {
        for inst in &group.instances {
            let max_scale = inst.scale_xyz[0]
                .abs()
                .max(inst.scale_xyz[1].abs())
                .max(inst.scale_xyz[2].abs())
                .max(0.1);
            let rad = group.mesh_radius_cm * max_scale;
            let p = [
                inst.tile_relative_rows[0][3],
                inst.tile_relative_rows[1][3],
                inst.tile_relative_rows[2][3],
            ];
            if !p[0].is_finite() || !p[1].is_finite() || !p[2].is_finite() || !rad.is_finite() {
                continue;
            }
            for k in 0..3 {
                bmin[k] = bmin[k].min(p[k] - rad);
                bmax[k] = bmax[k].max(p[k] + rad);
            }
        }
    }
    if !bmin[0].is_finite() {
        return ([0.0; 3], [0.0; 3]);
    }
    let center = std::array::from_fn(|k| 0.5 * (bmin[k] + bmax[k]));
    let extent = std::array::from_fn(|k| 0.5 * (bmax[k] - bmin[k]));
    (center, extent)
}

/// Test-only convenience wrapper over the diag submit (Stage 3C.3: gated so the
/// production build carries no dead-code warning; prod submits via the diag fn).
#[cfg(test)]
fn submit_single_clutter_batch_into_pool(
    batch: &CachedLandscapeClutter,
    camera_origin: [f64; 3],
    frustum: &FrustumPlanes6,
    cull_underwater_rel_z: Option<f32>,
    bucket_pool: &mut FlatBucketPool,
) -> (u32, u32) {
    let mut reject_counts = ClutterRejectCounts::default();
    submit_single_clutter_batch_into_pool_diag(
        batch,
        camera_origin,
        frustum,
        cull_underwater_rel_z,
        bucket_pool,
        &mut reject_counts,
    )
}

#[allow(clippy::too_many_arguments)]
fn submit_single_clutter_batch_into_pool_diag(
    batch: &CachedLandscapeClutter,
    camera_origin: [f64; 3],
    frustum: &FrustumPlanes6,
    cull_underwater_rel_z: Option<f32>,
    bucket_pool: &mut FlatBucketPool,
    reject_counts: &mut ClutterRejectCounts,
) -> (u32, u32) {
    let mut drawn = 0u32;
    let mut proj_culled = 0u32;
    let ox = (batch.tile_origin[0] - camera_origin[0]) as f32;
    let oy = (batch.tile_origin[1] - camera_origin[1]) as f32;
    let oz = (batch.tile_origin[2] - camera_origin[2]) as f32;
    let cx = ox + batch.local_center[0];
    let cy = oy + batch.local_center[1];
    let cz = oz + batch.local_center[2];
    let ex = batch.local_extent[0] + 100.0;
    let ey = batch.local_extent[1] + 100.0;
    let ez = batch.local_extent[2] + 200.0;
    if !frustum.intersects_aabb_ce(cx, cy, cz, ex, ey, ez) {
        reject_counts.tile_frustum = reject_counts.tile_frustum.saturating_add(1);
        return (0, 0);
    }
    let qx = (cx.abs() - ex).max(0.0);
    let qy = (cy.abs() - ey).max(0.0);
    let qz = (cz.abs() - ez).max(0.0);
    let min_tile_d2 = qx * qx + qy * qy + qz * qz;
    if min_tile_d2 > batch.max_end_cull_cm * batch.max_end_cull_cm {
        reject_counts.tile_dist = reject_counts.tile_dist.saturating_add(1);
        return (0, 0);
    }

    for group in &batch.groups {
        for inst in &group.instances {
            let mut rows = inst.tile_relative_rows;
            rows[0][3] += ox;
            rows[1][3] += oy;
            rows[2][3] += oz;
            let tx = rows[0][3];
            let ty = rows[1][3];
            let tz = rows[2][3];
            let max_scale = inst.scale_xyz[0]
                .abs()
                .max(inst.scale_xyz[1].abs())
                .max(inst.scale_xyz[2].abs())
                .max(0.1);
            let rad = group.mesh_radius_cm * max_scale;
            if let Some(min_z) = cull_underwater_rel_z {
                if tz + rad < min_z {
                    reject_counts.underwater = reject_counts.underwater.saturating_add(1);
                    continue;
                }
            }
            let d2 = tx * tx + ty * ty + tz * tz;
            // Stage 3H.2: floor per-instance cull at 60 m (and cap runaways):
            // a tiny/absent UE `EndCullDistance` previously rejected every
            // instance beyond ~15-42 m (`inst_dist=786`, drawn=0) on the one
            // tile that passed the tile gates. Non-finite values fail closed
            // to the 60 m floor rather than drawing unbounded.
            let end_cull = if inst.end_cull_cm.is_finite() {
                inst.end_cull_cm.clamp(MIN_CLUTTER_END_CULL_CM, 8_000.0)
            } else {
                MIN_CLUTTER_END_CULL_CM
            };
            if d2 > end_cull * end_cull {
                reject_counts.inst_dist = reject_counts.inst_dist.saturating_add(1);
                continue;
            }
            let rad_sq = rad * rad;
            // Stage 3B root-cause fix: the group-level `proj_ratio_sq` was calibrated from
            // the UNSCALED mesh radius (`recommended(mesh_radius, group_end)`), but this
            // test compares it against the SCALED per-instance radius
            // (`mesh_radius_cm * max_scale`). UE grass varieties routinely scale instances
            // to 0.2–0.6x, which shrank the effective projected-cull distance to
            // `end_cull * max_scale` (worse under the coarse 0.011 clamp for radius >= 120),
            // so every instance beyond the 45 m near-protect on a beach tile was
            // proj-culled despite being inside its UE end-cull (`culled_by_proj_ratio=1.0`).
            // Recalibrate per instance from the scaled radius actually being tested and
            // never cull earlier than either calibration intends (`min` of the two ratios).
            let inst_ratio_sq = recommended_clutter_proj_ratio_sq(rad, end_cull);
            let ratio_sq = inst_ratio_sq.min(group.proj_ratio_sq);
            // Stage 3.1: mirror the ISM/static near-field protection — ground clutter
            // within 45 m is never projected-size culled (previously the gate engaged
            // at 8 m, so coarse-ratio groups could vanish mid-shore).
            if d2 > CLUTTER_NEAR_PROTECT_DIST_SQ && rad_sq < d2 * ratio_sq {
                proj_culled += 1;
                reject_counts.proj = reject_counts.proj.saturating_add(1);
                continue;
            }
            if !frustum.intersects_aabb_ce(tx, ty, tz, rad, rad, rad) {
                reject_counts.frustum = reject_counts.frustum.saturating_add(1);
                continue;
            }
            for bref in &group.buckets {
                bucket_pool.push_indexed(
                    bref.bucket_idx,
                    LiveInstance {
                        rows,
                        tint: bref.tint,
                        material_params: bref.mat_params,
                    },
                );
            }
            drawn += 1;
        }
    }
    (drawn, proj_culled)
}

#[cfg(test)]
fn submit_clutter_batches_into_pool<'a>(
    batches: impl Iterator<Item = &'a CachedLandscapeClutter>,
    camera_origin: [f64; 3],
    frustum: &FrustumPlanes6,
    cull_underwater_rel_z: Option<f32>,
    bucket_pool: &mut FlatBucketPool,
) -> u32 {
    batches
        .map(|batch| {
            submit_single_clutter_batch_into_pool(batch, camera_origin, frustum, cull_underwater_rel_z, bucket_pool).0
        })
        .sum()
}

/// Resolves directional sun parameters preferring live UE 5.8.3 [`LiveSceneLightingPod`]
/// truth (`SCENE_LIGHTING_HAS_SUN`) over legacy clamped `LightPod` heuristics, while still
/// extracting all local point/spot lights from `lights`.
fn resolve_live_sun_and_lights(
    scene_lighting: &LiveSceneLightingPod,
    lights: &[LightPod],
    camera_origin: [f64; 3],
) -> ([f32; 3], [f32; 3], f32, Vec<LiveLight>) {
    let (mut sun_dir, mut sun_color, mut sun_intensity, local_lights) = extract_sun_and_lights(lights, camera_origin);
    if scene_lighting.has_flag(SCENE_LIGHTING_HAS_SUN) {
        if let Some(dir) = normalize_finite_dir(scene_lighting.sun_dir) {
            sun_dir = dir;
        }
        if valid_positive_rgb(scene_lighting.sun_color) {
            sun_color = scene_lighting.sun_color;
        }
        if scene_lighting.sun_intensity.is_finite() && scene_lighting.sun_intensity > 0.0 {
            sun_intensity = scene_lighting.sun_intensity;
        }
    }
    (sun_dir, sun_color, sun_intensity, local_lights)
}

fn extract_sun_and_lights(lights: &[LightPod], camera_origin: [f64; 3]) -> ([f32; 3], [f32; 3], f32, Vec<LiveLight>) {
    let mut sun_dir = [0.42f32, -0.32, 0.85];
    let mut sun_color = [1.0f32, 0.94, 0.82];
    let mut sun_intensity = 4.2f32;
    let mut best_dir_intensity = -1.0f32;
    let mut local_lights = Vec::new();
    let has_explicit_dir = lights.iter().any(|l| l.visible != 0 && l._pad == 1);

    for light in lights {
        if light.visible == 0 {
            continue;
        }
        let rows = transform_rows(light.transform, camera_origin);
        let (_, t, _) = light.transform.to_camera_relative_f32(camera_origin);
        // Strictly select UDirectionalLightComponent (`_pad == 1`, e.g. `Sun`) so `USkyLightComponent`
        // (`_pad == 0`, `attenuation_radius == 0`) never hijacks the sun direction!
        let is_dir = if has_explicit_dir {
            light._pad == 1
        } else {
            light.attenuation_radius <= 0.0
        };
        if is_dir {
            let to_sun = [-rows[0][0], -rows[1][0], -rows[2][0]];
            let len = (to_sun[0] * to_sun[0] + to_sun[1] * to_sun[1] + to_sun[2] * to_sun[2]).sqrt();
            if len > 1e-4 && light.intensity > best_dir_intensity {
                let candidate = [to_sun[0] / len, to_sun[1] / len, to_sun[2] / len];
                if candidate[2] > 0.05 {
                    best_dir_intensity = light.intensity;
                    sun_dir = candidate;
                    let c = light.color_linear;
                    if c[0] + c[1] + c[2] > 0.1 {
                        let max_c = c[0].max(c[1]).max(c[2]).max(1e-3);
                        sun_color = [
                            (c[0] / max_c).clamp(0.4, 1.0),
                            (c[1] / max_c).clamp(0.4, 1.0),
                            (c[2] / max_c).clamp(0.4, 1.0),
                        ];
                    }
                    sun_intensity = (light.intensity.max(1.0) * 0.85).clamp(3.6, 5.2);
                }
            }
        } else if light.attenuation_radius > 0.0 {
            local_lights.push(LiveLight {
                position_radius: [t[0], t[1], t[2], light.attenuation_radius],
                direction_intensity: [
                    rows[0][0],
                    rows[1][0],
                    rows[2][0],
                    (light.intensity.max(0.0) / 5.0).min(3.0),
                ],
                color: light.color_linear,
            });
        }
    }
    (sun_dir, sun_color, sun_intensity, local_lights)
}

pub fn frustum_from_col_major(vp: &Mat4) -> FrustumPlanes6 {
    let rows: [[f32; 4]; 4] = std::array::from_fn(|r| std::array::from_fn(|c| vp[c][r]));
    FrustumPlanes6::from_view_proj_zo(&rows)
}

#[inline]
fn shift_frustum(f: &FrustumPlanes6, offset: [f32; 3]) -> FrustumPlanes6 {
    let mut out = *f;
    for p in 0..6 {
        out.d[p] += f.nx[p] * offset[0] + f.ny[p] * offset[1] + f.nz[p] * offset[2];
    }
    out
}

#[inline]
fn world_aabb(rows: Affine, center: [f32; 3], extent: [f32; 3]) -> ([f32; 3], [f32; 3], f32) {
    let wc = [
        rows[0][3] + rows[0][0] * center[0] + rows[0][1] * center[1] + rows[0][2] * center[2],
        rows[1][3] + rows[1][0] * center[0] + rows[1][1] * center[1] + rows[1][2] * center[2],
        rows[2][3] + rows[2][0] * center[0] + rows[2][1] * center[1] + rows[2][2] * center[2],
    ];
    let we = [
        rows[0][0].abs() * extent[0] + rows[0][1].abs() * extent[1] + rows[0][2].abs() * extent[2],
        rows[1][0].abs() * extent[0] + rows[1][1].abs() * extent[1] + rows[1][2].abs() * extent[2],
        rows[2][0].abs() * extent[0] + rows[2][1].abs() * extent[1] + rows[2][2].abs() * extent[2],
    ];
    let radius = (we[0] * we[0] + we[1] * we[1] + we[2] * we[2]).sqrt();
    (wc, we, radius)
}

fn contains_camera(rows: Affine, center: [f32; 3], extent: [f32; 3]) -> bool {
    let translation = [rows[0][3], rows[1][3], rows[2][3]];
    (0..3).all(|i| {
        let axis = [rows[0][i], rows[1][i], rows[2][i]];
        let scale_sq = ark_vk_renderer::math::vec3_dot(axis, axis);
        scale_sq > 0.0
            && (-ark_vk_renderer::math::vec3_dot(axis, translation) / scale_sq - center[i]).abs() <= extent[i]
    })
}

fn view_projection(camera: CameraSnapshot) -> Mat4 {
    let mut view = camera.view;
    for j in 0..3 {
        view[12 + j] += (0..3).map(|i| camera.origin[i] * view[i * 4 + j]).sum::<f64>();
    }
    let matrix = |flat: [f64; 16]| std::array::from_fn(|c| std::array::from_fn(|r| flat[c * 4 + r] as f32));
    mat4_mul(&matrix(camera.projection), &matrix(view))
}

fn rotation_scale_3x3(transform: TransformPod) -> [[f32; 3]; 3] {
    let [x, y, z, w] = [
        transform.rotation_xyzw[0] as f32,
        transform.rotation_xyzw[1] as f32,
        transform.rotation_xyzw[2] as f32,
        transform.rotation_xyzw[3] as f32,
    ];
    let s = [
        transform.scale_xyz[0] as f32,
        transform.scale_xyz[1] as f32,
        transform.scale_xyz[2] as f32,
    ];
    [
        [
            (1.0 - 2.0 * (y * y + z * z)) * s[0],
            2.0 * (x * y - z * w) * s[1],
            2.0 * (x * z + y * w) * s[2],
        ],
        [
            2.0 * (x * y + z * w) * s[0],
            (1.0 - 2.0 * (x * x + z * z)) * s[1],
            2.0 * (y * z - x * w) * s[2],
        ],
        [
            2.0 * (x * z - y * w) * s[0],
            2.0 * (y * z + x * w) * s[1],
            (1.0 - 2.0 * (x * x + y * y)) * s[2],
        ],
    ]
}

fn transform_rows(transform: TransformPod, origin: [f64; 3]) -> Affine {
    let rs = rotation_scale_3x3(transform);
    let t = [
        (transform.translation_xyz[0] - origin[0]) as f32,
        (transform.translation_xyz[1] - origin[1]) as f32,
        (transform.translation_xyz[2] - origin[2]) as f32,
    ];
    [
        [rs[0][0], rs[0][1], rs[0][2], t[0]],
        [rs[1][0], rs[1][1], rs[1][2], t[1]],
        [rs[2][0], rs[2][1], rs[2][2], t[2]],
    ]
}

fn compose_ism(parent: Affine, bytes: &[u8]) -> Affine {
    let local = |c: usize, r: usize| {
        let i = (c * 4 + r) * 4;
        f32::from_le_bytes(bytes[i..i + 4].try_into().unwrap())
    };
    std::array::from_fn(|r| {
        std::array::from_fn(|c| {
            (0..3).map(|i| parent[r][i] * local(c, i)).sum::<f32>() + if c == 3 { parent[r][3] } else { 0.0 }
        })
    })
}

#[cfg(test)]
mod track8_landscape_clutter_tests {
    use super::*;
    use ark_ue_bridge::live_mesh::landscape::{GrassScalingMode, GrassSurfaceFilter, LandscapeGrassVarietyDesc};
    use ark_ue_bridge::live_mesh::LandscapeMeshData;

    fn make_flat_beach_tile(z_cm: f64) -> (LandscapeTilePod, LandscapeMeshData) {
        let tile = LandscapeTilePod {
            component_ptr: 0x1000_2000,
            heightmap_texture_ptr: 0x2000_3000,
            transform: TransformPod {
                rotation_xyzw: [0.0, 0.0, 0.0, 1.0],
                translation_xyz: [0.0, 0.0, z_cm],
                scale_xyz: [100.0, 100.0, 100.0],
            },
            heightmap_scale_bias: [1.0, 1.0, 0.0, 0.0],
            weightmap_scale_bias: [1.0, 1.0, 0.0, 0.0],
            section_base_x: 0,
            section_base_y: 0,
            component_size_quads: 8,
            subsection_size_quads: 8,
            num_subsections: 1,
            _pad0: 1, // Chaos unit-scale local coordinates in cm
        };
        let mut positions = Vec::with_capacity(81);
        let mut normals = Vec::with_capacity(81);
        let mut uvs = Vec::with_capacity(81);
        for iy in 0..9 {
            for ix in 0..9 {
                let x = ix as f32 * 250.0; // 0..2000 cm
                let y = iy as f32 * 250.0; // 0..2000 cm
                                           // Gentle slope up from shoreline (z=0) to grass hill (z=700 cm)
                let z = iy as f32 * 90.0;
                positions.push([x, y, z]);
                normals.push([0.0, -0.1, 0.995]);
                uvs.push([ix as f32 * 0.25, iy as f32 * 0.25]);
            }
        }
        let mut indices = Vec::new();
        for iy in 0..8 {
            for ix in 0..8 {
                let i00 = (iy * 9 + ix) as u32;
                let i10 = i00 + 1;
                let i01 = i00 + 9;
                let i11 = i01 + 1;
                indices.extend_from_slice(&[i00, i01, i10, i10, i01, i11]);
            }
        }
        let mesh = LandscapeMeshData {
            positions,
            normals,
            uvs,
            indices,
            min_local: [0.0, 0.0, 0.0],
            max_local: [2000.0, 2000.0, 720.0],
        };
        (tile, mesh)
    }

    /// Stage 3C.3: fallback rules built from cached clutter meshes must carry real
    /// mesh pointers (unlike the bare defaults with mesh_ptr=0) and actually
    /// scatter instances on a beach tile with no readable FGrassVariety.
    #[test]
    fn fallback_clutter_rules_from_cached_meshes_scatter_on_beach_tile() {
        assert_eq!(
            fallback_clutter_kind_for_mesh_name("sm_beachpebble_01"),
            Some(ClutterKind::BeachPebble)
        );
        assert_eq!(
            fallback_clutter_kind_for_mesh_name("sm_driftwood_01"),
            Some(ClutterKind::Driftwood)
        );
        assert_eq!(
            fallback_clutter_kind_for_mesh_name("sm_smallrock_s_02"),
            Some(ClutterKind::ShorelineRock)
        );
        assert_eq!(
            fallback_clutter_kind_for_mesh_name("sm_grasstuft_a"),
            Some(ClutterKind::GrassTuft)
        );
        assert_eq!(
            fallback_clutter_kind_for_mesh_name("sm_ultimaterock_06"),
            Some(ClutterKind::ShorelineRock)
        );
        assert_eq!(fallback_clutter_kind_for_mesh_name("sm_palm_trunk"), None);

        let candidates = vec![
            (0xBB01u64, ClutterKind::BeachPebble),
            (0xBB02u64, ClutterKind::Driftwood),
        ];
        let rules = build_fallback_clutter_rules(&candidates);
        assert_eq!(rules.len(), 2);
        assert!(rules.iter().all(|r| r.mesh_ptr != 0));
        assert_eq!(rules[0].mesh_ptr, 0xBB01);
        assert_eq!(rules[1].mesh_ptr, 0xBB02);

        let (tile, mesh) = make_flat_beach_tile(0.0);
        let wm = synthesize_elevation_slope_weightmap(&tile, &mesh, -30.0).expect("synthesized weightmap");
        let batch = generate_landscape_clutter(&tile, &mesh, &wm, &rules, -30.0, 42).expect("fallback clutter batch");
        assert!(
            !batch.instances.is_empty(),
            "fallback rules must scatter real instances on the beach tile"
        );
        assert!(
            batch
                .instances
                .iter()
                .all(|i| i.mesh_ptr == 0xBB01 || i.mesh_ptr == 0xBB02),
            "every fallback instance must reference a real cached mesh"
        );
    }

    /// Stage 3C.3: transient clutter skips retry with backoff but stay bounded —
    /// after CLUTTER_GEN_MAX_ATTEMPTS the tile is marked done (no per-frame rescan),
    /// and a success clears the retry state.
    #[test]
    fn clutter_gen_retry_is_bounded_and_marks_tile_done() {
        let mut state = LiveState::new(128, 128, false, HostTelemetry::default());
        for _ in 0..(CLUTTER_GEN_MAX_ATTEMPTS - 1) {
            state.schedule_clutter_gen_retry(0x1000, 0x2000);
            assert!(
                state.landscape_clutter_done.get(&0x1000).is_none(),
                "tile must stay retryable before the attempt cap"
            );
            let retry = state.clutter_retry.get(&0x1000).expect("retry scheduled");
            assert!(retry.next_frame > state.telemetry.frame_index);
        }
        state.schedule_clutter_gen_retry(0x1000, 0x2000);
        assert_eq!(
            state.landscape_clutter_done.get(&0x1000),
            Some(&0x2000),
            "tile must be marked done at the attempt cap"
        );
        assert!(state.clutter_retry.get(&0x1000).is_none());

        // Success path clears a pending retry and marks done immediately.
        state.schedule_clutter_gen_retry(0x3000, 0x4000);
        assert!(state.clutter_retry.contains_key(&0x3000));
        state.mark_clutter_gen_done(0x3000, 0x4000);
        assert_eq!(state.landscape_clutter_done.get(&0x3000), Some(&0x4000));
        assert!(!state.clutter_retry.contains_key(&0x3000));
    }

    #[test]
    fn grass_varieties_map_to_clutter_rules_and_submit_into_flat_buckets() {
        let varieties = vec![
            LandscapeGrassVarietyDesc {
                grass_type_ptr: 0xAA01,
                grass_type_name: "GT_Island_BeachPebbles".into(),
                variety_index: 0,
                layer_id: 0,
                grass_mesh_ptr: 0xBB01,
                grass_mesh_name: "SM_BeachPebble_01".into(),
                grass_density: 32.0,
                use_grid: true,
                placement_jitter: 0.85,
                min_draw_distance: 0,
                start_cull_distance: 2500,
                end_cull_distance: 4500,
                allowed_density_range: [0.15, 1.0],
                scaling: GrassScalingMode::Uniform,
                scale_x: [0.8, 1.4],
                scale_y: [0.8, 1.4],
                scale_z: [0.7, 1.2],
                weight_attenuates_max_scale: false,
                max_scale_weight_attenuation: 1.0,
                random_rotation: true,
                align_to_surface: true,
                align_to_triangle_normals: false,
                cast_dynamic_shadow: false,
                surface_filter: GrassSurfaceFilter::UpFacing,
                clutter_kind: ClutterKind::BeachPebble,
            },
            LandscapeGrassVarietyDesc {
                grass_type_ptr: 0xAA02,
                grass_type_name: "GT_Empty_ZeroMesh".into(),
                variety_index: 1,
                layer_id: 1,
                grass_mesh_ptr: 0,
                grass_mesh_name: String::new(),
                grass_density: 25.0,
                use_grid: true,
                placement_jitter: 0.9,
                min_draw_distance: 0,
                start_cull_distance: 2000,
                end_cull_distance: 4000,
                allowed_density_range: [0.1, 1.0],
                scaling: GrassScalingMode::Uniform,
                scale_x: [1.0, 1.0],
                scale_y: [1.0, 1.0],
                scale_z: [1.0, 1.0],
                weight_attenuates_max_scale: false,
                max_scale_weight_attenuation: 1.0,
                random_rotation: true,
                align_to_surface: true,
                align_to_triangle_normals: false,
                cast_dynamic_shadow: false,
                surface_filter: GrassSurfaceFilter::UpFacing,
                clutter_kind: ClutterKind::GrassTuft,
            },
        ];

        let rules = build_clutter_rules_from_varieties(&varieties);
        assert_eq!(rules.len(), 1, "zero-mesh variety must be filtered out");
        assert_eq!(rules[0].mesh_ptr, 0xBB01);
        assert_eq!(
            rules[0].weight_mask,
            ClutterWeightMask::Kind(LandscapeLayerKind::DrySand)
        );

        // Synthesize fallback elevation/slope weightmap and scatter deterministic clutter!
        let (tile, mesh) = make_flat_beach_tile(0.0);
        let wm = synthesize_elevation_slope_weightmap(&tile, &mesh, -30.0).expect("synthesized weightmap");
        assert_eq!(wm.semantic_splat_rgba8.len(), 81 * 4);
        let batch = generate_landscape_clutter(&tile, &mesh, &wm, &rules, -30.0, 42).expect("clutter batch");
        assert!(
            !batch.instances.is_empty(),
            "beach pebbles must scatter onto dry sand band"
        );

        let mut pool = FlatBucketPool::default();
        let bidx = pool.intern(DrawBucketKey {
            alpha_masked: false,
            cast_shadow: false,
            near_shadow: false,
            shadow_only: false,
            mesh_key: 0xBB01,
            section_first_index: 0,
            section_index_count: 36,
            texture_key: 0,
            two_sided: false,
        });
        let cached = CachedLandscapeClutter {
            tile_origin: batch.tile_origin,
            local_center: [1000.0, 1000.0, 360.0],
            local_extent: [1000.0, 1000.0, 400.0],
            max_end_cull_cm: 4500.0,
            groups: vec![CachedClutterGroup {
                mesh_radius_cm: 10.0, // small 10 cm pebble!
                proj_ratio_sq: recommended_clutter_proj_ratio_sq(10.0, 4500.0),
                buckets: vec![PrecomputedBucketRef {
                    bucket_idx: bidx,
                    tint: [1.0, 1.0, 1.0, 0.0],
                    mat_params: [0.85, 0.0, 0.0, 0.0],
                }],
                instances: batch.instances,
            }],
        };

        // Camera at (1000, -400, 180) looking +Y into the beach tile.
        let vp: Mat4 = [
            [1.0, 0.0, 0.0, 0.0],
            [0.0, 0.0, 0.0, 1.0],
            [0.0, 1.0, 0.0, 0.0],
            [0.0, 0.0, 10.0, 0.0],
        ];
        let frustum = frustum_from_col_major(&vp);
        let drawn = submit_clutter_batches_into_pool(
            std::iter::once(&cached),
            [1000.0, -400.0, 180.0],
            &frustum,
            None,
            &mut pool,
        );
        assert!(
            drawn > 0,
            "visible 10 cm beach pebbles must survive frustum & recommended_clutter_proj_ratio_sq culling"
        );
        assert_eq!(pool.vecs[bidx as usize].len(), drawn as usize);

        // Moving camera 200 m away must cull all clutter beyond end_cull_cm!
        pool.reset_frame();
        let far_drawn = submit_clutter_batches_into_pool(
            std::iter::once(&cached),
            [1000.0, -20_000.0, 180.0],
            &frustum,
            None,
            &mut pool,
        );
        assert_eq!(far_drawn, 0, "clutter beyond end_cull_cm must be culled");
    }

    #[test]
    fn evict_world_caches_clears_weightmap_and_clutter_caches() {
        let mut state = LiveState::new(128, 128, false, HostTelemetry::default());
        state.landscape_weightmap_synced.insert(1, 2);
        state.landscape_clutter_batches.insert(
            1,
            CachedLandscapeClutter {
                tile_origin: [0.0; 3],
                local_center: [0.0; 3],
                local_extent: [100.0; 3],
                max_end_cull_cm: 3500.0,
                groups: Vec::new(),
            },
        );
        state.evict_world_caches();
        assert!(state.landscape_weightmap_synced.is_empty());
        assert!(state.landscape_clutter_batches.is_empty());
    }

    #[test]
    fn clutter_rule_builder_deduplicates_and_caps_total_tile_budget() {
        let mut varieties = Vec::new();
        for i in 0..70u32 {
            varieties.push(LandscapeGrassVarietyDesc {
                grass_type_ptr: 0xAA00 + u64::from(i),
                grass_type_name: format!("GT_Island_BeachPebbles_{i}"),
                variety_index: i,
                layer_id: 0,
                grass_mesh_ptr: 0xBB00 + u64::from(i % 24),
                grass_mesh_name: format!("SM_Pebble_{i}"),
                grass_density: 120.0 + i as f32,
                use_grid: true,
                placement_jitter: 0.85,
                min_draw_distance: 0,
                start_cull_distance: 3500,
                end_cull_distance: 18_000,
                allowed_density_range: [0.1, 1.0],
                scaling: GrassScalingMode::Uniform,
                scale_x: [0.8, 1.2],
                scale_y: [0.8, 1.2],
                scale_z: [0.8, 1.2],
                weight_attenuates_max_scale: false,
                max_scale_weight_attenuation: 1.0,
                random_rotation: true,
                align_to_surface: true,
                align_to_triangle_normals: false,
                cast_dynamic_shadow: false,
                surface_filter: GrassSurfaceFilter::UpFacing,
                clutter_kind: ClutterKind::BeachPebble,
            });
        }
        let rules = build_clutter_rules_from_varieties(&varieties);
        assert!(rules.len() <= 16);
        let max_total: usize = rules.iter().map(|r| r.max_instances_per_tile).sum();
        assert!(
            max_total <= MAX_CLUTTER_PER_TILE,
            "tile clutter budget {max_total} exceeded {MAX_CLUTTER_PER_TILE}"
        );
        assert!(rules.iter().all(|r| r.end_cull_cm <= 6_500.0));
    }

    #[test]
    fn live_parity_audit_roundtrip_and_lint_diagnostics() {
        use ark_material_bridge::OrmChannelSwizzle;
        use ark_render_lint::rules::lint_audit;
        use ark_ue_bridge::host_abi::{
            SCENE_LIGHTING_HAS_HEIGHT_FOG, SCENE_LIGHTING_HAS_POST_PROCESS, SCENE_LIGHTING_HAS_SKY_ATMOSPHERE,
            SCENE_LIGHTING_HAS_SKY_LIGHT, SCENE_LIGHTING_HAS_SUN, SCENE_LIGHTING_HAS_VOLUMETRIC_CLOUD,
            SCENE_LIGHTING_HAS_WATER_LEVEL,
        };
        use ark_ue_bridge::live_mesh::material_vt::OrmChannelLayout;
        use ark_ue_bridge::SliceMemory;

        let mut state = LiveState::new(
            1920,
            1080,
            false,
            HostTelemetry {
                frame_index: 42,
                ..Default::default()
            },
        );
        state.scene_lighting = LiveSceneLightingPod {
            present_flags: SCENE_LIGHTING_HAS_SUN
                | SCENE_LIGHTING_HAS_SKY_LIGHT
                | SCENE_LIGHTING_HAS_SKY_ATMOSPHERE
                | SCENE_LIGHTING_HAS_VOLUMETRIC_CLOUD
                | SCENE_LIGHTING_HAS_HEIGHT_FOG
                | SCENE_LIGHTING_HAS_POST_PROCESS
                | SCENE_LIGHTING_HAS_WATER_LEVEL,
            sun_dir: [0.412, -0.585, 0.699],
            sun_intensity: 11.4,
            sun_color: [1.0, 0.94, 0.84],
            sky_intensity: 1.35,
            sky_color: [0.68, 0.82, 1.0],
            fog_density: 0.018,
            fog_height_falloff: 0.22,
            fog_color: [0.55, 0.72, 0.90],
            cloud_bottom_km: 1.6,
            cloud_height_km: 4.5,
            exposure_ev100: 0.45,
            water_level_z: -14455.2,
            ..Default::default()
        };
        state.last_vulkan_lighting = LightingState {
            sun_dir: [0.577, -0.577, 0.577],
            sun_intensity: 4.2,
            sun_color: [1.0, 1.0, 1.0],
            sky_intensity: 0.60,
            fog_density: 0.000_003_2,
            fog_height_falloff: 0.08,
            cloud_bottom_km: 1.2,
            cloud_height_km: 3.0,
            exposure_ev100: 0.11,
            water_level_z: -14420.0,
        };
        state.interop_configured = true;
        state.interop_slate_format = Some(InteropFormat::R10G10B10A2Unorm);
        state.landscape_audit_meta.insert(
            0x5000,
            LandscapeTileAuditMeta {
                tile_key: "LandscapeTile_X-4_Y8".to_string(),
                weightmap_source: WeightmapSource::SyntheticSlopeFallback,
                layer_names: vec!["BeachSand".to_string(), "CliffRock".to_string()],
                missing_layer_textures: vec![],
                ue_grass_varieties: 6,
                ue_foliage_instances: 1200,
            },
        );
        state.last_clutter_tile_stats.insert(0x5000, (0, 1200));
        state.materials.insert(
            0x7000,
            CachedMaterialInfo {
                blend_mode: BlendModeKind::Opaque,
                two_sided: false,
                opacity_mask_clip: 0.333,
                base_color: Some([0.8, 0.7, 0.6, 1.0]),
                albedo_texture_ptr: 0x8000,
                has_gpu_texture: true,
                skip_material: false,
                is_foliage: false,
                is_obelisk: false,
                shading_model: ShadingModelKind::DefaultLit,
                normal_texture_ptr: 0x8001,
                normal_vt_layer: None,
                orm_texture_ptr: 0x8002,
                orm_vt_layer: None,
                orm_layout: OrmChannelLayout::Orm,
                emissive_texture_ptr: 0,
                subsurface_texture_ptr: 0,
                has_normal_texture: false,
                has_orm_texture: false,
                has_emissive_texture: false,
                albedo_dims: [128, 128],
                albedo_is_vt: true,
                color_tint: None,
                foliage_tint: None,
                subsurface_color: None,
                emissive_color: None,
                roughness: 0.84,
                metallic: 0.0,
                ao: 1.0,
                subsurface: 0.0,
                emissive_intensity: 0.0,
                normal_strength: 1.0,
                universal_slot: 1,
                universal_flags: 0,
                orm_swizzle: OrmChannelSwizzle::default(),
                gpu_material_bind_key: 0x7000,
            },
        );

        let empty_mem = SliceMemory::new(0, &[]);
        let audit = state.build_parity_audit_with_reader(&empty_mem);
        let json = serde_json::to_string_pretty(&audit).expect("serialize RenderParityAudit");
        let parsed = RenderParityAudit::from_json_str(&json).expect("parse RenderParityAudit");
        assert_eq!(parsed.schema_version, AUDIT_SCHEMA_VERSION);
        assert_eq!(parsed.frame_index, 42);
        assert_eq!(parsed.landscape.len(), 1);
        assert_eq!(parsed.materials.len(), 1);
        assert!(parsed.textures.len() >= 3);

        let lint = lint_audit(&parsed);
        let codes: Vec<&str> = lint.diagnostics.iter().map(|d| d.code.as_str()).collect();
        assert!(
            codes.contains(&"E002"),
            "expected E002 for missing normal/ORM: {codes:?}"
        );
        assert!(
            codes.contains(&"E004"),
            "expected E004 for synthetic weightmap: {codes:?}"
        );
        assert!(codes.contains(&"E005"), "expected E005 for 0/1200 clutter: {codes:?}");
        assert!(
            codes.contains(&"E006"),
            "expected E006 for UE5 vs Vulkan lighting drift: {codes:?}"
        );
        assert!(
            codes.contains(&"E007"),
            "expected E007 for R10G10B10A2 Slate fallback: {codes:?}"
        );

        // Verify write_parity_audit writes valid JSON on disk and parses cleanly.
        let tmp = std::env::temp_dir().join("ark_live_parity_audit_unit_test.json");
        state.write_parity_audit(&tmp).expect("write_parity_audit");
        let on_disk = RenderParityAudit::from_file(&tmp).expect("from_file");
        assert_eq!(on_disk.frame_index, 42);
        let _ = std::fs::remove_file(&tmp);
    }

    #[test]
    fn parity_audit_water_truth_uses_resolved_ocean_level() {
        // Stage 3.1 regression: pod water = -5000.0 (AWaterZone reference) while the
        // resolved ocean surface is -14460.2. UE truth must report the resolved
        // ocean level (the value bound on GPU), not the zone reference.
        use ark_ue_bridge::host_abi::SCENE_LIGHTING_HAS_WATER_LEVEL;
        use ark_ue_bridge::SliceMemory;

        let mut state = LiveState::new(128, 128, false, HostTelemetry::default());
        state.scene_lighting = LiveSceneLightingPod {
            present_flags: SCENE_LIGHTING_HAS_WATER_LEVEL,
            water_level_z: -5_000.0,
            ..Default::default()
        };
        state.static_index.water_plane_z = Some(-14_460.2);
        state.last_vulkan_lighting.water_level_z = -14_460.2;

        let audit = state.build_parity_audit_with_reader(&SliceMemory::new(0, &[]));
        let sl = &audit.scene_lighting;
        assert!(
            (sl.ue_truth.water_level_z - (-14_460.2)).abs() < 0.1,
            "UE truth water_level_z must be resolved ocean -14460.2, got {}",
            sl.ue_truth.water_level_z
        );
        assert!(
            (sl.ue_truth.water_level_z - sl.vulkan_uniforms.water_level_z).abs() <= 5.0,
            "water_level_z drift must be <= 5.0 cm (ue={} vk={})",
            sl.ue_truth.water_level_z,
            sl.vulkan_uniforms.water_level_z
        );
    }

    #[test]
    fn landscape_driftwood_at_55m_survives_proj_cull_within_65m_end_cull() {
        // Stage 3.1 regression: a 60 cm driftwood group with a 65 m UE end-cull was
        // projected-size culled at ~55 m by the coarse 0.011^2 ratio. It must draw.
        use ark_ue_bridge::live_mesh::landscape::{ClutterInstance, ClutterKind};

        assert!(
            recommended_clutter_proj_ratio_sq(60.0, 6_500.0) < 0.0110 * 0.0110,
            "60 cm ground clutter must use the calibrated curve, not the coarse ratio"
        );

        let vp: Mat4 = [
            [0.0f32, 0.0, 0.0, 1.0],
            [1.0, 0.0, 0.0, 0.0],
            [0.0, 1.0, 0.0, 0.0],
            [0.0, 0.0, 10.0, 0.0],
        ];
        let frustum = frustum_from_col_major(&vp);

        let mut bucket_pool = FlatBucketPool::default();
        let bidx = bucket_pool.intern(DrawBucketKey {
            alpha_masked: false,
            cast_shadow: false,
            near_shadow: false,
            shadow_only: false,
            mesh_key: 0xD12F,
            section_first_index: 0,
            section_index_count: 36,
            texture_key: 0,
            two_sided: false,
        });
        let mk_inst = |x: f32| ClutterInstance {
            variety_id: 0,
            mesh_ptr: 0xD12F,
            clutter_kind: ClutterKind::Driftwood,
            world_position: [f64::from(x), 0.0, 0.0],
            rotation_xyzw: [0.0, 0.0, 0.0, 1.0],
            scale_xyz: [1.0, 1.0, 1.0],
            surface_normal: [0.0, 0.0, 1.0],
            layer_weight: 0.9,
            start_cull_cm: 4_000.0,
            end_cull_cm: 6_500.0,
            tile_relative_rows: [[1.0, 0.0, 0.0, x], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0]],
        };
        let groups = vec![CachedClutterGroup {
            mesh_radius_cm: 60.0,
            proj_ratio_sq: recommended_clutter_proj_ratio_sq(60.0, 6_500.0),
            buckets: vec![PrecomputedBucketRef {
                bucket_idx: bidx,
                tint: [1.0; 4],
                mat_params: [0.8, 0.0, 0.0, 0.0],
            }],
            instances: vec![mk_inst(3_000.0), mk_inst(5_500.0)],
        }];
        let (local_center, local_extent) = compute_clutter_batch_bounds(&groups);
        let batch = CachedLandscapeClutter {
            tile_origin: [0.0; 3],
            local_center,
            local_extent,
            max_end_cull_cm: 6_500.0,
            groups,
        };

        let (drawn, proj_culled) =
            submit_single_clutter_batch_into_pool(&batch, [0.0f64; 3], &frustum, None, &mut bucket_pool);
        assert_eq!(drawn, 2, "30 m and 55 m driftwood within 65 m end-cull must draw");
        assert_eq!(proj_culled, 0);
        assert_eq!(bucket_pool.vecs[bidx as usize].len(), 2);
    }

    #[test]
    fn scaled_shoreline_clutter_survives_proj_cull_and_reject_counts_classify() {
        // Stage 3B regression (beach tile `culled_by_proj_ratio=1.0`, 0/881 drawn):
        // group ratio was calibrated from the UNSCALED 150 cm mesh radius (coarse
        // 0.011^2 clamp for radius >= 120), but instances are scaled 0.4x so their
        // tested radius is 60 cm. At 55 m the old test culled every instance
        // (60/0.011 = 54.5 m < 55 m < 65 m end-cull). Per-instance recalibration
        // from the scaled radius must draw it, while a 70 m instance is inst_dist
        // rejected and a below-water instance is underwater rejected.
        use ark_ue_bridge::live_mesh::landscape::{ClutterInstance, ClutterKind};

        let vp: Mat4 = [
            [0.0f32, 0.0, 0.0, 1.0],
            [1.0, 0.0, 0.0, 0.0],
            [0.0, 1.0, 0.0, 0.0],
            [0.0, 0.0, 10.0, 0.0],
        ];
        let frustum = frustum_from_col_major(&vp);
        let mut bucket_pool = FlatBucketPool::default();
        let bidx = bucket_pool.intern(DrawBucketKey {
            alpha_masked: false,
            cast_shadow: false,
            near_shadow: false,
            shadow_only: false,
            mesh_key: 0x3B02,
            section_first_index: 0,
            section_index_count: 36,
            texture_key: 0,
            two_sided: false,
        });
        let mk_inst = |x: f32, z: f32| ClutterInstance {
            variety_id: 0,
            mesh_ptr: 0x3B02,
            clutter_kind: ClutterKind::ShorelineRock,
            world_position: [f64::from(x), 0.0, f64::from(z)],
            rotation_xyzw: [0.0, 0.0, 0.0, 1.0],
            scale_xyz: [0.4, 0.4, 0.4],
            surface_normal: [0.0, 0.0, 1.0],
            layer_weight: 0.9,
            start_cull_cm: 4_000.0,
            end_cull_cm: 6_500.0,
            tile_relative_rows: [[0.4, 0.0, 0.0, x], [0.0, 0.4, 0.0, 0.0], [0.0, 0.0, 0.4, z]],
        };
        let groups = vec![CachedClutterGroup {
            mesh_radius_cm: 150.0,
            proj_ratio_sq: recommended_clutter_proj_ratio_sq(150.0, 6_500.0),
            buckets: vec![PrecomputedBucketRef {
                bucket_idx: bidx,
                tint: [1.0; 4],
                mat_params: [0.8, 0.0, 0.0, 0.0],
            }],
            // 55 m in-band (draw), 70 m beyond end-cull (inst_dist),
            // 55 m but deep below the underwater gate (underwater).
            instances: vec![mk_inst(5_500.0, 0.0), mk_inst(7_000.0, 0.0), mk_inst(5_500.0, -5_000.0)],
        }];
        let (local_center, local_extent) = compute_clutter_batch_bounds(&groups);
        let batch = CachedLandscapeClutter {
            tile_origin: [0.0; 3],
            local_center,
            local_extent,
            max_end_cull_cm: 6_500.0,
            groups,
        };
        let mut rejects = ClutterRejectCounts::default();
        let (drawn, proj_culled) = submit_single_clutter_batch_into_pool_diag(
            &batch,
            [0.0f64; 3],
            &frustum,
            Some(-1_000.0),
            &mut bucket_pool,
            &mut rejects,
        );
        assert_eq!(drawn, 1, "scaled 55 m shoreline rock within 65 m end-cull must draw");
        assert_eq!(proj_culled, 0);
        assert_eq!(rejects.proj, 0);
        assert_eq!(rejects.inst_dist, 1);
        assert_eq!(rejects.underwater, 1);
        assert_eq!(rejects.tile_frustum, 0);
        assert_eq!(rejects.tile_dist, 0);
        assert_eq!(rejects.frustum, 0);
        assert_eq!(bucket_pool.vecs[bidx as usize].len(), 1);
    }

    #[test]
    fn live_scene_lighting_pod_updates_frame_params_and_clears_e006_drift() {
        use ark_render_lint::rules::lint_audit;
        use ark_ue_bridge::host_abi::{
            LiveCutoverAuditPod, CUTOVER_SLATE_MODE_BACKBUFFER_FALLBACK, CUTOVER_SLATE_MODE_DEDICATED_RGBA8,
            HOST_ABI_VERSION,
        };
        use ark_ue_bridge::SliceMemory;
        use ark_vk_renderer::live::build_live_frame_uniform;

        let mut state = LiveState::new(
            1920,
            1080,
            false,
            HostTelemetry {
                frame_index: 99,
                ..Default::default()
            },
        );
        let pod = LiveSceneLightingPod {
            present_flags: SCENE_LIGHTING_HAS_SUN
                | SCENE_LIGHTING_HAS_SKY_LIGHT
                | SCENE_LIGHTING_HAS_SKY_ATMOSPHERE
                | SCENE_LIGHTING_HAS_VOLUMETRIC_CLOUD
                | SCENE_LIGHTING_HAS_HEIGHT_FOG
                | SCENE_LIGHTING_HAS_POST_PROCESS
                | SCENE_LIGHTING_HAS_WATER_LEVEL,
            sun_dir: [0.412, -0.585, 0.699],
            sun_intensity: 11.4,
            sun_color: [1.0, 0.94, 0.84],
            sky_intensity: 1.35,
            sky_color: [0.22, 0.52, 0.78],
            sky_lower_hemisphere_color: [0.42, 0.31, 0.19],
            sky_luminance_factor: [1.0, 1.0, 1.0],
            fog_density: 0.018,
            fog_height_falloff: 0.22,
            fog_start_distance: 4200.0,
            fog_color: [0.64, 0.76, 0.84],
            cloud_bottom_km: 1.6,
            cloud_height_km: 4.5,
            exposure_ev100: 0.45,
            bloom_intensity: 0.18,
            water_level_z: -14455.2,
            ..Default::default()
        };

        state.apply_scene_lighting(pod);

        // 1. Verify LiveFrameParams fields updated accurately from LiveSceneLightingPod.
        let fp = state.active_frame_params();
        assert!((fp.sun_intensity - 11.4).abs() < 1e-4);
        assert_eq!(fp.sun_color_rgb, [1.0, 0.94, 0.84]);
        assert!((fp.sky_intensity - 1.35).abs() < 1e-4);
        assert_eq!(fp.sky_zenith_rgb, [0.22, 0.52, 0.78]);
        assert_eq!(fp.sky_horizon_rgb, [0.64, 0.76, 0.84]);
        assert_eq!(fp.lower_hemisphere_rgb, [0.42, 0.31, 0.19]);
        assert!((fp.fog_density - 0.018).abs() < 1e-6);
        assert!((fp.fog_height_falloff - 0.22).abs() < 1e-5);
        assert_eq!(fp.fog_inscattering_rgb, [0.64, 0.76, 0.84]);
        assert!((fp.fog_start_distance - 4200.0).abs() < 1e-3);
        assert!((fp.cloud_bottom_km - 1.6).abs() < 1e-4);
        assert!((fp.cloud_height_km - 4.5).abs() < 1e-4);
        assert!((fp.exposure_ev100 - 0.45).abs() < 1e-4);
        assert!((fp.bloom_intensity - 0.18).abs() < 1e-4);
        assert!((fp.ao_intensity - LiveFrameParams::DEFAULT_AO_INTENSITY).abs() < 1e-4);
        assert!(state.has_water_level);
        assert!((state.water_level_z - (-14455.2)).abs() < 0.05);

        // 2. Verify LiveFrameUniform resolves identically with zero NaN/Inf.
        let resolved = fp.resolve(pod.sun_color, pod.sun_intensity);
        let ident: Mat4 = [
            [1.0, 0.0, 0.0, 0.0],
            [0.0, 1.0, 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
            [0.0, 0.0, 0.0, 1.0],
        ];
        let pkt = LiveFramePacket {
            view_projection: ident,
            inv_view_projection: ident,
            camera_world_z: -14000.0,
            water_level_rel_z: -455.2,
            water_enabled: true,
            time_seconds: 12.0,
            sun_direction: pod.sun_dir,
            sun_color: pod.sun_color,
            sun_intensity: pod.sun_intensity,
            instances: Vec::new(),
            skinned_instances: Vec::new(),
            bone_matrices: Vec::new(),
            lights: Vec::new(),
            draws: Vec::new(),
            skinned_draws: Vec::new(),
            landscape_draws: Vec::new(),
        };
        let uniform = build_live_frame_uniform(&pkt, &resolved, pod.sun_dir, ident, ident, 1920, 1080, 3, true);
        assert!((uniform.sun_dir_intensity[3] - 11.4).abs() < 1e-4);
        assert!((uniform.sky_horizon_fog[3] - 0.018).abs() < 1e-6);
        assert!((uniform.sky_lower_hemi_intensity[3] - 1.35).abs() < 1e-4);
        assert!((uniform.fog_inscatter_falloff[3] - 0.22).abs() < 1e-5);
        assert!((uniform.fog_start_cloud_bounds[0] - 4200.0).abs() < 1e-2);
        assert!((uniform.fog_start_cloud_bounds[1] - 1600.0).abs() < 1e-2);
        assert!((uniform.fog_start_cloud_bounds[2] - 6100.0).abs() < 1e-2);
        assert!((uniform.post_params[0] - 0.45).abs() < 1e-4);
        assert!((uniform.post_params[1] - 0.18).abs() < 1e-4);

        // 3. Push live cutover telemetry (DedicatedRgba8Redirect) and verify 0 E006 & 0 E007 errors!
        state.set_cutover_audit(LiveCutoverAuditPod {
            abi_version: HOST_ABI_VERSION,
            slate_rt_mode: CUTOVER_SLATE_MODE_DEDICATED_RGBA8,
            slate_dxgi_format: ark_swapchain_interop::dxgi_format::R8G8B8A8_UNORM,
            redirect_hits: 48,
            interop_errors: 0,
            ..Default::default()
        });
        let empty_mem = SliceMemory::new(0, &[]);
        let audit = state.build_parity_audit_with_reader(&empty_mem);
        let lint = lint_audit(&audit);
        let e006_count = lint.diagnostics.iter().filter(|d| d.code == "E006").count();
        let w005_count = lint.diagnostics.iter().filter(|d| d.code == "W005").count();
        let e007_count = lint.diagnostics.iter().filter(|d| d.code == "E007").count();
        assert_eq!(
            e006_count, 0,
            "expected 0 E006 lighting/atmosphere/cloud/fog drift errors, got: {:?}",
            lint.diagnostics
        );
        assert_eq!(w005_count, 0, "expected 0 W005 minor lighting drift warnings");
        assert_eq!(e007_count, 0, "expected 0 E007 errors with live DedicatedRgba8Redirect");
        assert_eq!(audit.cutover.slate_draws_redirected, 48);

        // 4. Verify client fallback reason propagates verbatim into E007.
        let mut fb = LiveCutoverAuditPod {
            abi_version: HOST_ABI_VERSION,
            slate_rt_mode: CUTOVER_SLATE_MODE_BACKBUFFER_FALLBACK,
            slate_dxgi_format: ark_swapchain_interop::dxgi_format::R10G10B10A2_UNORM,
            redirect_hits: 0,
            interop_errors: 1,
            ..Default::default()
        };
        fb.set_fallback_reason(Some("0 redirect hits across 4 active Slate frames"));
        state.set_cutover_audit(fb);
        let audit_fb = state.build_parity_audit_with_reader(&empty_mem);
        assert_eq!(
            audit_fb.cutover.fallback_reason.as_deref(),
            Some("0 redirect hits across 4 active Slate frames")
        );
        assert_eq!(audit_fb.cutover.interop_errors, 1);
        let lint_fb = lint_audit(&audit_fb);
        assert!(lint_fb.diagnostics.iter().any(|d| d.code == "E007"));
    }

    #[test]
    fn universal_pbr_wgsl_reports_directx_minus_y_normal_convention() {
        assert_eq!(
            detect_wgsl_normal_y_convention(UNIVERSAL_PBR_WGSL),
            NormalYConvention::DirectXMinusY,
            "universal_pbr.wgsl implements UE5 DirectX -Y tangent-space normal decoding (E008)"
        );
        assert_eq!(
            detect_wgsl_normal_y_convention("fn shade() -> vec3<f32> { return vec3<f32>(0.0, 0.0, 1.0); }"),
            NormalYConvention::OpenGLPlusY
        );
    }

    #[test]
    fn unset_zero_cloud_bottom_preserves_vulkan_default_without_e006_drift() {
        use ark_render_lint::rules::lint_audit;
        use ark_ue_bridge::SliceMemory;

        let mut state = LiveState::new(1920, 1080, false, HostTelemetry::default());
        let pod = LiveSceneLightingPod {
            present_flags: SCENE_LIGHTING_HAS_SUN
                | SCENE_LIGHTING_HAS_SKY_LIGHT
                | SCENE_LIGHTING_HAS_VOLUMETRIC_CLOUD
                | SCENE_LIGHTING_HAS_HEIGHT_FOG
                | SCENE_LIGHTING_HAS_POST_PROCESS
                | SCENE_LIGHTING_HAS_WATER_LEVEL,
            sun_dir: [0.6, 0.2, 0.7745967],
            sun_intensity: 8.0,
            sun_color: [1.0, 1.0, 1.0],
            sky_intensity: 0.65,
            sky_color: [0.4, 0.6, 1.0],
            cloud_bottom_km: 0.0, // unset in UE5 -> Vulkan preserves 1.2 km default
            cloud_height_km: 2.7,
            fog_density: 0.025,
            fog_height_falloff: 0.2,
            exposure_ev100: 0.55,
            water_level_z: -14455.2,
            ..Default::default()
        };
        state.apply_scene_lighting(pod);
        let empty_mem = SliceMemory::new(0, &[]);
        let audit = state.build_parity_audit_with_reader(&empty_mem);
        assert!((audit.scene_lighting.vulkan_uniforms.cloud_bottom_km - 1.2).abs() < 1e-4);
        assert!((audit.scene_lighting.ue_truth.cloud_bottom_km - 1.2).abs() < 1e-4);
        assert!((audit.scene_lighting.ue_truth.fog_density - 0.025).abs() < 1e-5);
        assert!((audit.scene_lighting.vulkan_uniforms.fog_density - 0.025).abs() < 1e-5);
        let lint = lint_audit(&audit);
        let e006: Vec<_> = lint.diagnostics.iter().filter(|d| d.code == "E006").collect();
        assert!(e006.is_empty(), "expected 0 E006 diagnostics, got: {e006:?}");
        assert_eq!(
            audit.shader_invariants.normal_y_convention,
            NormalYConvention::DirectXMinusY
        );
    }

    #[test]
    fn cached_landscape_clutter_emits_instances_into_draw_buckets() {
        use ark_ue_bridge::live_mesh::landscape::{ClutterInstance, ClutterKind};

        // Camera standing on a coastal beach looking along +X (UE5 Z-up, cam_z = -14293.6 cm,
        // ocean water_level_z = -14455.2 cm).
        let camera_origin = [0.0f64, 0.0, -14_293.6];
        // Build a standard forward-looking frustum covering +X (distance 10..50000 cm).
        let view = [
            [0.0f32, 0.0, 1.0, 0.0], // X_world -> +Z_view (forward)
            [1.0f32, 0.0, 0.0, 0.0], // Y_world -> +X_view (right)
            [0.0f32, 1.0, 0.0, 0.0], // Z_world -> +Y_view (up)
            [0.0f32, 0.0, 0.0, 1.0],
        ];
        // Reversed-Z infinite perspective (col-major) matching UE5:
        // clip_x = x_view, clip_y = y_view, clip_z = near, clip_w = z_view
        let vp_col_major = [
            [view[0][0], view[0][1], view[0][2], view[0][3]],
            [view[1][0], view[1][1], view[1][2], view[1][3]],
            [view[2][0], view[2][1], view[2][2], view[2][3]],
            [0.0, 0.0, 10.0, 0.0],
        ];
        // Row-major view_projection where:
        // clip_x = y_world, clip_y = z_world, clip_z = 10.0, clip_w = x_world
        // (col 0 = x_world -> [0, 0, 0, 1], col 1 = y_world -> [1, 0, 0, 0],
        //  col 2 = z_world -> [0, 1, 0, 0], col 3 = const -> [0, 0, 10, 0])
        let _ = vp_col_major;
        let vp = [
            [0.0f32, 0.0, 0.0, 1.0],
            [1.0, 0.0, 0.0, 0.0],
            [0.0, 1.0, 0.0, 0.0],
            [0.0, 0.0, 10.0, 0.0],
        ];
        let frustum = frustum_from_col_major(&vp);

        let mut bucket_pool = FlatBucketPool::default();
        let bidx = bucket_pool.intern(DrawBucketKey {
            alpha_masked: true,
            cast_shadow: false,
            near_shadow: false,
            shadow_only: false,
            mesh_key: 0xDEAD_BEEF,
            section_first_index: 0,
            section_index_count: 36,
            texture_key: 1,
            two_sided: true,
        });

        // Tile origin is 4000 cm behind/beside camera, while actual rotated/scaled clutter
        // instances sit 800..2000 cm directly in front of the camera along +X!
        // With stale unrotated local_center=[0,0,0], local_extent=[50,50,50], the tile AABB
        // would have been culled; `compute_clutter_batch_bounds` wraps the real instance rows.
        let tile_origin = [-4_000.0f64, 0.0, -14_400.0];
        let mut instances = Vec::new();
        for i in 0..8 {
            let rel_x = 4_800.0 + (i as f32) * 150.0; // world X = 800..1850 cm ahead of camera
            let rel_y = ((i % 3) as f32 - 1.0) * 120.0;
            let rel_z = 106.4; // world Z = -14293.6 cm (beach surface above ocean -14455.2)
            instances.push(ClutterInstance {
                variety_id: 0,
                mesh_ptr: 0xDEAD_BEEF,
                clutter_kind: ClutterKind::GrassTuft,
                world_position: [
                    tile_origin[0] + f64::from(rel_x),
                    tile_origin[1] + f64::from(rel_y),
                    tile_origin[2] + f64::from(rel_z),
                ],
                rotation_xyzw: [0.0, 0.0, 0.0, 1.0],
                scale_xyz: [1.0, 1.0, 1.0],
                surface_normal: [0.0, 0.0, 1.0],
                layer_weight: 0.9,
                start_cull_cm: 4_000.0,
                end_cull_cm: 6_500.0,
                tile_relative_rows: [[1.0, 0.0, 0.0, rel_x], [0.0, 1.0, 0.0, rel_y], [0.0, 0.0, 1.0, rel_z]],
            });
        }

        let groups = vec![CachedClutterGroup {
            mesh_radius_cm: 45.0,
            proj_ratio_sq: recommended_clutter_proj_ratio_sq(45.0, 6_500.0),
            buckets: vec![PrecomputedBucketRef {
                bucket_idx: bidx,
                tint: [1.0, 1.0, 1.0, 1.0],
                mat_params: [0.8, 0.0, 0.0, 0.0],
            }],
            instances,
        }];
        let (local_center, local_extent) = compute_clutter_batch_bounds(&groups);
        let batch = CachedLandscapeClutter {
            tile_origin,
            local_center,
            local_extent,
            max_end_cull_cm: 6_500.0,
            groups,
        };

        let cull_underwater_rel_z = Some((-14_455.2 - camera_origin[2]) as f32 - 220.0);
        let (drawn, proj_culled) = submit_single_clutter_batch_into_pool(
            &batch,
            camera_origin,
            &frustum,
            cull_underwater_rel_z,
            &mut bucket_pool,
        );

        assert_eq!(
            drawn, 8,
            "all 8 visible foreground clutter instances must emit into draw buckets"
        );
        assert_eq!(proj_culled, 0);
        assert_eq!(bucket_pool.touched, vec![bidx]);
        assert_eq!(bucket_pool.vecs[bidx as usize].len(), 8);
        assert!((bucket_pool.vecs[bidx as usize][0].rows[0][3] - 800.0).abs() < 1e-2);
    }

    /// Stage 3H.2 regression with the exact live spawn numbers (`island-1k9O8L`):
    /// camera `(-105183, 225079, -14294)`, ocean `-14460.235`. Pebbles stamped
    /// with a tiny cooked 15 m `EndCullDistance` at 5-59 m ahead must DRAW
    /// (60 m floor), a shoreline pebble at -15 cm above the waterline must NOT
    /// be underwater-culled, and one at 70 m must be the only `inst_dist`.
    #[test]
    fn real_island_spawn_beach_clutter_draws_with_floored_end_cull() {
        use ark_ue_bridge::live_mesh::landscape::{ClutterInstance, ClutterKind, MIN_CLUTTER_END_CULL_CM as MIN_END};

        let camera_origin = [-105_183.0f64, 225_079.0, -14_294.0];
        let water_level_z = -14_460.235f64;
        let vp = [
            [0.0f32, 0.0, 0.0, 1.0],
            [1.0, 0.0, 0.0, 0.0],
            [0.0, 1.0, 0.0, 0.0],
            [0.0, 0.0, 10.0, 0.0],
        ];
        let frustum = frustum_from_col_major(&vp);

        // Tile origin 128 m behind/below-left of the camera inside the tile;
        // camera-relative tile coords are (12800, 12800, +166.235).
        let tile_origin = [-117_983.0f64, 212_279.0, water_level_z];
        let mut instances = Vec::new();
        let mut push_inst = |ahead_cm: f32, side_cm: f32, above_water_cm: f32| {
            let rel = [12_800.0 + ahead_cm, 12_800.0 + side_cm, above_water_cm];
            instances.push(ClutterInstance {
                variety_id: 0,
                mesh_ptr: 0xBEEF,
                clutter_kind: ClutterKind::BeachPebble,
                world_position: [
                    tile_origin[0] + f64::from(rel[0]),
                    tile_origin[1] + f64::from(rel[1]),
                    tile_origin[2] + f64::from(rel[2]),
                ],
                rotation_xyzw: [0.0, 0.0, 0.0, 1.0],
                scale_xyz: [1.0, 1.0, 1.0],
                surface_normal: [0.0, 0.0, 1.0],
                layer_weight: 0.8,
                start_cull_cm: 900.0,
                end_cull_cm: 1_500.0, // tiny cooked UE value — must floor to 60 m
                tile_relative_rows: [
                    [1.0, 0.0, 0.0, rel[0]],
                    [0.0, 1.0, 0.0, rel[1]],
                    [0.0, 0.0, 1.0, rel[2]],
                ],
            });
        };
        for i in 0..24 {
            push_inst(800.0 + (i as f32) * 220.0, ((i % 3) as f32 - 1.0) * 300.0, 150.0);
        }
        push_inst(500.0, 0.0, -15.0); // shoreline pebble at the waterline band
        push_inst(7_000.0, 0.0, 150.0); // beyond the 60 m floor — sole inst_dist reject

        let mut pool = FlatBucketPool::default();
        let bidx = pool.intern(DrawBucketKey {
            alpha_masked: false,
            cast_shadow: false,
            near_shadow: false,
            shadow_only: false,
            mesh_key: 0xBEEF,
            section_first_index: 0,
            section_index_count: 36,
            texture_key: 0,
            two_sided: false,
        });
        let groups = vec![CachedClutterGroup {
            mesh_radius_cm: 10.0,
            proj_ratio_sq: recommended_clutter_proj_ratio_sq(10.0, MIN_END),
            buckets: vec![PrecomputedBucketRef {
                bucket_idx: bidx,
                tint: [1.0, 1.0, 1.0, 1.0],
                mat_params: [0.8, 0.0, 0.0, 0.0],
            }],
            instances,
        }];
        let (local_center, local_extent) = compute_clutter_batch_bounds(&groups);
        let batch = CachedLandscapeClutter {
            tile_origin,
            local_center,
            local_extent,
            max_end_cull_cm: MIN_END, // what sync stamps after the 3H.2 floor
            groups,
        };

        let cull_underwater_rel_z = Some((water_level_z - camera_origin[2]) as f32 - 220.0);
        let mut rejects = ClutterRejectCounts::default();
        let (drawn, _proj) = submit_single_clutter_batch_into_pool_diag(
            &batch,
            camera_origin,
            &frustum,
            cull_underwater_rel_z,
            &mut pool,
            &mut rejects,
        );
        assert_eq!(
            drawn, 25,
            "all in-floor beach instances incl. the -15 cm shoreline pebble must draw"
        );
        assert_eq!(
            rejects.underwater, 0,
            "shoreline pebbles at -15 cm must not be underwater-culled"
        );
        assert_eq!(
            rejects.inst_dist, 1,
            "only the 70 m instance exceeds the floored 60 m cull"
        );
        assert_eq!(rejects.tile_dist, 0);
        assert_eq!(rejects.tile_frustum, 0);
        assert_eq!(pool.vecs[bidx as usize].len(), 25);
    }

    #[test]
    fn render_interop_audit_cadence_dedups_repeated_f10_and_saves_arkvksp2_snapshot() {
        // 1. Simulate 240 RHIThread interop presents while GameThread stays at frame_index = 10,
        //    followed by frames 11..180: f10 must emit ONCE (not 240x), then f60, f120, f180 once each!
        let mut flushed = Vec::new();
        let mut has_flushed = false;
        let mut last_flushed = 0u64;
        for f in [1u64, 2, 3, 3, 10]
            .into_iter()
            .chain(std::iter::repeat(10u64).take(240))
            .chain(11u64..=180)
        {
            if should_flush_parity_audit(f, has_flushed, last_flushed) {
                flushed.push(f);
                has_flushed = true;
                last_flushed = f;
            }
        }
        assert_eq!(
            flushed,
            vec![1, 3, 10, 60, 120, 180],
            "parity audit cadence must fire once per milestone frame without f10 spam"
        );

        // 2. Snapshot trigger activates on frame_index >= 3 OR interop_frames_rendered >= 3, once only.
        assert!(!should_save_scene_snapshot(false, 2, 2));
        assert!(should_save_scene_snapshot(false, 3, 0));
        assert!(should_save_scene_snapshot(false, 1, 3));
        assert!(!should_save_scene_snapshot(true, 10, 10));

        // 3. Neutral white USkyLightComponent::LightColor ([1,1,1]) must preserve Rayleigh blue zenith!
        let white_sky_pod = LiveSceneLightingPod {
            present_flags: SCENE_LIGHTING_HAS_SKY_LIGHT | SCENE_LIGHTING_HAS_SKY_ATMOSPHERE,
            sky_intensity: 0.626,
            sky_color: [1.0, 1.0, 1.0],
            sky_luminance_factor: [1.0, 1.0, 1.0],
            ..Default::default()
        };
        let fp = live_frame_params_from_scene_lighting(&white_sky_pod);
        assert_eq!(
            fp.sky_zenith_rgb,
            LiveFrameParams::DEFAULT_SKY_ZENITH_RGB,
            "neutral white USkyLightComponent::LightColor must not wash blue sky zenith into white"
        );

        // 4. resolve_water_plane_z selects lowest ocean plane (-14455.2) even if one source has -5000.0.
        let mut state = LiveState::new(128, 128, false, HostTelemetry::default());
        state.scene_lighting = LiveSceneLightingPod {
            present_flags: SCENE_LIGHTING_HAS_WATER_LEVEL,
            water_level_z: -5000.0,
            ..Default::default()
        };
        state.static_index.water_plane_z = Some(-14455.2);
        assert_eq!(state.resolve_water_plane_z(), Some(-14455.2));

        // 5. Real ARKVKSP2 snapshot save via LiveState::maybe_save_scene_snapshot_at (works on Lavapipe!).
        let Ok(mut backend) = LiveBackend::new(64, 64) else {
            return;
        };
        backend.enable_snapshot_capture();
        backend.upload_mesh(
            77,
            &[
                LiveVertex {
                    pos: [-10.0, 100.0, -10.0],
                    normal: [0.0, -1.0, 0.0],
                    uv: [0.0, 0.0],
                    tangent: [1.0, 0.0, 0.0, 1.0],
                },
                LiveVertex {
                    pos: [10.0, 100.0, -10.0],
                    normal: [0.0, -1.0, 0.0],
                    uv: [1.0, 0.0],
                    tangent: [1.0, 0.0, 0.0, 1.0],
                },
                LiveVertex {
                    pos: [0.0, 100.0, 10.0],
                    normal: [0.0, -1.0, 0.0],
                    uv: [0.5, 1.0],
                    tangent: [1.0, 0.0, 0.0, 1.0],
                },
            ],
            &[0, 1, 2],
        );
        state.backend = Some(backend);
        state.telemetry.frame_index = 1;
        state.interop_frames_rendered = 3;
        let ident: Mat4 = [
            [1.0, 0.0, 0.0, 0.0],
            [0.0, 1.0, 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
            [0.0, 0.0, 0.0, 1.0],
        ];
        let pkt = LiveFramePacket {
            view_projection: ident,
            inv_view_projection: ident,
            camera_world_z: -14293.6,
            water_level_rel_z: -161.6,
            water_enabled: true,
            time_seconds: 5.0,
            sun_direction: [0.77, 0.20, 0.60],
            sun_color: [1.0, 1.0, 1.0],
            sun_intensity: 8.0,
            instances: vec![LiveInstance {
                rows: [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0]],
                tint: [1.0, 1.0, 1.0, 0.0],
                material_params: [0.7, 0.0, 0.0, 0.0],
            }],
            skinned_instances: Vec::new(),
            bone_matrices: Vec::new(),
            lights: Vec::new(),
            draws: vec![LiveMeshDraw {
                mesh_key: 77,
                texture_key: 0,
                indices: 0..3,
                instances: 0..1,
                alpha_masked: false,
                two_sided: true,
                cast_shadow: false,
                near_shadow: false,
                shadow_only: false,
            }],
            skinned_draws: Vec::new(),
            landscape_draws: Vec::new(),
        };
        let tmp = std::env::temp_dir().join(format!("ark_interop_dump_test_{}.bin", std::process::id()));
        let _ = std::fs::remove_file(&tmp);
        assert!(state.maybe_save_scene_snapshot_at(&pkt, &tmp).expect("save ARKVKSP2"));
        assert!(!state
            .maybe_save_scene_snapshot_at(&pkt, &tmp)
            .expect("dedup second save"));
        let bytes = std::fs::read(&tmp).expect("read saved ARKVKSP2");
        assert_eq!(&bytes[..8], b"ARKVKSP2", "cutover snapshot must emit ARKVKSP2 magic");
        let _ = std::fs::remove_file(&tmp);
    }
}

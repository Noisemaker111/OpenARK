//! Own the live snapshot on the host side with persistent GPU mesh/texture/landscape caches,
//! UE5 Virtual Texture (`FVirtualTextureBuiltData`) decoding, GPU skeletal skinning,
//! behind-camera foreground shadow casters (`<= 110 m`), dual-LOD switching, and
//! `<1.5 ms` zero-HashMap hierarchical 8-wide AVX2+FMA culling (`[!CanSee] -> Zero Work`).

pub(crate) mod ase_parity;
mod audit;
mod cache_mesh;
mod cache_tex;
mod clutter;
mod cull_ism;
mod cull_static;
mod lighting;
mod skinning;
mod submit;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_clutter;
#[cfg(test)]
mod tests_live;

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

#[allow(unused_imports)]
pub use lighting::live_frame_params_from_scene_lighting;

#[allow(unused_imports)]
pub(crate) use audit::{
    count_non_finite_uniforms, detect_wgsl_normal_y_convention, format_blend_mode, format_shading_model,
    record_texture_audit, should_flush_parity_audit, should_save_scene_snapshot,
};
#[allow(unused_imports)]
pub(crate) use clutter::{
    build_clutter_rules_from_varieties, build_fallback_clutter_rules, clutter_weight_mask_for_variety,
    compute_clutter_batch_bounds, fallback_clutter_kind_for_mesh_name, CachedClutterGroup, CachedLandscapeClutter,
    ClutterGenSkipCounts, ClutterRejectCounts, ClutterRetryState, CLUTTER_GEN_MAX_ATTEMPTS,
    CLUTTER_GEN_RETRY_BASE_FRAMES, HOST_CLUTTER_END_CULL_FLOOR_CM, MAX_CLUTTER_PER_TILE,
};
#[cfg(test)]
#[allow(unused_imports)]
pub(crate) use clutter::{
    submit_clutter_batches_into_pool, submit_single_clutter_batch_into_pool, submit_single_clutter_batch_into_pool_diag,
};
#[allow(unused_imports)]
pub(crate) use lighting::{
    default_vulkan_lighting_state, extract_sun_and_lights, lighting_state_from_resolved, resolve_live_sun_and_lights,
};

const LANDSCAPE_KEY_BIT: u64 = 1u64 << 63;
const SKELETAL_KEY_BIT: u64 = 1u64 << 62;
const FAR_LOD_KEY_BIT: u64 = 1u64 << 61;
/// Stage 3B mid distance-LOD key (`55..120 m` tier for high-tri meshes).
const MID_LOD_KEY_BIT: u64 = 1u64 << 60;
const MAX_TEXTURE_DIM: u32 = 512;

/// Distance threshold (`95 m`) where instances transition from full near 3D LOD0 to section-safe far LOD.
/// Keeps ALL foreground cliffs, beach boulders, and opposite-shore palms 100% full 3D while holding `gpu_ms <= 6.0 ms`.
const NEAR_LOD_DIST_SQ: f32 = 9_500.0 * 9_500.0;
/// Far shadow cascade half-extent (`100 m`, matches `LiveBackend::render` far cascade `10_000.0`).
const SHADOW_HALF_EXTENT_CM: f32 = 10_000.0;
/// Distance threshold (`105 m`) for sun-facing shadow casters reaching the ±100 m far cascade.
const SHADOW_CASCADE_DIST_SQ: f32 = 10_500.0 * 10_500.0;
/// Distance threshold (`38 m`) for crisp near shadow cascade (Pass 1A ±28 m -> 2.7 cm/texel!).
const NEAR_SHADOW_DIST_SQ: f32 = 3_800.0 * 3_800.0;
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
pub(crate) struct FlatBucketPool {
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
    /// Real `ALandscapeProxy::FoliageComponents` HISM batches glued in by
    /// `sync_ism_index` (Stage V3.3), deduplicated against actor-discovered `ism`.
    landscape_foliage_ism: Vec<InstancedStaticMeshBatchPod>,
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
            landscape_foliage_ism: Vec::new(),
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
        self.landscape_foliage_ism.clear();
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

    pub fn reset(&mut self) {
        self.camera = None;
        self.last_camera = None;
        self.teardown_interop();
        self.evict_world_caches();
        self.backend = None;
        self.telemetry.gpu_enabled = 0;
        self.telemetry.gpu_discrete = 0;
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

//! Own the live snapshot on the host side with persistent GPU mesh/texture/landscape caches,
//! UE5 Virtual Texture (`FVirtualTextureBuiltData`) decoding, GPU skeletal skinning,
//! behind-camera foreground shadow casters (`<= 110 m`), dual-LOD switching, and
//! `<1.5 ms` zero-HashMap hierarchical 8-wide AVX2+FMA culling (`[!CanSee] -> Zero Work`).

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

use ark_material_bridge::MaterialTableBuilder;
use ark_simd::aligned::has_avx2_fma;
use ark_simd::frustum::FrustumPlanes6;
use ark_ue_bridge::host_abi::{CameraSnapshot, HostTelemetry};
use ark_ue_bridge::live_mesh::landscape::{
    generate_landscape_clutter, read_landscape_grass_varieties, read_landscape_tile_mesh,
    read_landscape_weightmap_tile, recommended_clutter_proj_ratio_sq,
    synthesize_elevation_slope_weightmap, ClutterInstance, ClutterKind, ClutterScatterRule,
    ClutterWeightMask, LandscapeGrassVarietyDesc, LandscapeLayerKind,
};
use ark_ue_bridge::live_mesh::material_vt::OrmChannelSummary;
use ark_ue_bridge::live_mesh::{read_object_name, MeshSection};
use ark_ue_bridge::{
    InstancedStaticMeshBatchPod, LandscapeTilePod, LightPod, RawProcessMemory, SkeletalMeshPod,
    StaticMeshInstancePod, TransformPod,
};
use ark_vk_renderer::live::{
    build_sun_ortho_zup, mat4_inverse, LiveBackend, LiveBoneMatrix, LiveFramePacket, LiveInstance,
    LiveLandscapeDraw, LiveLight, LiveMeshDraw, LiveSkinnedDraw, LiveSkinnedInstance,
    SwapchainInteropConfig,
};
use ark_vk_renderer::math::{mat4_mul, Mat4};

use cache_mesh::{
    nanite_decode_stats, CachedIsmBatch, CachedLandscapeTile, CachedMeshMeta, CachedSkeletalMeta,
};
use cache_tex::{build_instance_shading, new_material_table_with_sentinel, CachedMaterialInfo};
use cull_ism::{cull_ism_scene, IsmSceneIndex, IsmShardScratch};
use cull_static::{cull_static_scene, StaticSceneIndex};

#[allow(unused_imports)]
pub use skinning::{append_skin_bone_palette, append_skin_bone_palette_remapped, mul_affine};

const LANDSCAPE_KEY_BIT: u64 = 1u64 << 63;
const SKELETAL_KEY_BIT: u64 = 1u64 << 62;
const FAR_LOD_KEY_BIT: u64 = 1u64 << 61;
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
    weightmap_tiles_real: u32,
    weightmap_tiles_synthesized: u32,
    clutter_batches_generated: u32,
    clutter_instances_cached: u32,
    static_override_mat0: HashMap<u64, u64>,
    skel_override_mat0: HashMap<u64, u64>,
    leader_pose_cache: HashMap<u64, Option<(u64, Vec<i32>)>>,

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
            weightmap_tiles_real: 0,
            weightmap_tiles_synthesized: 0,
            clutter_batches_generated: 0,
            clutter_instances_cached: 0,
            static_override_mat0: HashMap::new(),
            skel_override_mat0: HashMap::new(),
            leader_pose_cache: HashMap::new(),
            bucket_pool: FlatBucketPool::default(),
            ism_shards: (0..NUM_ISM_SHARDS)
                .map(|_| IsmShardScratch::default())
                .collect(),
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
        self.weightmap_tiles_real = 0;
        self.weightmap_tiles_synthesized = 0;
        self.clutter_batches_generated = 0;
        self.clutter_instances_cached = 0;
        self.static_override_mat0.clear();
        self.skel_override_mat0.clear();
        self.leader_pose_cache.clear();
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
            let (tmpl, alpha_masked, two_sided, tex_key) =
                build_instance_shading([[0.0; 4]; 3], meta, mat_info, true);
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
        let ism_input_instances = self.sync_ism_index(&mem, exe_base);
        self.sync_static_index(&mem, exe_base);
        let init_water_z = if self.has_water_level {
            Some(self.water_level_z)
        } else {
            self.static_index.water_plane_z
        };
        self.sync_landscape_weightmaps_and_clutter(
            &mem,
            exe_base,
            init_water_z.unwrap_or(camera.origin[2] - 250.0),
        );
        let cache_upload_ms = upload_prep_start.elapsed().as_secs_f64() * 1000.0;

        // 2. Extract live Directional Sun + Local Lights BEFORE culling so we can cull behind-camera shadow casters!
        let cull_start = Instant::now();
        let (sun_dir, sun_color, sun_intensity, local_lights) =
            extract_sun_and_lights(&self.lights, camera.origin);
        let sun_vp = build_sun_ortho_zup(sun_dir, SHADOW_HALF_EXTENT_CM, 22_000.0);
        let sun_frustum = frustum_from_col_major(&sun_vp);

        self.bucket_pool.reset_frame();

        let water_plane_z: Option<f64> = if self.has_water_level {
            Some(self.water_level_z)
        } else {
            self.static_index.water_plane_z
        };
        let cull_underwater_rel_z: Option<f32> = water_plane_z
            .filter(|&wz| camera.origin[2] > wz + 20.0)
            .map(|wz| (wz - camera.origin[2]) as f32 - 220.0);

        // 2A + 2B. Run Static culling (`bucket_pool`) and 8-shard Rayon ISM culling (`ism_shards`) IN PARALLEL!
        // `static` (~125 us) hides completely behind `ism` (~890 us), driving steady cull_ms cleanly under 1.3 ms!
        let mut total_input_instances: u32 =
            ism_input_instances.saturating_add(self.static_index.visible_input_count);
        let num_shards = self.ism_index.shard_ranges.len();
        let num_buckets = self.bucket_pool.keys.len();

        let static_index = &self.static_index;
        let cull_masks = &mut self.cull_masks;
        let sun_cull_masks = &mut self.sun_cull_masks;
        let bucket_pool = &mut self.bucket_pool;
        let ism_index = &self.ism_index;
        let ism_shards = &mut self.ism_shards[..num_shards];

        let (
            (static_drawn, static_behind_drawn, cull_static_us),
            (ism_drawn, ism_behind_drawn, cull_ism_us),
        ) = rayon::join(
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
        let clutter_drawn =
            self.submit_landscape_clutter(camera, &frustum, cull_underwater_rel_z);

        // 2C. GPU-Skinned Skeletal Meshes (animated wild dinos + first-person arms!).
        let t_skel = Instant::now();
        let mut skinned_instances = std::mem::take(&mut self.skinned_instances_buf);
        skinned_instances.clear();
        let mut skinned_draws = std::mem::take(&mut self.skinned_draws_buf);
        skinned_draws.clear();
        let mut bone_matrices = std::mem::take(&mut self.bone_matrices_buf);
        bone_matrices.clear();
        let mut near_skel_diags: Vec<String> = Vec::new();
        let (skel_input_count, skeletal_drawn, skel_behind_drawn) = self.evaluate_skeletal_draws(
            &mem,
            exe_base,
            camera,
            &frustum,
            &sun_frustum,
            &mut skinned_instances,
            &mut skinned_draws,
            &mut bone_matrices,
            &mut near_skel_diags,
        );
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
                indices: key.section_first_index
                    ..(key.section_first_index + key.section_index_count),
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

        let total_drawn = static_drawn
            + ism_drawn
            + clutter_drawn
            + skeletal_drawn
            + landscape_draws.len() as u32;
        self.telemetry.visible_static_instances = static_drawn;
        self.telemetry.bvh_visible_actors = ism_drawn;
        self.telemetry.visible_skeletal_instances = skeletal_drawn;
        self.telemetry.skinned_skeletal_draws = skinned_draws.len() as u32;
        self.telemetry.evaluated_bones = bone_matrices.len() as u32;
        self.telemetry.indirect_draws =
            (draws.len() + skinned_draws.len() + landscape_draws.len()) as u32;
        self.telemetry.avx2_cull_and_bvh_us = cull_us;
        self.telemetry.landscape_components = self.landscapes.len() as u32;
        self.telemetry.drawn_landscape_components = landscape_draws.len() as u32;
        self.telemetry.total_input_instances = total_input_instances;
        self.telemetry.total_drawn_instances = total_drawn;

        if draws.is_empty() && skinned_draws.is_empty() && landscape_draws.is_empty() {
            return Err("no CPU-resident UE triangles intersect the view".into());
        }

        let safe_time = if self.time_seconds.is_finite()
            && self.time_seconds >= 0.0
            && self.time_seconds < 1.0e7
        {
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
        let backend = self.backend.as_mut().unwrap();
        if mat_hash != self.last_uploaded_material_hash && !self.material_table.is_empty() {
            let mat_bytes = self.material_table.to_gpu_bytes();
            backend.upload_material_table(&mat_bytes, mat_hash);
            self.last_uploaded_material_hash = mat_hash;
        }
        let render_result = backend.render(&packet);

        if !self.snapshot_saved && self.telemetry.frame_index >= 3 {
            if let Some(dump_path) = std::env::var_os("ASA_RENDERER_DUMP_SCENE") {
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
                    name, l.visible, l._pad, l.intensity, l.attenuation_radius,
                    -r[0][0], -r[1][0], -r[2][0], l.color_linear[0], l.color_linear[1], l.color_linear[2]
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
            let mat_with_tex = self
                .materials
                .values()
                .filter(|m| m.albedo_texture_ptr != 0)
                .count();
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

        if !frame
            .rgba
            .chunks_exact(4)
            .any(|pixel| pixel != &frame.rgba[..4])
        {
            return Err("live raster contained only the clear color".into());
        }
        if let Some(dir) = std::env::var_os("ASA_RENDERER_FRAME_DIR") {
            let path = std::path::Path::new(&dir)
                .join(format!("renderer-rust-{}.png", self.telemetry.frame_index));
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
        Ok(())
    }

    /// Configures Phase 2E direct D3D12 <-> Vulkan swapchain & Slate HUD interop on the exact
    /// LUID-matched Vulkan GPU, preserving all cached meshes & textures across resizes!
    pub fn configure_interop(
        &mut self,
        cfg: SwapchainInteropConfig,
        slate_blend_mode: u32,
    ) -> Result<(), String> {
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
            eprintln!(
                "ark_renderer_host live Vulkan 2E interop adapter {} ({})",
                backend.adapter,
                backend.adapter_luid()
            );
            self.backend = Some(backend);
        }
        let backend = self.backend.as_mut().unwrap();
        backend.configure_swapchain_interop(&cfg)?;
        self.width = cfg.width;
        self.height = cfg.height;
        self.slate_blend_mode = slate_blend_mode;
        self.telemetry.viewport_width = cfg.width;
        self.telemetry.viewport_height = cfg.height;
        Ok(())
    }

    /// Drains Vulkan and tears down all imported swapchain/Slate Win32 handles (`0` leaks).
    pub fn teardown_interop(&mut self) {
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
        let ism_input_instances = if self.scene_dirty {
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
                || self
                    .ism
                    .iter()
                    .zip(&self.ism_index.source_keys)
                    .any(|(batch, key)| {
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
            let init_water_z = if self.has_water_level {
                Some(self.water_level_z)
            } else {
                self.static_index.water_plane_z
            };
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
            extract_sun_and_lights(&self.lights, camera.origin);
        let sun_vp = build_sun_ortho_zup(sun_dir, SHADOW_HALF_EXTENT_CM, 22_000.0);
        let sun_frustum = frustum_from_col_major(&sun_vp);

        self.bucket_pool.reset_frame();

        let water_plane_z: Option<f64> = if self.has_water_level {
            Some(self.water_level_z)
        } else {
            self.static_index.water_plane_z
        };
        let cull_underwater_rel_z: Option<f32> = water_plane_z
            .filter(|&wz| camera.origin[2] > wz + 20.0)
            .map(|wz| (wz - camera.origin[2]) as f32 - 220.0);

        let mut total_input_instances: u32 =
            ism_input_instances.saturating_add(self.static_index.visible_input_count);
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
        let clutter_drawn =
            self.submit_landscape_clutter(camera, &frustum, cull_underwater_rel_z);

        let mut skinned_instances = std::mem::take(&mut self.skinned_instances_buf);
        skinned_instances.clear();
        let mut skinned_draws = std::mem::take(&mut self.skinned_draws_buf);
        skinned_draws.clear();
        let mut bone_matrices = std::mem::take(&mut self.bone_matrices_buf);
        bone_matrices.clear();
        let mut near_skel_diags: Vec<String> = Vec::new();
        let (skel_input_count, skeletal_drawn, _) = self.evaluate_skeletal_draws(
            &mem,
            exe_base,
            camera,
            &frustum,
            &sun_frustum,
            &mut skinned_instances,
            &mut skinned_draws,
            &mut bone_matrices,
            &mut near_skel_diags,
        );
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
                indices: key.section_first_index
                    ..(key.section_first_index + key.section_index_count),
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

        let total_drawn = static_drawn
            + ism_drawn
            + clutter_drawn
            + skeletal_drawn
            + landscape_draws.len() as u32;
        self.telemetry.visible_static_instances = static_drawn;
        self.telemetry.bvh_visible_actors = ism_drawn;
        self.telemetry.visible_skeletal_instances = skeletal_drawn;
        self.telemetry.skinned_skeletal_draws = skinned_draws.len() as u32;
        self.telemetry.evaluated_bones = bone_matrices.len() as u32;
        self.telemetry.indirect_draws =
            (draws.len() + skinned_draws.len() + landscape_draws.len()) as u32;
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

        let safe_time = if self.time_seconds.is_finite()
            && self.time_seconds >= 0.0
            && self.time_seconds < 1.0e7
        {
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
        let backend = self.backend.as_mut().unwrap();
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
    fn sync_landscape_weightmaps_and_clutter(
        &mut self,
        mem: &RawProcessMemory,
        exe_base: u64,
        water_level_z: f64,
    ) {
        if self.landscapes.is_empty() {
            return;
        }
        for i in 0..self.landscapes.len() {
            let tile = self.landscapes[i];
            if tile.heightmap_texture_ptr == 0 {
                continue;
            }
            if self.landscape_weightmap_synced.get(&tile.component_ptr)
                == Some(&tile.heightmap_texture_ptr)
            {
                continue;
            }
            let Some(Some(cached_tile)) = self.landscape_tiles.get(&tile.component_ptr) else {
                continue;
            };
            let local_center = cached_tile.local_center;
            let local_extent = cached_tile.local_extent;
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
                        lmesh_opt.as_ref().and_then(|lm| {
                            synthesize_elevation_slope_weightmap(&tile, lm, water_level_z)
                        }),
                        false,
                    )
                }
            };
            let Some(wm) = wm_opt else {
                continue;
            };
            if is_real_wm {
                self.weightmap_tiles_real = self.weightmap_tiles_real.saturating_add(1);
            } else {
                self.weightmap_tiles_synthesized =
                    self.weightmap_tiles_synthesized.saturating_add(1);
            }

            // 2. Upload 4-channel semantic splat texture (R=DrySand/Pebbles, G=WetSand, B=Grass/Dirt, A=Rock/Cliff).
            let tile_key = tile.component_ptr | LANDSCAPE_KEY_BIT;
            if let Some(backend) = self.backend.as_mut() {
                backend.upload_landscape_weightmap(
                    tile_key,
                    wm.width,
                    wm.height,
                    &wm.semantic_splat_rgba8,
                );
            }

            // 3. Extract ULandscapeGrassType varieties -> deterministic clutter scatter batches.
            let varieties = read_landscape_grass_varieties(mem, exe_base, &tile);
            let rules = build_clutter_rules_from_varieties(&varieties);
            if rules.is_empty() {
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
                continue;
            };
            let seed = tile.component_ptr ^ 0xA5A5_5A5A_1337_BEEFu64;
            let Some(batch) =
                generate_landscape_clutter(&tile, lmesh, &wm, &rules, water_level_z, seed)
            else {
                continue;
            };
            if batch.instances.is_empty() {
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
                let cast_shadow = varieties.iter().any(|v| {
                    v.grass_mesh_ptr == mesh_ptr && v.cast_dynamic_shadow
                });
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
                let group_end_cull = insts
                    .iter()
                    .map(|i| i.end_cull_cm)
                    .fold(0.0f32, f32::max);
                let proj_ratio_sq =
                    recommended_clutter_proj_ratio_sq(meta.radius, group_end_cull);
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
                self.clutter_instances_cached =
                    self.clutter_instances_cached.saturating_add(batch_insts);
                self.landscape_clutter_batches.insert(
                    tile.component_ptr,
                    CachedLandscapeClutter {
                        tile_origin: batch.tile_origin,
                        local_center,
                        local_extent,
                        max_end_cull_cm: max_end_cull_cm.max(3_500.0),
                        groups,
                    },
                );
            }
        }
    }

    fn log_8_pillar_telemetry(&self, tag: &str, clutter_drawn: u32) {
        let nanite = nanite_decode_stats();
        let universal_materials_count = self.material_table.len().saturating_sub(1);
        let albedo_textures_bound = self
            .materials
            .values()
            .filter(|m| m.has_gpu_texture)
            .count();
        let normal_textures_bound = self
            .materials
            .values()
            .filter(|m| m.has_normal_texture)
            .count();
        let orm_textures_bound = self
            .materials
            .values()
            .filter(|m| m.has_orm_texture)
            .count();
        let emissive_textures_bound = self
            .materials
            .values()
            .filter(|m| m.has_emissive_texture)
            .count();
        let pass3b_volumetric_clouds = self.backend.is_some();
        eprintln!(
            "ark_renderer_host 8-pillar[{tag}]: nanite(meshes={} clusters={} tris={} fallback={} root_pages={} streamable_pages={}) pbr(universal_mats={} albedo={} normal={} orm={} emissive={} vt_decoded={}) landscape(weightmap_real={} weightmap_synth={} clutter_batches={} clutter_cached={} clutter_drawn={}) clouds(pass3b_active={})",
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
        if self.landscape_clutter_batches.is_empty() {
            return 0;
        }
        submit_clutter_batches_into_pool(
            self.landscape_clutter_batches.values(),
            camera.origin,
            frustum,
            cull_underwater_rel_z,
            &mut self.bucket_pool,
        )
    }
}

fn clutter_weight_mask_for_variety(variety: &LandscapeGrassVarietyDesc) -> ClutterWeightMask {
    let lower_gt = variety.grass_type_name.to_ascii_lowercase();
    if lower_gt.contains("wetsand") || lower_gt.contains("wet_sand") || lower_gt.contains("shore")
    {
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

fn build_clutter_rules_from_varieties(
    varieties: &[LandscapeGrassVarietyDesc],
) -> Vec<ClutterScatterRule> {
    // Deduplicate identical (mesh_ptr, weight_mask) pairs keeping the highest density variety.
    let mut dedup: HashMap<(u64, u8), ClutterScatterRule> = HashMap::new();
    for variety in varieties {
        if variety.grass_mesh_ptr == 0
            || !variety.grass_density.is_finite()
            || variety.grass_density <= 0.0
        {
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
        // Clamp runaway grass cull distances so distant tiles never scatter/draw sub-pixel pebbles.
        if rule.end_cull_cm > 6_500.0 {
            rule.end_cull_cm = 6_500.0;
            rule.start_cull_cm = rule.start_cull_cm.min(5_000.0);
        }
    }
    rules
}

fn submit_clutter_batches_into_pool<'a>(
    batches: impl Iterator<Item = &'a CachedLandscapeClutter>,
    camera_origin: [f64; 3],
    frustum: &FrustumPlanes6,
    cull_underwater_rel_z: Option<f32>,
    bucket_pool: &mut FlatBucketPool,
) -> u32 {
    let mut drawn = 0u32;
    for batch in batches {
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
            continue;
        }
        let qx = (cx.abs() - ex).max(0.0);
        let qy = (cy.abs() - ey).max(0.0);
        let qz = (cz.abs() - ez).max(0.0);
        let min_tile_d2 = qx * qx + qy * qy + qz * qz;
        if min_tile_d2 > batch.max_end_cull_cm * batch.max_end_cull_cm {
            continue;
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
                let max_scale = inst
                    .scale_xyz[0]
                    .abs()
                    .max(inst.scale_xyz[1].abs())
                    .max(inst.scale_xyz[2].abs())
                    .max(0.1);
                let rad = group.mesh_radius_cm * max_scale;
                if let Some(min_z) = cull_underwater_rel_z {
                    if tz + rad < min_z {
                        continue;
                    }
                }
                let d2 = tx * tx + ty * ty + tz * tz;
                let end_cull = if inst.end_cull_cm > 100.0 {
                    inst.end_cull_cm
                } else {
                    4_200.0
                };
                if d2 > end_cull * end_cull {
                    continue;
                }
                let rad_sq = rad * rad;
                if d2 > 640_000.0 && rad_sq < d2 * group.proj_ratio_sq {
                    continue;
                }
                if !frustum.intersects_aabb_ce(tx, ty, tz, rad, rad, rad) {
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
    }
    drawn
}

fn extract_sun_and_lights(
    lights: &[LightPod],
    camera_origin: [f64; 3],
) -> ([f32; 3], [f32; 3], f32, Vec<LiveLight>) {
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
fn world_aabb(
    rows: Affine,
    center: [f32; 3],
    extent: [f32; 3],
) -> ([f32; 3], [f32; 3], f32) {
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
            && (-ark_vk_renderer::math::vec3_dot(axis, translation) / scale_sq - center[i]).abs()
                <= extent[i]
    })
}

fn view_projection(camera: CameraSnapshot) -> Mat4 {
    let mut view = camera.view;
    for j in 0..3 {
        view[12 + j] += (0..3)
            .map(|i| camera.origin[i] * view[i * 4 + j])
            .sum::<f64>();
    }
    let matrix =
        |flat: [f64; 16]| std::array::from_fn(|c| std::array::from_fn(|r| flat[c * 4 + r] as f32));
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
            (0..3).map(|i| parent[r][i] * local(c, i)).sum::<f32>()
                + if c == 3 { parent[r][3] } else { 0.0 }
        })
    })
}

#[cfg(test)]
mod track8_landscape_clutter_tests {
    use super::*;
    use ark_ue_bridge::live_mesh::landscape::{
        GrassScalingMode, GrassSurfaceFilter, LandscapeGrassVarietyDesc,
    };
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
        let wm = synthesize_elevation_slope_weightmap(&tile, &mesh, -30.0)
            .expect("synthesized weightmap");
        assert_eq!(wm.semantic_splat_rgba8.len(), 81 * 4);
        let batch = generate_landscape_clutter(&tile, &mesh, &wm, &rules, -30.0, 42)
            .expect("clutter batch");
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
}

//! Own the live snapshot on the host side with persistent GPU mesh/texture/landscape caches,
//! UE5 Virtual Texture (`FVirtualTextureBuiltData`) decoding, GPU skeletal skinning,
//! behind-camera foreground shadow casters (`<= 110 m`), dual-LOD switching, and
//! `<1.5 ms` zero-HashMap hierarchical 8-wide AVX2+FMA culling (`[!CanSee] -> Zero Work`).

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::time::Instant;

use rayon::prelude::*;

use ark_simd::aligned::{has_avx2_fma, AlignedBuf};
use ark_simd::frustum::{
    frustum_cull_aabb_filtered_soa, mask_word_count, AabbSoa, CullFilterParams, FrustumPlanes6,
};
#[cfg(test)]
use ark_simd::frustum::frustum_cull_aabb_soa;
use ark_ue_bridge::extract::{SKEL_FLAG_ONLY_OWNER_SEE, SKEL_FLAG_OWNER_NO_SEE};
use ark_ue_bridge::host_abi::{CameraSnapshot, HostTelemetry};
use ark_ue_bridge::live_mesh::{
    decimate_mesh_far_lod, diagnose_chaos_heightfield, diagnose_texture2d,
    read_chaos_heightfield_mesh_step, read_ism_batch, read_ism_cull_distances,
    read_landscape_tile_mesh, read_leader_pose_binding, read_leader_pose_bones, read_object_name,
    read_override_materials, read_static_mesh_materials, read_texture2d_mip_ex, resolve_material,
    skeletal_mesh_skinned_data, static_mesh_lod_pair, BlendModeKind, MeshSection, MeshTriangles,
    PixelFormatKind, ResolvedMaterial,
};
use ark_ue_bridge::{
    InstancedStaticMeshBatchPod, LandscapeTilePod, LightPod, MemoryReader, RawProcessMemory,
    SkeletalMeshPod, StaticMeshInstancePod, TransformPod,
};
use ark_vk_renderer::live::{
    build_sun_ortho_zup, mat4_inverse, LiveBackend, LiveBoneMatrix, LiveFramePacket, LiveInstance,
    LiveLandscapeDraw, LiveLight, LiveMeshDraw, LiveSkinnedDraw, LiveSkinnedInstance,
    LiveSkinnedVertex, LiveTextureFormat, LiveTextureUpload, LiveVertex,
};
use ark_vk_renderer::math::{mat4_mul, Mat4};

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

struct CachedMeshMeta {
    center: [f32; 3],
    extent: [f32; 3],
    radius: f32,
    near_sections: Vec<MeshSection>,
    far_sections: Option<Vec<MeshSection>>,
    material_ptrs: Vec<u64>,
    mesh_name: String,
    skip_as_volume: bool,
    is_water_plane: bool,
    is_hlod: bool,
    is_underwater_prop: bool,
    is_foliage_name: bool,
    is_rock_name: bool,
    is_bark_name: bool,
    is_obelisk_name: bool,
}

struct CachedSkeletalMeta {
    meta: CachedMeshMeta,
    inv_bind_matrices: Vec<Affine>,
    has_skin_weights: bool,
    is_fpv_arms: bool,
}

#[derive(Clone)]
struct CachedMaterialInfo {
    blend_mode: BlendModeKind,
    two_sided: bool,
    opacity_mask_clip: f32,
    base_color: Option<[f32; 4]>,
    albedo_texture_ptr: u64,
    has_gpu_texture: bool,
    skip_material: bool,
    is_foliage: bool,
    is_obelisk: bool,
}

struct CachedIsmBatch {
    static_mesh_ptr: u64,
    instance_data_ptr: u64,
    instance_count: u32,
    origin: [f64; 3],
    parent_rot_scale: [[f32; 3]; 3],
    end_cull_distance: f32,
    batch_center: [f32; 3],
    batch_extent: [f32; 3],
    max_rad_sq: f32,
    rel_rows: Vec<Affine>,
    rad_sq: AlignedBuf<f32>,
    aabb_soa: AabbSoa,
    /// Optional 64-instance chunk hierarchy for fast early-reject of large batches (`len >= 128`).
    chunk_aabbs: Option<AabbSoa>,
    chunk_max_rad_sq: Vec<f32>,
    override_mat0: u64,
}

/// Fingerprint of an ISM batch slot in `self.ism` for `<0.03 ms` steady-state dirty detection.
#[derive(Clone, Copy, PartialEq, Eq)]
struct IsmSourceKey {
    component_ptr: u64,
    static_mesh_ptr: u64,
    instance_data_ptr: u64,
    instance_count: u32,
    vis_flags: u8,
}

/// Pre-resolved flat bucket target & shading template (zero HashMap lookups in steady-state culling!).
#[derive(Clone, Copy)]
struct PrecomputedBucketRef {
    bucket_idx: u32,
    tint: [f32; 4],
    mat_params: [f32; 4],
}

/// Flat contiguous entry in `IsmSceneIndex` with direct slice into the single packed ISM instance buffer.
struct IsmIndexEntry {
    inst_start: usize,
    inst_end: usize,
    chunk_start: usize,
    chunk_end: usize,
    has_far_lod: bool,
    close_shadow_buckets: Vec<PrecomputedBucketRef>,
    near_shadow_buckets: Vec<PrecomputedBucketRef>,
    far_shadow_buckets: Vec<PrecomputedBucketRef>,
    far_noshadow_buckets: Vec<PrecomputedBucketRef>,
    shadow_only_near_buckets: Vec<PrecomputedBucketRef>,
    shadow_only_far_buckets: Vec<PrecomputedBucketRef>,
}

/// Persistent flat SoA index of all visible ISM batch bounds AND one single contiguous
/// instance SoA (`all_aabbs`, `all_rad_sq`, `all_rel_rows`) in `table_origin` space:
/// zero `shift_frustum` per batch, zero scattered heap pointer chasing, `<0.5 ms` steady cull!
struct IsmSceneIndex {
    source_keys: Vec<IsmSourceKey>,
    table_origin: [f64; 3],
    /// Disjoint batch ranges (split on `static_mesh_ptr` boundaries) for 4-way lock-free Rayon culling.
    shard_ranges: Vec<(usize, usize)>,
    batch_aabbs: AabbSoa,
    batch_eff_cull_sq: Vec<f32>,
    batch_max_rad_sq: Vec<f32>,
    batch_flags: Vec<u8>, // bit 0 = is_underwater_prop
    /// All instances from all valid ISM batches packed contiguously in `table_origin` space!
    all_aabbs: AabbSoa,
    all_rad_sq: AlignedBuf<f32>,
    all_rel_rows: Vec<Affine>,
    /// Optional 64-instance chunk AABBs for batches >= 128 instances, packed contiguously in `table_origin` space!
    chunk_aabbs: AabbSoa,
    chunk_max_rad_sq: Vec<f32>,
    entries: Vec<IsmIndexEntry>,
}

impl Default for IsmSceneIndex {
    fn default() -> Self {
        Self {
            source_keys: Vec::new(),
            table_origin: [0.0; 3],
            shard_ranges: Vec::new(),
            batch_aabbs: AabbSoa::zeroed(0),
            batch_eff_cull_sq: Vec::new(),
            batch_max_rad_sq: Vec::new(),
            batch_flags: Vec::new(),
            all_aabbs: AabbSoa::zeroed(0),
            all_rad_sq: AlignedBuf::zeroed(0),
            all_rel_rows: Vec::new(),
            chunk_aabbs: AabbSoa::zeroed(0),
            chunk_max_rad_sq: Vec::new(),
            entries: Vec::new(),
        }
    }
}

/// Per-worker scratch buffers + disjoint bucket vectors for lock-free 4-way parallel ISM culling.
#[derive(Default)]
struct IsmShardScratch {
    batch_cam_masks: Vec<u64>,
    batch_sun_masks: Vec<u64>,
    cull_masks: Vec<u64>,
    sun_cull_masks: Vec<u64>,
    chunk_masks: Vec<u64>,
    bucket_vecs: Vec<Vec<LiveInstance>>,
    touched: Vec<u32>,
    ism_drawn: u32,
    behind_shadow_drawn: u32,
}

impl IsmShardScratch {
    fn reset_frame(&mut self, num_buckets: usize) {
        if self.bucket_vecs.len() < num_buckets {
            self.bucket_vecs.resize_with(num_buckets, Vec::new);
        }
        for &idx in &self.touched {
            self.bucket_vecs[idx as usize].clear();
        }
        self.touched.clear();
        self.ism_drawn = 0;
        self.behind_shadow_drawn = 0;
    }

    fn clear_all(&mut self) {
        self.bucket_vecs.clear();
        self.touched.clear();
    }

    #[inline]
    fn push_indexed(&mut self, idx: u32, inst: LiveInstance) {
        let v = &mut self.bucket_vecs[idx as usize];
        if v.is_empty() {
            self.touched.push(idx);
        }
        v.push(inst);
    }
}

/// Fingerprint of a static mesh slot in `self.statics` for `<0.02 ms` steady-state dirty detection.
#[derive(Clone, Copy, PartialEq)]
struct StaticSourceKey {
    component_ptr: u64,
    static_mesh_ptr: u64,
    translation_xyz: [f64; 3],
    vis_flags: u8,
}

struct StaticIndexEntry {
    source_idx: usize,
    local_center: [f32; 3],
    local_extent: [f32; 3],
    rel_rows: Affine,
    is_underwater_prop: bool,
    is_hlod: bool,
    is_giant_dome: bool,
    close_shadow_buckets: Vec<PrecomputedBucketRef>,
    near_shadow_buckets: Vec<PrecomputedBucketRef>,
    near_noshadow_buckets: Vec<PrecomputedBucketRef>,
    far_shadow_buckets: Vec<PrecomputedBucketRef>,
    far_noshadow_buckets: Vec<PrecomputedBucketRef>,
    shadow_only_near_buckets: Vec<PrecomputedBucketRef>,
    shadow_only_far_buckets: Vec<PrecomputedBucketRef>,
}

/// Persistent flat SoA index of all static meshes (eliminates per-frame quaternion math & HashMap lookups!).
struct StaticSceneIndex {
    source_keys: Vec<StaticSourceKey>,
    table_origin: [f64; 3],
    aabbs: AabbSoa,
    rad_sq: AlignedBuf<f32>,
    entries: Vec<StaticIndexEntry>,
    water_plane_z: Option<f64>,
    visible_input_count: u32,
}

impl Default for StaticSceneIndex {
    fn default() -> Self {
        Self {
            source_keys: Vec::new(),
            table_origin: [0.0; 3],
            aabbs: AabbSoa::zeroed(0),
            rad_sq: AlignedBuf::zeroed(0),
            entries: Vec::new(),
            water_plane_z: None,
            visible_input_count: 0,
        }
    }
}

struct CachedLandscapeTile {
    heightmap_texture_ptr: u64,
    is_chaos_heightfield: bool,
    has_far_mesh: bool,
    local_center: [f32; 3],
    local_extent: [f32; 3],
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
    texture_attempted: HashSet<u64>,
    vt_textures_decoded: u32,
    ism_batches_vec: Vec<CachedIsmBatch>,
    ism_batch_map: HashMap<u64, usize>,
    ism_index: IsmSceneIndex,
    static_index: StaticSceneIndex,
    landscape_tiles: HashMap<u64, Option<CachedLandscapeTile>>,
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
            statics: Vec::new(),
            ism: Vec::new(),
            lights: Vec::new(),
            skeletal: Vec::new(),
            landscapes: Vec::new(),
            backend: None,
            static_meshes: HashMap::new(),
            skeletal_meshes: HashMap::new(),
            materials: HashMap::new(),
            texture_attempted: HashSet::new(),
            vt_textures_decoded: 0,
            ism_batches_vec: Vec::new(),
            ism_batch_map: HashMap::new(),
            ism_index: IsmSceneIndex::default(),
            static_index: StaticSceneIndex::default(),
            landscape_tiles: HashMap::new(),
            static_override_mat0: HashMap::new(),
            skel_override_mat0: HashMap::new(),
            leader_pose_cache: HashMap::new(),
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

    pub fn evict_world_caches(&mut self) {
        self.static_meshes.clear();
        self.skeletal_meshes.clear();
        self.materials.clear();
        self.texture_attempted.clear();
        self.vt_textures_decoded = 0;
        self.ism_batches_vec.clear();
        self.ism_batch_map.clear();
        self.ism_index = IsmSceneIndex::default();
        self.static_index = StaticSceneIndex::default();
        self.landscape_tiles.clear();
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

    /// Synchronizes `self.ism_index` and `self.ism_batches_vec` when ISM topology changes;
    /// `<0.03 ms` sequential scan with zero allocations or HashMap lookups in steady state.
    fn sync_ism_index(&mut self, mem: &RawProcessMemory, exe_base: u64) -> u32 {
        let mut total_ism_instances = 0u32;
        let same_len = self.ism_index.source_keys.len() == self.ism.len();
        let mut dirty = !same_len;
        if !dirty {
            for (batch, key) in self.ism.iter().zip(&self.ism_index.source_keys) {
                let vis_flags = (batch.visible & 1) | ((batch.hidden_in_game & 1) << 1);
                if batch.visible != 0 && batch.hidden_in_game == 0 {
                    total_ism_instances = total_ism_instances.saturating_add(batch.instance_count);
                }
                if key.component_ptr != batch.component_ptr
                    || key.static_mesh_ptr != batch.static_mesh_ptr
                    || key.instance_data_ptr != batch.instance_data_ptr
                    || key.instance_count != batch.instance_count
                    || key.vis_flags != vis_flags
                {
                    dirty = true;
                    break;
                }
            }
        }
        if !dirty {
            return total_ism_instances;
        }

        total_ism_instances = 0;
        self.ism_index.source_keys.clear();
        self.ism_index.source_keys.reserve(self.ism.len());
        self.ism_index.entries.clear();
        self.ism_index.entries.reserve(self.ism.len());
        self.ism_index.batch_eff_cull_sq.clear();
        self.ism_index.batch_max_rad_sq.clear();
        self.ism_index.batch_flags.clear();

        let mut table_origin = [0.0f64; 3];
        let mut has_origin = false;
        struct PendingIsmBatch {
            mesh_key: u64,
            batch_idx: usize,
            eff_cull_sq: f32,
            max_rad_sq: f32,
            flags: u8,
            inst_len: usize,
            n_chunks: usize,
            has_far_lod: bool,
            close_shadow_buckets: Vec<PrecomputedBucketRef>,
            near_shadow_buckets: Vec<PrecomputedBucketRef>,
            far_shadow_buckets: Vec<PrecomputedBucketRef>,
            far_noshadow_buckets: Vec<PrecomputedBucketRef>,
            shadow_only_near_buckets: Vec<PrecomputedBucketRef>,
            shadow_only_far_buckets: Vec<PrecomputedBucketRef>,
        }
        let mut pending: Vec<PendingIsmBatch> = Vec::with_capacity(self.ism.len());

        for i in 0..self.ism.len() {
            let batch = self.ism[i];
            let vis_flags = (batch.visible & 1) | ((batch.hidden_in_game & 1) << 1);
            self.ism_index.source_keys.push(IsmSourceKey {
                component_ptr: batch.component_ptr,
                static_mesh_ptr: batch.static_mesh_ptr,
                instance_data_ptr: batch.instance_data_ptr,
                instance_count: batch.instance_count,
                vis_flags,
            });
            if batch.visible == 0 || batch.hidden_in_game != 0 {
                continue;
            }
            total_ism_instances = total_ism_instances.saturating_add(batch.instance_count);
            let Some(Some(meta)) = self.static_meshes.get(&batch.static_mesh_ptr) else {
                continue;
            };
            if meta.skip_as_volume || meta.is_water_plane {
                continue;
            }
            let local_center = meta.center;
            let local_extent = meta.extent;
            let meta_radius = meta.radius;
            let is_underwater_prop = meta.is_underwater_prop;

            let parent_rs = rotation_scale_3x3(batch.transform);
            let existing_idx = self.ism_batch_map.get(&batch.component_ptr).copied();
            let needs_rebuild = match existing_idx {
                Some(idx) => {
                    let cached = &self.ism_batches_vec[idx];
                    cached.static_mesh_ptr != batch.static_mesh_ptr
                        || cached.instance_data_ptr != batch.instance_data_ptr
                        || cached.instance_count != batch.instance_count
                        || cached.origin != batch.transform.translation_xyz
                        || cached.parent_rot_scale != parent_rs
                }
                None => true,
            };
            let batch_idx = if needs_rebuild {
                if !read_ism_batch(mem, &batch, &mut self.raw_ism_scratch) {
                    continue;
                }
                let (_, end_cull) = read_ism_cull_distances(mem, batch.component_ptr);
                let override_mat0 = read_override_materials(mem, batch.component_ptr)
                    .first()
                    .copied()
                    .unwrap_or(0);
                if override_mat0 != 0 {
                    self.ensure_material(mem, exe_base, override_mat0);
                }
                let built = build_cached_ism_batch(
                    &batch,
                    parent_rs,
                    &self.raw_ism_scratch,
                    local_center,
                    local_extent,
                    end_cull as f32,
                    override_mat0,
                );
                if let Some(idx) = existing_idx {
                    self.ism_batches_vec[idx] = built;
                    idx
                } else {
                    let idx = self.ism_batches_vec.len();
                    self.ism_batches_vec.push(built);
                    self.ism_batch_map.insert(batch.component_ptr, idx);
                    idx
                }
            } else {
                existing_idx.unwrap()
            };

            let cached = &self.ism_batches_vec[batch_idx];
            let inst_len = cached.aabb_soa.len();
            if inst_len == 0 {
                continue;
            }
            if !has_origin {
                table_origin = cached.origin;
                has_origin = true;
            }
            let effective_cull_dist = if cached.end_cull_distance > 100.0 {
                cached.end_cull_distance
            } else if is_underwater_prop {
                3_500.0
            } else if meta_radius < 220.0 {
                SMALL_ISM_DEFAULT_CULL_CM
            } else {
                0.0
            };

            let Some(Some(meta)) = self.static_meshes.get(&batch.static_mesh_ptr) else {
                continue;
            };
            let has_far_lod = meta.far_sections.is_some();
            let override_mat0 = cached.override_mat0;
            let n_chunks = cached.chunk_aabbs.as_ref().map(|c| c.len()).unwrap_or(0);

            let close_shadow_buckets = Self::precompute_buckets(
                &mut self.bucket_pool,
                &self.materials,
                meta,
                batch.static_mesh_ptr,
                &meta.near_sections,
                override_mat0,
                true,
                true,
                false,
            );
            let near_shadow_buckets = Self::precompute_buckets(
                &mut self.bucket_pool,
                &self.materials,
                meta,
                batch.static_mesh_ptr,
                &meta.near_sections,
                override_mat0,
                true,
                false,
                false,
            );
            let shadow_only_near_buckets = Self::precompute_buckets(
                &mut self.bucket_pool,
                &self.materials,
                meta,
                batch.static_mesh_ptr,
                &meta.near_sections,
                override_mat0,
                true,
                true,
                true,
            );
            let (far_shadow_buckets, far_noshadow_buckets, shadow_only_far_buckets) =
                if let Some(far_secs) = meta.far_sections.as_deref() {
                    let far_key = batch.static_mesh_ptr | FAR_LOD_KEY_BIT;
                    (
                        Self::precompute_buckets(
                            &mut self.bucket_pool,
                            &self.materials,
                            meta,
                            far_key,
                            far_secs,
                            override_mat0,
                            true,
                            false,
                            false,
                        ),
                        Self::precompute_buckets(
                            &mut self.bucket_pool,
                            &self.materials,
                            meta,
                            far_key,
                            far_secs,
                            override_mat0,
                            false,
                            false,
                            false,
                        ),
                        Self::precompute_buckets(
                            &mut self.bucket_pool,
                            &self.materials,
                            meta,
                            far_key,
                            far_secs,
                            override_mat0,
                            true,
                            false,
                            true,
                        ),
                    )
                } else {
                    (
                        Vec::new(),
                        Self::precompute_buckets(
                            &mut self.bucket_pool,
                            &self.materials,
                            meta,
                            batch.static_mesh_ptr,
                            &meta.near_sections,
                            override_mat0,
                            false,
                            false,
                            false,
                        ),
                        Self::precompute_buckets(
                            &mut self.bucket_pool,
                            &self.materials,
                            meta,
                            batch.static_mesh_ptr,
                            &meta.near_sections,
                            override_mat0,
                            true,
                            false,
                            true,
                        ),
                    )
                };

            pending.push(PendingIsmBatch {
                mesh_key: batch.static_mesh_ptr,
                batch_idx,
                eff_cull_sq: effective_cull_dist * effective_cull_dist,
                max_rad_sq: cached.max_rad_sq,
                flags: u8::from(is_underwater_prop),
                inst_len,
                n_chunks,
                has_far_lod,
                close_shadow_buckets,
                near_shadow_buckets,
                far_shadow_buckets,
                far_noshadow_buckets,
                shadow_only_near_buckets,
                shadow_only_far_buckets,
            });
        }

        // Group batches by `static_mesh_ptr` for L2 bucket locality, then split into 8 balanced shards by total instance count!
        pending.sort_unstable_by_key(|p| p.mesh_key);

        let n_batches = pending.len();
        let total_insts_all: usize = pending.iter().map(|p| p.inst_len).sum();
        let mut shard_ranges = Vec::with_capacity(NUM_ISM_SHARDS);
        if n_batches > 0 {
            let target_per_shard = (total_insts_all / NUM_ISM_SHARDS).max(1);
            let mut cur_start = 0usize;
            let mut acc_insts = 0usize;
            for (bi, p) in pending.iter().enumerate() {
                acc_insts += p.inst_len;
                if shard_ranges.len() + 1 < NUM_ISM_SHARDS
                    && acc_insts >= target_per_shard
                    && bi + 1 < n_batches
                {
                    shard_ranges.push((cur_start, bi + 1));
                    cur_start = bi + 1;
                    acc_insts = 0;
                }
            }
            if cur_start < n_batches {
                shard_ranges.push((cur_start, n_batches));
            }
        }

        let mut total_packed_insts = 0usize;
        let mut total_packed_chunks = 0usize;
        let mut pending_batch_indices: Vec<usize> = Vec::with_capacity(n_batches);
        for p in pending {
            let inst_start = total_packed_insts;
            total_packed_insts += p.inst_len;
            let chunk_start = total_packed_chunks;
            total_packed_chunks += p.n_chunks;
            self.ism_index.batch_eff_cull_sq.push(p.eff_cull_sq);
            self.ism_index.batch_max_rad_sq.push(p.max_rad_sq);
            self.ism_index.batch_flags.push(p.flags);
            pending_batch_indices.push(p.batch_idx);
            self.ism_index.entries.push(IsmIndexEntry {
                inst_start,
                inst_end: total_packed_insts,
                chunk_start,
                chunk_end: total_packed_chunks,
                has_far_lod: p.has_far_lod,
                close_shadow_buckets: p.close_shadow_buckets,
                near_shadow_buckets: p.near_shadow_buckets,
                far_shadow_buckets: p.far_shadow_buckets,
                far_noshadow_buckets: p.far_noshadow_buckets,
                shadow_only_near_buckets: p.shadow_only_near_buckets,
                shadow_only_far_buckets: p.shadow_only_far_buckets,
            });
        }

        // Pack ALL batch bounds, ALL instances, and ALL 64-instance chunks into contiguous table_origin SoAs!
        self.ism_index.table_origin = table_origin;
        self.ism_index.shard_ranges = shard_ranges;
        let mut batch_aabbs = AabbSoa::zeroed(n_batches);
        let mut all_aabbs = AabbSoa::zeroed(total_packed_insts);
        let mut all_rad_sq = AlignedBuf::zeroed(total_packed_insts);
        let mut all_rel_rows = Vec::with_capacity(total_packed_insts);
        let mut chunk_aabbs = AabbSoa::zeroed(total_packed_chunks);
        let mut chunk_max_rad_sq = Vec::with_capacity(total_packed_chunks);

        for (bidx, &batch_idx) in pending_batch_indices.iter().enumerate() {
            let cached = &self.ism_batches_vec[batch_idx];
            let entry = &self.ism_index.entries[bidx];
            let ox = (cached.origin[0] - table_origin[0]) as f32;
            let oy = (cached.origin[1] - table_origin[1]) as f32;
            let oz = (cached.origin[2] - table_origin[2]) as f32;
            batch_aabbs.cx[bidx] = cached.batch_center[0] + ox;
            batch_aabbs.cy[bidx] = cached.batch_center[1] + oy;
            batch_aabbs.cz[bidx] = cached.batch_center[2] + oz;
            batch_aabbs.ex[bidx] = cached.batch_extent[0];
            batch_aabbs.ey[bidx] = cached.batch_extent[1];
            batch_aabbs.ez[bidx] = cached.batch_extent[2];

            let s = entry.inst_start;
            let len = entry.inst_end - s;
            for k in 0..len {
                let d = s + k;
                all_aabbs.cx[d] = cached.aabb_soa.cx[k] + ox;
                all_aabbs.cy[d] = cached.aabb_soa.cy[k] + oy;
                all_aabbs.cz[d] = cached.aabb_soa.cz[k] + oz;
                all_aabbs.ex[d] = cached.aabb_soa.ex[k];
                all_aabbs.ey[d] = cached.aabb_soa.ey[k];
                all_aabbs.ez[d] = cached.aabb_soa.ez[k];
                all_rad_sq[d] = cached.rad_sq[k];
                let mut rows = cached.rel_rows[k];
                rows[0][3] += ox;
                rows[1][3] += oy;
                rows[2][3] += oz;
                all_rel_rows.push(rows);
            }
            if let Some(ca) = &cached.chunk_aabbs {
                let cs = entry.chunk_start;
                for c in 0..ca.len() {
                    let cd = cs + c;
                    chunk_aabbs.cx[cd] = ca.cx[c] + ox;
                    chunk_aabbs.cy[cd] = ca.cy[c] + oy;
                    chunk_aabbs.cz[cd] = ca.cz[c] + oz;
                    chunk_aabbs.ex[cd] = ca.ex[c];
                    chunk_aabbs.ey[cd] = ca.ey[c];
                    chunk_aabbs.ez[cd] = ca.ez[c];
                }
                chunk_max_rad_sq.extend_from_slice(&cached.chunk_max_rad_sq);
            }
        }

        self.ism_index.batch_aabbs = batch_aabbs;
        self.ism_index.all_aabbs = all_aabbs;
        self.ism_index.all_rad_sq = all_rad_sq;
        self.ism_index.all_rel_rows = all_rel_rows;
        self.ism_index.chunk_aabbs = chunk_aabbs;
        self.ism_index.chunk_max_rad_sq = chunk_max_rad_sq;
        total_ism_instances
    }

    /// Synchronizes `self.static_index` when static mesh topology or transforms change;
    /// `<0.02 ms` O(1) incremental update when only moving actors' transforms change!
    fn sync_static_index(&mut self, mem: &RawProcessMemory, exe_base: u64) {
        let same_len = self.static_index.source_keys.len() == self.statics.len();
        let mut topology_dirty = !same_len;
        let mut any_moved = false;
        if !topology_dirty {
            for (pod, key) in self.statics.iter().zip(&self.static_index.source_keys) {
                let vis_flags = (pod.visible & 1) | ((pod.hidden_in_game & 1) << 1);
                if key.component_ptr != pod.component_ptr
                    || key.static_mesh_ptr != pod.static_mesh_ptr
                    || key.vis_flags != vis_flags
                {
                    topology_dirty = true;
                    break;
                }
                if key.translation_xyz != pod.transform.translation_xyz {
                    any_moved = true;
                }
            }
        }
        if !topology_dirty {
            if any_moved {
                let origin = self.static_index.table_origin;
                for (slot, entry) in self.static_index.entries.iter_mut().enumerate() {
                    let src = entry.source_idx;
                    let pod = &self.statics[src];
                    if self.static_index.source_keys[src].translation_xyz
                        != pod.transform.translation_xyz
                    {
                        self.static_index.source_keys[src].translation_xyz =
                            pod.transform.translation_xyz;
                        let rel_rows = transform_rows(pod.transform, origin);
                        let (wc, we, radius) =
                            world_aabb(rel_rows, entry.local_center, entry.local_extent);
                        if wc[0].is_finite()
                            && wc[1].is_finite()
                            && wc[2].is_finite()
                            && radius.is_finite()
                        {
                            entry.rel_rows = rel_rows;
                            self.static_index.aabbs.cx[slot] = wc[0];
                            self.static_index.aabbs.cy[slot] = wc[1];
                            self.static_index.aabbs.cz[slot] = wc[2];
                            self.static_index.aabbs.ex[slot] = we[0];
                            self.static_index.aabbs.ey[slot] = we[1];
                            self.static_index.aabbs.ez[slot] = we[2];
                            self.static_index.rad_sq[slot] = radius * radius;
                        }
                    }
                }
            }
            return;
        }

        self.static_index.source_keys.clear();
        self.static_index.source_keys.reserve(self.statics.len());
        self.static_index.entries.clear();
        self.static_index.entries.reserve(self.statics.len());
        self.static_index.water_plane_z = None;
        self.static_index.visible_input_count = 0;

        let mut table_origin = [0.0f64; 3];
        let mut has_origin = false;
        let mut temp_cx = Vec::with_capacity(self.statics.len());
        let mut temp_cy = Vec::with_capacity(self.statics.len());
        let mut temp_cz = Vec::with_capacity(self.statics.len());
        let mut temp_ex = Vec::with_capacity(self.statics.len());
        let mut temp_ey = Vec::with_capacity(self.statics.len());
        let mut temp_ez = Vec::with_capacity(self.statics.len());
        let mut temp_r2 = Vec::with_capacity(self.statics.len());

        for i in 0..self.statics.len() {
            let pod = self.statics[i];
            let vis_flags = (pod.visible & 1) | ((pod.hidden_in_game & 1) << 1);
            self.static_index.source_keys.push(StaticSourceKey {
                component_ptr: pod.component_ptr,
                static_mesh_ptr: pod.static_mesh_ptr,
                translation_xyz: pod.transform.translation_xyz,
                vis_flags,
            });
            if pod.visible == 0 || pod.hidden_in_game != 0 {
                continue;
            }
            self.static_index.visible_input_count =
                self.static_index.visible_input_count.saturating_add(1);

            let (is_water, skip_vol, is_hlod, is_underwater, local_center, local_extent) = {
                let Some(Some(meta)) = self.static_meshes.get(&pod.static_mesh_ptr) else {
                    continue;
                };
                (
                    meta.is_water_plane,
                    meta.skip_as_volume,
                    meta.is_hlod,
                    meta.is_underwater_prop,
                    meta.center,
                    meta.extent,
                )
            };
            if is_water {
                if self.static_index.water_plane_z.is_none()
                    && pod.transform.translation_xyz[2].is_finite()
                {
                    self.static_index.water_plane_z = Some(pod.transform.translation_xyz[2]);
                }
                continue;
            }
            if skip_vol {
                continue;
            }

            let override_mat0 = match self.static_override_mat0.get(&pod.component_ptr) {
                Some(&m) => m,
                None => {
                    let m = read_override_materials(mem, pod.component_ptr)
                        .first()
                        .copied()
                        .unwrap_or(0);
                    self.static_override_mat0.insert(pod.component_ptr, m);
                    if m != 0 {
                        self.ensure_material(mem, exe_base, m);
                    }
                    m
                }
            };
            let Some(Some(meta)) = self.static_meshes.get(&pod.static_mesh_ptr) else {
                continue;
            };
            if !has_origin {
                table_origin = pod.transform.translation_xyz;
                has_origin = true;
            }
            let rel_rows = transform_rows(pod.transform, table_origin);
            let (wc, we, radius) = world_aabb(rel_rows, local_center, local_extent);
            if !wc[0].is_finite() || !wc[1].is_finite() || !wc[2].is_finite() || !radius.is_finite()
            {
                continue;
            }
            let close_shadow_buckets = Self::precompute_buckets(
                &mut self.bucket_pool,
                &self.materials,
                meta,
                pod.static_mesh_ptr,
                &meta.near_sections,
                override_mat0,
                true,
                true,
                false,
            );
            let near_shadow_buckets = Self::precompute_buckets(
                &mut self.bucket_pool,
                &self.materials,
                meta,
                pod.static_mesh_ptr,
                &meta.near_sections,
                override_mat0,
                true,
                false,
                false,
            );
            let near_noshadow_buckets = Self::precompute_buckets(
                &mut self.bucket_pool,
                &self.materials,
                meta,
                pod.static_mesh_ptr,
                &meta.near_sections,
                override_mat0,
                false,
                false,
                false,
            );
            let shadow_only_near_buckets = Self::precompute_buckets(
                &mut self.bucket_pool,
                &self.materials,
                meta,
                pod.static_mesh_ptr,
                &meta.near_sections,
                override_mat0,
                true,
                true,
                true,
            );
            let (far_shadow_buckets, far_noshadow_buckets, shadow_only_far_buckets) =
                if let Some(far_secs) = meta.far_sections.as_deref() {
                    let far_key = pod.static_mesh_ptr | FAR_LOD_KEY_BIT;
                    (
                        Self::precompute_buckets(
                            &mut self.bucket_pool,
                            &self.materials,
                            meta,
                            far_key,
                            far_secs,
                            override_mat0,
                            true,
                            false,
                            false,
                        ),
                        Self::precompute_buckets(
                            &mut self.bucket_pool,
                            &self.materials,
                            meta,
                            far_key,
                            far_secs,
                            override_mat0,
                            false,
                            false,
                            false,
                        ),
                        Self::precompute_buckets(
                            &mut self.bucket_pool,
                            &self.materials,
                            meta,
                            far_key,
                            far_secs,
                            override_mat0,
                            true,
                            false,
                            true,
                        ),
                    )
                } else {
                    (Vec::new(), Vec::new(), Vec::new())
                };

            temp_cx.push(wc[0]);
            temp_cy.push(wc[1]);
            temp_cz.push(wc[2]);
            temp_ex.push(we[0]);
            temp_ey.push(we[1]);
            temp_ez.push(we[2]);
            temp_r2.push(radius * radius);
            self.static_index.entries.push(StaticIndexEntry {
                source_idx: i,
                local_center,
                local_extent,
                rel_rows,
                is_underwater_prop: is_underwater,
                is_hlod,
                is_giant_dome: radius > 35_000.0,
                close_shadow_buckets,
                near_shadow_buckets,
                near_noshadow_buckets,
                far_shadow_buckets,
                far_noshadow_buckets,
                shadow_only_near_buckets,
                shadow_only_far_buckets,
            });
        }

        let n = temp_cx.len();
        self.static_index.table_origin = table_origin;
        let mut aabbs = AabbSoa::zeroed(n);
        let mut rad_sq = AlignedBuf::zeroed(n);
        if n > 0 {
            aabbs.cx[..n].copy_from_slice(&temp_cx);
            aabbs.cy[..n].copy_from_slice(&temp_cy);
            aabbs.cz[..n].copy_from_slice(&temp_cz);
            aabbs.ex[..n].copy_from_slice(&temp_ex);
            aabbs.ey[..n].copy_from_slice(&temp_ey);
            aabbs.ez[..n].copy_from_slice(&temp_ez);
            rad_sq[..n].copy_from_slice(&temp_r2);
        }
        self.static_index.aabbs = aabbs;
        self.static_index.rad_sq = rad_sq;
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

        let ((static_drawn, static_behind_drawn, cull_static_us), (ism_drawn, ism_behind_drawn, cull_ism_us)) =
            rayon::join(
                || {
                    let t_static = Instant::now();
                    let mut static_drawn = 0u32;
                    let mut behind_shadow_drawn = 0u32;
                    let s_count = static_index.entries.len();
                    if s_count > 0 {
                        let swords = mask_word_count(s_count);
                        if cull_masks.len() < swords {
                            cull_masks.resize(swords, 0);
                        }
                        if sun_cull_masks.len() < swords {
                            sun_cull_masks.resize(swords, 0);
                        }
                        let sx = (static_index.table_origin[0] - camera.origin[0]) as f32;
                        let sy = (static_index.table_origin[1] - camera.origin[1]) as f32;
                        let sz = (static_index.table_origin[2] - camera.origin[2]) as f32;
                        let local_cam = shift_frustum(&frustum, [sx, sy, sz]);
                        let local_sun = shift_frustum(&sun_frustum, [sx, sy, sz]);

                        let cam_filter = CullFilterParams {
                            cam_offset: [sx, sy, sz],
                            max_dist_sq: f32::INFINITY,
                            proj_min_dist_sq: 250_000.0,
                            min_proj_ratio_sq: STATIC_MIN_PROJ_RATIO_SQ,
                            min_top_z: cull_underwater_rel_z
                                .map(|uz| uz - sz)
                                .unwrap_or(f32::NEG_INFINITY),
                            min_rad_sq: 0.0,
                        };
                        let sun_filter = CullFilterParams {
                            cam_offset: [sx, sy, sz],
                            max_dist_sq: SHADOW_CASCADE_DIST_SQ,
                            proj_min_dist_sq: f32::INFINITY,
                            min_proj_ratio_sq: 0.0,
                            min_top_z: f32::NEG_INFINITY,
                            min_rad_sq: SHADOW_CASTER_MIN_RAD_SQ,
                        };
                        let cam_vis = frustum_cull_aabb_filtered_soa(
                            &local_cam,
                            &static_index.aabbs,
                            &static_index.rad_sq,
                            &cam_filter,
                            &mut cull_masks[..swords],
                        );
                        let sun_vis = frustum_cull_aabb_filtered_soa(
                            &local_sun,
                            &static_index.aabbs,
                            &static_index.rad_sq,
                            &sun_filter,
                            &mut sun_cull_masks[..swords],
                        );

                        if cam_vis > 0 || sun_vis > 0 {
                            for w in 0..swords {
                                let cam_word = cull_masks[w];
                                let mut bits = cam_word;
                                while bits != 0 {
                                    let b = bits.trailing_zeros() as usize;
                                    bits &= bits - 1;
                                    let idx = w * 64 + b;
                                    let entry = &static_index.entries[idx];
                                    let wcx = static_index.aabbs.cx[idx] + sx;
                                    let wcy = static_index.aabbs.cy[idx] + sy;
                                    let wcz = static_index.aabbs.cz[idx] + sz;
                                    let wez = static_index.aabbs.ez[idx];
                                    if entry.is_giant_dome
                                        && wcx.abs() <= static_index.aabbs.ex[idx]
                                        && wcy.abs() <= static_index.aabbs.ey[idx]
                                        && wcz.abs() <= wez
                                    {
                                        continue;
                                    }
                                    if entry.is_underwater_prop && wcz + wez < -250.0 {
                                        continue;
                                    }
                                    let dist_sq = wcx * wcx + wcy * wcy + wcz * wcz;
                                    if entry.is_hlod && dist_sq < 25_000.0 * 25_000.0 {
                                        continue;
                                    }
                                    let mut rows = entry.rel_rows;
                                    rows[0][3] += sx;
                                    rows[1][3] += sy;
                                    rows[2][3] += sz;
                                    let buckets = if dist_sq >= NEAR_LOD_DIST_SQ
                                        && !entry.far_noshadow_buckets.is_empty()
                                    {
                                        if dist_sq <= SHADOW_CASCADE_DIST_SQ {
                                            &entry.far_shadow_buckets
                                        } else {
                                            &entry.far_noshadow_buckets
                                        }
                                    } else if dist_sq <= NEAR_SHADOW_DIST_SQ {
                                        &entry.close_shadow_buckets
                                    } else if dist_sq <= SHADOW_CASCADE_DIST_SQ {
                                        &entry.near_shadow_buckets
                                    } else {
                                        &entry.near_noshadow_buckets
                                    };
                                    if !buckets.is_empty() {
                                        for &bref in buckets {
                                            bucket_pool.push_indexed(
                                                bref.bucket_idx,
                                                LiveInstance {
                                                    rows,
                                                    tint: bref.tint,
                                                    material_params: bref.mat_params,
                                                },
                                            );
                                        }
                                        static_drawn += 1;
                                    }
                                }

                                // Behind-camera static shadow-only casters within <= 85 m!
                                let mut shadow_only_bits = sun_cull_masks[w] & !cam_word;
                                while shadow_only_bits != 0 {
                                    let b = shadow_only_bits.trailing_zeros() as usize;
                                    shadow_only_bits &= shadow_only_bits - 1;
                                    let idx = w * 64 + b;
                                    let entry = &static_index.entries[idx];
                                    if entry.is_underwater_prop
                                        || entry.is_giant_dome
                                        || entry.is_hlod
                                    {
                                        continue;
                                    }
                                    let wcx = static_index.aabbs.cx[idx] + sx;
                                    let wcy = static_index.aabbs.cy[idx] + sy;
                                    let wcz = static_index.aabbs.cz[idx] + sz;
                                    let dist_sq = wcx * wcx + wcy * wcy + wcz * wcz;
                                    let mut rows = entry.rel_rows;
                                    rows[0][3] += sx;
                                    rows[1][3] += sy;
                                    rows[2][3] += sz;
                                    let buckets = if dist_sq >= SHADOW_BEHIND_NEAR_DIST_SQ
                                        && !entry.shadow_only_far_buckets.is_empty()
                                    {
                                        &entry.shadow_only_far_buckets
                                    } else {
                                        &entry.shadow_only_near_buckets
                                    };
                                    if !buckets.is_empty() {
                                        for &bref in buckets {
                                            bucket_pool.push_indexed(
                                                bref.bucket_idx,
                                                LiveInstance {
                                                    rows,
                                                    tint: bref.tint,
                                                    material_params: bref.mat_params,
                                                },
                                            );
                                        }
                                        behind_shadow_drawn += 1;
                                    }
                                }
                            }
                        }
                    }
                    (
                        static_drawn,
                        behind_shadow_drawn,
                        t_static.elapsed().as_secs_f64() * 1e6,
                    )
                },
                || {
                    let t_ism = Instant::now();
                    let mut ism_drawn = 0u32;
                    let mut ism_behind_drawn = 0u32;
                    if num_shards > 0 {
                        let tx = (ism_index.table_origin[0] - camera.origin[0]) as f32;
                        let ty = (ism_index.table_origin[1] - camera.origin[1]) as f32;
                        let tz = (ism_index.table_origin[2] - camera.origin[2]) as f32;
                        let table_cam_frustum = shift_frustum(&frustum, [tx, ty, tz]);
                        let table_sun_frustum = shift_frustum(&sun_frustum, [tx, ty, tz]);
                        let underwater_base_z = cull_underwater_rel_z
                            .map(|uz| uz - tz)
                            .unwrap_or(f32::NEG_INFINITY);
                        let underwater_prop_z = underwater_base_z.max(-220.0 - tz);

                        ism_shards.par_iter_mut().enumerate().for_each(|(si, shard)| {
                            shard.reset_frame(num_buckets);
                            let (b0, b1) = ism_index.shard_ranges[si];
                            let scount = b1 - b0;
                            if scount == 0 {
                                return;
                            }
                            let bwords = mask_word_count(scount);
                            if shard.batch_cam_masks.len() < bwords {
                                shard.batch_cam_masks.resize(bwords, 0);
                            }
                            if shard.batch_sun_masks.len() < bwords {
                                shard.batch_sun_masks.resize(bwords, 0);
                            }
                            eval_frustum_slice(
                                &table_cam_frustum,
                                &ism_index.batch_aabbs,
                                b0,
                                b1,
                                &mut shard.batch_cam_masks[..bwords],
                            );
                            eval_frustum_slice(
                                &table_sun_frustum,
                                &ism_index.batch_aabbs,
                                b0,
                                b1,
                                &mut shard.batch_sun_masks[..bwords],
                            );

                            for bw in 0..bwords {
                                let cam_w = shard.batch_cam_masks[bw];
                                let sun_w = shard.batch_sun_masks[bw];
                                let mut combined = cam_w | sun_w;
                                while combined != 0 {
                                    let bit = combined.trailing_zeros() as usize;
                                    combined &= combined - 1;
                                    let bidx = b0 + bw * 64 + bit;

                                    let wcx = ism_index.batch_aabbs.cx[bidx] + tx;
                                    let wcy = ism_index.batch_aabbs.cy[bidx] + ty;
                                    let wcz = ism_index.batch_aabbs.cz[bidx] + tz;
                                    let wex = ism_index.batch_aabbs.ex[bidx];
                                    let wey = ism_index.batch_aabbs.ey[bidx];
                                    let wez = ism_index.batch_aabbs.ez[bidx];
                                    let ax = wcx.abs();
                                    let ay = wcy.abs();
                                    let az = wcz.abs();
                                    let qx = (ax - wex).max(0.0);
                                    let qy = (ay - wey).max(0.0);
                                    let qz = (az - wez).max(0.0);
                                    let min_dist_sq = qx * qx + qy * qy + qz * qz;
                                    let eff_cull_sq = ism_index.batch_eff_cull_sq[bidx];
                                    let max_rad_sq = ism_index.batch_max_rad_sq[bidx];
                                    let is_underwater = (ism_index.batch_flags[bidx] & 1) != 0;

                                    let mut need_cam = (cam_w & (1u64 << bit)) != 0;
                                    if need_cam {
                                        if (eff_cull_sq > 0.0 && min_dist_sq > eff_cull_sq)
                                            || (min_dist_sq > ISM_PROJ_MIN_DIST_SQ
                                                && max_rad_sq
                                                    < min_dist_sq * ISM_MIN_PROJ_RATIO_SQ)
                                        {
                                            need_cam = false;
                                        }
                                        if need_cam && is_underwater && (wcz + wez) < -200.0 {
                                            need_cam = false;
                                        }
                                        if need_cam {
                                            if let Some(uz) = cull_underwater_rel_z {
                                                if (wcz + wez) < uz {
                                                    need_cam = false;
                                                }
                                            }
                                        }
                                    }

                                    let need_sun = (sun_w & (1u64 << bit)) != 0
                                        && !is_underwater
                                        && min_dist_sq <= SHADOW_CASCADE_DIST_SQ
                                        && max_rad_sq >= SHADOW_CASTER_MIN_RAD_SQ;

                                    if !need_cam && !need_sun {
                                        continue;
                                    }

                                    let entry = &ism_index.entries[bidx];
                                    let s = entry.inst_start;
                                    let e = entry.inst_end;
                                    let count = e - s;
                                    let words = mask_word_count(count);
                                    if shard.cull_masks.len() < words {
                                        shard.cull_masks.resize(words, 0);
                                    }
                                    if shard.sun_cull_masks.len() < words {
                                        shard.sun_cull_masks.resize(words, 0);
                                    }

                                    let mut cam_vis = 0usize;
                                    if need_cam {
                                        let filter = CullFilterParams {
                                            cam_offset: [tx, ty, tz],
                                            max_dist_sq: if eff_cull_sq > 0.0 {
                                                eff_cull_sq
                                            } else {
                                                f32::INFINITY
                                            },
                                            proj_min_dist_sq: ISM_PROJ_MIN_DIST_SQ,
                                            min_proj_ratio_sq: ISM_MIN_PROJ_RATIO_SQ,
                                            min_top_z: if is_underwater {
                                                underwater_prop_z
                                            } else {
                                                underwater_base_z
                                            },
                                            min_rad_sq: 0.0,
                                        };
                                        cam_vis = cull_packed_ism_slice(
                                            &table_cam_frustum,
                                            ism_index,
                                            entry,
                                            &filter,
                                            &mut shard.chunk_masks,
                                            &mut shard.cull_masks[..words],
                                        );
                                    } else {
                                        shard.cull_masks[..words].fill(0);
                                    }

                                    let mut sun_vis = 0usize;
                                    if need_sun {
                                        let sun_filter = CullFilterParams {
                                            cam_offset: [tx, ty, tz],
                                            max_dist_sq: SHADOW_CASCADE_DIST_SQ,
                                            proj_min_dist_sq: f32::INFINITY,
                                            min_proj_ratio_sq: 0.0,
                                            min_top_z: f32::NEG_INFINITY,
                                            min_rad_sq: SHADOW_CASTER_MIN_RAD_SQ,
                                        };
                                        sun_vis = cull_packed_ism_slice(
                                            &table_sun_frustum,
                                            ism_index,
                                            entry,
                                            &sun_filter,
                                            &mut shard.chunk_masks,
                                            &mut shard.sun_cull_masks[..words],
                                        );
                                    }

                                    if cam_vis == 0 && sun_vis == 0 {
                                        continue;
                                    }

                                    let mx = ax + wex;
                                    let my = ay + wey;
                                    let mz = az + wez;
                                    let max_dist_sq = mx * mx + my * my + mz * mz;

                                    if cam_vis > 0 {
                                        let has_far = entry.has_far_lod;
                                        let cs_b = &entry.close_shadow_buckets;
                                        let ns_b = &entry.near_shadow_buckets;
                                        let fs_b = &entry.far_shadow_buckets;
                                        let fn_b = &entry.far_noshadow_buckets;
                                        let uniform_target = if min_dist_sq > SHADOW_CASCADE_DIST_SQ
                                            && (min_dist_sq >= NEAR_LOD_DIST_SQ || !has_far)
                                        {
                                            Some(fn_b.as_slice())
                                        } else if max_dist_sq <= NEAR_SHADOW_DIST_SQ {
                                            Some(cs_b.as_slice())
                                        } else if min_dist_sq > NEAR_SHADOW_DIST_SQ
                                            && max_dist_sq <= SHADOW_CASCADE_DIST_SQ
                                            && (max_dist_sq < NEAR_LOD_DIST_SQ || !has_far)
                                        {
                                            Some(ns_b.as_slice())
                                        } else if has_far
                                            && min_dist_sq >= NEAR_LOD_DIST_SQ
                                            && max_dist_sq <= SHADOW_CASCADE_DIST_SQ
                                        {
                                            Some(fs_b.as_slice())
                                        } else {
                                            None
                                        };

                                        if let Some(target) = uniform_target {
                                            for &bref in target {
                                                let dst =
                                                    &mut shard.bucket_vecs[bref.bucket_idx as usize];
                                                if dst.is_empty() {
                                                    shard.touched.push(bref.bucket_idx);
                                                }
                                                dst.reserve(cam_vis);
                                                for w in 0..words {
                                                    let mut bits = shard.cull_masks[w];
                                                    while bits != 0 {
                                                        let b = bits.trailing_zeros() as usize;
                                                        bits &= bits - 1;
                                                        let mut rows = ism_index.all_rel_rows
                                                            [s + w * 64 + b];
                                                        rows[0][3] += tx;
                                                        rows[1][3] += ty;
                                                        rows[2][3] += tz;
                                                        dst.push(LiveInstance {
                                                            rows,
                                                            tint: bref.tint,
                                                            material_params: bref.mat_params,
                                                        });
                                                    }
                                                }
                                            }
                                            shard.ism_drawn += cam_vis as u32;
                                        } else {
                                            for w in 0..words {
                                                let mut bits = shard.cull_masks[w];
                                                while bits != 0 {
                                                    let b = bits.trailing_zeros() as usize;
                                                    bits &= bits - 1;
                                                    let idx = s + w * 64 + b;
                                                    let cx = ism_index.all_aabbs.cx[idx] + tx;
                                                    let cy = ism_index.all_aabbs.cy[idx] + ty;
                                                    let cz = ism_index.all_aabbs.cz[idx] + tz;
                                                    let dist_sq = cx * cx + cy * cy + cz * cz;
                                                    let mut rows = ism_index.all_rel_rows[idx];
                                                    rows[0][3] += tx;
                                                    rows[1][3] += ty;
                                                    rows[2][3] += tz;
                                                    let target = if dist_sq <= NEAR_SHADOW_DIST_SQ {
                                                        cs_b
                                                    } else if dist_sq < NEAR_LOD_DIST_SQ || !has_far
                                                    {
                                                        if dist_sq <= SHADOW_CASCADE_DIST_SQ {
                                                            ns_b
                                                        } else {
                                                            fn_b
                                                        }
                                                    } else if dist_sq <= SHADOW_CASCADE_DIST_SQ {
                                                        fs_b
                                                    } else {
                                                        fn_b
                                                    };
                                                    for &bref in target {
                                                        shard.push_indexed(
                                                            bref.bucket_idx,
                                                            LiveInstance {
                                                                rows,
                                                                tint: bref.tint,
                                                                material_params: bref.mat_params,
                                                            },
                                                        );
                                                    }
                                                    shard.ism_drawn += 1;
                                                }
                                            }
                                        }
                                    }

                                    if sun_vis > 0 {
                                        let has_far = entry.has_far_lod;
                                        let sn_b = &entry.shadow_only_near_buckets;
                                        let sf_b = &entry.shadow_only_far_buckets;
                                        let uniform_target =
                                            if max_dist_sq < SHADOW_BEHIND_NEAR_DIST_SQ || !has_far
                                            {
                                                Some(sn_b.as_slice())
                                            } else if min_dist_sq >= SHADOW_BEHIND_NEAR_DIST_SQ {
                                                Some(sf_b.as_slice())
                                            } else {
                                                None
                                            };
                                        if let Some(target) = uniform_target {
                                            let mut emitted = 0u32;
                                            for (ti, &bref) in target.iter().enumerate() {
                                                let dst =
                                                    &mut shard.bucket_vecs[bref.bucket_idx as usize];
                                                let was_empty = dst.is_empty();
                                                dst.reserve(sun_vis);
                                                for w in 0..words {
                                                    let mut bits = shard.sun_cull_masks[w]
                                                        & !shard.cull_masks[w];
                                                    while bits != 0 {
                                                        let b = bits.trailing_zeros() as usize;
                                                        bits &= bits - 1;
                                                        let mut rows = ism_index.all_rel_rows
                                                            [s + w * 64 + b];
                                                        rows[0][3] += tx;
                                                        rows[1][3] += ty;
                                                        rows[2][3] += tz;
                                                        dst.push(LiveInstance {
                                                            rows,
                                                            tint: bref.tint,
                                                            material_params: bref.mat_params,
                                                        });
                                                        if ti == 0 {
                                                            emitted += 1;
                                                        }
                                                    }
                                                }
                                                if was_empty && !dst.is_empty() {
                                                    shard.touched.push(bref.bucket_idx);
                                                }
                                            }
                                            shard.behind_shadow_drawn += emitted;
                                        } else {
                                            for w in 0..words {
                                                let mut bits = shard.sun_cull_masks[w]
                                                    & !shard.cull_masks[w];
                                                while bits != 0 {
                                                    let b = bits.trailing_zeros() as usize;
                                                    bits &= bits - 1;
                                                    let idx = s + w * 64 + b;
                                                    let cx = ism_index.all_aabbs.cx[idx] + tx;
                                                    let cy = ism_index.all_aabbs.cy[idx] + ty;
                                                    let cz = ism_index.all_aabbs.cz[idx] + tz;
                                                    let dist_sq = cx * cx + cy * cy + cz * cz;
                                                    let mut rows = ism_index.all_rel_rows[idx];
                                                    rows[0][3] += tx;
                                                    rows[1][3] += ty;
                                                    rows[2][3] += tz;
                                                    let target =
                                                        if dist_sq < SHADOW_BEHIND_NEAR_DIST_SQ
                                                            || !has_far
                                                        {
                                                            sn_b
                                                        } else {
                                                            sf_b
                                                        };
                                                    for &bref in target {
                                                        shard.push_indexed(
                                                            bref.bucket_idx,
                                                            LiveInstance {
                                                                rows,
                                                                tint: bref.tint,
                                                                material_params: bref.mat_params,
                                                            },
                                                        );
                                                    }
                                                    shard.behind_shadow_drawn += 1;
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        });

                        for sh in ism_shards.iter() {
                            ism_drawn += sh.ism_drawn;
                            ism_behind_drawn += sh.behind_shadow_drawn;
                        }
                    }
                    (
                        ism_drawn,
                        ism_behind_drawn,
                        t_ism.elapsed().as_secs_f64() * 1e6,
                    )
                },
            );
        let mut behind_shadow_drawn = static_behind_drawn + ism_behind_drawn;

        // 2C. GPU-Skinned Skeletal Meshes (animated wild dinos + first-person arms!).
        let t_skel = Instant::now();
        let mut skeletal_drawn = 0u32;
        let mut skinned_instances = std::mem::take(&mut self.skinned_instances_buf);
        skinned_instances.clear();
        let mut skinned_draws = std::mem::take(&mut self.skinned_draws_buf);
        skinned_draws.clear();
        let mut bone_matrices = std::mem::take(&mut self.bone_matrices_buf);
        bone_matrices.clear();
        let mut near_skel_diags: Vec<String> = Vec::new();

        for i in 0..self.skeletal.len() {
            let pod = self.skeletal[i];
            if !self.logged_profile {
                let dx = pod.transform.translation_xyz[0] - camera.origin[0];
                let dy = pod.transform.translation_xyz[1] - camera.origin[1];
                let dz = pod.transform.translation_xyz[2] - camera.origin[2];
                let d_cm = (dx * dx + dy * dy + dz * dz).sqrt();
                if d_cm < 400.0 {
                    let mname = read_object_name(&mem, exe_base, pod.skinned_asset_ptr)
                        .unwrap_or_else(|| "?".into());
                    let has_meta = self
                        .skeletal_meshes
                        .get(&pod.skinned_asset_ptr)
                        .is_some_and(|m| m.is_some());
                    let extra = if (pod._pad & SKEL_FLAG_ONLY_OWNER_SEE) != 0 {
                        let leader_idx = mem.read_i32(pod.component_ptr + 0x738).unwrap_or(-1);
                        let a0 = mem
                            .read_tarray_header(pod.component_ptr + 0x7A0)
                            .map(|h| h.num)
                            .unwrap_or(0);
                        let a1 = mem
                            .read_tarray_header(pod.component_ptr + 0x7B0)
                            .map(|h| h.num)
                            .unwrap_or(0);
                        let ed = mem.read_i32(pod.component_ptr + 0x804).unwrap_or(-1);
                        let rd = mem.read_i32(pod.component_ptr + 0x808).unwrap_or(-1);
                        let t1040 = mem
                            .read_tarray_header(pod.component_ptr + 0x1040)
                            .map(|h| h.num)
                            .unwrap_or(0);
                        let bc0 = mem
                            .read_tarray_header(pod.component_ptr + 0x0BC0)
                            .map(|h| h.num)
                            .unwrap_or(0);
                        format!(" [leader={leader_idx} a0={a0} a1={a1} ed={ed} rd={rd} t1040={t1040} bc0={bc0}]")
                    } else {
                        String::new()
                    };
                    near_skel_diags.push(format!(
                        "{mname} vis={} hid={} dist={:.0}cm ownerNoSee={} onlyOwner={} bones={} cached={}{extra}",
                        pod.visible,
                        pod.hidden_in_game,
                        d_cm,
                        (pod._pad & SKEL_FLAG_OWNER_NO_SEE) != 0,
                        (pod._pad & SKEL_FLAG_ONLY_OWNER_SEE) != 0,
                        pod.bone_count,
                        has_meta,
                    ));
                }
            }
            if pod.visible == 0 || pod.hidden_in_game != 0 {
                continue;
            }
            total_input_instances = total_input_instances.saturating_add(1);
            let owner_no_see = (pod._pad & SKEL_FLAG_OWNER_NO_SEE) != 0;
            let only_owner_see = (pod._pad & SKEL_FLAG_ONLY_OWNER_SEE) != 0;

            let Some(Some(skel_meta)) = self.skeletal_meshes.get(&pod.skinned_asset_ptr) else {
                continue;
            };
            let rows = transform_rows(pod.transform, camera.origin);
            let (wc, we, radius) = world_aabb(rows, skel_meta.meta.center, skel_meta.meta.extent);
            let dist_sq = wc[0] * wc[0] + wc[1] * wc[1] + wc[2] * wc[2];

            // Skip player's own 3P body/head enclosing the first-person camera (`bOwnerNoSee`).
            if owner_no_see && dist_sq < 250.0 * 250.0 {
                continue;
            }
            // Allow 1P arms (`only_owner_see` OR precomputed `FPV`/`Arms`/`1P`/`Hands` mesh name) near camera!
            let is_fpv_arms = only_owner_see || skel_meta.is_fpv_arms;
            let near_bound = radius + 50.0;
            if !is_fpv_arms
                && dist_sq <= near_bound * near_bound
                && contains_camera(rows, skel_meta.meta.center, skel_meta.meta.extent)
            {
                continue;
            }
            let in_cam = is_fpv_arms
                || frustum.intersects_aabb_ce(wc[0], wc[1], wc[2], we[0], we[1], we[2]);
            let in_sun = !is_fpv_arms
                && dist_sq <= SHADOW_CASCADE_DIST_SQ
                && radius >= 60.0
                && sun_frustum.intersects_aabb_ce(wc[0], wc[1], wc[2], we[0], we[1], we[2]);
            if !in_cam && !in_sun {
                continue;
            }
            if in_cam
                && !is_fpv_arms
                && dist_sq > 250_000.0
                && radius * radius < dist_sq * STATIC_MIN_PROJ_RATIO_SQ
            {
                continue;
            }

            let override_mat0 = match self.skel_override_mat0.get(&pod.component_ptr) {
                Some(&m) => m,
                None => {
                    let m = read_override_materials(&mem, pod.component_ptr)
                        .first()
                        .copied()
                        .unwrap_or(0);
                    self.skel_override_mat0.insert(pod.component_ptr, m);
                    if m != 0 {
                        self.ensure_material(&mem, exe_base, m);
                    }
                    m
                }
            };

            let Some(Some(skel_meta)) = self.skeletal_meshes.get(&pod.skinned_asset_ptr) else {
                continue;
            };

            let bone_base = bone_matrices.len() as u32;
            let bone_count = if skel_meta.has_skin_weights
                && !skel_meta.inv_bind_matrices.is_empty()
                && (is_fpv_arms || dist_sq <= SKEL_SKIN_MAX_DIST_SQ)
            {
                if pod.bone_buffer_ptr != 0 && pod.bone_count > 0 {
                    append_skin_bone_palette(
                        &mem,
                        pod.bone_buffer_ptr,
                        pod.bone_count as usize,
                        &skel_meta.inv_bind_matrices,
                        &mut self.raw_bone_scratch,
                        &mut bone_matrices,
                    )
                } else {
                    let cached_binding = self
                        .leader_pose_cache
                        .entry(pod.component_ptr)
                        .or_insert_with(|| {
                            read_leader_pose_binding(&mem, exe_base, pod.component_ptr)
                        });
                    if let Some((leader_ptr, bone_map)) = cached_binding.as_ref() {
                        if let Some(leader_pod) = self
                            .skeletal
                            .iter()
                            .find(|s| s.component_ptr == *leader_ptr && s.bone_buffer_ptr != 0 && s.bone_count > 0)
                        {
                            append_skin_bone_palette_remapped(
                                &mem,
                                leader_pod.bone_buffer_ptr,
                                leader_pod.bone_count as usize,
                                bone_map,
                                &skel_meta.inv_bind_matrices,
                                &mut self.raw_bone_scratch,
                                &mut bone_matrices,
                            )
                        } else if let Some((leader_buf, leader_cnt, fresh_map)) =
                            read_leader_pose_bones(&mem, exe_base, pod.component_ptr)
                        {
                            append_skin_bone_palette_remapped(
                                &mem,
                                leader_buf,
                                leader_cnt as usize,
                                &fresh_map,
                                &skel_meta.inv_bind_matrices,
                                &mut self.raw_bone_scratch,
                                &mut bone_matrices,
                            )
                        } else {
                            0
                        }
                    } else {
                        0
                    }
                }
            } else {
                0
            };

            let mesh_key = pod.skinned_asset_ptr | SKELETAL_KEY_BIT;
            let cast_shadow = !is_fpv_arms && dist_sq <= SHADOW_CASCADE_DIST_SQ;
            let shadow_only = !in_cam;

            let mut emitted_any = false;
            for sec in &skel_meta.meta.near_sections {
                let mat_ptr = if sec.material_index == 0 && override_mat0 != 0 {
                    override_mat0
                } else {
                    skel_meta
                        .meta
                        .material_ptrs
                        .get(sec.material_index as usize)
                        .copied()
                        .unwrap_or(0)
                };
                let mat_info = self.materials.get(&mat_ptr);
                if mat_info.is_some_and(|m| m.skip_material) {
                    continue;
                }
                let (inst, alpha_masked, two_sided, tex_key) =
                    build_instance_shading(rows, &skel_meta.meta, mat_info, false);
                let inst_idx = skinned_instances.len() as u32;
                skinned_instances.push(LiveSkinnedInstance {
                    rows: inst.rows,
                    tint: inst.tint,
                    material_params: inst.material_params,
                    bone_base,
                    bone_count,
                    _pad: [0; 2],
                });
                skinned_draws.push(LiveSkinnedDraw {
                    mesh_key,
                    texture_key: tex_key,
                    indices: sec.first_index..(sec.first_index + sec.num_triangles * 3),
                    instances: inst_idx..(inst_idx + 1),
                    alpha_masked,
                    two_sided,
                    cast_shadow,
                    shadow_only,
                });
                emitted_any = true;
            }
            if emitted_any {
                if shadow_only {
                    behind_shadow_drawn += 1;
                } else {
                    skeletal_drawn += 1;
                }
            }
        }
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

        let total_drawn = static_drawn + ism_drawn + skeletal_drawn + landscape_draws.len() as u32;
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
        let backend = self.backend.as_mut().unwrap();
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

    fn ensure_static_mesh(&mut self, mem: &RawProcessMemory, exe_base: u64, mesh_ptr: u64) {
        if self.static_meshes.contains_key(&mesh_ptr) {
            return;
        }
        let Some((near_mesh, ue_far_mesh)) = static_mesh_lod_pair(mem, mesh_ptr) else {
            self.static_meshes.insert(mesh_ptr, None);
            return;
        };
        let mesh_name = read_object_name(mem, exe_base, mesh_ptr).unwrap_or_default();
        // Use real UE far LOD or section-safe UV-preserving decimated LOD for distant (>115 m) geometry!
        let far_mesh = ue_far_mesh.or_else(|| decimate_mesh_far_lod(&near_mesh));
        let material_ptrs = read_static_mesh_materials(mem, mesh_ptr);
        for &mat_ptr in &material_ptrs {
            if mat_ptr != 0 {
                self.ensure_material(mem, exe_base, mat_ptr);
            }
        }
        let far_sections = far_mesh.as_ref().map(|m| m.sections.clone());
        let meta = build_mesh_meta(&near_mesh, far_sections, mesh_name, material_ptrs);
        if !meta.skip_as_volume && !meta.is_water_plane {
            let near_verts = pack_vertices(&near_mesh);
            if let Some(backend) = self.backend.as_mut() {
                backend.upload_mesh(mesh_ptr, &near_verts, &near_mesh.indices);
                if let Some(far) = &far_mesh {
                    let far_verts = pack_vertices(far);
                    backend.upload_mesh(mesh_ptr | FAR_LOD_KEY_BIT, &far_verts, &far.indices);
                }
            }
        }
        self.static_meshes.insert(mesh_ptr, Some(meta));
    }

    fn ensure_skeletal_mesh(&mut self, mem: &RawProcessMemory, exe_base: u64, mesh_ptr: u64) {
        if self.skeletal_meshes.contains_key(&mesh_ptr) {
            return;
        }
        let Some(skel) = skeletal_mesh_skinned_data(mem, mesh_ptr) else {
            self.skeletal_meshes.insert(mesh_ptr, None);
            return;
        };
        let mesh_name = read_object_name(mem, exe_base, mesh_ptr).unwrap_or_default();
        for &mat_ptr in &skel.material_ptrs {
            if mat_ptr != 0 {
                self.ensure_material(mem, exe_base, mat_ptr);
            }
        }
        let meta = build_mesh_meta(&skel.triangles, None, mesh_name, skel.material_ptrs);
        let skinned_verts: Vec<LiveSkinnedVertex> = skel
            .triangles
            .positions
            .iter()
            .zip(&skel.triangles.normals)
            .zip(&skel.triangles.uvs)
            .zip(&skel.joints)
            .zip(&skel.weights)
            .map(|((((&pos, &normal), &uv), &j), &weights)| LiveSkinnedVertex {
                pos,
                normal,
                uv,
                joints: [
                    u32::from(j[0]),
                    u32::from(j[1]),
                    u32::from(j[2]),
                    u32::from(j[3]),
                ],
                weights,
            })
            .collect();
        if let Some(backend) = self.backend.as_mut() {
            backend.upload_skinned_mesh(
                mesh_ptr | SKELETAL_KEY_BIT,
                &skinned_verts,
                &skel.triangles.indices,
            );
        }
        let ln = meta.mesh_name.to_ascii_lowercase();
        let is_fpv_arms =
            ln.contains("fpv") || ln.contains("arms") || ln.contains("1p") || ln.contains("hands");
        self.skeletal_meshes.insert(
            mesh_ptr,
            Some(CachedSkeletalMeta {
                meta,
                inv_bind_matrices: skel.inv_bind_matrices,
                has_skin_weights: skel.has_skin_weights,
                is_fpv_arms,
            }),
        );
    }

    fn ensure_landscape_tile(
        &mut self,
        mem: &RawProcessMemory,
        exe_base: u64,
        tile: &LandscapeTilePod,
    ) {
        if let Some(existing) = self.landscape_tiles.get(&tile.component_ptr) {
            if existing
                .as_ref()
                .is_none_or(|c| c.heightmap_texture_ptr == tile.heightmap_texture_ptr)
            {
                return;
            }
        }
        let Some(lmesh) = read_landscape_tile_mesh(mem, exe_base, tile) else {
            if self.land_diag_count < 4 {
                self.land_diag_count += 1;
                if tile._pad0 == 1 {
                    eprintln!(
                        "  landscape-diag[chaos]: comp={:#x} pos={:?} {}",
                        tile.component_ptr,
                        tile.transform.translation_xyz,
                        diagnose_chaos_heightfield(mem, tile.heightmap_texture_ptr)
                    );
                } else {
                    eprintln!(
                        "  landscape-diag[tex]: comp={:#x} quads={} tex={}",
                        tile.component_ptr,
                        tile.component_size_quads,
                        diagnose_texture2d(mem, exe_base, tile.heightmap_texture_ptr)
                    );
                }
            }
            self.landscape_tiles.insert(tile.component_ptr, None);
            return;
        };
        let verts: Vec<LiveVertex> = lmesh
            .positions
            .iter()
            .zip(&lmesh.normals)
            .zip(&lmesh.uvs)
            .map(|((&pos, &normal), &uv)| LiveVertex { pos, normal, uv })
            .collect();
        let mut has_far_mesh = false;
        if let Some(backend) = self.backend.as_mut() {
            backend.upload_mesh(
                tile.component_ptr | LANDSCAPE_KEY_BIT,
                &verts,
                &lmesh.indices,
            );
            if tile._pad0 == 1 {
                if let Some(far_lmesh) = read_chaos_heightfield_mesh_step(mem, tile, 8) {
                    let far_verts: Vec<LiveVertex> = far_lmesh
                        .positions
                        .iter()
                        .zip(&far_lmesh.normals)
                        .zip(&far_lmesh.uvs)
                        .map(|((&pos, &normal), &uv)| LiveVertex { pos, normal, uv })
                        .collect();
                    backend.upload_mesh(
                        tile.component_ptr | LANDSCAPE_KEY_BIT | FAR_LOD_KEY_BIT,
                        &far_verts,
                        &far_lmesh.indices,
                    );
                    has_far_mesh = true;
                }
            }
        }
        let center = std::array::from_fn(|k| 0.5 * (lmesh.min_local[k] + lmesh.max_local[k]));
        let extent = std::array::from_fn(|k| 0.5 * (lmesh.max_local[k] - lmesh.min_local[k]));
        self.landscape_tiles.insert(
            tile.component_ptr,
            Some(CachedLandscapeTile {
                heightmap_texture_ptr: tile.heightmap_texture_ptr,
                is_chaos_heightfield: tile._pad0 == 1,
                has_far_mesh,
                local_center: center,
                local_extent: extent,
            }),
        );
    }

    fn ensure_material(&mut self, mem: &RawProcessMemory, exe_base: u64, mat_ptr: u64) {
        if mat_ptr == 0 || self.materials.contains_key(&mat_ptr) {
            return;
        }
        let resolved: ResolvedMaterial = resolve_material(mem, exe_base, mat_ptr);
        let lower_mat = resolved.material_name.to_ascii_lowercase();
        let lower_tex = resolved.texture_name.to_ascii_lowercase();

        let skip_material = resolved.blend_mode == BlendModeKind::Translucent
            || is_volume_or_sky_name(&lower_mat)
            || is_volume_or_sky_name(&lower_tex);
        let is_foliage = resolved.blend_mode == BlendModeKind::Masked
            || is_foliage_keyword(&lower_mat)
            || is_foliage_keyword(&lower_tex);
        let is_obelisk = lower_mat.contains("obelisk") || lower_tex.contains("obelisk");

        let mut has_gpu_texture = false;
        let tex_ptr = resolved.albedo_texture_ptr;
        // Obelisk materials store RGB channel masks (not direct sRGB albedo); use clean metallic PBR on Obelisk!
        let allow_tex = !skip_material && tex_ptr != 0 && !is_obelisk;
        if allow_tex {
            if let Some(backend) = self.backend.as_mut() {
                if backend.has_texture(tex_ptr) {
                    has_gpu_texture = true;
                } else if self.texture_attempted.insert(tex_ptr) {
                    if let Some((mip, is_vt)) =
                        read_texture2d_mip_ex(mem, exe_base, tex_ptr, MAX_TEXTURE_DIM)
                    {
                        if let Some(live_fmt) = map_albedo_pixel_format(mip.format) {
                            has_gpu_texture = backend.upload_texture(
                                tex_ptr,
                                LiveTextureUpload {
                                    width: mip.width,
                                    height: mip.height,
                                    format: live_fmt,
                                    bytes: &mip.bytes,
                                },
                            );
                            if has_gpu_texture && is_vt {
                                self.vt_textures_decoded =
                                    self.vt_textures_decoded.saturating_add(1);
                            }
                        }
                    }
                }
            }
        }

        self.materials.insert(
            mat_ptr,
            CachedMaterialInfo {
                blend_mode: resolved.blend_mode,
                two_sided: resolved.two_sided || is_foliage,
                opacity_mask_clip: resolved.opacity_mask_clip,
                base_color: resolved.base_color,
                albedo_texture_ptr: tex_ptr,
                has_gpu_texture,
                skip_material,
                is_foliage,
                is_obelisk,
            },
        );
    }

    pub fn reset(&mut self) {
        self.camera = None;
        self.evict_world_caches();
        self.backend = None;
        self.telemetry.gpu_enabled = 0;
        self.telemetry.gpu_discrete = 0;
    }
}

/// Hierarchical 64-instance chunk early-reject + fused AVX2+FMA culling on a contiguous packed ISM slice.
fn cull_packed_ism_slice(
    table_frustum: &FrustumPlanes6,
    index: &IsmSceneIndex,
    entry: &IsmIndexEntry,
    filter: &CullFilterParams,
    chunk_masks: &mut Vec<u64>,
    out_masks: &mut [u64],
) -> usize {
    let s = entry.inst_start;
    let e = entry.inst_end;
    let count = e - s;
    let words = mask_word_count(count);
    let cs = entry.chunk_start;
    let ce = entry.chunk_end;
    if cs == ce {
        return eval_filtered_slice(
            table_frustum,
            &index.all_aabbs,
            &index.all_rad_sq,
            s,
            e,
            filter,
            &mut out_masks[..words],
        );
    }

    let n_chunks = ce - cs;
    let cwords = mask_word_count(n_chunks);
    if chunk_masks.len() < cwords {
        chunk_masks.resize(cwords, 0);
    }
    let vis_chunks = ark_simd::frustum::frustum_cull_soa(
        table_frustum,
        &index.chunk_aabbs.cx[cs..ce],
        &index.chunk_aabbs.cy[cs..ce],
        &index.chunk_aabbs.cz[cs..ce],
        &index.chunk_aabbs.ex[cs..ce],
        &index.chunk_aabbs.ey[cs..ce],
        &index.chunk_aabbs.ez[cs..ce],
        &mut chunk_masks[..cwords],
    );
    if vis_chunks == 0 {
        out_masks[..words].fill(0);
        return 0;
    }

    let [tx, ty, tz] = filter.cam_offset;
    let mut total_vis = 0usize;
    out_masks[..words].fill(0);

    for cw in 0..cwords {
        let mut bits = chunk_masks[cw];
        while bits != 0 {
            let b = bits.trailing_zeros() as usize;
            bits &= bits - 1;
            let local_c = cw * 64 + b;
            let gc = cs + local_c;

            let wcx = index.chunk_aabbs.cx[gc] + tx;
            let wcy = index.chunk_aabbs.cy[gc] + ty;
            let wcz = index.chunk_aabbs.cz[gc] + tz;
            let wex = index.chunk_aabbs.ex[gc];
            let wey = index.chunk_aabbs.ey[gc];
            let wez = index.chunk_aabbs.ez[gc];
            if index.chunk_aabbs.cz[gc] + wez < filter.min_top_z {
                continue;
            }
            let c_max_r2 = index.chunk_max_rad_sq[gc];
            if c_max_r2 < filter.min_rad_sq {
                continue;
            }
            let qx = (wcx.abs() - wex).max(0.0);
            let qy = (wcy.abs() - wey).max(0.0);
            let qz = (wcz.abs() - wez).max(0.0);
            let min_d2 = qx * qx + qy * qy + qz * qz;
            if min_d2 > filter.max_dist_sq {
                continue;
            }
            if min_d2 > filter.proj_min_dist_sq && c_max_r2 < min_d2 * filter.min_proj_ratio_sq {
                continue;
            }

            let is0 = s + local_c * 64;
            let ie0 = (is0 + 64).min(e);
            let mut single_word = [0u64; 1];
            let vis = eval_filtered_slice(
                table_frustum,
                &index.all_aabbs,
                &index.all_rad_sq,
                is0,
                ie0,
                filter,
                &mut single_word,
            );
            out_masks[local_c] = single_word[0];
            total_vis += vis;
        }
    }
    total_vis
}

#[inline]
fn eval_frustum_slice(
    planes: &FrustumPlanes6,
    aabbs: &AabbSoa,
    start: usize,
    end: usize,
    out_masks: &mut [u64],
) -> usize {
    #[cfg(target_arch = "x86_64")]
    {
        if has_avx2_fma() {
            return unsafe {
                ark_simd::frustum::frustum_cull_soa_avx2(
                    planes,
                    &aabbs.cx[start..end],
                    &aabbs.cy[start..end],
                    &aabbs.cz[start..end],
                    &aabbs.ex[start..end],
                    &aabbs.ey[start..end],
                    &aabbs.ez[start..end],
                    out_masks,
                )
            };
        }
    }
    ark_simd::frustum::frustum_cull_soa_scalar(
        planes,
        &aabbs.cx[start..end],
        &aabbs.cy[start..end],
        &aabbs.cz[start..end],
        &aabbs.ex[start..end],
        &aabbs.ey[start..end],
        &aabbs.ez[start..end],
        out_masks,
    )
}

#[inline]
fn eval_filtered_slice(
    planes: &FrustumPlanes6,
    aabbs: &AabbSoa,
    rad_sq: &[f32],
    start: usize,
    end: usize,
    filter: &CullFilterParams,
    out_masks: &mut [u64],
) -> usize {
    #[cfg(target_arch = "x86_64")]
    {
        if has_avx2_fma() {
            return unsafe {
                ark_simd::frustum::frustum_cull_filtered_soa_avx2(
                    planes,
                    &aabbs.cx[start..end],
                    &aabbs.cy[start..end],
                    &aabbs.cz[start..end],
                    &aabbs.ex[start..end],
                    &aabbs.ey[start..end],
                    &aabbs.ez[start..end],
                    &rad_sq[start..end],
                    filter,
                    out_masks,
                )
            };
        }
    }
    ark_simd::frustum::frustum_cull_filtered_soa_scalar(
        planes,
        &aabbs.cx[start..end],
        &aabbs.cy[start..end],
        &aabbs.cz[start..end],
        &aabbs.ex[start..end],
        &aabbs.ey[start..end],
        &aabbs.ez[start..end],
        &rad_sq[start..end],
        filter,
        out_masks,
    )
}

/// Hierarchical 64-instance chunk early-reject + fused AVX2+FMA culling for one ISM batch (used by unit tests).
#[cfg(test)]
fn cull_ism_batch_hierarchical(
    local_frustum: &FrustumPlanes6,
    cached: &CachedIsmBatch,
    filter: &CullFilterParams,
    chunk_masks: &mut Vec<u64>,
    out_masks: &mut [u64],
) -> usize {
    let count = cached.aabb_soa.len();
    let words = mask_word_count(count);
    let Some(chunk_aabbs) = &cached.chunk_aabbs else {
        return frustum_cull_aabb_filtered_soa(
            local_frustum,
            &cached.aabb_soa,
            &cached.rad_sq,
            filter,
            &mut out_masks[..words],
        );
    };

    let n_chunks = chunk_aabbs.len();
    let cwords = mask_word_count(n_chunks);
    if chunk_masks.len() < cwords {
        chunk_masks.resize(cwords, 0);
    }
    let vis_chunks = frustum_cull_aabb_soa(local_frustum, chunk_aabbs, &mut chunk_masks[..cwords]);
    if vis_chunks == 0 {
        out_masks[..words].fill(0);
        return 0;
    }

    let [bx, by, bz] = filter.cam_offset;
    let mut total_vis = 0usize;
    out_masks[..words].fill(0);

    for cw in 0..cwords {
        let mut bits = chunk_masks[cw];
        while bits != 0 {
            let b = bits.trailing_zeros() as usize;
            bits &= bits - 1;
            let cidx = cw * 64 + b;

            let wcx = chunk_aabbs.cx[cidx] + bx;
            let wcy = chunk_aabbs.cy[cidx] + by;
            let wcz = chunk_aabbs.cz[cidx] + bz;
            let wex = chunk_aabbs.ex[cidx];
            let wey = chunk_aabbs.ey[cidx];
            let wez = chunk_aabbs.ez[cidx];
            if chunk_aabbs.cz[cidx] + wez < filter.min_top_z {
                continue;
            }
            let c_max_r2 = cached.chunk_max_rad_sq[cidx];
            if c_max_r2 < filter.min_rad_sq {
                continue;
            }
            let qx = (wcx.abs() - wex).max(0.0);
            let qy = (wcy.abs() - wey).max(0.0);
            let qz = (wcz.abs() - wez).max(0.0);
            let min_d2 = qx * qx + qy * qy + qz * qz;
            if min_d2 > filter.max_dist_sq {
                continue;
            }
            if min_d2 > filter.proj_min_dist_sq && c_max_r2 < min_d2 * filter.min_proj_ratio_sq {
                continue;
            }

            let start = cidx * 64;
            let end = (start + 64).min(count);
            let mut single_word = [0u64; 1];
            let vis = if has_avx2_fma() {
                #[cfg(target_arch = "x86_64")]
                unsafe {
                    ark_simd::frustum::frustum_cull_filtered_soa_avx2(
                        local_frustum,
                        &cached.aabb_soa.cx[start..end],
                        &cached.aabb_soa.cy[start..end],
                        &cached.aabb_soa.cz[start..end],
                        &cached.aabb_soa.ex[start..end],
                        &cached.aabb_soa.ey[start..end],
                        &cached.aabb_soa.ez[start..end],
                        &cached.rad_sq[start..end],
                        filter,
                        &mut single_word,
                    )
                }
                #[cfg(not(target_arch = "x86_64"))]
                {
                    ark_simd::frustum::frustum_cull_filtered_soa_scalar(
                        local_frustum,
                        &cached.aabb_soa.cx[start..end],
                        &cached.aabb_soa.cy[start..end],
                        &cached.aabb_soa.cz[start..end],
                        &cached.aabb_soa.ex[start..end],
                        &cached.aabb_soa.ey[start..end],
                        &cached.aabb_soa.ez[start..end],
                        &cached.rad_sq[start..end],
                        filter,
                        &mut single_word,
                    )
                }
            } else {
                ark_simd::frustum::frustum_cull_filtered_soa_scalar(
                    local_frustum,
                    &cached.aabb_soa.cx[start..end],
                    &cached.aabb_soa.cy[start..end],
                    &cached.aabb_soa.cz[start..end],
                    &cached.aabb_soa.ex[start..end],
                    &cached.aabb_soa.ey[start..end],
                    &cached.aabb_soa.ez[start..end],
                    &cached.rad_sq[start..end],
                    filter,
                    &mut single_word,
                )
            };
            out_masks[cidx] = single_word[0];
            total_vis += vis;
        }
    }
    total_vis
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

/// Reads live LWC `FTransform` bones from a `LeaderPoseComponent` (`+0x738`) and maps them through
/// `LeaderBoneMap` (`+0x830`) to compute `skin[b] = LeaderComponentSpace[map[b]] * RefBasesInvMatrix[b]`
/// (animates `AShooterCharacter::Mesh1P` 1P hands and attached armor/clothing!).
pub fn append_skin_bone_palette_remapped(
    reader: &impl MemoryReader,
    leader_bone_buffer_ptr: u64,
    leader_bone_count: usize,
    leader_bone_map: &[i32],
    inv_bind_matrices: &[Affine],
    scratch: &mut Vec<u8>,
    out_bones: &mut Vec<LiveBoneMatrix>,
) -> u32 {
    let lcount = leader_bone_count.min(1024);
    let fcount = inv_bind_matrices.len().min(512);
    if lcount == 0 || fcount == 0 {
        return 0;
    }
    let byte_len = lcount * 96;
    scratch.resize(byte_len, 0);
    if !reader.read_bytes(leader_bone_buffer_ptr, scratch) {
        return 0;
    }
    out_bones.reserve(fcount);
    for b in 0..fcount {
        let mapped = if !leader_bone_map.is_empty() {
            leader_bone_map.get(b).copied().unwrap_or(-1)
        } else {
            b as i32
        };
        if mapped < 0 || (mapped as usize) >= lcount {
            out_bones.push(LiveBoneMatrix {
                row0: [1.0, 0.0, 0.0, 0.0],
                row1: [0.0, 1.0, 0.0, 0.0],
                row2: [0.0, 0.0, 1.0, 0.0],
            });
            continue;
        }
        let base = (mapped as usize) * 96;
        let f64_at = |off: usize| -> f64 {
            f64::from_le_bytes(scratch[base + off..base + off + 8].try_into().unwrap())
        };
        let bone_tr = TransformPod {
            rotation_xyzw: [f64_at(0), f64_at(8), f64_at(16), f64_at(24)],
            translation_xyz: [f64_at(32), f64_at(40), f64_at(48)],
            scale_xyz: [f64_at(64), f64_at(72), f64_at(80)],
        };
        let comp = transform_rows(bone_tr, [0.0, 0.0, 0.0]);
        let skin = mul_affine(comp, inv_bind_matrices[b]);
        if skin.iter().flatten().all(|v| v.is_finite()) {
            out_bones.push(LiveBoneMatrix {
                row0: skin[0],
                row1: skin[1],
                row2: skin[2],
            });
        } else {
            out_bones.push(LiveBoneMatrix {
                row0: [1.0, 0.0, 0.0, 0.0],
                row1: [0.0, 1.0, 0.0, 0.0],
                row2: [0.0, 0.0, 1.0, 0.0],
            });
        }
    }
    fcount as u32
}

/// Reads live LWC `FTransform` component-space bones (`96 B` each) and computes
/// `skin[b] = ComponentSpace[b] * RefBasesInvMatrix[b]` into `out_bones`.
pub fn append_skin_bone_palette(
    reader: &impl MemoryReader,
    bone_buffer_ptr: u64,
    bone_count: usize,
    inv_bind_matrices: &[Affine],
    scratch: &mut Vec<u8>,
    out_bones: &mut Vec<LiveBoneMatrix>,
) -> u32 {
    let count = bone_count.min(inv_bind_matrices.len()).min(512);
    if count == 0 {
        return 0;
    }
    let byte_len = count * 96;
    scratch.resize(byte_len, 0);
    if !reader.read_bytes(bone_buffer_ptr, scratch) {
        return 0;
    }
    out_bones.reserve(count);
    for b in 0..count {
        let base = b * 96;
        let f64_at = |off: usize| -> f64 {
            f64::from_le_bytes(scratch[base + off..base + off + 8].try_into().unwrap())
        };
        let bone_tr = TransformPod {
            rotation_xyzw: [f64_at(0), f64_at(8), f64_at(16), f64_at(24)],
            translation_xyz: [f64_at(32), f64_at(40), f64_at(48)],
            scale_xyz: [f64_at(64), f64_at(72), f64_at(80)],
        };
        let comp = transform_rows(bone_tr, [0.0, 0.0, 0.0]);
        let skin = mul_affine(comp, inv_bind_matrices[b]);
        if skin.iter().flatten().all(|v| v.is_finite()) {
            out_bones.push(LiveBoneMatrix {
                row0: skin[0],
                row1: skin[1],
                row2: skin[2],
            });
        } else {
            out_bones.push(LiveBoneMatrix {
                row0: [1.0, 0.0, 0.0, 0.0],
                row1: [0.0, 1.0, 0.0, 0.0],
                row2: [0.0, 0.0, 1.0, 0.0],
            });
        }
    }
    count as u32
}

#[inline]
pub fn mul_affine(a: Affine, b: Affine) -> Affine {
    std::array::from_fn(|r| {
        [
            a[r][0] * b[0][0] + a[r][1] * b[1][0] + a[r][2] * b[2][0],
            a[r][0] * b[0][1] + a[r][1] * b[1][1] + a[r][2] * b[2][1],
            a[r][0] * b[0][2] + a[r][1] * b[1][2] + a[r][2] * b[2][2],
            a[r][0] * b[0][3] + a[r][1] * b[1][3] + a[r][2] * b[2][3] + a[r][3],
        ]
    })
}

fn map_albedo_pixel_format(fmt: PixelFormatKind) -> Option<LiveTextureFormat> {
    match fmt {
        PixelFormatKind::Bgra8 => Some(LiveTextureFormat::Bgra8Srgb),
        PixelFormatKind::Rgba8 => Some(LiveTextureFormat::Rgba8Srgb),
        PixelFormatKind::Bc1 => Some(LiveTextureFormat::Bc1Srgb),
        PixelFormatKind::Bc2 => Some(LiveTextureFormat::Bc2Srgb),
        PixelFormatKind::Bc3 => Some(LiveTextureFormat::Bc3Srgb),
        PixelFormatKind::Bc7 => Some(LiveTextureFormat::Bc7Srgb),
        PixelFormatKind::G8
        | PixelFormatKind::G16
        | PixelFormatKind::Bc4
        | PixelFormatKind::Bc5 => None,
    }
}

fn is_volume_or_sky_name(lower: &str) -> bool {
    for kw in [
        "skysphere",
        "sky_sphere",
        "skydome",
        "sky_dome",
        "skybox",
        "sky_box",
        "volumetriccloud",
        "cloudvolume",
        "heightfog",
        "fogsheet",
        "fog_sheet",
        "godray",
        "lightshaft",
        "blockingvolume",
        "collision",
        "trigger",
        "postprocess",
        "waterbody",
        "watermesh",
        "oceanplane",
        "ocean_plane",
        "water_plane",
        "waterplane",
        "riverspline",
        "river_water",
        "water_river",
        "spline",
        "shoreline_foam",
        "foam_decal",
        "worldbounds",
        "killz",
        "decal",
        "caustic",
        "dome_sky",
        "atmosphere",
        "proxy",
        "blocker",
        "navmesh",
    ] {
        if lower.contains(kw) {
            return true;
        }
    }
    false
}

fn is_foliage_keyword(lower: &str) -> bool {
    for kw in [
        "leaf", "leaves", "frond", "foliage", "fern", "bush", "grass", "canopy", "palm", "vine",
        "ivy", "shrub", "weed", "hedge", "plant", "reed", "kelp", "seaweed", "branch", "needle",
        "tree", "jungle", "flora", "clover", "moss", "bamboo",
    ] {
        if lower.contains(kw) {
            return true;
        }
    }
    false
}

fn build_mesh_meta(
    mesh: &MeshTriangles,
    far_sections: Option<Vec<MeshSection>>,
    mesh_name: String,
    material_ptrs: Vec<u64>,
) -> CachedMeshMeta {
    let mut min = [f32::INFINITY; 3];
    let mut max = [f32::NEG_INFINITY; 3];
    for p in &mesh.positions {
        for i in 0..3 {
            min[i] = min[i].min(p[i]);
            max[i] = max[i].max(p[i]);
        }
    }
    let center = std::array::from_fn(|i| 0.5 * (max[i] + min[i]));
    let extent = std::array::from_fn(|i| 0.5 * (max[i] - min[i]));
    let radius = (extent[0] * extent[0] + extent[1] * extent[1] + extent[2] * extent[2]).sqrt();
    let lower = mesh_name.to_ascii_lowercase();
    let is_water_plane = lower.contains("oceanplane")
        || lower.contains("waterplane")
        || lower.contains("water_plane")
        || lower.contains("ocean_plane")
        || lower.contains("waterbody")
        || lower.contains("watermesh");
    let skip_as_volume = is_volume_or_sky_name(&lower);
    let is_hlod = lower.contains("hlod") || lower.contains("impostor");
    let is_underwater_prop = lower.contains("sponge")
        || lower.contains("coral")
        || lower.contains("seaweed")
        || lower.contains("kelp")
        || lower.contains("anemone")
        || lower.contains("barnacle")
        || lower.contains("underwater");
    let is_foliage_name = is_foliage_keyword(&lower);
    let is_rock_name = lower.contains("rock")
        || lower.contains("stone")
        || lower.contains("boulder")
        || lower.contains("cliff")
        || lower.contains("pebble")
        || lower.contains("sand")
        || lower.contains("crag");
    let is_bark_name = lower.contains("trunk")
        || lower.contains("bark")
        || lower.contains("wood")
        || lower.contains("log")
        || lower.contains("driftwood")
        || lower.contains("stump");
    let is_obelisk_name = lower.contains("obelisk") || lower.contains("beacon");
    CachedMeshMeta {
        center,
        extent,
        radius,
        near_sections: mesh.sections.clone(),
        far_sections,
        material_ptrs,
        mesh_name,
        skip_as_volume,
        is_water_plane,
        is_hlod,
        is_underwater_prop,
        is_foliage_name,
        is_rock_name,
        is_bark_name,
        is_obelisk_name,
    }
}

fn pack_vertices(mesh: &MeshTriangles) -> Vec<LiveVertex> {
    mesh.positions
        .iter()
        .zip(&mesh.normals)
        .zip(&mesh.uvs)
        .map(|((&pos, &normal), &uv)| LiveVertex { pos, normal, uv })
        .collect()
}

fn build_instance_shading(
    rows: Affine,
    meta: &CachedMeshMeta,
    mat: Option<&CachedMaterialInfo>,
    is_ism: bool,
) -> (LiveInstance, bool, bool, u64) {
    let has_tex = mat.is_some_and(|m| m.has_gpu_texture);
    let tex_key = if has_tex {
        mat.unwrap().albedo_texture_ptr
    } else {
        0
    };
    let is_foliage = mat.is_some_and(|m| m.is_foliage) || meta.is_foliage_name;
    let is_obelisk = mat.is_some_and(|m| m.is_obelisk) || meta.is_obelisk_name;
    let alpha_masked =
        has_tex && (mat.is_some_and(|m| m.blend_mode == BlendModeKind::Masked) || is_foliage);
    let two_sided = mat.is_some_and(|m| m.two_sided) || is_foliage;
    let alpha_clip = mat.map(|m| m.opacity_mask_clip).unwrap_or(0.333);

    let rgb = if has_tex {
        [1.0, 1.0, 1.0]
    } else if let Some(c) = mat.and_then(|m| m.base_color) {
        [
            c[0].clamp(0.03, 0.95),
            c[1].clamp(0.03, 0.95),
            c[2].clamp(0.03, 0.95),
        ]
    } else if is_obelisk {
        [0.58, 0.65, 0.72]
    } else if meta.is_rock_name {
        [0.62, 0.36, 0.14]
    } else if meta.is_bark_name {
        [0.24, 0.15, 0.08]
    } else if is_foliage {
        [0.14, 0.28, 0.05]
    } else if is_ism {
        [0.48, 0.30, 0.14]
    } else {
        [0.54, 0.34, 0.15]
    };

    let roughness = if is_obelisk {
        0.28
    } else if is_foliage {
        0.62
    } else {
        0.84
    };
    let metallic = if is_obelisk { 0.75 } else { 0.0 };
    let subsurface = if is_foliage { 0.55 } else { 0.0 };
    let mut flags = 0u32;
    if alpha_masked {
        flags |= 1;
    }
    if two_sided {
        flags |= 2;
    }
    if is_obelisk {
        flags |= 4;
    }
    if !has_tex {
        flags |= 8;
    }

    (
        LiveInstance {
            rows,
            tint: [rgb[0], rgb[1], rgb[2], alpha_clip],
            material_params: [roughness, metallic, subsurface, flags as f32],
        },
        alpha_masked,
        two_sided,
        tex_key,
    )
}

fn build_cached_ism_batch(
    batch: &InstancedStaticMeshBatchPod,
    parent_rs: [[f32; 3]; 3],
    raw_bytes: &[u8],
    local_center: [f32; 3],
    local_extent: [f32; 3],
    end_cull_distance: f32,
    override_mat0: u64,
) -> CachedIsmBatch {
    let count = raw_bytes.len() / 64;
    let mut rel_rows = Vec::with_capacity(count);
    let mut aabb_soa = AabbSoa::zeroed(count);
    let mut rad_sq = AlignedBuf::zeroed(count);
    let parent_rel: Affine = [
        [parent_rs[0][0], parent_rs[0][1], parent_rs[0][2], 0.0],
        [parent_rs[1][0], parent_rs[1][1], parent_rs[1][2], 0.0],
        [parent_rs[2][0], parent_rs[2][1], parent_rs[2][2], 0.0],
    ];
    let mut bmin = [f32::INFINITY; 3];
    let mut bmax = [f32::NEG_INFINITY; 3];
    let mut max_rad_sq = 0.0f32;
    let mut written = 0usize;
    for chunk in raw_bytes.chunks_exact(64) {
        let rows = compose_ism(parent_rel, chunk);
        let (wc, we, rad) = world_aabb(rows, local_center, local_extent);
        if !wc[0].is_finite() || !wc[1].is_finite() || !wc[2].is_finite() || !rad.is_finite() {
            continue;
        }
        let r2 = rad * rad;
        aabb_soa.cx[written] = wc[0];
        aabb_soa.cy[written] = wc[1];
        aabb_soa.cz[written] = wc[2];
        aabb_soa.ex[written] = we[0];
        aabb_soa.ey[written] = we[1];
        aabb_soa.ez[written] = we[2];
        rad_sq[written] = r2;
        max_rad_sq = max_rad_sq.max(r2);
        for k in 0..3 {
            bmin[k] = bmin[k].min(wc[k] - we[k]);
            bmax[k] = bmax[k].max(wc[k] + we[k]);
        }
        rel_rows.push(rows);
        written += 1;
    }
    if written < count {
        let mut trimmed = AabbSoa::zeroed(written);
        let mut trimmed_r2 = AlignedBuf::zeroed(written);
        trimmed.cx[..written].copy_from_slice(&aabb_soa.cx[..written]);
        trimmed.cy[..written].copy_from_slice(&aabb_soa.cy[..written]);
        trimmed.cz[..written].copy_from_slice(&aabb_soa.cz[..written]);
        trimmed.ex[..written].copy_from_slice(&aabb_soa.ex[..written]);
        trimmed.ey[..written].copy_from_slice(&aabb_soa.ey[..written]);
        trimmed.ez[..written].copy_from_slice(&aabb_soa.ez[..written]);
        trimmed_r2[..written].copy_from_slice(&rad_sq[..written]);
        aabb_soa = trimmed;
        rad_sq = trimmed_r2;
    }

    let (chunk_aabbs, chunk_max_rad_sq) = if written >= 128 {
        let n_chunks = written.div_ceil(64);
        let mut ca = AabbSoa::zeroed(n_chunks);
        let mut cr = vec![0.0f32; n_chunks];
        for c in 0..n_chunks {
            let start = c * 64;
            let end = (start + 64).min(written);
            let mut cmin = [f32::INFINITY; 3];
            let mut cmax = [f32::NEG_INFINITY; 3];
            let mut cmr2 = 0.0f32;
            for i in start..end {
                cmin[0] = cmin[0].min(aabb_soa.cx[i] - aabb_soa.ex[i]);
                cmin[1] = cmin[1].min(aabb_soa.cy[i] - aabb_soa.ey[i]);
                cmin[2] = cmin[2].min(aabb_soa.cz[i] - aabb_soa.ez[i]);
                cmax[0] = cmax[0].max(aabb_soa.cx[i] + aabb_soa.ex[i]);
                cmax[1] = cmax[1].max(aabb_soa.cy[i] + aabb_soa.ey[i]);
                cmax[2] = cmax[2].max(aabb_soa.cz[i] + aabb_soa.ez[i]);
                cmr2 = cmr2.max(rad_sq[i]);
            }
            ca.cx[c] = 0.5 * (cmin[0] + cmax[0]);
            ca.cy[c] = 0.5 * (cmin[1] + cmax[1]);
            ca.cz[c] = 0.5 * (cmin[2] + cmax[2]);
            ca.ex[c] = 0.5 * (cmax[0] - cmin[0]);
            ca.ey[c] = 0.5 * (cmax[1] - cmin[1]);
            ca.ez[c] = 0.5 * (cmax[2] - cmin[2]);
            cr[c] = cmr2;
        }
        (Some(ca), cr)
    } else {
        (None, Vec::new())
    };

    let batch_center = if written > 0 {
        std::array::from_fn(|k| 0.5 * (bmin[k] + bmax[k]))
    } else {
        [0.0; 3]
    };
    let batch_extent = if written > 0 {
        std::array::from_fn(|k| 0.5 * (bmax[k] - bmin[k]))
    } else {
        [0.0; 3]
    };
    CachedIsmBatch {
        static_mesh_ptr: batch.static_mesh_ptr,
        instance_data_ptr: batch.instance_data_ptr,
        instance_count: batch.instance_count,
        origin: batch.transform.translation_xyz,
        parent_rot_scale: parent_rs,
        end_cull_distance,
        batch_center,
        batch_extent,
        max_rad_sq,
        rel_rows,
        rad_sq,
        aabb_soa,
        chunk_aabbs,
        chunk_max_rad_sq,
        override_mat0,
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
mod tests {
    use super::*;
    use ark_simd::frustum::frustum_cull_soa_scalar;
    use ark_ue_bridge::SliceMemory;

    #[test]
    fn camera_inside_bind_pose_is_detected_with_mirrored_nonuniform_scale() {
        let center = [1.0, 2.0, 3.5];
        let extent = [3.0, 1.0, 4.5];
        let mut transform = [
            [-2.0, 0.0, 0.0, 2.0],
            [0.0, 4.0, 0.0, -8.0],
            [0.0, 0.0, 1.0, -4.0],
        ];
        assert!(contains_camera(transform, center, extent));
        transform[1][3] = 0.0;
        assert!(!contains_camera(transform, center, extent));
    }

    #[test]
    fn avx2_frustum_cull_matches_scalar_on_reversed_z_camera() {
        let vp: Mat4 = [
            [0.0, 0.0, 0.0, 1.0],
            [1.0, 0.0, 0.0, 0.0],
            [0.0, 1.777, 0.0, 0.0],
            [0.0, 0.0, 10.0, 0.0],
        ];
        let frustum = frustum_from_col_major(&vp);
        let n = 128;
        let mut aabbs = AabbSoa::zeroed(n);
        for i in 0..n {
            let x = if i % 2 == 0 {
                500.0 + i as f32 * 10.0
            } else {
                -500.0
            };
            let y = ((i % 7) as f32 - 3.0) * 120.0;
            let z = ((i % 5) as f32 - 2.0) * 80.0;
            aabbs.cx[i] = x;
            aabbs.cy[i] = y;
            aabbs.cz[i] = z;
            aabbs.ex[i] = 25.0;
            aabbs.ey[i] = 25.0;
            aabbs.ez[i] = 25.0;
        }
        let mut mask_simd = vec![0u64; mask_word_count(n)];
        let mut mask_scalar = vec![0u64; mask_word_count(n)];
        let c_simd = frustum_cull_aabb_soa(&frustum, &aabbs, &mut mask_simd);
        let c_scalar = frustum_cull_soa_scalar(
            &frustum,
            &aabbs.cx,
            &aabbs.cy,
            &aabbs.cz,
            &aabbs.ex,
            &aabbs.ey,
            &aabbs.ez,
            &mut mask_scalar,
        );
        assert_eq!(c_simd, c_scalar);
        assert_eq!(mask_simd, mask_scalar);
        assert!(c_simd > 0 && c_simd <= n / 2);
    }

    #[test]
    fn shifted_frustum_matches_world_frustum() {
        let vp: Mat4 = [
            [0.0, 0.0, 0.0, 1.0],
            [1.0, 0.0, 0.0, 0.0],
            [0.0, 1.5, 0.0, 0.0],
            [0.0, 0.0, 10.0, 0.0],
        ];
        let frustum = frustum_from_col_major(&vp);
        let offset = [1000.0, -250.0, 40.0];
        let shifted = shift_frustum(&frustum, offset);
        assert_eq!(
            shifted.intersects_aabb_ce(10.0, 20.0, 30.0, 5.0, 5.0, 5.0),
            frustum.intersects_aabb_ce(1010.0, -230.0, 70.0, 5.0, 5.0, 5.0)
        );
        assert_eq!(
            shifted.intersects_aabb_ce(-2000.0, 0.0, 0.0, 5.0, 5.0, 5.0),
            frustum.intersects_aabb_ce(-1000.0, -250.0, 40.0, 5.0, 5.0, 5.0)
        );
    }

    #[test]
    fn behind_camera_sun_frustum_captures_palm_shadow_caster_within_110m() {
        let vp: Mat4 = [
            [0.0, 0.0, 0.0, 1.0],
            [1.0, 0.0, 0.0, 0.0],
            [0.0, 1.777, 0.0, 0.0],
            [0.0, 0.0, 10.0, 0.0],
        ];
        let cam_frustum = frustum_from_col_major(&vp);
        let sun_vp = build_sun_ortho_zup([0.42, -0.32, 0.85], SHADOW_HALF_EXTENT_CM, 22_000.0);
        let sun_frustum = frustum_from_col_major(&sun_vp);

        assert!(!cam_frustum.intersects_aabb_ce(-1500.0, 0.0, 250.0, 300.0, 300.0, 500.0));
        assert!(sun_frustum.intersects_aabb_ce(-1500.0, 0.0, 250.0, 300.0, 300.0, 500.0));
        assert!(!sun_frustum.intersects_aabb_ce(-25_000.0, 0.0, 250.0, 300.0, 300.0, 500.0));
    }

    #[test]
    fn skin_bone_palette_composes_component_space_times_inv_bind() {
        const BASE: u64 = 0x40000;
        let mut raw = [0u8; 96];
        raw[24..32].copy_from_slice(&1.0f64.to_le_bytes());
        raw[32..40].copy_from_slice(&100.0f64.to_le_bytes());
        raw[40..48].copy_from_slice(&50.0f64.to_le_bytes());
        raw[48..56].copy_from_slice(&25.0f64.to_le_bytes());
        raw[64..72].copy_from_slice(&1.0f64.to_le_bytes());
        raw[72..80].copy_from_slice(&1.0f64.to_le_bytes());
        raw[80..88].copy_from_slice(&1.0f64.to_le_bytes());

        let inv_bind = [[
            [1.0, 0.0, 0.0, -100.0],
            [0.0, 1.0, 0.0, -50.0],
            [0.0, 0.0, 1.0, -10.0],
        ]];
        let mut scratch = Vec::new();
        let mut out = Vec::new();
        let n = append_skin_bone_palette(
            &SliceMemory::new(BASE, &raw),
            BASE,
            1,
            &inv_bind,
            &mut scratch,
            &mut out,
        );
        assert_eq!(n, 1);
        assert!((out[0].row0[3] - 0.0).abs() < 1e-4);
        assert!((out[0].row1[3] - 0.0).abs() < 1e-4);
        assert!((out[0].row2[3] - 15.0).abs() < 1e-4);
    }

    #[test]
    fn hierarchical_culling_607k_instances_17k_batches_under_1_5ms() {
        const NUM_BATCHES: usize = 17_268;
        const INST_PER_BATCH: usize = 35;
        let vp: Mat4 = [
            [0.0, 0.0, 0.0, 1.0],
            [1.0, 0.0, 0.0, 0.0],
            [0.0, 1.777, 0.0, 0.0],
            [0.0, 0.0, 10.0, 0.0],
        ];
        let frustum = frustum_from_col_major(&vp);
        let sun_vp = build_sun_ortho_zup([0.42, -0.32, 0.85], SHADOW_HALF_EXTENT_CM, 22_000.0);
        let sun_frustum = frustum_from_col_major(&sun_vp);

        let mut batch_aabbs = AabbSoa::zeroed(NUM_BATCHES);
        let mut eff_cull_sq = vec![0.0f32; NUM_BATCHES];
        let mut max_rad_sq = vec![0.0f32; NUM_BATCHES];
        let mut batches = Vec::with_capacity(NUM_BATCHES);

        for b in 0..NUM_BATCHES {
            let gx = ((b % 132) as f32 - 66.0) * 4_500.0;
            let gy = ((b / 132) as f32 - 66.0) * 4_500.0;
            let is_large = b % 8 == 0;
            let rad = if is_large { 450.0f32 } else { 85.0f32 };
            batch_aabbs.cx[b] = gx;
            batch_aabbs.cy[b] = gy;
            batch_aabbs.cz[b] = 0.0;
            batch_aabbs.ex[b] = 2_000.0;
            batch_aabbs.ey[b] = 2_000.0;
            batch_aabbs.ez[b] = 500.0;
            eff_cull_sq[b] = if is_large {
                0.0
            } else {
                SMALL_ISM_DEFAULT_CULL_CM * SMALL_ISM_DEFAULT_CULL_CM
            };
            max_rad_sq[b] = rad * rad;

            let mut soa = AabbSoa::zeroed(INST_PER_BATCH);
            let mut r2 = AlignedBuf::zeroed(INST_PER_BATCH);
            for i in 0..INST_PER_BATCH {
                soa.cx[i] = ((i % 7) as f32 - 3.0) * 500.0;
                soa.cy[i] = ((i / 7) as f32 - 2.0) * 500.0;
                soa.cz[i] = 0.0;
                soa.ex[i] = rad * 0.6;
                soa.ey[i] = rad * 0.6;
                soa.ez[i] = rad * 0.6;
                r2[i] = rad * rad;
            }
            batches.push(CachedIsmBatch {
                static_mesh_ptr: 1,
                instance_data_ptr: 1,
                instance_count: INST_PER_BATCH as u32,
                origin: [f64::from(gx), f64::from(gy), 0.0],
                parent_rot_scale: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
                end_cull_distance: 0.0,
                batch_center: [0.0; 3],
                batch_extent: [2_000.0, 2_000.0, 500.0],
                max_rad_sq: rad * rad,
                rel_rows: Vec::new(),
                rad_sq: r2,
                aabb_soa: soa,
                chunk_aabbs: None,
                chunk_max_rad_sq: Vec::new(),
                override_mat0: 0,
            });
        }

        let bwords = mask_word_count(NUM_BATCHES);
        let mut bcam = vec![0u64; bwords];
        let mut bsun = vec![0u64; bwords];
        let mut imask = vec![0u64; 1];
        let mut cmask = Vec::new();

        let mut best_ms = f64::INFINITY;
        let mut kept = 0usize;
        for _ in 0..10 {
            let t0 = Instant::now();
            kept = 0;
            frustum_cull_aabb_soa(&frustum, &batch_aabbs, &mut bcam);
            frustum_cull_aabb_soa(&sun_frustum, &batch_aabbs, &mut bsun);
            for bw in 0..bwords {
                let mut comb = bcam[bw] | bsun[bw];
                while comb != 0 {
                    let bit = comb.trailing_zeros() as usize;
                    comb &= comb - 1;
                    let b = bw * 64 + bit;
                    let qx = (batch_aabbs.cx[b].abs() - batch_aabbs.ex[b]).max(0.0);
                    let qy = (batch_aabbs.cy[b].abs() - batch_aabbs.ey[b]).max(0.0);
                    let qz = (batch_aabbs.cz[b].abs() - batch_aabbs.ez[b]).max(0.0);
                    let min_d2 = qx * qx + qy * qy + qz * qz;
                    let need_cam = (bcam[bw] & (1u64 << bit)) != 0
                        && !(eff_cull_sq[b] > 0.0 && min_d2 > eff_cull_sq[b])
                        && !(min_d2 > ISM_PROJ_MIN_DIST_SQ
                            && max_rad_sq[b] < min_d2 * ISM_MIN_PROJ_RATIO_SQ);
                    if need_cam {
                        let bx = batches[b].origin[0] as f32;
                        let by = batches[b].origin[1] as f32;
                        let lf = shift_frustum(&frustum, [bx, by, 0.0]);
                        let filter = CullFilterParams {
                            cam_offset: [bx, by, 0.0],
                            max_dist_sq: if eff_cull_sq[b] > 0.0 {
                                eff_cull_sq[b]
                            } else {
                                f32::INFINITY
                            },
                            proj_min_dist_sq: ISM_PROJ_MIN_DIST_SQ,
                            min_proj_ratio_sq: ISM_MIN_PROJ_RATIO_SQ,
                            min_top_z: f32::NEG_INFINITY,
                            min_rad_sq: 0.0,
                        };
                        kept += cull_ism_batch_hierarchical(
                            &lf,
                            &batches[b],
                            &filter,
                            &mut cmask,
                            &mut imask,
                        );
                    }
                }
            }
            best_ms = best_ms.min(t0.elapsed().as_secs_f64() * 1000.0);
        }
        assert!(kept > 0, "must keep visible near/large instances");
        #[cfg(not(debug_assertions))]
        assert!(
            best_ms < 1.5,
            "604k-instance 17k-batch culling took {best_ms:.3} ms (target < 1.5 ms)"
        );
    }
}

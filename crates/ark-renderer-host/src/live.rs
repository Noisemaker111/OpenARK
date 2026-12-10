//! Own the live snapshot on the host side with persistent GPU mesh/texture/landscape caches,
//! dual-LOD switching (near detailed / far coarsest), shadow-cascade distance culling,
//! persistent SoA ISM world-space caches, and 8-wide AVX2+FMA frustum culling (`[!CanSee] -> Zero Work`).

use std::collections::{HashMap, HashSet};
use std::time::Instant;

use ark_simd::aligned::has_avx2_fma;
use ark_simd::frustum::{
    frustum_cull_aabb_soa, frustum_cull_soa, mask_word_count, AabbSoa, FrustumPlanes6,
};
use ark_ue_bridge::host_abi::{CameraSnapshot, HostTelemetry};
use ark_ue_bridge::live_mesh::{
    decimate_mesh_far_lod, diagnose_chaos_heightfield, diagnose_texture2d,
    read_chaos_heightfield_mesh_step, read_ism_batch, read_ism_cull_distances,
    read_landscape_tile_mesh, read_object_name, read_override_materials,
    read_static_mesh_materials, read_texture2d_mip, resolve_material, skeletal_mesh_triangles,
    static_mesh_lod_pair, BlendModeKind, MeshSection, MeshTriangles, PixelFormatKind,
    ResolvedMaterial,
};
use ark_ue_bridge::{
    InstancedStaticMeshBatchPod, LandscapeTilePod, LightPod, RawProcessMemory, SkeletalMeshPod,
    StaticMeshInstancePod, TransformPod,
};
use ark_vk_renderer::live::{
    mat4_inverse, LiveBackend, LiveFramePacket, LiveInstance, LiveLandscapeDraw, LiveLight,
    LiveMeshDraw, LiveTextureFormat, LiveTextureUpload, LiveVertex,
};
use ark_vk_renderer::math::{mat4_mul, Mat4};

const LANDSCAPE_KEY_BIT: u64 = 1u64 << 63;
const SKELETAL_KEY_BIT: u64 = 1u64 << 62;
const FAR_LOD_KEY_BIT: u64 = 1u64 << 61;
const MAX_TEXTURE_DIM: u32 = 512;

/// Distance threshold (`90 m`) where instances transition from full near LOD0 to cached far LOD.
/// Keeping near LOD out to 90 m ensures all foreground & opposite-shore palms/rocks stay 100% crisp.
const NEAR_LOD_DIST_SQ: f32 = 9_000.0 * 9_000.0;
/// Distance threshold (`110 m`) matching the directional shadow cascade.
const SHADOW_CASCADE_DIST_SQ: f32 = 11_000.0 * 11_000.0;
/// Distance threshold (`300 m`) where landscape tiles switch from 128x128 to coarse 32x32 mesh.
const FAR_LANDSCAPE_DIST_SQ: f32 = 30_000.0 * 30_000.0;

/// Minimum projected angular radius (~2.5 px for static heroes, ~11 px for distant ISM foliage clutter).
const STATIC_MIN_PROJ_RATIO_SQ: f32 = 0.0024 * 0.0024;
const ISM_MIN_PROJ_RATIO_SQ: f32 = 0.0110 * 0.0110;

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
    rel_rows: Vec<Affine>,
    radii: Vec<f32>,
    aabb_soa: AabbSoa,
    override_mat0: u64,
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
    mesh_key: u64,
    section_first_index: u32,
    section_index_count: u32,
    texture_key: u64,
    two_sided: bool,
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
    skeletal_meshes: HashMap<u64, Option<CachedMeshMeta>>,
    materials: HashMap<u64, CachedMaterialInfo>,
    texture_attempted: HashSet<u64>,
    ism_batches: HashMap<u64, CachedIsmBatch>,
    landscape_tiles: HashMap<u64, Option<CachedLandscapeTile>>,
    static_override_mat0: HashMap<u64, u64>,

    // Reusable zero-alloc per-frame scratch buffers
    cull_masks: Vec<u64>,
    static_cx: Vec<f32>,
    static_cy: Vec<f32>,
    static_cz: Vec<f32>,
    static_ex: Vec<f32>,
    static_ey: Vec<f32>,
    static_ez: Vec<f32>,
    static_rows: Vec<Affine>,
    static_meta_keys: Vec<u64>,
    static_comp_ptrs: Vec<u64>,
    static_radii: Vec<f32>,
    batch_near_rows: Vec<Affine>,
    batch_far_shadow_rows: Vec<Affine>,
    batch_far_noshadow_rows: Vec<Affine>,
    draw_buckets: HashMap<DrawBucketKey, Vec<LiveInstance>>,
    raw_ism_scratch: Vec<u8>,
    start_instant: Instant,
    logged_profile: bool,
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
            ism_batches: HashMap::new(),
            landscape_tiles: HashMap::new(),
            static_override_mat0: HashMap::new(),
            cull_masks: Vec::new(),
            static_cx: Vec::new(),
            static_cy: Vec::new(),
            static_cz: Vec::new(),
            static_ex: Vec::new(),
            static_ey: Vec::new(),
            static_ez: Vec::new(),
            static_rows: Vec::new(),
            static_meta_keys: Vec::new(),
            static_comp_ptrs: Vec::new(),
            static_radii: Vec::new(),
            batch_near_rows: Vec::new(),
            batch_far_shadow_rows: Vec::new(),
            batch_far_noshadow_rows: Vec::new(),
            draw_buckets: HashMap::with_capacity(512),
            raw_ism_scratch: Vec::new(),
            start_instant: Instant::now(),
            logged_profile: false,
            land_diag_count: 0,
        }
    }

    pub fn evict_world_caches(&mut self) {
        self.static_meshes.clear();
        self.skeletal_meshes.clear();
        self.materials.clear();
        self.texture_attempted.clear();
        self.ism_batches.clear();
        self.landscape_tiles.clear();
        self.static_override_mat0.clear();
        self.draw_buckets.clear();
        self.logged_profile = false;
        self.land_diag_count = 0;
        if let Some(backend) = self.backend.as_mut() {
            backend.clear_caches();
        }
    }

    pub fn render(&mut self) -> Result<(), String> {
        let camera = self.camera.take().ok_or("no fresh live snapshot")?;
        if self.backend.is_none() {
            let backend = LiveBackend::new(self.width, self.height)?;
            eprintln!("ark_renderer_host live Vulkan 2C adapter {}", backend.adapter);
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
        let cache_upload_ms = upload_prep_start.elapsed().as_secs_f64() * 1000.0;

        // 2. AVX2 Frustum Culling + Dual-LOD + Underwater & Shadow-Cascade [!CanSee] Culling.
        let cull_start = Instant::now();
        // Reuse persistent draw_buckets allocations in place (zero steady-state bucket Vec allocs!).
        for bucket in self.draw_buckets.values_mut() {
            bucket.clear();
        }
        let mut draw_buckets = std::mem::take(&mut self.draw_buckets);

        // Track live water surface Z if any static ocean/water plane is present.
        let mut water_plane_z: Option<f64> = if self.has_water_level {
            Some(self.water_level_z)
        } else {
            None
        };

        // 2A. Static Meshes — build SoA AABBs and run AVX2 frustum_cull_soa!
        self.static_cx.clear();
        self.static_cy.clear();
        self.static_cz.clear();
        self.static_ex.clear();
        self.static_ey.clear();
        self.static_ez.clear();
        self.static_rows.clear();
        self.static_meta_keys.clear();
        self.static_comp_ptrs.clear();
        self.static_radii.clear();

        let mut total_input_instances: u32 = 0;

        for pod in &self.statics {
            if pod.visible == 0 || pod.hidden_in_game != 0 {
                continue;
            }
            total_input_instances = total_input_instances.saturating_add(1);
            let Some(Some(meta)) = self.static_meshes.get(&pod.static_mesh_ptr) else {
                continue;
            };
            if meta.is_water_plane {
                if water_plane_z.is_none() && pod.transform.translation_xyz[2].is_finite() {
                    water_plane_z = Some(pod.transform.translation_xyz[2]);
                }
                continue;
            }
            if meta.skip_as_volume {
                continue;
            }
            let rows = transform_rows(pod.transform, camera.origin);
            let (wc, we, radius) = world_aabb(rows, meta.center, meta.extent);
            // Skip giant skybox/fog/bounds domes enclosing the camera (> 350 m radius).
            if radius > 35_000.0
                && wc[0].abs() <= we[0]
                && wc[1].abs() <= we[1]
                && wc[2].abs() <= we[2]
            {
                continue;
            }
            // Skip WorldPartition HLOD proxy meshes near the camera (< 250 m) where real detail meshes live.
            let dist_sq = wc[0] * wc[0] + wc[1] * wc[1] + wc[2] * wc[2];
            if meta.is_hlod && dist_sq < 25_000.0 * 25_000.0 {
                continue;
            }
            self.static_cx.push(wc[0]);
            self.static_cy.push(wc[1]);
            self.static_cz.push(wc[2]);
            self.static_ex.push(we[0]);
            self.static_ey.push(we[1]);
            self.static_ez.push(we[2]);
            self.static_rows.push(rows);
            self.static_meta_keys.push(pod.static_mesh_ptr);
            self.static_comp_ptrs.push(pod.component_ptr);
            self.static_radii.push(radius);
        }

        // Known live ocean surface level (from WaterBodyComponent / WaterMeshComponent / WaterPlane).
        // If camera is above water, deep underwater ocean-floor props (corals/sponges/seaweed) are occluded by opaque ocean!
        let cull_underwater_rel_z: Option<f32> = water_plane_z
            .filter(|&wz| camera.origin[2] > wz + 20.0)
            .map(|wz| (wz - camera.origin[2]) as f32 - 220.0);

        let mut static_drawn = 0u32;
        if !self.static_cx.is_empty() {
            let words = mask_word_count(self.static_cx.len());
            if self.cull_masks.len() < words {
                self.cull_masks.resize(words, 0);
            }
            frustum_cull_soa(
                &frustum,
                &self.static_cx,
                &self.static_cy,
                &self.static_cz,
                &self.static_ex,
                &self.static_ey,
                &self.static_ez,
                &mut self.cull_masks[..words],
            );
            for w in 0..words {
                let mut bits = self.cull_masks[w];
                while bits != 0 {
                    let b = bits.trailing_zeros() as usize;
                    bits &= bits - 1;
                    let idx = w * 64 + b;
                    let radius = self.static_radii[idx];
                    let cx = self.static_cx[idx];
                    let cy = self.static_cy[idx];
                    let cz = self.static_cz[idx];
                    let ez = self.static_ez[idx];
                    let dist_sq = cx * cx + cy * cy + cz * cz;
                    if dist_sq > 250_000.0 && radius * radius < dist_sq * STATIC_MIN_PROJ_RATIO_SQ {
                        continue;
                    }
                    if let Some(uz) = cull_underwater_rel_z {
                        if cz + ez < uz {
                            continue;
                        }
                    }
                    let mesh_ptr = self.static_meta_keys[idx];
                    let comp_ptr = self.static_comp_ptrs[idx];
                    let rows = self.static_rows[idx];
                    let override_mat0 = *self
                        .static_override_mat0
                        .entry(comp_ptr)
                        .or_insert_with(|| {
                            read_override_materials(&mem, comp_ptr)
                                .first()
                                .copied()
                                .unwrap_or(0)
                        });
                    if override_mat0 != 0 {
                        self.ensure_material(&mem, exe_base, override_mat0);
                    }
                    let Some(Some(meta)) = self.static_meshes.get(&mesh_ptr) else {
                        continue;
                    };
                    if meta.is_underwater_prop && cz + ez < -250.0 {
                        continue;
                    }
                    let use_far = dist_sq >= NEAR_LOD_DIST_SQ && meta.far_sections.is_some();
                    let (mesh_key, sections) = if use_far {
                        (mesh_ptr | FAR_LOD_KEY_BIT, meta.far_sections.as_deref().unwrap())
                    } else {
                        (mesh_ptr, meta.near_sections.as_slice())
                    };
                    let cast_shadow = dist_sq <= SHADOW_CASCADE_DIST_SQ;

                    let mut emitted_any = false;
                    for sec in sections {
                        let mat_ptr = if sec.material_index == 0 && override_mat0 != 0 {
                            override_mat0
                        } else {
                            meta.material_ptrs
                                .get(sec.material_index as usize)
                                .copied()
                                .unwrap_or(0)
                        };
                        let mat_info = self.materials.get(&mat_ptr);
                        if mat_info.is_some_and(|m| m.skip_material) {
                            continue;
                        }
                        let (inst, alpha_masked, two_sided, tex_key) =
                            build_instance_shading(rows, meta, mat_info, false);
                        let key = DrawBucketKey {
                            alpha_masked,
                            cast_shadow,
                            mesh_key,
                            section_first_index: sec.first_index,
                            section_index_count: sec.num_triangles * 3,
                            texture_key: tex_key,
                            two_sided,
                        };
                        draw_buckets.entry(key).or_default().push(inst);
                        emitted_any = true;
                    }
                    if emitted_any {
                        static_drawn += 1;
                    }
                }
            }
        }

        // 2B. ISM Batches — Persistent world-space AabbSoa + AVX2 frustum_cull_aabb_soa + Dual-LOD!
        let mut ism_drawn = 0u32;
        for i in 0..self.ism.len() {
            let batch = self.ism[i];
            if batch.visible == 0 || batch.hidden_in_game != 0 {
                continue;
            }
            total_input_instances = total_input_instances.saturating_add(batch.instance_count);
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
            let needs_rebuild = match self.ism_batches.get(&batch.component_ptr) {
                Some(cached) => {
                    cached.static_mesh_ptr != batch.static_mesh_ptr
                        || cached.instance_data_ptr != batch.instance_data_ptr
                        || cached.instance_count != batch.instance_count
                        || cached.origin != batch.transform.translation_xyz
                        || cached.parent_rot_scale != parent_rs
                }
                None => true,
            };
            if needs_rebuild {
                if !read_ism_batch(&mem, &batch, &mut self.raw_ism_scratch) {
                    continue;
                }
                let (_, end_cull) = read_ism_cull_distances(&mem, batch.component_ptr);
                let override_mat0 = read_override_materials(&mem, batch.component_ptr)
                    .first()
                    .copied()
                    .unwrap_or(0);
                if override_mat0 != 0 {
                    self.ensure_material(&mem, exe_base, override_mat0);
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
                self.ism_batches.insert(batch.component_ptr, built);
            }

            let Some(cached) = self.ism_batches.get(&batch.component_ptr) else {
                continue;
            };
            if cached.aabb_soa.is_empty() {
                continue;
            }

            // Shift frustum planes into batch-origin space (6 dot products) and test batch AABB first!
            let bx = (cached.origin[0] - camera.origin[0]) as f32;
            let by = (cached.origin[1] - camera.origin[1]) as f32;
            let bz = (cached.origin[2] - camera.origin[2]) as f32;
            let local_frustum = shift_frustum(&frustum, [bx, by, bz]);
            if !local_frustum.intersects_aabb_ce(
                cached.batch_center[0],
                cached.batch_center[1],
                cached.batch_center[2],
                cached.batch_extent[0],
                cached.batch_extent[1],
                cached.batch_extent[2],
            ) {
                continue;
            }
            // Fast batch-level underwater rejection when entire batch lies deep underwater!
            if is_underwater_prop && (cached.batch_center[2] + cached.batch_extent[2] + bz) < -200.0
            {
                continue;
            }
            if let Some(uz) = cull_underwater_rel_z {
                if (cached.batch_center[2] + cached.batch_extent[2] + bz) < uz {
                    continue;
                }
            }

            // 8-wide AVX2+FMA frustum cull over every instance in this visible ISM batch!
            let count = cached.aabb_soa.len();
            let words = mask_word_count(count);
            if self.cull_masks.len() < words {
                self.cull_masks.resize(words, 0);
            }
            let vis_count = frustum_cull_aabb_soa(
                &local_frustum,
                &cached.aabb_soa,
                &mut self.cull_masks[..words],
            );
            if vis_count == 0 {
                continue;
            }

            let Some(Some(meta)) = self.static_meshes.get(&batch.static_mesh_ptr) else {
                continue;
            };
            let has_far_lod = meta.far_sections.is_some();
            let effective_cull_dist = if cached.end_cull_distance > 100.0 {
                cached.end_cull_distance
            } else if is_underwater_prop {
                3_500.0 // Only close shallow-water seabed corals/kelp within 35m!
            } else if meta_radius < 220.0 {
                SMALL_ISM_DEFAULT_CULL_CM
            } else {
                0.0
            };
            let effective_cull_sq = effective_cull_dist * effective_cull_dist;

            // Reuse zero-alloc scratch vectors for near (<65m, shadow), far-shadow (65..125m), far-noshadow (>125m)
            self.batch_near_rows.clear();
            self.batch_far_shadow_rows.clear();
            self.batch_far_noshadow_rows.clear();

            for w in 0..words {
                let mut bits = self.cull_masks[w];
                while bits != 0 {
                    let b = bits.trailing_zeros() as usize;
                    bits &= bits - 1;
                    let idx = w * 64 + b;
                    let radius = cached.radii[idx];
                    let cx = cached.aabb_soa.cx[idx] + bx;
                    let cy = cached.aabb_soa.cy[idx] + by;
                    let cz = cached.aabb_soa.cz[idx] + bz;
                    let ez = cached.aabb_soa.ez[idx];
                    if is_underwater_prop && cz + ez < -220.0 {
                        continue;
                    }
                    if let Some(uz) = cull_underwater_rel_z {
                        if cz + ez < uz {
                            continue;
                        }
                    }
                    let dist_sq = cx * cx + cy * cy + cz * cz;
                    if effective_cull_sq > 0.0 && dist_sq > effective_cull_sq {
                        continue;
                    }
                    if dist_sq > 1_200_000.0 && radius * radius < dist_sq * ISM_MIN_PROJ_RATIO_SQ {
                        continue;
                    }
                    let mut rows = cached.rel_rows[idx];
                    rows[0][3] += bx;
                    rows[1][3] += by;
                    rows[2][3] += bz;
                    if dist_sq < NEAR_LOD_DIST_SQ || !has_far_lod {
                        if dist_sq <= SHADOW_CASCADE_DIST_SQ {
                            self.batch_near_rows.push(rows);
                        } else {
                            self.batch_far_noshadow_rows.push(rows);
                        }
                    } else if dist_sq <= SHADOW_CASCADE_DIST_SQ {
                        self.batch_far_shadow_rows.push(rows);
                    } else {
                        self.batch_far_noshadow_rows.push(rows);
                    }
                }
            }

            let batch_kept = self.batch_near_rows.len()
                + self.batch_far_shadow_rows.len()
                + self.batch_far_noshadow_rows.len();
            if batch_kept == 0 {
                continue;
            }
            ism_drawn += batch_kept as u32;

            // Helper closure to emit one LOD+shadow slice into draw_buckets
            let emit_slice = |buckets: &mut HashMap<DrawBucketKey, Vec<LiveInstance>>,
                              slice: &[Affine],
                              mesh_key: u64,
                              sections: &[MeshSection],
                              cast_shadow: bool| {
                if slice.is_empty() {
                    return;
                }
                for sec in sections {
                    let mat_ptr = if sec.material_index == 0 && cached.override_mat0 != 0 {
                        cached.override_mat0
                    } else {
                        meta.material_ptrs
                            .get(sec.material_index as usize)
                            .copied()
                            .unwrap_or(0)
                    };
                    let mat_info = self.materials.get(&mat_ptr);
                    if mat_info.is_some_and(|m| m.skip_material) {
                        continue;
                    }
                    let (tmpl, alpha_masked, two_sided, tex_key) =
                        build_instance_shading([[0.0; 4]; 3], meta, mat_info, true);
                    let key = DrawBucketKey {
                        alpha_masked,
                        cast_shadow,
                        mesh_key,
                        section_first_index: sec.first_index,
                        section_index_count: sec.num_triangles * 3,
                        texture_key: tex_key,
                        two_sided,
                    };
                    let entry = buckets.entry(key).or_default();
                    entry.reserve(slice.len());
                    for &rows in slice {
                        entry.push(LiveInstance {
                            rows,
                            tint: tmpl.tint,
                            material_params: tmpl.material_params,
                        });
                    }
                }
            };

            emit_slice(
                &mut draw_buckets,
                &self.batch_near_rows,
                batch.static_mesh_ptr,
                &meta.near_sections,
                true,
            );
            if let Some(far_secs) = meta.far_sections.as_deref() {
                emit_slice(
                    &mut draw_buckets,
                    &self.batch_far_shadow_rows,
                    batch.static_mesh_ptr | FAR_LOD_KEY_BIT,
                    far_secs,
                    true,
                );
                emit_slice(
                    &mut draw_buckets,
                    &self.batch_far_noshadow_rows,
                    batch.static_mesh_ptr | FAR_LOD_KEY_BIT,
                    far_secs,
                    false,
                );
            } else {
                emit_slice(
                    &mut draw_buckets,
                    &self.batch_far_noshadow_rows,
                    batch.static_mesh_ptr,
                    &meta.near_sections,
                    false,
                );
            }
        }

        // 2C. Skeletal Meshes (omit camera-enclosing first-person bind pose).
        let mut skeletal_drawn = 0u32;
        for pod in &self.skeletal {
            if pod.visible == 0 || pod.hidden_in_game != 0 {
                continue;
            }
            total_input_instances = total_input_instances.saturating_add(1);
            let Some(Some(meta)) = self.skeletal_meshes.get(&pod.skinned_asset_ptr) else {
                continue;
            };
            let rows = transform_rows(pod.transform, camera.origin);
            if contains_camera(rows, meta.center, meta.extent) {
                continue;
            }
            let (wc, we, radius) = world_aabb(rows, meta.center, meta.extent);
            if !frustum.intersects_aabb_ce(wc[0], wc[1], wc[2], we[0], we[1], we[2]) {
                continue;
            }
            let dist_sq = wc[0] * wc[0] + wc[1] * wc[1] + wc[2] * wc[2];
            // Skip unskinned first-person hands/arms directly in front of the camera (<1.4 m).
            if dist_sq < 140.0 * 140.0 && radius < 220.0 {
                continue;
            }
            if dist_sq > 250_000.0 && radius * radius < dist_sq * STATIC_MIN_PROJ_RATIO_SQ {
                continue;
            }
            let mesh_key = pod.skinned_asset_ptr | SKELETAL_KEY_BIT;
            let cast_shadow = dist_sq <= SHADOW_CASCADE_DIST_SQ;
            for sec in &meta.near_sections {
                let key = DrawBucketKey {
                    alpha_masked: false,
                    cast_shadow,
                    mesh_key,
                    section_first_index: sec.first_index,
                    section_index_count: sec.num_triangles * 3,
                    texture_key: 0,
                    two_sided: false,
                };
                draw_buckets.entry(key).or_default().push(LiveInstance {
                    rows,
                    tint: [0.44, 0.31, 0.21, 0.0],
                    material_params: [0.68, 0.0, 0.0, 8.0],
                });
            }
            skeletal_drawn += 1;
        }

        // 2D. Flatten draw buckets + Live ALandscape Terrain Tiles.
        let mut instances: Vec<LiveInstance> = Vec::with_capacity(
            (static_drawn + ism_drawn + skeletal_drawn + self.landscapes.len() as u32) as usize,
        );
        let mut draws: Vec<LiveMeshDraw> = Vec::with_capacity(draw_buckets.len());
        let mut top_draws: Vec<(u64, u32, u32, bool, String)> = Vec::new();
        let mut total_main_tris = 0u64;
        let mut total_shadow_tris = 0u64;

        for (&key, bucket_instances) in &draw_buckets {
            if bucket_instances.is_empty() {
                continue;
            }
            let start = instances.len() as u32;
            let count = bucket_instances.len() as u32;
            let tris = key.section_index_count / 3;
            let draw_tris = u64::from(tris) * u64::from(count);
            total_main_tris += draw_tris;
            if key.cast_shadow {
                total_shadow_tris += draw_tris;
            }
            if !self.logged_profile {
                let base_ptr = key.mesh_key & !(FAR_LOD_KEY_BIT | SKELETAL_KEY_BIT);
                let lod_tag = if key.mesh_key & FAR_LOD_KEY_BIT != 0 {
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
            });
        }
        self.draw_buckets = draw_buckets;

        let mut landscape_draws: Vec<LiveLandscapeDraw> = Vec::new();
        let mut landscape_min_z = f64::INFINITY;
        let mut landscape_max_z = f64::NEG_INFINITY;
        for tile in &self.landscapes {
            let Some(Some(cached)) = self.landscape_tiles.get(&tile.component_ptr) else {
                continue;
            };
            // Chaos FHeightField positions already bake in ComponentToWorld scale, so use unit scale.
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

        let cull_us = cull_start.elapsed().as_secs_f64() * 1e6;

        // 3. Extract live Directional Sun + Local Lights.
        let mut sun_dir = [0.42f32, -0.32, 0.85];
        let mut sun_color = [1.0f32, 0.94, 0.82];
        let mut sun_intensity = 3.2f32;
        let mut best_dir_intensity = -1.0f32;
        let mut local_lights = Vec::new();

        for light in &self.lights {
            if light.visible == 0 {
                continue;
            }
            let rows = transform_rows(light.transform, camera.origin);
            let (_, t, _) = light.transform.to_camera_relative_f32(camera.origin);
            let is_dir = light._pad == 1 || light.attenuation_radius <= 0.0;
            if is_dir {
                let to_sun = [-rows[0][0], -rows[1][0], -rows[2][0]];
                let len = (to_sun[0] * to_sun[0] + to_sun[1] * to_sun[1] + to_sun[2] * to_sun[2])
                    .sqrt();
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
                        sun_intensity = (light.intensity.max(1.0) * 0.65).clamp(2.4, 4.5);
                    }
                }
            } else {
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

        // Determine live ocean water Z from captured WaterBody/WaterMesh/WaterPlane or landscape shoreline.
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
        self.telemetry.indirect_draws = (draws.len() + landscape_draws.len()) as u32;
        self.telemetry.avx2_cull_and_bvh_us = cull_us;
        self.telemetry.landscape_components = self.landscapes.len() as u32;
        self.telemetry.drawn_landscape_components = landscape_draws.len() as u32;
        self.telemetry.total_input_instances = total_input_instances;
        self.telemetry.total_drawn_instances = total_drawn;

        if draws.is_empty() && landscape_draws.is_empty() {
            return Err("no CPU-resident UE triangles intersect the view".into());
        }

        // Keep shader time in [0, 3600) so f32 noise/fract() never loses fractional precision!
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
            lights: local_lights,
            draws,
            landscape_draws,
        };

        self.telemetry.gpu_enabled = 1;
        self.telemetry.gpu_discrete = 1;
        let backend = self.backend.as_mut().unwrap();
        let frame = backend.render(&packet)?;

        self.telemetry.cached_meshes = backend.cached_mesh_count() as u32;
        self.telemetry.cached_textures = backend.cached_texture_count() as u32;
        self.telemetry.upload_ms = cache_upload_ms + frame.upload_ms;

        if !self.logged_profile {
            self.logged_profile = true;
            top_draws.sort_by(|a, b| b.0.cmp(&a.0));
            eprintln!(
                "ark_renderer_host 2C profile: gpu={:.3}ms upload={:.3}ms (cache={:.3}ms) cull={:.3}ms drawn={}/{} (static={} ism={} skel={} land={}/{}) draws={} main_tris={} shadow_tris={} cached_meshes={} cached_textures={} water={} (z={:.1}, cam_z={:.1}, land_z=[{:.0},{:.0}]) sun={:?}",
                frame.gpu_ms,
                self.telemetry.upload_ms,
                cache_upload_ms,
                cull_us / 1000.0,
                total_drawn,
                total_input_instances,
                static_drawn,
                ism_drawn,
                skeletal_drawn,
                self.telemetry.drawn_landscape_components,
                self.telemetry.landscape_components,
                self.telemetry.indirect_draws,
                total_main_tris,
                total_shadow_tris,
                self.telemetry.cached_meshes,
                self.telemetry.cached_textures,
                water_enabled,
                water_world_z,
                camera.origin[2],
                landscape_min_z,
                landscape_max_z,
                sun_dir,
            );
            for (tot_tris, insts, tris, sh, name) in top_draws.iter().take(10) {
                eprintln!(
                    "  top-draw: {} total_tris ({} insts x {} tris, shadow={}) mesh={}",
                    tot_tris, insts, tris, sh, name
                );
            }
            let mat_with_tex = self.materials.values().filter(|m| m.albedo_texture_ptr != 0).count();
            let mat_uploaded = self.materials.values().filter(|m| m.has_gpu_texture).count();
            eprintln!(
                "  materials: total={} with_albedo_ptr={} uploaded_gpu={} attempted_tex={}",
                self.materials.len(),
                mat_with_tex,
                mat_uploaded,
                self.texture_attempted.len(),
            );
            let mut missed = 0;
            for m in self.materials.values() {
                if m.albedo_texture_ptr != 0 && !m.has_gpu_texture && !m.skip_material && missed < 3 {
                    missed += 1;
                    eprintln!(
                        "  tex-miss: {}",
                        diagnose_texture2d(&mem, exe_base, m.albedo_texture_ptr)
                    );
                }
            }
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
        // If UE5 Nanite fallback only ships 1 LOD (common on trees/bushes/rocks), build a one-time
        // cached vertex-clustered far LOD so distant (>50m) instances draw 10x-100x fewer tris!
        let far_mesh = ue_far_mesh.or_else(|| decimate_mesh_far_lod(&near_mesh));
        let mesh_name = read_object_name(mem, exe_base, mesh_ptr).unwrap_or_default();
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
        let Some(mesh) = skeletal_mesh_triangles(mem, mesh_ptr) else {
            self.skeletal_meshes.insert(mesh_ptr, None);
            return;
        };
        let mesh_name = read_object_name(mem, exe_base, mesh_ptr).unwrap_or_default();
        let meta = build_mesh_meta(&mesh, None, mesh_name, Vec::new());
        let verts = pack_vertices(&mesh);
        if let Some(backend) = self.backend.as_mut() {
            backend.upload_mesh(mesh_ptr | SKELETAL_KEY_BIT, &verts, &mesh.indices);
        }
        self.skeletal_meshes.insert(mesh_ptr, Some(meta));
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
        if self.land_diag_count == 0 && tile._pad0 == 1 {
            self.land_diag_count = 1;
            eprintln!(
                "  landscape-ok[chaos]: comp={:#x} verts={} tris={} local_z=[{:.1},{:.1}] world_pos={:?}",
                tile.component_ptr,
                lmesh.positions.len(),
                lmesh.indices.len() / 3,
                lmesh.min_local[2],
                lmesh.max_local[2],
                tile.transform.translation_xyz,
            );
        }
        let verts: Vec<LiveVertex> = lmesh
            .positions
            .iter()
            .zip(&lmesh.normals)
            .zip(&lmesh.uvs)
            .map(|((&pos, &normal), &uv)| LiveVertex { pos, normal, uv })
            .collect();
        let mut has_far_mesh = false;
        if let Some(backend) = self.backend.as_mut() {
            backend.upload_mesh(tile.component_ptr | LANDSCAPE_KEY_BIT, &verts, &lmesh.indices);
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
        if !skip_material && tex_ptr != 0 {
            if let Some(backend) = self.backend.as_mut() {
                if backend.has_texture(tex_ptr) {
                    has_gpu_texture = true;
                } else if self.texture_attempted.insert(tex_ptr) {
                    if let Some(mip) = read_texture2d_mip(mem, exe_base, tex_ptr, MAX_TEXTURE_DIM) {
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

/// Only accept genuine RGB/RGBA sRGB formats for albedo textures (reject BC4/BC5/G8/G16 normal & mask maps).
fn map_albedo_pixel_format(fmt: PixelFormatKind) -> Option<LiveTextureFormat> {
    match fmt {
        PixelFormatKind::Bgra8 => Some(LiveTextureFormat::Bgra8Srgb),
        PixelFormatKind::Rgba8 => Some(LiveTextureFormat::Rgba8Srgb),
        PixelFormatKind::Bc1 => Some(LiveTextureFormat::Bc1Srgb),
        PixelFormatKind::Bc2 => Some(LiveTextureFormat::Bc2Srgb),
        PixelFormatKind::Bc3 => Some(LiveTextureFormat::Bc3Srgb),
        PixelFormatKind::Bc7 => Some(LiveTextureFormat::Bc7Srgb),
        PixelFormatKind::G8 | PixelFormatKind::G16 | PixelFormatKind::Bc4 | PixelFormatKind::Bc5 => {
            None
        }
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
        "river",
        "spline",
        "shoreline",
        "foam",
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
        flags |= 8; // Enable natural world-space mineral/bark micro-grain on fallback materials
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
    let mut radii = Vec::with_capacity(count);
    let mut aabb_soa = AabbSoa::zeroed(count);
    let parent_rel: Affine = [
        [parent_rs[0][0], parent_rs[0][1], parent_rs[0][2], 0.0],
        [parent_rs[1][0], parent_rs[1][1], parent_rs[1][2], 0.0],
        [parent_rs[2][0], parent_rs[2][1], parent_rs[2][2], 0.0],
    ];
    let mut bmin = [f32::INFINITY; 3];
    let mut bmax = [f32::NEG_INFINITY; 3];
    let mut written = 0usize;
    for chunk in raw_bytes.chunks_exact(64) {
        let rows = compose_ism(parent_rel, chunk);
        let (wc, we, rad) = world_aabb(rows, local_center, local_extent);
        if !wc[0].is_finite() || !wc[1].is_finite() || !wc[2].is_finite() || !rad.is_finite() {
            continue;
        }
        aabb_soa.cx[written] = wc[0];
        aabb_soa.cy[written] = wc[1];
        aabb_soa.cz[written] = wc[2];
        aabb_soa.ex[written] = we[0];
        aabb_soa.ey[written] = we[1];
        aabb_soa.ez[written] = we[2];
        for k in 0..3 {
            bmin[k] = bmin[k].min(wc[k] - we[k]);
            bmax[k] = bmax[k].max(wc[k] + we[k]);
        }
        rel_rows.push(rows);
        radii.push(rad);
        written += 1;
    }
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
        rel_rows,
        radii,
        aabb_soa,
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
}

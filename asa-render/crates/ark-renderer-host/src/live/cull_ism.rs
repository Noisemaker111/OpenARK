//! Rayon-parallel contiguous AVX2+FMA `IsmSceneIndex` synchronization, hierarchical 64-instance
//! chunk culling, and per-shard lock-free draw bucket emission.

use std::time::Instant;

use rayon::prelude::*;

use ark_simd::aligned::{has_avx2_fma, AlignedBuf};
use ark_simd::frustum::{mask_word_count, AabbSoa, CullFilterParams, FrustumPlanes6};
use ark_ue_bridge::host_abi::CameraSnapshot;
use ark_ue_bridge::live_mesh::landscape::recommended_clutter_proj_ratio_sq;
use ark_ue_bridge::live_mesh::{read_ism_batch, read_ism_cull_distances, read_override_materials};
use ark_ue_bridge::RawProcessMemory;
use ark_vk_renderer::live::LiveInstance;

use super::cache_mesh::{
    build_cached_ism_batch, is_ground_clutter_name, lod_tier_for_dist_sq, section_tri_count,
    LodTier, FAR_LOD_DIST_SQ, HIGH_TRI_LOD_MIN_TRIS, MID_LOD_DIST_SQ,
};
use super::{
    rotation_scale_3x3, shift_frustum, Affine, LiveState, PrecomputedBucketRef, FAR_LOD_KEY_BIT,
    ISM_MIN_PROJ_RATIO_SQ, ISM_PROJ_MIN_DIST_SQ, MID_LOD_KEY_BIT, NEAR_SHADOW_DIST_SQ,
    NUM_ISM_SHARDS, SHADOW_BEHIND_NEAR_DIST_SQ, SHADOW_CASCADE_DIST_SQ, SHADOW_CASTER_MIN_RAD_SQ,
    SMALL_ISM_DEFAULT_CULL_CM,
};

/// Near-field protection radius (`45 m`) inside which small ground clutter (beach pebbles,
/// twigs, driftwood, grass tufts, shoreline stones) is NEVER dropped by projected-radius culling.
pub(super) const CLUTTER_NEAR_PROTECT_DIST_CM: f32 = 4_500.0;
pub(super) const CLUTTER_NEAR_PROTECT_DIST_SQ: f32 =
    CLUTTER_NEAR_PROTECT_DIST_CM * CLUTTER_NEAR_PROTECT_DIST_CM;
/// Default end-cull distance (`48 m`) for small beach/ground clutter with no UE5 cull distance.
const CLUTTER_DEFAULT_END_CULL_CM: f32 = 4_800.0;
/// Mesh radius threshold (`< 45 cm`) matching Track 3's `recommended_clutter_proj_ratio_sq`.
const CLUTTER_SMALL_RADIUS_CM: f32 = 45.0;
/// Maximum radius (`120 cm`) for named beach/ground clutter props (driftwood, small rocks, tufts).
const CLUTTER_NAMED_MAX_RADIUS_CM: f32 = 120.0;

/// Computes per-batch `(effective_cull_dist_cm, proj_min_dist_sq, min_proj_ratio_sq)` using
/// Track 3's `recommended_clutter_proj_ratio_sq` while guaranteeing `< 45 m` near-field ground
/// clutter is never culled prematurely and far-field culling stays fast and zero-alloc.
#[inline]
pub(super) fn compute_ism_batch_cull_policy(
    meta_radius_cm: f32,
    max_inst_rad_cm: f32,
    end_cull_distance_cm: f32,
    is_underwater_prop: bool,
    is_ground_clutter: bool,
) -> (f32, f32, f32) {
    let min_rad = meta_radius_cm.min(max_inst_rad_cm);
    let is_small_clutter = !is_underwater_prop
        && ((min_rad > 0.0 && min_rad < CLUTTER_SMALL_RADIUS_CM)
            || (is_ground_clutter && meta_radius_cm <= CLUTTER_NAMED_MAX_RADIUS_CM));

    let effective_cull_dist = if is_underwater_prop {
        if end_cull_distance_cm > 100.0 {
            end_cull_distance_cm
        } else {
            3_500.0
        }
    } else if is_small_clutter {
        if end_cull_distance_cm > 100.0 {
            end_cull_distance_cm.max(CLUTTER_NEAR_PROTECT_DIST_CM)
        } else {
            CLUTTER_DEFAULT_END_CULL_CM
        }
    } else if end_cull_distance_cm > 100.0 {
        end_cull_distance_cm
    } else if meta_radius_cm < 220.0 {
        SMALL_ISM_DEFAULT_CULL_CM
    } else {
        0.0
    };

    if is_small_clutter {
        // Track 3's recommended_clutter_proj_ratio_sq requires radius < 45 cm to activate the
        // clutter curve; clamp named driftwood/tufts to 44 cm so they also receive gentle far falloff.
        let clutter_rad = if min_rad > 0.0 && min_rad.is_finite() {
            min_rad.min(44.0)
        } else {
            12.0
        };
        let ratio_sq = recommended_clutter_proj_ratio_sq(clutter_rad, effective_cull_dist);
        (effective_cull_dist, CLUTTER_NEAR_PROTECT_DIST_SQ, ratio_sq)
    } else {
        (
            effective_cull_dist,
            ISM_PROJ_MIN_DIST_SQ,
            ISM_MIN_PROJ_RATIO_SQ,
        )
    }
}

/// Fingerprint of an ISM batch slot in `self.ism` for `<0.03 ms` steady-state dirty detection.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct IsmSourceKey {
    pub(super) component_ptr: u64,
    pub(super) static_mesh_ptr: u64,
    pub(super) instance_data_ptr: u64,
    pub(super) instance_count: u32,
    pub(super) vis_flags: u8,
}

/// Flat contiguous entry in `IsmSceneIndex` with direct slice into the single packed ISM instance buffer.
pub(super) struct IsmIndexEntry {
    pub(super) inst_start: usize,
    pub(super) inst_end: usize,
    pub(super) chunk_start: usize,
    pub(super) chunk_end: usize,
    pub(super) has_far_lod: bool,
    pub(super) has_mid_lod: bool,
    pub(super) near_tri_count: u32,
    pub(super) close_shadow_buckets: Vec<PrecomputedBucketRef>,
    pub(super) near_shadow_buckets: Vec<PrecomputedBucketRef>,
    pub(super) mid_shadow_buckets: Vec<PrecomputedBucketRef>,
    pub(super) mid_noshadow_buckets: Vec<PrecomputedBucketRef>,
    pub(super) far_shadow_buckets: Vec<PrecomputedBucketRef>,
    pub(super) far_noshadow_buckets: Vec<PrecomputedBucketRef>,
    pub(super) shadow_only_near_buckets: Vec<PrecomputedBucketRef>,
    pub(super) shadow_only_mid_buckets: Vec<PrecomputedBucketRef>,
    pub(super) shadow_only_far_buckets: Vec<PrecomputedBucketRef>,
}

/// Persistent flat SoA index of all visible ISM batch bounds AND one single contiguous
/// instance SoA (`all_aabbs`, `all_rad_sq`, `all_rel_rows`) in `table_origin` space:
/// zero `shift_frustum` per batch, zero scattered heap pointer chasing, `<0.5 ms` steady cull!
pub(super) struct IsmSceneIndex {
    pub(super) source_keys: Vec<IsmSourceKey>,
    pub(super) table_origin: [f64; 3],
    /// Disjoint batch ranges (split on `static_mesh_ptr` boundaries) for lock-free Rayon culling.
    pub(super) shard_ranges: Vec<(usize, usize)>,
    pub(super) batch_aabbs: AabbSoa,
    pub(super) batch_eff_cull_sq: Vec<f32>,
    pub(super) batch_max_rad_sq: Vec<f32>,
    pub(super) batch_proj_min_dist_sq: Vec<f32>,
    pub(super) batch_min_proj_ratio_sq: Vec<f32>,
    pub(super) batch_flags: Vec<u8>, // bit 0 = is_underwater_prop
    /// All instances from all valid ISM batches packed contiguously in `table_origin` space!
    pub(super) all_aabbs: AabbSoa,
    pub(super) all_rad_sq: AlignedBuf<f32>,
    pub(super) all_rel_rows: Vec<Affine>,
    /// Optional 64-instance chunk AABBs for batches >= 128 instances, packed contiguously in `table_origin` space!
    pub(super) chunk_aabbs: AabbSoa,
    pub(super) chunk_max_rad_sq: Vec<f32>,
    pub(super) entries: Vec<IsmIndexEntry>,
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
            batch_proj_min_dist_sq: Vec::new(),
            batch_min_proj_ratio_sq: Vec::new(),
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

/// Per-worker scratch buffers + disjoint bucket vectors for lock-free parallel ISM culling.
#[derive(Default)]
pub(super) struct IsmShardScratch {
    pub(super) batch_cam_masks: Vec<u64>,
    pub(super) batch_sun_masks: Vec<u64>,
    pub(super) cull_masks: Vec<u64>,
    pub(super) sun_cull_masks: Vec<u64>,
    pub(super) chunk_masks: Vec<u64>,
    pub(super) bucket_vecs: Vec<Vec<LiveInstance>>,
    pub(super) touched: Vec<u32>,
    pub(super) ism_drawn: u32,
    pub(super) behind_shadow_drawn: u32,
}

impl IsmShardScratch {
    pub(super) fn reset_frame(&mut self, num_buckets: usize) {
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

    pub(super) fn clear_all(&mut self) {
        self.bucket_vecs.clear();
        self.touched.clear();
    }

    #[inline]
    pub(super) fn push_indexed(&mut self, idx: u32, inst: LiveInstance) {
        let v = &mut self.bucket_vecs[idx as usize];
        if v.is_empty() {
            self.touched.push(idx);
        }
        v.push(inst);
    }
}

impl LiveState {
    /// Synchronizes `self.ism_index` and `self.ism_batches_vec` when ISM topology changes;
    /// `<0.03 ms` sequential scan with zero allocations or HashMap lookups in steady state.
    pub(super) fn sync_ism_index(&mut self, mem: &RawProcessMemory, exe_base: u64) -> u32 {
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
        self.ism_index.batch_proj_min_dist_sq.clear();
        self.ism_index.batch_min_proj_ratio_sq.clear();
        self.ism_index.batch_flags.clear();

        let mut table_origin = [0.0f64; 3];
        let mut has_origin = false;
        struct PendingIsmBatch {
            mesh_key: u64,
            batch_idx: usize,
            eff_cull_sq: f32,
            max_rad_sq: f32,
            proj_min_dist_sq: f32,
            min_proj_ratio_sq: f32,
            flags: u8,
            inst_len: usize,
            n_chunks: usize,
            has_far_lod: bool,
            has_mid_lod: bool,
            near_tri_count: u32,
            close_shadow_buckets: Vec<PrecomputedBucketRef>,
            near_shadow_buckets: Vec<PrecomputedBucketRef>,
            mid_shadow_buckets: Vec<PrecomputedBucketRef>,
            mid_noshadow_buckets: Vec<PrecomputedBucketRef>,
            far_shadow_buckets: Vec<PrecomputedBucketRef>,
            far_noshadow_buckets: Vec<PrecomputedBucketRef>,
            shadow_only_near_buckets: Vec<PrecomputedBucketRef>,
            shadow_only_mid_buckets: Vec<PrecomputedBucketRef>,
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
            let is_ground_clutter = is_ground_clutter_name(&meta.mesh_name.to_ascii_lowercase());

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
            let (effective_cull_dist, proj_min_dist_sq, min_proj_ratio_sq) =
                compute_ism_batch_cull_policy(
                    meta_radius,
                    cached.max_rad_sq.sqrt(),
                    cached.end_cull_distance,
                    is_underwater_prop,
                    is_ground_clutter,
                );

            let Some(Some(meta)) = self.static_meshes.get(&batch.static_mesh_ptr) else {
                continue;
            };
            let has_far_lod = meta.far_sections.is_some();
            let has_mid_lod = meta.mid_sections.is_some();
            let near_tri_count = section_tri_count(&meta.near_sections) as u32;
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
            let (mid_shadow_buckets, mid_noshadow_buckets, shadow_only_mid_buckets) =
                if let Some(mid_secs) = meta.mid_sections.as_deref() {
                    let mid_key = batch.static_mesh_ptr | MID_LOD_KEY_BIT;
                    (
                        Self::precompute_buckets(
                            &mut self.bucket_pool,
                            &self.materials,
                            meta,
                            mid_key,
                            mid_secs,
                            override_mat0,
                            true,
                            false,
                            false,
                        ),
                        Self::precompute_buckets(
                            &mut self.bucket_pool,
                            &self.materials,
                            meta,
                            mid_key,
                            mid_secs,
                            override_mat0,
                            false,
                            false,
                            false,
                        ),
                        Self::precompute_buckets(
                            &mut self.bucket_pool,
                            &self.materials,
                            meta,
                            mid_key,
                            mid_secs,
                            override_mat0,
                            true,
                            false,
                            true,
                        ),
                    )
                } else {
                    (Vec::new(), Vec::new(), Vec::new())
                };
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
                proj_min_dist_sq,
                min_proj_ratio_sq,
                flags: u8::from(is_underwater_prop),
                inst_len,
                n_chunks,
                has_far_lod,
                has_mid_lod,
                near_tri_count,
                close_shadow_buckets,
                near_shadow_buckets,
                mid_shadow_buckets,
                mid_noshadow_buckets,
                far_shadow_buckets,
                far_noshadow_buckets,
                shadow_only_near_buckets,
                shadow_only_mid_buckets,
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
            self.ism_index
                .batch_proj_min_dist_sq
                .push(p.proj_min_dist_sq);
            self.ism_index
                .batch_min_proj_ratio_sq
                .push(p.min_proj_ratio_sq);
            self.ism_index.batch_flags.push(p.flags);
            pending_batch_indices.push(p.batch_idx);
            self.ism_index.entries.push(IsmIndexEntry {
                inst_start,
                inst_end: total_packed_insts,
                chunk_start,
                chunk_end: total_packed_chunks,
                has_far_lod: p.has_far_lod,
                has_mid_lod: p.has_mid_lod,
                near_tri_count: p.near_tri_count,
                close_shadow_buckets: p.close_shadow_buckets,
                near_shadow_buckets: p.near_shadow_buckets,
                mid_shadow_buckets: p.mid_shadow_buckets,
                mid_noshadow_buckets: p.mid_noshadow_buckets,
                far_shadow_buckets: p.far_shadow_buckets,
                far_noshadow_buckets: p.far_noshadow_buckets,
                shadow_only_near_buckets: p.shadow_only_near_buckets,
                shadow_only_mid_buckets: p.shadow_only_mid_buckets,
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
}

#[allow(clippy::too_many_arguments)]
pub(super) fn cull_ism_scene(
    ism_index: &IsmSceneIndex,
    ism_shards: &mut [IsmShardScratch],
    num_buckets: usize,
    camera: CameraSnapshot,
    frustum: &FrustumPlanes6,
    sun_frustum: &FrustumPlanes6,
    cull_underwater_rel_z: Option<f32>,
) -> (u32, u32, f64) {
    let t_ism = Instant::now();
    let mut ism_drawn = 0u32;
    let mut ism_behind_drawn = 0u32;
    if !ism_shards.is_empty() {
        let tx = (ism_index.table_origin[0] - camera.origin[0]) as f32;
        let ty = (ism_index.table_origin[1] - camera.origin[1]) as f32;
        let tz = (ism_index.table_origin[2] - camera.origin[2]) as f32;
        let table_cam_frustum = shift_frustum(frustum, [tx, ty, tz]);
        let table_sun_frustum = shift_frustum(sun_frustum, [tx, ty, tz]);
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
                    let proj_min_dist_sq = ism_index.batch_proj_min_dist_sq[bidx];
                    let min_proj_ratio_sq = ism_index.batch_min_proj_ratio_sq[bidx];
                    let is_underwater = (ism_index.batch_flags[bidx] & 1) != 0;

                    let mut need_cam = (cam_w & (1u64 << bit)) != 0;
                    if need_cam {
                        if (eff_cull_sq > 0.0 && min_dist_sq > eff_cull_sq)
                            || (min_dist_sq > proj_min_dist_sq
                                && max_rad_sq < min_dist_sq * min_proj_ratio_sq)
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
                            proj_min_dist_sq,
                            min_proj_ratio_sq,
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
                        let has_mid = entry.has_mid_lod;
                        let near_tris = entry.near_tri_count as usize;
                        let cs_b = &entry.close_shadow_buckets;
                        let ns_b = &entry.near_shadow_buckets;
                        let ms_b = &entry.mid_shadow_buckets;
                        let mn_b = &entry.mid_noshadow_buckets;
                        let fs_b = &entry.far_shadow_buckets;
                        let fn_b = &entry.far_noshadow_buckets;
                        // Stage 3B distance tiers: near < 25 m, mid 25..65 m, far > 65 m
                        // for high-tri meshes (legacy 95 m far threshold preserved when no
                        // mid tier exists). Near-branch behaviour is unchanged.
                        let target_for = |dist_sq: f32| -> &[PrecomputedBucketRef] {
                            match lod_tier_for_dist_sq(dist_sq, near_tris, has_mid, has_far) {
                                LodTier::Far => {
                                    if dist_sq <= SHADOW_CASCADE_DIST_SQ && !fs_b.is_empty() {
                                        fs_b
                                    } else {
                                        fn_b
                                    }
                                }
                                LodTier::Mid => {
                                    if dist_sq <= SHADOW_CASCADE_DIST_SQ {
                                        if ms_b.is_empty() { ns_b } else { ms_b }
                                    } else if mn_b.is_empty() {
                                        fn_b
                                    } else {
                                        mn_b
                                    }
                                }
                                LodTier::Near => {
                                    if dist_sq <= NEAR_SHADOW_DIST_SQ {
                                        cs_b
                                    } else if dist_sq <= SHADOW_CASCADE_DIST_SQ {
                                        ns_b
                                    } else {
                                        fn_b
                                    }
                                }
                            }
                        };
                        let tier_min =
                            lod_tier_for_dist_sq(min_dist_sq, near_tris, has_mid, has_far);
                        let tier_max =
                            lod_tier_for_dist_sq(max_dist_sq, near_tris, has_mid, has_far);
                        let uniform_target = if tier_min == tier_max {
                            let t: Option<&[PrecomputedBucketRef]> = match tier_min {
                                LodTier::Far => Some(if max_dist_sq <= SHADOW_CASCADE_DIST_SQ {
                                    target_for(min_dist_sq)
                                } else {
                                    fn_b.as_slice()
                                }),
                                LodTier::Mid => {
                                    if (min_dist_sq <= SHADOW_CASCADE_DIST_SQ)
                                        == (max_dist_sq <= SHADOW_CASCADE_DIST_SQ)
                                    {
                                        Some(target_for(min_dist_sq))
                                    } else {
                                        None
                                    }
                                }
                                LodTier::Near => {
                                    if max_dist_sq <= NEAR_SHADOW_DIST_SQ {
                                        Some(cs_b.as_slice())
                                    } else if min_dist_sq > NEAR_SHADOW_DIST_SQ
                                        && max_dist_sq <= SHADOW_CASCADE_DIST_SQ
                                    {
                                        Some(ns_b.as_slice())
                                    } else if min_dist_sq > SHADOW_CASCADE_DIST_SQ {
                                        Some(fn_b.as_slice())
                                    } else {
                                        None
                                    }
                                }
                            };
                            t.filter(|s| !s.is_empty())
                        } else {
                            None
                        };

                        if let Some(target) = uniform_target {
                            for &bref in target {
                                let dst = &mut shard.bucket_vecs[bref.bucket_idx as usize];
                                if dst.is_empty() {
                                    shard.touched.push(bref.bucket_idx);
                                }
                                dst.reserve(cam_vis);
                                for w in 0..words {
                                    let mut bits = shard.cull_masks[w];
                                    while bits != 0 {
                                        let b = bits.trailing_zeros() as usize;
                                        bits &= bits - 1;
                                        let mut rows = ism_index.all_rel_rows[s + w * 64 + b];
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
                                    let target = target_for(dist_sq);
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
                        let has_mid = entry.has_mid_lod;
                        let near_tris = entry.near_tri_count as usize;
                        let sn_b = &entry.shadow_only_near_buckets;
                        let sm_b = &entry.shadow_only_mid_buckets;
                        let sf_b = &entry.shadow_only_far_buckets;
                        let uniform_target = if has_mid
                            && near_tris > HIGH_TRI_LOD_MIN_TRIS
                            && min_dist_sq >= MID_LOD_DIST_SQ
                            && max_dist_sq < FAR_LOD_DIST_SQ
                            && !sm_b.is_empty()
                        {
                            Some(sm_b.as_slice())
                        } else if max_dist_sq < SHADOW_BEHIND_NEAR_DIST_SQ || !has_far {
                            Some(sn_b.as_slice())
                        } else if min_dist_sq >= SHADOW_BEHIND_NEAR_DIST_SQ {
                            Some(sf_b.as_slice())
                        } else {
                            None
                        };
                        if let Some(target) = uniform_target {
                            let mut emitted = 0u32;
                            for (ti, &bref) in target.iter().enumerate() {
                                let dst = &mut shard.bucket_vecs[bref.bucket_idx as usize];
                                let was_empty = dst.is_empty();
                                dst.reserve(sun_vis);
                                for w in 0..words {
                                    let mut bits =
                                        shard.sun_cull_masks[w] & !shard.cull_masks[w];
                                    while bits != 0 {
                                        let b = bits.trailing_zeros() as usize;
                                        bits &= bits - 1;
                                        let mut rows = ism_index.all_rel_rows[s + w * 64 + b];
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
                                let mut bits = shard.sun_cull_masks[w] & !shard.cull_masks[w];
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
                                    let target = if has_mid
                                        && near_tris > HIGH_TRI_LOD_MIN_TRIS
                                        && dist_sq >= MID_LOD_DIST_SQ
                                        && dist_sq < FAR_LOD_DIST_SQ
                                        && !sm_b.is_empty()
                                    {
                                        sm_b
                                    } else if dist_sq < SHADOW_BEHIND_NEAR_DIST_SQ || !has_far {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::live::{frustum_from_col_major, SHADOW_HALF_EXTENT_CM};
    use ark_vk_renderer::live::build_sun_ortho_zup;
    use ark_vk_renderer::math::Mat4;

    #[test]
    fn beach_pebbles_and_twigs_retained_within_45m_and_culled_far() {
        // 8 cm beach pebble ISM batch with instances at 12 m, 25 m, 44 m, and 65 m in front of camera.
        let (eff_cull, proj_min_d2, min_proj_r2) =
            compute_ism_batch_cull_policy(8.0, 8.0, 0.0, false, true);
        assert!(eff_cull >= 4_500.0);
        assert_eq!(proj_min_d2, CLUTTER_NEAR_PROTECT_DIST_SQ);
        assert!(min_proj_r2 < ISM_MIN_PROJ_RATIO_SQ);

        let distances_cm = [1_200.0f32, 2_500.0, 4_400.0, 6_500.0];
        let n = distances_cm.len();
        let mut all_aabbs = AabbSoa::zeroed(n);
        let mut all_rad_sq = AlignedBuf::zeroed(n);
        let mut all_rel_rows = Vec::with_capacity(n);
        for (i, &x) in distances_cm.iter().enumerate() {
            all_aabbs.cx[i] = x;
            all_aabbs.cy[i] = 0.0;
            all_aabbs.cz[i] = 0.0;
            all_aabbs.ex[i] = 5.0;
            all_aabbs.ey[i] = 5.0;
            all_aabbs.ez[i] = 5.0;
            all_rad_sq[i] = 8.0 * 8.0;
            all_rel_rows.push([
                [1.0, 0.0, 0.0, x],
                [0.0, 1.0, 0.0, 0.0],
                [0.0, 0.0, 1.0, 0.0],
            ]);
        }

        let mut batch_aabbs = AabbSoa::zeroed(1);
        batch_aabbs.cx[0] = 3_850.0;
        batch_aabbs.ex[0] = 2_700.0;
        batch_aabbs.ey[0] = 50.0;
        batch_aabbs.ez[0] = 50.0;

        let bref = PrecomputedBucketRef {
            bucket_idx: 0,
            tint: [1.0; 4],
            mat_params: [0.0; 4],
        };
        let index = IsmSceneIndex {
            source_keys: Vec::new(),
            table_origin: [0.0; 3],
            shard_ranges: vec![(0, 1)],
            batch_aabbs,
            batch_eff_cull_sq: vec![eff_cull * eff_cull],
            batch_max_rad_sq: vec![8.0 * 8.0],
            batch_proj_min_dist_sq: vec![proj_min_d2],
            batch_min_proj_ratio_sq: vec![min_proj_r2],
            batch_flags: vec![0],
            all_aabbs,
            all_rad_sq,
            all_rel_rows,
            chunk_aabbs: AabbSoa::zeroed(0),
            chunk_max_rad_sq: Vec::new(),
            entries: vec![IsmIndexEntry {
                inst_start: 0,
                inst_end: n,
                chunk_start: 0,
                chunk_end: 0,
                has_far_lod: false,
                has_mid_lod: false,
                near_tri_count: 0,
                close_shadow_buckets: vec![bref],
                near_shadow_buckets: vec![bref],
                mid_shadow_buckets: Vec::new(),
                mid_noshadow_buckets: Vec::new(),
                far_shadow_buckets: Vec::new(),
                far_noshadow_buckets: vec![bref],
                shadow_only_near_buckets: Vec::new(),
                shadow_only_mid_buckets: Vec::new(),
                shadow_only_far_buckets: Vec::new(),
            }],
        };

        let vp: Mat4 = [
            [0.0, 0.0, 0.0, 1.0],
            [1.0, 0.0, 0.0, 0.0],
            [0.0, 1.777, 0.0, 0.0],
            [0.0, 0.0, 10.0, 0.0],
        ];
        let cam_frustum = frustum_from_col_major(&vp);
        let sun_vp = build_sun_ortho_zup([0.4, -0.3, 0.85], SHADOW_HALF_EXTENT_CM, 22_000.0);
        let sun_frustum = frustum_from_col_major(&sun_vp);
        let cam = CameraSnapshot {
            origin: [0.0; 3],
            projection: [0.0; 16],
            view: [0.0; 16],
        };
        let mut shards = vec![IsmShardScratch::default()];
        let (drawn, _, _) =
            cull_ism_scene(&index, &mut shards, 1, cam, &cam_frustum, &sun_frustum, None);
        // Instances at 12 m, 25 m, and 44 m MUST all survive; 65 m instance MUST be culled!
        assert_eq!(drawn, 3);
        let xs: Vec<f32> = shards[0].bucket_vecs[0]
            .iter()
            .map(|inst| inst.rows[0][3])
            .collect();
        assert_eq!(xs, vec![1_200.0, 2_500.0, 4_400.0]);
    }
}

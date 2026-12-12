//! Rayon-parallel contiguous AVX2+FMA `IsmSceneIndex` synchronization, hierarchical 64-instance
//! chunk culling, and per-shard lock-free draw bucket emission.
//!
//! Split (Stage U4.1): this module holds shared types/policy; `sync` rebuilds the index,
//! `cull` emits draws, `tests` holds unit tests — each file <= 950 lines.

#[cfg(test)]
mod tests;

mod cull;
mod sync;

pub(super) use cull::cull_ism_scene;

use std::time::Instant;

use rayon::prelude::*;

use ark_simd::aligned::{has_avx2_fma, AlignedBuf};
use ark_simd::frustum::{mask_word_count, AabbSoa, CullFilterParams, FrustumPlanes6};
use ark_ue_bridge::host_abi::CameraSnapshot;
use ark_ue_bridge::live_mesh::landscape::clutter::{
    landscape_proxy_ptrs_for_tiles, read_landscape_foliage_hism_batches, LandscapeFoliageHismStats,
};
use ark_ue_bridge::live_mesh::landscape::recommended_clutter_proj_ratio_sq;
use ark_ue_bridge::live_mesh::{read_ism_batch, read_ism_cull_distances, read_override_materials};
use ark_ue_bridge::RawProcessMemory;
use ark_vk_renderer::live::LiveInstance;

use super::cache_mesh::{
    build_cached_ism_batch, is_ground_clutter_name, lod_tier_for_dist_sq, section_tri_count, LodTier,
};
use super::{
    rotation_scale_3x3, shift_frustum, Affine, LiveState, PrecomputedBucketRef, FAR_LOD_KEY_BIT, ISM_MIN_PROJ_RATIO_SQ,
    ISM_PROJ_MIN_DIST_SQ, MID_LOD_KEY_BIT, NEAR_SHADOW_DIST_SQ, NUM_ISM_SHARDS, SHADOW_CASCADE_DIST_SQ,
    SHADOW_CASTER_MIN_RAD_SQ, SMALL_ISM_DEFAULT_CULL_CM,
};

/// Coarsest available buckets for a `shadow_only` (behind-camera, shadow-map-only) draw
/// (Stage U4.1): far if present, else mid, else near. `has_far`/`has_mid` gate the
/// far/mid buckets because ISM precomputes a near-derived `shadow_only_far` fallback
/// when no far section exists. Soft blurred shadows cannot distinguish full near detail.
#[inline]
pub(super) fn shadow_only_coarse_buckets<'a>(
    near: &'a [PrecomputedBucketRef],
    mid: &'a [PrecomputedBucketRef],
    far: &'a [PrecomputedBucketRef],
    has_mid: bool,
    has_far: bool,
) -> &'a [PrecomputedBucketRef] {
    if has_far && !far.is_empty() {
        far
    } else if has_mid && !mid.is_empty() {
        mid
    } else {
        near
    }
}

/// Distance-tiered `shadow_only` buckets (Stage V3.1): casters inside the near
/// shadow cascade (`<= NEAR_SHADOW_DIST_SQ`, `live.wgsl` samples near-only for
/// `edge_n < 0.78`) MUST emit `shadow_only_near` (`near_shadow = true`) buckets or
/// they never reach Pass 1A and cast no shadow on the foreground beach / 1P hands.
/// Beyond that radius the coarsest tier (`far > mid > near`) stays correct.
#[inline]
pub(super) fn shadow_only_buckets_for_dist_sq<'a>(
    dist_sq: f32,
    near: &'a [PrecomputedBucketRef],
    mid: &'a [PrecomputedBucketRef],
    far: &'a [PrecomputedBucketRef],
    has_mid: bool,
    has_far: bool,
) -> &'a [PrecomputedBucketRef] {
    if dist_sq <= NEAR_SHADOW_DIST_SQ && !near.is_empty() {
        near
    } else {
        shadow_only_coarse_buckets(near, mid, far, has_mid, has_far)
    }
}

/// Near-field protection radius (`45 m`) inside which small ground clutter (beach pebbles,
/// twigs, driftwood, grass tufts, shoreline stones) is NEVER dropped by projected-radius culling.
pub(super) const CLUTTER_NEAR_PROTECT_DIST_CM: f32 = 4_500.0;
pub(super) const CLUTTER_NEAR_PROTECT_DIST_SQ: f32 = CLUTTER_NEAR_PROTECT_DIST_CM * CLUTTER_NEAR_PROTECT_DIST_CM;
/// Default end-cull distance (`48 m`) for small beach/ground clutter with no UE5 cull distance.
const CLUTTER_DEFAULT_END_CULL_CM: f32 = 4_800.0;
/// Mesh radius threshold (`< 45 cm`) matching Track 3's `recommended_clutter_proj_ratio_sq`.
const CLUTTER_SMALL_RADIUS_CM: f32 = 45.0;
/// Maximum radius (`120 cm`) for named beach/ground clutter props (driftwood, small rocks, tufts).
const CLUTTER_NAMED_MAX_RADIUS_CM: f32 = 120.0;
/// Tree-sized ISM floor (`500 cm` bounding radius: palms / canopy trees): a cooked
/// UE `InstanceEndCullDistance` of ~100-200 m culled far-shore `BigPalm_SM` /
/// `Palm01_SM` at `120-400 m` in `island-zmQmnh` while larger deciduous canopies
/// (no/short end-cull) drew behind them. Floor tree end-cull at `450 m`; the
/// projected-radius gate still bounds draws (`radius / 0.011`).
pub(super) const TREE_ISM_MIN_RADIUS_CM: f32 = 500.0;
pub(super) const TREE_ISM_MIN_END_CULL_CM: f32 = 45_000.0;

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
    is_landscape_foliage: bool,
) -> (f32, f32, f32) {
    let min_rad = meta_radius_cm.min(max_inst_rad_cm);
    // Stage V3.3: real `ALandscapeProxy::FoliageComponents` HISM batches are
    // ground clutter by construction (beach pebbles, driftwood, shells) even
    // when the mesh name matches no clutter heuristic — otherwise a 15 cm
    // pebble (`r/d = 0.0083` at 18 m) dies under the coarse `0.011^2` gate
    // beyond `ISM_PROJ_MIN_DIST_SQ` (~11 m). Foliage batches get the same
    // `< 45 m` near-protection as named clutter.
    let is_small_clutter = !is_underwater_prop
        && ((min_rad > 0.0 && min_rad < CLUTTER_SMALL_RADIUS_CM)
            || ((is_ground_clutter || is_landscape_foliage) && meta_radius_cm <= CLUTTER_NAMED_MAX_RADIUS_CM));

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
        if meta_radius_cm >= TREE_ISM_MIN_RADIUS_CM {
            end_cull_distance_cm.max(TREE_ISM_MIN_END_CULL_CM)
        } else {
            end_cull_distance_cm
        }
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
        (effective_cull_dist, ISM_PROJ_MIN_DIST_SQ, ISM_MIN_PROJ_RATIO_SQ)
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

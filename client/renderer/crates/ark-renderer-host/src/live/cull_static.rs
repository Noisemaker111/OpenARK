//! O(1) incremental `StaticSceneIndex` synchronization and AVX2 frustum + shadow culling.

use std::time::Instant;

use ark_simd::aligned::AlignedBuf;
use ark_simd::frustum::{frustum_cull_aabb_filtered_soa, mask_word_count, AabbSoa, CullFilterParams, FrustumPlanes6};
use ark_ue_bridge::host_abi::CameraSnapshot;
use ark_ue_bridge::live_mesh::landscape::recommended_clutter_proj_ratio_sq;
use ark_ue_bridge::live_mesh::read_override_materials;
use ark_ue_bridge::RawProcessMemory;
use ark_vk_renderer::live::LiveInstance;

use super::cache_mesh::{lod_tier_for_dist_sq, section_tri_count, LodTier};
use super::{
    shift_frustum, transform_rows, world_aabb, Affine, FlatBucketPool, LiveState, PrecomputedBucketRef,
    FAR_LOD_KEY_BIT, MID_LOD_KEY_BIT, NEAR_SHADOW_DIST_SQ, SHADOW_CASCADE_DIST_SQ, SHADOW_CASTER_MIN_RAD_SQ,
    STATIC_MIN_PROJ_RATIO_SQ,
};

/// Coarsest available buckets for a `shadow_only` (behind-camera, shadow-map-only) draw
/// (Stage U4.1): far if present, else mid, else near. Soft blurred shadows cannot
/// distinguish full near detail, so coarse casters cut shadow vertex work at any distance.
#[inline]
fn shadow_only_coarse_buckets<'a>(entry: &'a StaticIndexEntry) -> &'a [PrecomputedBucketRef] {
    if !entry.shadow_only_far_buckets.is_empty() {
        &entry.shadow_only_far_buckets
    } else if !entry.shadow_only_mid_buckets.is_empty() {
        &entry.shadow_only_mid_buckets
    } else {
        &entry.shadow_only_near_buckets
    }
}

/// Distance-tiered `shadow_only` buckets (Stage V3.1, mirrors ISM): inside the
/// near cascade the caster MUST emit `shadow_only_near` (`near_shadow = true`)
/// or Pass 1A never sees it; beyond it the coarsest tier applies.
#[inline]
fn shadow_only_buckets_for_dist_sq<'a>(
    entry: &'a StaticIndexEntry,
    dist_sq: f32,
) -> &'a [PrecomputedBucketRef] {
    if dist_sq <= NEAR_SHADOW_DIST_SQ && !entry.shadow_only_near_buckets.is_empty() {
        &entry.shadow_only_near_buckets
    } else {
        shadow_only_coarse_buckets(entry)
    }
}

/// Folds one water-plane surface elevation (cm) into `current`, keeping the LOWEST finite
/// elevation. The ocean surface (`-14460.2 cm` on TheIsland_WP) must win over any higher
/// inland/zone water plane (`-5000.0 cm` `AWaterZone` reference) regardless of statics
/// iteration order; first-plane-wins previously poisoned landscape clutter generation
/// (beach scatter floated ~95 m above the shoreline and was distance-culled to `0` drawn).
#[inline]
pub(super) fn consider_water_plane_z(current: &mut Option<f64>, z: f64) {
    if z.is_finite() {
        *current = Some(match *current {
            Some(prev) => prev.min(z),
            None => z,
        });
    }
}

/// Near-field protection radius (`45 m`) inside which small static ground props (beach pebbles,
/// twigs, driftwood, shoreline stones) are NEVER dropped by projected-radius culling.
const STATIC_NEAR_CLUTTER_PROTECT_DIST_CM: f32 = 4_500.0;
const STATIC_NEAR_CLUTTER_PROTECT_DIST_SQ: f32 =
    STATIC_NEAR_CLUTTER_PROTECT_DIST_CM * STATIC_NEAR_CLUTTER_PROTECT_DIST_CM;

/// Fingerprint of a static mesh slot in `self.statics` for `<0.02 ms` steady-state dirty detection.
#[derive(Clone, Copy, PartialEq)]
pub(super) struct StaticSourceKey {
    pub(super) component_ptr: u64,
    pub(super) static_mesh_ptr: u64,
    pub(super) translation_xyz: [f64; 3],
    pub(super) vis_flags: u8,
}

pub(super) struct StaticIndexEntry {
    pub(super) source_idx: usize,
    pub(super) local_center: [f32; 3],
    pub(super) local_extent: [f32; 3],
    pub(super) rel_rows: Affine,
    pub(super) is_underwater_prop: bool,
    pub(super) is_hlod: bool,
    pub(super) is_giant_dome: bool,
    pub(super) has_mid_lod: bool,
    pub(super) near_tri_count: u32,
    pub(super) close_shadow_buckets: Vec<PrecomputedBucketRef>,
    pub(super) near_shadow_buckets: Vec<PrecomputedBucketRef>,
    pub(super) near_noshadow_buckets: Vec<PrecomputedBucketRef>,
    pub(super) mid_shadow_buckets: Vec<PrecomputedBucketRef>,
    pub(super) mid_noshadow_buckets: Vec<PrecomputedBucketRef>,
    pub(super) far_shadow_buckets: Vec<PrecomputedBucketRef>,
    pub(super) far_noshadow_buckets: Vec<PrecomputedBucketRef>,
    pub(super) shadow_only_near_buckets: Vec<PrecomputedBucketRef>,
    pub(super) shadow_only_mid_buckets: Vec<PrecomputedBucketRef>,
    pub(super) shadow_only_far_buckets: Vec<PrecomputedBucketRef>,
}

/// Persistent flat SoA index of all static meshes (eliminates per-frame quaternion math & HashMap lookups!).
pub(super) struct StaticSceneIndex {
    pub(super) source_keys: Vec<StaticSourceKey>,
    pub(super) table_origin: [f64; 3],
    pub(super) aabbs: AabbSoa,
    pub(super) rad_sq: AlignedBuf<f32>,
    pub(super) entries: Vec<StaticIndexEntry>,
    pub(super) water_plane_z: Option<f64>,
    pub(super) visible_input_count: u32,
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

impl LiveState {
    /// Synchronizes `self.static_index` when static mesh topology or transforms change;
    /// `<0.02 ms` O(1) incremental update when only moving actors' transforms change!
    pub(super) fn sync_static_index(&mut self, mem: &RawProcessMemory, exe_base: u64) {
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
                    if self.static_index.source_keys[src].translation_xyz != pod.transform.translation_xyz {
                        self.static_index.source_keys[src].translation_xyz = pod.transform.translation_xyz;
                        let rel_rows = transform_rows(pod.transform, origin);
                        let (wc, we, radius) = world_aabb(rel_rows, entry.local_center, entry.local_extent);
                        if wc[0].is_finite() && wc[1].is_finite() && wc[2].is_finite() && radius.is_finite() {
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
            self.static_index.visible_input_count = self.static_index.visible_input_count.saturating_add(1);

            let (is_water, skip_vol, is_hlod, is_underwater, local_center, local_extent, has_mid_lod, near_tri_count) = {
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
                    meta.mid_sections.is_some(),
                    section_tri_count(&meta.near_sections) as u32,
                )
            };
            if is_water {
                // Keep the LOWEST ocean surface across ALL water planes (zone plane at
                // `-5000.0` iterated first must never shadow the ocean at `-14460.2`).
                consider_water_plane_z(&mut self.static_index.water_plane_z, pod.transform.translation_xyz[2]);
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
            if !wc[0].is_finite() || !wc[1].is_finite() || !wc[2].is_finite() || !radius.is_finite() {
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
            let (mid_shadow_buckets, mid_noshadow_buckets, shadow_only_mid_buckets) =
                if let Some(mid_secs) = meta.mid_sections.as_deref() {
                    let mid_key = pod.static_mesh_ptr | MID_LOD_KEY_BIT;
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
                has_mid_lod,
                near_tri_count,
                close_shadow_buckets,
                near_shadow_buckets,
                near_noshadow_buckets,
                mid_shadow_buckets,
                mid_noshadow_buckets,
                far_shadow_buckets,
                far_noshadow_buckets,
                shadow_only_near_buckets,
                shadow_only_mid_buckets,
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
}

#[allow(clippy::too_many_arguments)]
pub(super) fn cull_static_scene(
    static_index: &StaticSceneIndex,
    camera: CameraSnapshot,
    frustum: &FrustumPlanes6,
    sun_frustum: &FrustumPlanes6,
    cull_underwater_rel_z: Option<f32>,
    cull_masks: &mut Vec<u64>,
    sun_cull_masks: &mut Vec<u64>,
    bucket_pool: &mut FlatBucketPool,
) -> (u32, u32, f64) {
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
        let local_cam = shift_frustum(frustum, [sx, sy, sz]);
        let local_sun = shift_frustum(sun_frustum, [sx, sy, sz]);

        let far_static_proj_ratio_sq =
            recommended_clutter_proj_ratio_sq(10.0, STATIC_NEAR_CLUTTER_PROTECT_DIST_CM).min(STATIC_MIN_PROJ_RATIO_SQ);
        let cam_filter = CullFilterParams {
            cam_offset: [sx, sy, sz],
            max_dist_sq: f32::INFINITY,
            proj_min_dist_sq: STATIC_NEAR_CLUTTER_PROTECT_DIST_SQ,
            min_proj_ratio_sq: far_static_proj_ratio_sq,
            min_top_z: cull_underwater_rel_z.map(|uz| uz - sz).unwrap_or(f32::NEG_INFINITY),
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
                    // Stage 3B distance tiers (near < 25 m, mid 25..65 m, far > 65 m for
                    // high-tri meshes with both tiers; legacy 95 m far preserved otherwise).
                    let tier = lod_tier_for_dist_sq(
                        dist_sq,
                        entry.near_tri_count as usize,
                        entry.has_mid_lod,
                        !entry.far_noshadow_buckets.is_empty(),
                    );
                    let buckets = match tier {
                        LodTier::Far => {
                            // Empty far buckets (all far materials skipped) fall back
                            // down-tier instead of culling the instance outright.
                            if dist_sq <= SHADOW_CASCADE_DIST_SQ && !entry.far_shadow_buckets.is_empty() {
                                &entry.far_shadow_buckets
                            } else if !entry.far_noshadow_buckets.is_empty() {
                                &entry.far_noshadow_buckets
                            } else if !entry.mid_noshadow_buckets.is_empty() {
                                &entry.mid_noshadow_buckets
                            } else {
                                &entry.near_noshadow_buckets
                            }
                        }
                        LodTier::Mid => {
                            if dist_sq <= SHADOW_CASCADE_DIST_SQ {
                                if entry.mid_shadow_buckets.is_empty() {
                                    &entry.near_shadow_buckets
                                } else {
                                    &entry.mid_shadow_buckets
                                }
                            } else if entry.mid_noshadow_buckets.is_empty() {
                                &entry.near_noshadow_buckets
                            } else {
                                &entry.mid_noshadow_buckets
                            }
                        }
                        LodTier::Near => {
                            if dist_sq <= NEAR_SHADOW_DIST_SQ {
                                &entry.close_shadow_buckets
                            } else if dist_sq <= SHADOW_CASCADE_DIST_SQ {
                                &entry.near_shadow_buckets
                            } else {
                                &entry.near_noshadow_buckets
                            }
                        }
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

                // Behind-camera static shadow-only casters within the far cascade!
                let mut shadow_only_bits = sun_cull_masks[w] & !cam_word;
                while shadow_only_bits != 0 {
                    let b = shadow_only_bits.trailing_zeros() as usize;
                    shadow_only_bits &= shadow_only_bits - 1;
                    let idx = w * 64 + b;
                    let entry = &static_index.entries[idx];
                    if entry.is_underwater_prop || entry.is_giant_dome || entry.is_hlod {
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
                    // Stage V3.1: near-cascade casters emit `shadow_only_near`;
                    // coarsest tier beyond `NEAR_SHADOW_DIST_SQ`.
                    let buckets = shadow_only_buckets_for_dist_sq(entry, dist_sq);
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::live::{frustum_from_col_major, DrawBucketKey, SHADOW_HALF_EXTENT_CM};
    use ark_vk_renderer::live::build_sun_ortho_zup;
    use ark_vk_renderer::math::Mat4;

    #[test]
    fn static_beach_pebbles_and_twigs_retained_within_45m_and_culled_far() {
        // 6 cm static beach pebbles at 12 m, 30 m, 44 m (MUST stay visible) and 200 m (MUST cull).
        let distances_cm = [1_200.0f32, 3_000.0, 4_400.0, 20_000.0];
        let n = distances_cm.len();
        let mut aabbs = AabbSoa::zeroed(n);
        let mut rad_sq = AlignedBuf::zeroed(n);
        let mut pool = FlatBucketPool::default();
        let bidx = pool.intern(DrawBucketKey {
            alpha_masked: false,
            cast_shadow: true,
            near_shadow: true,
            shadow_only: false,
            mesh_key: 0x1000,
            section_first_index: 0,
            section_index_count: 12,
            texture_key: 0,
            two_sided: false,
        });
        let bref = PrecomputedBucketRef {
            bucket_idx: bidx,
            tint: [1.0; 4],
            mat_params: [0.0; 4],
        };
        let mut entries = Vec::with_capacity(n);
        for (i, &x) in distances_cm.iter().enumerate() {
            aabbs.cx[i] = x;
            aabbs.cy[i] = 0.0;
            aabbs.cz[i] = 0.0;
            aabbs.ex[i] = 4.0;
            aabbs.ey[i] = 4.0;
            aabbs.ez[i] = 4.0;
            rad_sq[i] = 6.0 * 6.0;
            entries.push(StaticIndexEntry {
                source_idx: i,
                local_center: [0.0; 3],
                local_extent: [4.0; 3],
                rel_rows: [[1.0, 0.0, 0.0, x], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0]],
                is_underwater_prop: false,
                is_hlod: false,
                is_giant_dome: false,
                has_mid_lod: false,
                near_tri_count: 0,
                close_shadow_buckets: vec![bref],
                near_shadow_buckets: vec![bref],
                near_noshadow_buckets: vec![bref],
                mid_shadow_buckets: Vec::new(),
                mid_noshadow_buckets: Vec::new(),
                far_shadow_buckets: Vec::new(),
                far_noshadow_buckets: Vec::new(),
                shadow_only_near_buckets: Vec::new(),
                shadow_only_mid_buckets: Vec::new(),
                shadow_only_far_buckets: Vec::new(),
            });
        }

        let static_index = StaticSceneIndex {
            source_keys: Vec::new(),
            table_origin: [0.0; 3],
            aabbs,
            rad_sq,
            entries,
            water_plane_z: None,
            visible_input_count: n as u32,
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
        let mut cmask = Vec::new();
        let mut smask = Vec::new();
        let (drawn, _, _) = cull_static_scene(
            &static_index,
            cam,
            &cam_frustum,
            &sun_frustum,
            None,
            &mut cmask,
            &mut smask,
            &mut pool,
        );
        // 12 m, 30 m, 44 m pebbles MUST all survive; 200 m pebble MUST be culled by far ratio!
        assert_eq!(drawn, 3);
        let xs: Vec<f32> = pool.vecs[bidx as usize].iter().map(|inst| inst.rows[0][3]).collect();
        assert_eq!(xs, vec![1_200.0, 3_000.0, 4_400.0]);
    }

    #[test]
    fn high_tri_rock_selects_near_mid_far_buckets_by_distance() {
        // Stage 3B/3C.3: a 15,374-tri rock static must emit near buckets at 10 m,
        // mid buckets at 60 m, and far buckets at 130 m (55/120 m thresholds).
        let distances_cm = [1_000.0f32, 6_000.0, 13_000.0];
        let n = distances_cm.len();
        let mut aabbs = AabbSoa::zeroed(n);
        let mut rad_sq = AlignedBuf::zeroed(n);
        let mut pool = FlatBucketPool::default();
        let mk_bidx = |pool: &mut FlatBucketPool, key: u64| {
            pool.intern(DrawBucketKey {
                alpha_masked: false,
                cast_shadow: true,
                near_shadow: true,
                shadow_only: false,
                mesh_key: key,
                section_first_index: 0,
                section_index_count: 12,
                texture_key: 0,
                two_sided: false,
            })
        };
        let near_idx = mk_bidx(&mut pool, 0x3000);
        let mid_idx = mk_bidx(&mut pool, 0x3001);
        let far_idx = mk_bidx(&mut pool, 0x3002);
        let mk_bref = |bucket_idx| PrecomputedBucketRef {
            bucket_idx,
            tint: [1.0; 4],
            mat_params: [0.0; 4],
        };
        let (near_b, mid_b, far_b) = (mk_bref(near_idx), mk_bref(mid_idx), mk_bref(far_idx));
        let mut entries = Vec::with_capacity(n);
        for (i, &x) in distances_cm.iter().enumerate() {
            aabbs.cx[i] = x;
            aabbs.ex[i] = 100.0;
            aabbs.ey[i] = 100.0;
            aabbs.ez[i] = 100.0;
            rad_sq[i] = 300.0 * 300.0;
            entries.push(StaticIndexEntry {
                source_idx: i,
                local_center: [0.0; 3],
                local_extent: [100.0; 3],
                rel_rows: [[1.0, 0.0, 0.0, x], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0]],
                is_underwater_prop: false,
                is_hlod: false,
                is_giant_dome: false,
                has_mid_lod: true,
                near_tri_count: 15_374,
                close_shadow_buckets: vec![near_b],
                near_shadow_buckets: vec![near_b],
                near_noshadow_buckets: vec![near_b],
                mid_shadow_buckets: vec![mid_b],
                mid_noshadow_buckets: vec![mid_b],
                far_shadow_buckets: vec![far_b],
                far_noshadow_buckets: vec![far_b],
                shadow_only_near_buckets: Vec::new(),
                shadow_only_mid_buckets: Vec::new(),
                shadow_only_far_buckets: Vec::new(),
            });
        }
        let static_index = StaticSceneIndex {
            source_keys: Vec::new(),
            table_origin: [0.0; 3],
            aabbs,
            rad_sq,
            entries,
            water_plane_z: None,
            visible_input_count: n as u32,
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
        let mut cmask = Vec::new();
        let mut smask = Vec::new();
        let (drawn, _, _) = cull_static_scene(
            &static_index,
            cam,
            &cam_frustum,
            &sun_frustum,
            None,
            &mut cmask,
            &mut smask,
            &mut pool,
        );
        assert_eq!(drawn, 3);
        assert_eq!(pool.vecs[near_idx as usize].len(), 1, "10 m rock must use near LOD");
        assert_eq!(pool.vecs[mid_idx as usize].len(), 1, "60 m rock must use mid LOD");
        assert_eq!(pool.vecs[far_idx as usize].len(), 1, "130 m rock must use far LOD");
        assert_eq!(pool.vecs[near_idx as usize][0].rows[0][3], 1_000.0);
        assert_eq!(pool.vecs[mid_idx as usize][0].rows[0][3], 6_000.0);
        assert_eq!(pool.vecs[far_idx as usize][0].rows[0][3], 13_000.0);
    }

    #[test]
    fn shadow_only_selects_far_else_mid_else_near() {
        // Stage U4.1/V3.1: beyond the near cascade shadow-only draws use the
        // coarsest present tier; inside it the near tier always wins.
        let mk_entry = |near: u32, mid: Vec<u32>, far: Vec<u32>| {
            let bref = |bucket_idx| PrecomputedBucketRef {
                bucket_idx,
                tint: [1.0; 4],
                mat_params: [0.0; 4],
            };
            let to_brefs = |idxs: Vec<u32>| idxs.into_iter().map(bref).collect::<Vec<_>>();
            StaticIndexEntry {
                source_idx: 0,
                local_center: [0.0; 3],
                local_extent: [1.0; 3],
                rel_rows: [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0]],
                is_underwater_prop: false,
                is_hlod: false,
                is_giant_dome: false,
                has_mid_lod: false,
                near_tri_count: 0,
                close_shadow_buckets: Vec::new(),
                near_shadow_buckets: Vec::new(),
                near_noshadow_buckets: Vec::new(),
                mid_shadow_buckets: Vec::new(),
                mid_noshadow_buckets: Vec::new(),
                far_shadow_buckets: Vec::new(),
                far_noshadow_buckets: Vec::new(),
                shadow_only_near_buckets: vec![bref(near)],
                shadow_only_mid_buckets: to_brefs(mid),
                shadow_only_far_buckets: to_brefs(far),
            }
        };
        let idxs = |e: &StaticIndexEntry| {
            shadow_only_coarse_buckets(e)
                .iter()
                .map(|b| b.bucket_idx)
                .collect::<Vec<_>>()
        };
        assert_eq!(idxs(&mk_entry(1, vec![2], vec![3])), vec![3], "far wins");
        assert_eq!(idxs(&mk_entry(1, vec![2], vec![])), vec![2], "mid when no far");
        assert_eq!(idxs(&mk_entry(1, vec![], vec![])), vec![1], "near when neither");
        // V3.1 tiering: 10 m inside the near cascade -> near tier even with far
        // present; 70 m -> coarse (far) tier.
        let tier = |e: &StaticIndexEntry, dist_cm: f32| {
            shadow_only_buckets_for_dist_sq(e, dist_cm * dist_cm)
                .iter()
                .map(|b| b.bucket_idx)
                .collect::<Vec<_>>()
        };
        assert_eq!(tier(&mk_entry(1, vec![2], vec![3]), 1_000.0), vec![1], "10 m -> near");
        assert_eq!(tier(&mk_entry(1, vec![2], vec![3]), 7_000.0), vec![3], "70 m -> far");
    }


    #[test]
    fn water_plane_z_keeps_lowest_ocean_surface_regardless_of_order() {
        // Stage 3.1 regression: AWaterZone plane (-5000.0) iterated BEFORE the ocean
        // plane (-14460.2) must not shadow it (first-plane-wins floated beach clutter
        // ~95 m above the shoreline so every instance was distance-culled).
        let mut wz: Option<f64> = None;
        consider_water_plane_z(&mut wz, -5_000.0);
        consider_water_plane_z(&mut wz, -14_460.2);
        consider_water_plane_z(&mut wz, -13_000.0);
        assert_eq!(wz, Some(-14_460.2));
        // Reverse order resolves identically; non-finite values never poison the result.
        let mut wz: Option<f64> = None;
        consider_water_plane_z(&mut wz, -14_460.2);
        consider_water_plane_z(&mut wz, f64::NAN);
        consider_water_plane_z(&mut wz, -5_000.0);
        assert_eq!(wz, Some(-14_460.2));
    }
}

//! Per-frame ISM culling and draw emission (Stage U4.1 split from `cull_ism.rs`).

use super::*;

#[allow(clippy::too_many_arguments)]
pub(in crate::live) fn cull_ism_scene(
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
        let underwater_base_z = cull_underwater_rel_z.map(|uz| uz - tz).unwrap_or(f32::NEG_INFINITY);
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
                            || (min_dist_sq > proj_min_dist_sq && max_rad_sq < min_dist_sq * min_proj_ratio_sq)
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
                            max_dist_sq: if eff_cull_sq > 0.0 { eff_cull_sq } else { f32::INFINITY },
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
                                    // Fall back down the tier chain when far buckets are
                                    // empty (e.g. far sections whose materials all skip):
                                    // drawing near/mid geometry beats culling the instance.
                                    if dist_sq <= SHADOW_CASCADE_DIST_SQ {
                                        if !fs_b.is_empty() {
                                            fs_b
                                        } else if !ms_b.is_empty() {
                                            ms_b
                                        } else if !ns_b.is_empty() {
                                            ns_b
                                        } else {
                                            fn_b
                                        }
                                    } else if !fn_b.is_empty() {
                                        fn_b
                                    } else if !mn_b.is_empty() {
                                        mn_b
                                    } else {
                                        ns_b
                                    }
                                }
                                LodTier::Mid => {
                                    if dist_sq <= SHADOW_CASCADE_DIST_SQ {
                                        if ms_b.is_empty() {
                                            ns_b
                                        } else {
                                            ms_b
                                        }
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
                        let tier_min = lod_tier_for_dist_sq(min_dist_sq, near_tris, has_mid, has_far);
                        let tier_max = lod_tier_for_dist_sq(max_dist_sq, near_tris, has_mid, has_far);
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
                                    } else if min_dist_sq > NEAR_SHADOW_DIST_SQ && max_dist_sq <= SHADOW_CASCADE_DIST_SQ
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
                        let sn_b = &entry.shadow_only_near_buckets;
                        let sm_b = &entry.shadow_only_mid_buckets;
                        let sf_b = &entry.shadow_only_far_buckets;
                        // Stage V3.1: shadow-only casters inside the near cascade MUST
                        // use `shadow_only_near` (`near_shadow = true`) or Pass 1A never
                        // sees them — behind-camera palms cast no beach/hand shadows with
                        // the old always-coarsest tier. Uniform fast path when the whole
                        // batch sits on one side of `NEAR_SHADOW_DIST_SQ`; per-instance
                        // tiering otherwise.
                        let coarse = shadow_only_coarse_buckets(sn_b, sm_b, sf_b, has_mid, has_far);
                        let uniform_target = if max_dist_sq <= NEAR_SHADOW_DIST_SQ && !sn_b.is_empty() {
                            Some(sn_b.as_slice())
                        } else if min_dist_sq > NEAR_SHADOW_DIST_SQ {
                            Some(coarse)
                        } else {
                            None
                        }
                        .filter(|s| !s.is_empty());
                        if let Some(target) = uniform_target {
                            let mut emitted = 0u32;
                            for (ti, &bref) in target.iter().enumerate() {
                                let dst = &mut shard.bucket_vecs[bref.bucket_idx as usize];
                                let was_empty = dst.is_empty();
                                dst.reserve(sun_vis);
                                for w in 0..words {
                                    let mut bits = shard.sun_cull_masks[w] & !shard.cull_masks[w];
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
                                    let target =
                                        shadow_only_buckets_for_dist_sq(dist_sq, sn_b, sm_b, sf_b, has_mid, has_far);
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
    (ism_drawn, ism_behind_drawn, t_ism.elapsed().as_secs_f64() * 1e6)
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

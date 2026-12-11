use std::time::Instant;

use ark_simd::aligned::{has_avx2_fma, AlignedBuf};
use ark_simd::frustum::{
    frustum_cull_aabb_filtered_soa, frustum_cull_aabb_soa, frustum_cull_soa_scalar,
    mask_word_count, AabbSoa, CullFilterParams, FrustumPlanes6,
};
use ark_ue_bridge::SliceMemory;
use ark_vk_renderer::live::build_sun_ortho_zup;
use ark_vk_renderer::math::Mat4;

use super::cache_mesh::CachedIsmBatch;
use super::*;

/// Hierarchical 64-instance chunk early-reject + fused AVX2+FMA culling for one ISM batch.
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

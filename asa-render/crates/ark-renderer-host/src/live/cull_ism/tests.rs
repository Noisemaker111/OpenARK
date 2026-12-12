use super::*;
use crate::live::{frustum_from_col_major, SHADOW_HALF_EXTENT_CM};
use ark_vk_renderer::live::build_sun_ortho_zup;
use ark_vk_renderer::math::Mat4;

#[test]
fn beach_pebbles_and_twigs_retained_within_45m_and_culled_far() {
    // 8 cm beach pebble ISM batch with instances at 12 m, 25 m, 44 m, and 65 m in front of camera.
    let (eff_cull, proj_min_d2, min_proj_r2) = compute_ism_batch_cull_policy(8.0, 8.0, 0.0, false, true, false);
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
        all_rel_rows.push([[1.0, 0.0, 0.0, x], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0]]);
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
    let (drawn, _, _) = cull_ism_scene(&index, &mut shards, 1, cam, &cam_frustum, &sun_frustum, None);
    // Instances at 12 m, 25 m, and 44 m MUST all survive; 65 m instance MUST be culled!
    assert_eq!(drawn, 3);
    let xs: Vec<f32> = shards[0].bucket_vecs[0].iter().map(|inst| inst.rows[0][3]).collect();
    assert_eq!(xs, vec![1_200.0, 2_500.0, 4_400.0]);
}

#[test]
fn shadow_only_coarse_selector_prefers_far_then_mid_then_near() {
    // Stage U4.1: shadow-only draws use the coarsest present tier, gated by
    // has_far/has_mid (ISM precomputes a near-derived shadow_only_far fallback).
    let bref = |bucket_idx| PrecomputedBucketRef {
        bucket_idx,
        tint: [1.0; 4],
        mat_params: [0.0; 4],
    };
    let near = vec![bref(1)];
    let mid = vec![bref(2)];
    let far = vec![bref(3)];
    let empty: Vec<PrecomputedBucketRef> = Vec::new();
    let pick = |near: &[PrecomputedBucketRef],
                mid: &[PrecomputedBucketRef],
                far: &[PrecomputedBucketRef],
                has_mid: bool,
                has_far: bool| {
        shadow_only_coarse_buckets(near, mid, far, has_mid, has_far)
            .iter()
            .map(|b| b.bucket_idx)
            .collect::<Vec<_>>()
    };
    assert_eq!(pick(&near, &mid, &far, true, true), vec![3], "far wins");
    assert_eq!(pick(&near, &mid, &far, true, false), vec![2], "mid when no far tier");
    assert_eq!(
        pick(&near, &mid, &empty, true, true),
        vec![2],
        "mid when far buckets empty"
    );
    assert_eq!(pick(&near, &empty, &empty, false, false), vec![1], "near when neither");
    assert_eq!(
        pick(&near, &mid, &far, false, false),
        vec![1],
        "near-derived fallbacks ignored"
    );
}

#[test]
fn shadow_only_tiering_uses_near_inside_cascade_and_coarse_beyond() {
    // Stage V3.1: a behind-camera palm at 10 m MUST emit `shadow_only_near`
    // (Pass 1A only draws `near_shadow` casters); at 70 m the coarsest (far)
    // tier is correct for the far cascade.
    let bref = |bucket_idx| PrecomputedBucketRef {
        bucket_idx,
        tint: [1.0; 4],
        mat_params: [0.0; 4],
    };
    let near = vec![bref(1)];
    let mid = vec![bref(2)];
    let far = vec![bref(3)];
    let pick = |dist_cm: f32, has_mid: bool, has_far: bool| {
        shadow_only_buckets_for_dist_sq(dist_cm * dist_cm, &near, &mid, &far, has_mid, has_far)
            .iter()
            .map(|b| b.bucket_idx)
            .collect::<Vec<_>>()
    };
    assert_eq!(pick(1_000.0, true, true), vec![1], "10 m behind camera -> near tier");
    assert_eq!(pick(7_000.0, true, true), vec![3], "70 m -> far tier");
    assert_eq!(pick(7_000.0, true, false), vec![2], "70 m without far LOD -> mid tier");
    assert_eq!(pick(7_000.0, false, false), vec![1], "70 m near-only mesh -> near tier");
}

/// Stage V3.1: `BigPalm_SM`-sized ISM (900 cm bounding radius) stamped with a
/// cooked 120 m UE end-cull must survive culling at 200 m and 350 m (far-shore
/// palms across the bay) and emit far-LOD geometry.
#[test]
fn bigpalm_sized_ism_at_200m_and_350m_survives_and_emits_far_geometry() {
    let (eff_cull, proj_min_d2, min_proj_r2) =
        compute_ism_batch_cull_policy(900.0, 900.0, 12_000.0, false, false, false);
    assert_eq!(eff_cull, TREE_ISM_MIN_END_CULL_CM, "tree end-cull floored at 450 m");
    assert!(eff_cull >= 35_000.0);
    for dist_cm in [20_000.0f32, 35_000.0] {
        assert!(
            dist_cm * dist_cm <= eff_cull * eff_cull,
            "{dist_cm} cm within floored cull"
        );
        assert!(
            900.0 * 900.0 >= dist_cm * dist_cm * min_proj_r2,
            "900 cm palm passes projected-radius gate at {dist_cm} cm"
        );
    }
    assert_eq!(proj_min_d2, ISM_PROJ_MIN_DIST_SQ);
    assert_eq!(min_proj_r2, ISM_MIN_PROJ_RATIO_SQ);

    let distances_cm = [20_000.0f32, 35_000.0];
    let n = distances_cm.len();
    let mut all_aabbs = AabbSoa::zeroed(n);
    let mut all_rad_sq = AlignedBuf::zeroed(n);
    let mut all_rel_rows = Vec::with_capacity(n);
    for (i, &x) in distances_cm.iter().enumerate() {
        all_aabbs.cx[i] = x;
        all_aabbs.ex[i] = 500.0;
        all_aabbs.ey[i] = 500.0;
        all_aabbs.ez[i] = 700.0;
        all_rad_sq[i] = 900.0 * 900.0;
        all_rel_rows.push([[1.0, 0.0, 0.0, x], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0]]);
    }
    let mut batch_aabbs = AabbSoa::zeroed(1);
    batch_aabbs.cx[0] = 27_500.0;
    batch_aabbs.ex[0] = 8_000.0;
    batch_aabbs.ey[0] = 600.0;
    batch_aabbs.ez[0] = 800.0;

    let near_bref = PrecomputedBucketRef {
        bucket_idx: 0,
        tint: [1.0; 4],
        mat_params: [0.0; 4],
    };
    let far_bref = PrecomputedBucketRef {
        bucket_idx: 1,
        tint: [1.0; 4],
        mat_params: [0.0; 4],
    };
    let index = IsmSceneIndex {
        source_keys: Vec::new(),
        table_origin: [0.0; 3],
        shard_ranges: vec![(0, 1)],
        batch_aabbs,
        batch_eff_cull_sq: vec![eff_cull * eff_cull],
        batch_max_rad_sq: vec![900.0 * 900.0],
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
            has_far_lod: true,
            has_mid_lod: false,
            near_tri_count: 15_468, // BigPalm_SM decoded tris (`island-zmQmnh`)
            close_shadow_buckets: vec![near_bref],
            near_shadow_buckets: vec![near_bref],
            mid_shadow_buckets: Vec::new(),
            mid_noshadow_buckets: Vec::new(),
            far_shadow_buckets: vec![far_bref],
            far_noshadow_buckets: vec![far_bref],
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
    let (drawn, _, _) = cull_ism_scene(&index, &mut shards, 2, cam, &cam_frustum, &sun_frustum, None);
    assert_eq!(drawn, 2, "palms at 200 m and 350 m must survive culling");
    assert_eq!(shards[0].bucket_vecs[1].len(), 2, "both palms emit far-LOD geometry");
    assert_eq!(
        shards[0].bucket_vecs[0].len(),
        0,
        "no near-LOD geometry at far-shore range"
    );
}

/// Stage V3.3: a real `ALandscapeProxy::FoliageComponents` batch whose mesh name
/// matches no clutter heuristic must still get `< 45 m` near-protection when
/// flagged as landscape foliage — a 15 cm pebble at 18-30 m has
/// `r/d = 0.005-0.0083 < 0.011` and would die under the coarse gate beyond 11 m.
#[test]
fn landscape_foliage_pebble_15cm_survives_at_18m_and_30m() {
    // 15 cm foliage pebble: small-clutter protection (45 m proj-min distance).
    let (eff_cull, proj_min_d2, min_proj_r2) = compute_ism_batch_cull_policy(15.0, 15.0, 0.0, false, false, true);
    assert_eq!(
        proj_min_d2, CLUTTER_NEAR_PROTECT_DIST_SQ,
        "foliage batch protected to 45 m"
    );
    assert!(min_proj_r2 < ISM_MIN_PROJ_RATIO_SQ);
    // Foliage flag differentiator: a generic-named 90 cm piece (min radius
    // >= 45 cm, no clutter name) gets coarse treatment unless foliage-owned.
    let (_, fol_proj_min_d2, _) = compute_ism_batch_cull_policy(90.0, 90.0, 0.0, false, false, true);
    let (_, coarse_proj_min_d2, _) = compute_ism_batch_cull_policy(90.0, 90.0, 0.0, false, false, false);
    assert_eq!(fol_proj_min_d2, CLUTTER_NEAR_PROTECT_DIST_SQ);
    assert_eq!(coarse_proj_min_d2, ISM_PROJ_MIN_DIST_SQ);
    assert!(eff_cull >= 4_500.0);
    // The coarse gate really would kill this pebble at both distances.
    for d in [1_800.0f32, 3_000.0] {
        assert!(d * d > ISM_PROJ_MIN_DIST_SQ && 15.0 * 15.0 < d * d * ISM_MIN_PROJ_RATIO_SQ);
    }

    let distances_cm = [1_800.0f32, 3_000.0];
    let n = distances_cm.len();
    let mut all_aabbs = AabbSoa::zeroed(n);
    let mut all_rad_sq = AlignedBuf::zeroed(n);
    let mut all_rel_rows = Vec::with_capacity(n);
    for (i, &x) in distances_cm.iter().enumerate() {
        all_aabbs.cx[i] = x;
        all_aabbs.ex[i] = 5.0;
        all_aabbs.ey[i] = 5.0;
        all_aabbs.ez[i] = 5.0;
        all_rad_sq[i] = 15.0 * 15.0;
        all_rel_rows.push([[1.0, 0.0, 0.0, x], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0]]);
    }
    let mut batch_aabbs = AabbSoa::zeroed(1);
    batch_aabbs.cx[0] = 2_400.0;
    batch_aabbs.ex[0] = 700.0;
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
        batch_max_rad_sq: vec![15.0 * 15.0],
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
    let (drawn, _, _) = cull_ism_scene(&index, &mut shards, 1, cam, &cam_frustum, &sun_frustum, None);
    assert_eq!(drawn, 2, "15 cm foliage pebbles at 18 m and 30 m must survive");
    let xs: Vec<f32> = shards[0].bucket_vecs[0].iter().map(|inst| inst.rows[0][3]).collect();
    assert_eq!(xs, vec![1_800.0, 3_000.0]);
}

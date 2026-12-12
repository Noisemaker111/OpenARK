use super::*;
use ark_ue_bridge::live_mesh::landscape::{GrassScalingMode, GrassSurfaceFilter, LandscapeGrassVarietyDesc};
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

/// Stage 3C.3: fallback rules built from cached clutter meshes must carry real
/// mesh pointers (unlike the bare defaults with mesh_ptr=0) and actually
/// scatter instances on a beach tile with no readable FGrassVariety.
#[test]
fn fallback_clutter_rules_from_cached_meshes_scatter_on_beach_tile() {
    assert_eq!(
        fallback_clutter_kind_for_mesh_name("sm_beachpebble_01"),
        Some(ClutterKind::BeachPebble)
    );
    assert_eq!(
        fallback_clutter_kind_for_mesh_name("sm_driftwood_01"),
        Some(ClutterKind::Driftwood)
    );
    assert_eq!(
        fallback_clutter_kind_for_mesh_name("sm_smallrock_s_02"),
        Some(ClutterKind::ShorelineRock)
    );
    assert_eq!(
        fallback_clutter_kind_for_mesh_name("sm_grasstuft_a"),
        Some(ClutterKind::GrassTuft)
    );
    assert_eq!(
        fallback_clutter_kind_for_mesh_name("sm_ultimaterock_06"),
        Some(ClutterKind::ShorelineRock)
    );
    assert_eq!(fallback_clutter_kind_for_mesh_name("sm_palm_trunk"), None);

    let candidates = vec![
        (0xBB01u64, ClutterKind::BeachPebble),
        (0xBB02u64, ClutterKind::Driftwood),
    ];
    let rules = build_fallback_clutter_rules(&candidates);
    assert_eq!(rules.len(), 2);
    assert!(rules.iter().all(|r| r.mesh_ptr != 0));
    assert_eq!(rules[0].mesh_ptr, 0xBB01);
    assert_eq!(rules[1].mesh_ptr, 0xBB02);

    let (tile, mesh) = make_flat_beach_tile(0.0);
    let wm = synthesize_elevation_slope_weightmap(&tile, &mesh, -30.0).expect("synthesized weightmap");
    let batch = generate_landscape_clutter(&tile, &mesh, &wm, &rules, -30.0, 42).expect("fallback clutter batch");
    assert!(
        !batch.instances.is_empty(),
        "fallback rules must scatter real instances on the beach tile"
    );
    assert!(
        batch
            .instances
            .iter()
            .all(|i| i.mesh_ptr == 0xBB01 || i.mesh_ptr == 0xBB02),
        "every fallback instance must reference a real cached mesh"
    );
}

/// Stage 3C.3: transient clutter skips retry with backoff but stay bounded —
/// after CLUTTER_GEN_MAX_ATTEMPTS the tile is marked done (no per-frame rescan),
/// and a success clears the retry state.
#[test]
fn clutter_gen_retry_is_bounded_and_marks_tile_done() {
    let mut state = LiveState::new(128, 128, false, HostTelemetry::default());
    for _ in 0..(CLUTTER_GEN_MAX_ATTEMPTS - 1) {
        state.schedule_clutter_gen_retry(0x1000, 0x2000);
        assert!(
            state.landscape_clutter_done.get(&0x1000).is_none(),
            "tile must stay retryable before the attempt cap"
        );
        let retry = state.clutter_retry.get(&0x1000).expect("retry scheduled");
        assert!(retry.next_frame > state.telemetry.frame_index);
    }
    state.schedule_clutter_gen_retry(0x1000, 0x2000);
    assert_eq!(
        state.landscape_clutter_done.get(&0x1000),
        Some(&0x2000),
        "tile must be marked done at the attempt cap"
    );
    assert!(state.clutter_retry.get(&0x1000).is_none());

    // Success path clears a pending retry and marks done immediately.
    state.schedule_clutter_gen_retry(0x3000, 0x4000);
    assert!(state.clutter_retry.contains_key(&0x3000));
    state.mark_clutter_gen_done(0x3000, 0x4000);
    assert_eq!(state.landscape_clutter_done.get(&0x3000), Some(&0x4000));
    assert!(!state.clutter_retry.contains_key(&0x3000));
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
    let wm = synthesize_elevation_slope_weightmap(&tile, &mesh, -30.0).expect("synthesized weightmap");
    assert_eq!(wm.semantic_splat_rgba8.len(), 81 * 4);
    let batch = generate_landscape_clutter(&tile, &mesh, &wm, &rules, -30.0, 42).expect("clutter batch");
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

#[test]
fn landscape_driftwood_at_55m_survives_proj_cull_within_65m_end_cull() {
    // Stage 3.1 regression: a 60 cm driftwood group with a 65 m UE end-cull was
    // projected-size culled at ~55 m by the coarse 0.011^2 ratio. It must draw.
    use ark_ue_bridge::live_mesh::landscape::{ClutterInstance, ClutterKind};

    assert!(
        recommended_clutter_proj_ratio_sq(60.0, 6_500.0) < 0.0110 * 0.0110,
        "60 cm ground clutter must use the calibrated curve, not the coarse ratio"
    );

    let vp: Mat4 = [
        [0.0f32, 0.0, 0.0, 1.0],
        [1.0, 0.0, 0.0, 0.0],
        [0.0, 1.0, 0.0, 0.0],
        [0.0, 0.0, 10.0, 0.0],
    ];
    let frustum = frustum_from_col_major(&vp);

    let mut bucket_pool = FlatBucketPool::default();
    let bidx = bucket_pool.intern(DrawBucketKey {
        alpha_masked: false,
        cast_shadow: false,
        near_shadow: false,
        shadow_only: false,
        mesh_key: 0xD12F,
        section_first_index: 0,
        section_index_count: 36,
        texture_key: 0,
        two_sided: false,
    });
    let mk_inst = |x: f32| ClutterInstance {
        variety_id: 0,
        mesh_ptr: 0xD12F,
        clutter_kind: ClutterKind::Driftwood,
        world_position: [f64::from(x), 0.0, 0.0],
        rotation_xyzw: [0.0, 0.0, 0.0, 1.0],
        scale_xyz: [1.0, 1.0, 1.0],
        surface_normal: [0.0, 0.0, 1.0],
        layer_weight: 0.9,
        start_cull_cm: 4_000.0,
        end_cull_cm: 6_500.0,
        tile_relative_rows: [[1.0, 0.0, 0.0, x], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0]],
    };
    let groups = vec![CachedClutterGroup {
        mesh_radius_cm: 60.0,
        proj_ratio_sq: recommended_clutter_proj_ratio_sq(60.0, 6_500.0),
        buckets: vec![PrecomputedBucketRef {
            bucket_idx: bidx,
            tint: [1.0; 4],
            mat_params: [0.8, 0.0, 0.0, 0.0],
        }],
        instances: vec![mk_inst(3_000.0), mk_inst(5_500.0)],
    }];
    let (local_center, local_extent) = compute_clutter_batch_bounds(&groups);
    let batch = CachedLandscapeClutter {
        tile_origin: [0.0; 3],
        local_center,
        local_extent,
        max_end_cull_cm: 6_500.0,
        groups,
    };

    let (drawn, proj_culled) =
        submit_single_clutter_batch_into_pool(&batch, [0.0f64; 3], &frustum, None, &mut bucket_pool);
    assert_eq!(drawn, 2, "30 m and 55 m driftwood within 65 m end-cull must draw");
    assert_eq!(proj_culled, 0);
    assert_eq!(bucket_pool.vecs[bidx as usize].len(), 2);
}

#[test]
fn scaled_shoreline_clutter_survives_proj_cull_and_reject_counts_classify() {
    // Stage 3B regression (beach tile `culled_by_proj_ratio=1.0`, 0/881 drawn):
    // group ratio was calibrated from the UNSCALED 150 cm mesh radius (coarse
    // 0.011^2 clamp for radius >= 120), but instances are scaled 0.4x so their
    // tested radius is 60 cm. At 55 m the old test culled every instance
    // (60/0.011 = 54.5 m < 55 m < 65 m end-cull). Per-instance recalibration
    // from the scaled radius must draw it, while a 200 m instance is inst_dist
    // rejected (beyond the 150 m host floor) and a below-water instance is
    // underwater rejected.
    use ark_ue_bridge::live_mesh::landscape::{ClutterInstance, ClutterKind};

    let vp: Mat4 = [
        [0.0f32, 0.0, 0.0, 1.0],
        [1.0, 0.0, 0.0, 0.0],
        [0.0, 1.0, 0.0, 0.0],
        [0.0, 0.0, 10.0, 0.0],
    ];
    let frustum = frustum_from_col_major(&vp);
    let mut bucket_pool = FlatBucketPool::default();
    let bidx = bucket_pool.intern(DrawBucketKey {
        alpha_masked: false,
        cast_shadow: false,
        near_shadow: false,
        shadow_only: false,
        mesh_key: 0x3B02,
        section_first_index: 0,
        section_index_count: 36,
        texture_key: 0,
        two_sided: false,
    });
    let mk_inst = |x: f32, z: f32| ClutterInstance {
        variety_id: 0,
        mesh_ptr: 0x3B02,
        clutter_kind: ClutterKind::ShorelineRock,
        world_position: [f64::from(x), 0.0, f64::from(z)],
        rotation_xyzw: [0.0, 0.0, 0.0, 1.0],
        scale_xyz: [0.4, 0.4, 0.4],
        surface_normal: [0.0, 0.0, 1.0],
        layer_weight: 0.9,
        start_cull_cm: 4_000.0,
        end_cull_cm: 6_500.0,
        tile_relative_rows: [[0.4, 0.0, 0.0, x], [0.0, 0.4, 0.0, 0.0], [0.0, 0.0, 0.4, z]],
    };
    let groups = vec![CachedClutterGroup {
        mesh_radius_cm: 150.0,
        proj_ratio_sq: recommended_clutter_proj_ratio_sq(150.0, 6_500.0),
        buckets: vec![PrecomputedBucketRef {
            bucket_idx: bidx,
            tint: [1.0; 4],
            mat_params: [0.8, 0.0, 0.0, 0.0],
        }],
        // 55 m in-band (draw), 200 m beyond the host floor (inst_dist),
        // 55 m but deep below the underwater gate (underwater).
        instances: vec![mk_inst(5_500.0, 0.0), mk_inst(20_000.0, 0.0), mk_inst(5_500.0, -5_000.0)],
    }];
    let (local_center, local_extent) = compute_clutter_batch_bounds(&groups);
    let batch = CachedLandscapeClutter {
        tile_origin: [0.0; 3],
        local_center,
        local_extent,
        max_end_cull_cm: 6_500.0,
        groups,
    };
    let mut rejects = ClutterRejectCounts::default();
    let (drawn, proj_culled) = submit_single_clutter_batch_into_pool_diag(
        &batch,
        [0.0f64; 3],
        &frustum,
        Some(-1_000.0),
        &mut bucket_pool,
        &mut rejects,
    );
    assert_eq!(drawn, 1, "scaled 55 m shoreline rock within 65 m end-cull must draw");
    assert_eq!(proj_culled, 0);
    assert_eq!(rejects.proj, 0);
    assert_eq!(rejects.inst_dist, 1);
    assert_eq!(rejects.underwater, 1);
    assert_eq!(rejects.tile_frustum, 0);
    assert_eq!(rejects.tile_dist, 0);
    assert_eq!(rejects.frustum, 0);
    assert_eq!(bucket_pool.vecs[bidx as usize].len(), 1);
}

#[test]
fn cached_landscape_clutter_emits_instances_into_draw_buckets() {
    use ark_ue_bridge::live_mesh::landscape::{ClutterInstance, ClutterKind};

    // Camera standing on a coastal beach looking along +X (UE5 Z-up, cam_z = -14293.6 cm,
    // ocean water_level_z = -14455.2 cm).
    let camera_origin = [0.0f64, 0.0, -14_293.6];
    // Build a standard forward-looking frustum covering +X (distance 10..50000 cm).
    let view = [
        [0.0f32, 0.0, 1.0, 0.0], // X_world -> +Z_view (forward)
        [1.0f32, 0.0, 0.0, 0.0], // Y_world -> +X_view (right)
        [0.0f32, 1.0, 0.0, 0.0], // Z_world -> +Y_view (up)
        [0.0f32, 0.0, 0.0, 1.0],
    ];
    // Reversed-Z infinite perspective (col-major) matching UE5:
    // clip_x = x_view, clip_y = y_view, clip_z = near, clip_w = z_view
    let vp_col_major = [
        [view[0][0], view[0][1], view[0][2], view[0][3]],
        [view[1][0], view[1][1], view[1][2], view[1][3]],
        [view[2][0], view[2][1], view[2][2], view[2][3]],
        [0.0, 0.0, 10.0, 0.0],
    ];
    // Row-major view_projection where:
    // clip_x = y_world, clip_y = z_world, clip_z = 10.0, clip_w = x_world
    // (col 0 = x_world -> [0, 0, 0, 1], col 1 = y_world -> [1, 0, 0, 0],
    //  col 2 = z_world -> [0, 1, 0, 0], col 3 = const -> [0, 0, 10, 0])
    let _ = vp_col_major;
    let vp = [
        [0.0f32, 0.0, 0.0, 1.0],
        [1.0, 0.0, 0.0, 0.0],
        [0.0, 1.0, 0.0, 0.0],
        [0.0, 0.0, 10.0, 0.0],
    ];
    let frustum = frustum_from_col_major(&vp);

    let mut bucket_pool = FlatBucketPool::default();
    let bidx = bucket_pool.intern(DrawBucketKey {
        alpha_masked: true,
        cast_shadow: false,
        near_shadow: false,
        shadow_only: false,
        mesh_key: 0xDEAD_BEEF,
        section_first_index: 0,
        section_index_count: 36,
        texture_key: 1,
        two_sided: true,
    });

    // Tile origin is 4000 cm behind/beside camera, while actual rotated/scaled clutter
    // instances sit 800..2000 cm directly in front of the camera along +X!
    // With stale unrotated local_center=[0,0,0], local_extent=[50,50,50], the tile AABB
    // would have been culled; `compute_clutter_batch_bounds` wraps the real instance rows.
    let tile_origin = [-4_000.0f64, 0.0, -14_400.0];
    let mut instances = Vec::new();
    for i in 0..8 {
        let rel_x = 4_800.0 + (i as f32) * 150.0; // world X = 800..1850 cm ahead of camera
        let rel_y = ((i % 3) as f32 - 1.0) * 120.0;
        let rel_z = 106.4; // world Z = -14293.6 cm (beach surface above ocean -14455.2)
        instances.push(ClutterInstance {
            variety_id: 0,
            mesh_ptr: 0xDEAD_BEEF,
            clutter_kind: ClutterKind::GrassTuft,
            world_position: [
                tile_origin[0] + f64::from(rel_x),
                tile_origin[1] + f64::from(rel_y),
                tile_origin[2] + f64::from(rel_z),
            ],
            rotation_xyzw: [0.0, 0.0, 0.0, 1.0],
            scale_xyz: [1.0, 1.0, 1.0],
            surface_normal: [0.0, 0.0, 1.0],
            layer_weight: 0.9,
            start_cull_cm: 4_000.0,
            end_cull_cm: 6_500.0,
            tile_relative_rows: [[1.0, 0.0, 0.0, rel_x], [0.0, 1.0, 0.0, rel_y], [0.0, 0.0, 1.0, rel_z]],
        });
    }

    let groups = vec![CachedClutterGroup {
        mesh_radius_cm: 45.0,
        proj_ratio_sq: recommended_clutter_proj_ratio_sq(45.0, 6_500.0),
        buckets: vec![PrecomputedBucketRef {
            bucket_idx: bidx,
            tint: [1.0, 1.0, 1.0, 1.0],
            mat_params: [0.8, 0.0, 0.0, 0.0],
        }],
        instances,
    }];
    let (local_center, local_extent) = compute_clutter_batch_bounds(&groups);
    let batch = CachedLandscapeClutter {
        tile_origin,
        local_center,
        local_extent,
        max_end_cull_cm: 6_500.0,
        groups,
    };

    let cull_underwater_rel_z = Some((-14_455.2 - camera_origin[2]) as f32 - 220.0);
    let (drawn, proj_culled) =
        submit_single_clutter_batch_into_pool(&batch, camera_origin, &frustum, cull_underwater_rel_z, &mut bucket_pool);

    assert_eq!(
        drawn, 8,
        "all 8 visible foreground clutter instances must emit into draw buckets"
    );
    assert_eq!(proj_culled, 0);
    assert_eq!(bucket_pool.touched, vec![bidx]);
    assert_eq!(bucket_pool.vecs[bidx as usize].len(), 8);
    assert!((bucket_pool.vecs[bidx as usize][0].rows[0][3] - 800.0).abs() < 1e-2);
}

/// Stage 3H.2 regression with the exact live spawn numbers (`island-1k9O8L`):
/// camera `(-105183, 225079, -14294)`, ocean `-14460.235`. Pebbles stamped
/// with a tiny cooked 15 m `EndCullDistance` at 5-59 m ahead must DRAW
/// (host floor), a shoreline pebble at -15 cm above the waterline must NOT
/// be underwater-culled, and one at 200 m must be the only `inst_dist`.
#[test]
fn real_island_spawn_beach_clutter_draws_with_floored_end_cull() {
    use ark_ue_bridge::live_mesh::landscape::{ClutterInstance, ClutterKind, MIN_CLUTTER_END_CULL_CM as MIN_END};

    let camera_origin = [-105_183.0f64, 225_079.0, -14_294.0];
    let water_level_z = -14_460.235f64;
    let vp = [
        [0.0f32, 0.0, 0.0, 1.0],
        [1.0, 0.0, 0.0, 0.0],
        [0.0, 1.0, 0.0, 0.0],
        [0.0, 0.0, 10.0, 0.0],
    ];
    let frustum = frustum_from_col_major(&vp);

    // Tile origin 128 m behind/below-left of the camera inside the tile;
    // camera-relative tile coords are (12800, 12800, +166.235).
    let tile_origin = [-117_983.0f64, 212_279.0, water_level_z];
    let mut instances = Vec::new();
    let mut push_inst = |ahead_cm: f32, side_cm: f32, above_water_cm: f32| {
        let rel = [12_800.0 + ahead_cm, 12_800.0 + side_cm, above_water_cm];
        instances.push(ClutterInstance {
            variety_id: 0,
            mesh_ptr: 0xBEEF,
            clutter_kind: ClutterKind::BeachPebble,
            world_position: [
                tile_origin[0] + f64::from(rel[0]),
                tile_origin[1] + f64::from(rel[1]),
                tile_origin[2] + f64::from(rel[2]),
            ],
            rotation_xyzw: [0.0, 0.0, 0.0, 1.0],
            scale_xyz: [1.0, 1.0, 1.0],
            surface_normal: [0.0, 0.0, 1.0],
            layer_weight: 0.8,
            start_cull_cm: 900.0,
            end_cull_cm: 1_500.0, // tiny cooked UE value — must floor to the host floor
            tile_relative_rows: [
                [1.0, 0.0, 0.0, rel[0]],
                [0.0, 1.0, 0.0, rel[1]],
                [0.0, 0.0, 1.0, rel[2]],
            ],
        });
    };
    for i in 0..24 {
        push_inst(800.0 + (i as f32) * 220.0, ((i % 3) as f32 - 1.0) * 300.0, 150.0);
    }
    push_inst(500.0, 0.0, -15.0); // shoreline pebble at the waterline band
    push_inst(20_000.0, 0.0, 150.0); // beyond the host floor — sole inst_dist reject

    let mut pool = FlatBucketPool::default();
    let bidx = pool.intern(DrawBucketKey {
        alpha_masked: false,
        cast_shadow: false,
        near_shadow: false,
        shadow_only: false,
        mesh_key: 0xBEEF,
        section_first_index: 0,
        section_index_count: 36,
        texture_key: 0,
        two_sided: false,
    });
    let groups = vec![CachedClutterGroup {
        mesh_radius_cm: 10.0,
        proj_ratio_sq: recommended_clutter_proj_ratio_sq(10.0, MIN_END),
        buckets: vec![PrecomputedBucketRef {
            bucket_idx: bidx,
            tint: [1.0, 1.0, 1.0, 1.0],
            mat_params: [0.8, 0.0, 0.0, 0.0],
        }],
        instances,
    }];
    let (local_center, local_extent) = compute_clutter_batch_bounds(&groups);
    let batch = CachedLandscapeClutter {
        tile_origin,
        local_center,
        local_extent,
        max_end_cull_cm: HOST_CLUTTER_END_CULL_FLOOR_CM, // what sync stamps after the V3.1 floor
        groups,
    };

    let cull_underwater_rel_z = Some((water_level_z - camera_origin[2]) as f32 - 220.0);
    let mut rejects = ClutterRejectCounts::default();
    let (drawn, _proj) = submit_single_clutter_batch_into_pool_diag(
        &batch,
        camera_origin,
        &frustum,
        cull_underwater_rel_z,
        &mut pool,
        &mut rejects,
    );
    assert_eq!(
        drawn, 25,
        "all in-floor beach instances incl. the -15 cm shoreline pebble must draw"
    );
    assert_eq!(
        rejects.underwater, 0,
        "shoreline pebbles at -15 cm must not be underwater-culled"
    );
    assert_eq!(
        rejects.inst_dist, 1,
        "only the 200 m instance exceeds the host-floored cull"
    );
    assert_eq!(rejects.tile_dist, 0);
    assert_eq!(rejects.tile_frustum, 0);
    assert_eq!(pool.vecs[bidx as usize].len(), 25);
}

#[test]
fn high_density_grass_varieties_never_starve_beach_pebble_and_shoreline_rules() {
    let mk = |ptr: u64, gt: String, mesh_ptr: u64, mesh: String, kind: ClutterKind, density: f32| {
        LandscapeGrassVarietyDesc {
            grass_type_ptr: ptr,
            grass_type_name: gt,
            variety_index: 0,
            layer_id: 0,
            grass_mesh_ptr: mesh_ptr,
            grass_mesh_name: mesh,
            grass_density: density,
            use_grid: true,
            placement_jitter: 1.0,
            min_draw_distance: 0,
            start_cull_distance: 3000,
            end_cull_distance: 6000,
            allowed_density_range: [0.1, 1.0],
            scaling: GrassScalingMode::Uniform,
            scale_x: [0.8, 1.2],
            scale_y: [0.8, 1.2],
            scale_z: [0.8, 1.2],
            weight_attenuates_max_scale: false,
            max_scale_weight_attenuation: 0.0,
            random_rotation: true,
            align_to_surface: true,
            align_to_triangle_normals: false,
            cast_dynamic_shadow: false,
            surface_filter: GrassSurfaceFilter::UpFacing,
            clutter_kind: kind,
        }
    };
    let mut varieties = Vec::new();
    for i in 0..20u64 {
        varieties.push(mk(
            0x1000 + i,
            format!("LG_JungleGrass_{i}"),
            0x2000 + i,
            format!("SM_JungleGrass_{i}"),
            ClutterKind::GrassTuft,
            250.0 - i as f32,
        ));
    }
    varieties.push(mk(
        0x9001,
        "LG_BeachPebbles".into(),
        0x9101,
        "SM_BeachPebble_01".into(),
        ClutterKind::BeachPebble,
        8.0,
    ));
    varieties.push(mk(
        0x9002,
        "LG_WetSand_Rocks".into(),
        0x9102,
        "SM_ShoreRock_01".into(),
        ClutterKind::ShorelineRock,
        5.0,
    ));

    let rules = build_clutter_rules_from_varieties(&varieties);
    assert_eq!(rules.len(), 16);
    assert!(
        rules.iter().any(|r| r.mesh_ptr == 0x9101),
        "beach pebble variety must survive 16-rule cap alongside 20 denser grass varieties"
    );
    assert!(
        rules.iter().any(|r| r.mesh_ptr == 0x9102),
        "wet-sand shoreline rock variety must survive 16-rule cap alongside 20 denser grass varieties"
    );
}

/// Stage V3.1 regression (`island-zmQmnh`, `clutter_drawn=0 / 61,570`): exact
/// live camera `(-105183, 225079, -14294)` looking `-X` (yaw 174.8°). The sole
/// tile passing the gates rejected all 488 forward instances on `inst_dist`
/// (nearest forward scatter `> 60 m` across the cove) and 41 tiles on
/// `tile_dist`. Shoreline rocks stamped with a tiny cooked 15 m end-cull at
/// 80 m and 120 m ahead must now DRAW under the 150 m host floor.
#[test]
fn zmqmnh_camera_beach_clutter_beyond_60m_draws() {
    use ark_ue_bridge::live_mesh::landscape::{ClutterInstance, ClutterKind};

    let camera_origin = [-105_183.0f64, 225_079.0, -14_294.0];
    let water_level_z = -14_460.235f64;
    // Looking -X: clip_w = -x_world, clip_x = y_world, clip_y = z_world.
    let vp = [
        [0.0f32, 0.0, 0.0, -1.0],
        [1.0, 0.0, 0.0, 0.0],
        [0.0, 1.0, 0.0, 0.0],
        [0.0, 0.0, 10.0, 0.0],
    ];
    let frustum = frustum_from_col_major(&vp);

    let tile_origin = [camera_origin[0], camera_origin[1], water_level_z];
    let mk_inst = |ahead_cm: f32| {
        // Ahead = -X from the camera; tile-relative z sits on the beach surface.
        let rel = [-ahead_cm, 0.0f32, 180.0];
        ClutterInstance {
            variety_id: 0,
            mesh_ptr: 0x5EED,
            clutter_kind: ClutterKind::ShorelineRock,
            world_position: [
                tile_origin[0] + f64::from(rel[0]),
                tile_origin[1] + f64::from(rel[1]),
                tile_origin[2] + f64::from(rel[2]),
            ],
            rotation_xyzw: [0.0, 0.0, 0.0, 1.0],
            scale_xyz: [1.0, 1.0, 1.0],
            surface_normal: [0.0, 0.0, 1.0],
            layer_weight: 0.9,
            start_cull_cm: 900.0,
            end_cull_cm: 1_500.0, // tiny cooked UE value — host floor must rescue it
            tile_relative_rows: [
                [1.0, 0.0, 0.0, rel[0]],
                [0.0, 1.0, 0.0, rel[1]],
                [0.0, 0.0, 1.0, rel[2]],
            ],
        }
    };
    let groups = vec![CachedClutterGroup {
        mesh_radius_cm: 150.0,
        proj_ratio_sq: recommended_clutter_proj_ratio_sq(150.0, HOST_CLUTTER_END_CULL_FLOOR_CM),
        buckets: Vec::new(),
        instances: vec![mk_inst(8_000.0), mk_inst(12_000.0), mk_inst(20_000.0)],
    }];
    // Buckets are interned after groups move into the batch below via a pool id.
    let mut pool = FlatBucketPool::default();
    let bidx = pool.intern(DrawBucketKey {
        alpha_masked: false,
        cast_shadow: false,
        near_shadow: false,
        shadow_only: false,
        mesh_key: 0x5EED,
        section_first_index: 0,
        section_index_count: 36,
        texture_key: 0,
        two_sided: false,
    });
    let (local_center, local_extent) = compute_clutter_batch_bounds(&groups);
    let mut groups = groups;
    groups[0].buckets = vec![PrecomputedBucketRef {
        bucket_idx: bidx,
        tint: [1.0; 4],
        mat_params: [0.8, 0.0, 0.0, 0.0],
    }];
    let batch = CachedLandscapeClutter {
        tile_origin,
        local_center,
        local_extent,
        max_end_cull_cm: HOST_CLUTTER_END_CULL_FLOOR_CM,
        groups,
    };

    let cull_underwater_rel_z = Some((water_level_z - camera_origin[2]) as f32 - 220.0);
    let mut rejects = ClutterRejectCounts::default();
    let (drawn, _proj) = submit_single_clutter_batch_into_pool_diag(
        &batch,
        camera_origin,
        &frustum,
        cull_underwater_rel_z,
        &mut pool,
        &mut rejects,
    );
    assert_eq!(drawn, 2, "80 m and 120 m shoreline rocks ahead must draw");
    assert_eq!(rejects.inst_dist, 1, "only the 200 m rock exceeds the host floor");
    assert_eq!(rejects.tile_frustum, 0);
    assert_eq!(rejects.tile_dist, 0);
    assert_eq!(pool.vecs[bidx as usize].len(), 2);
}

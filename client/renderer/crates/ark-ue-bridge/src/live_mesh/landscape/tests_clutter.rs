use super::clutter::*;
use super::grass::*;
use super::heightfield::*;
use super::test_support::*;
use super::weightmap::*;
use super::*;
use crate::live_mesh::LandscapeMeshData;
use crate::{globals, LandscapeTilePod, SliceMemory, TransformPod, CLIENT_98_15_LAYOUT};

#[test]
fn grass_type_and_variety_extraction_reads_tmap_and_struct_fields() {
    const BASE: u64 = 0x01_0000_0000;
    let exe_base = (BASE + 0x100) - u64::from(globals::GNAME_POOL_RVA) - 0x10;
    const FNAME_BLOCK: u64 = BASE + 0x200;
    const COMP: u64 = BASE + 0x1000;
    const MAP_ELEMS: u64 = BASE + 0x2000;
    const GRASS_TYPE: u64 = BASE + 0x2400;
    const VARIETIES: u64 = BASE + 0x2600;
    const MESH_OBJ: u64 = BASE + 0x3000;

    let mut mem = vec![0u8; 0x4000];
    let key_ci = write_fname_pool_entry(&mut mem, BASE, exe_base, FNAME_BLOCK, 2, "BeachPebbles");
    let mesh_ci = write_fname_pool_entry(&mut mem, BASE, exe_base, FNAME_BLOCK, 32, "SM_BeachPebble_01");
    let gt_ci = write_fname_pool_entry(&mut mem, BASE, exe_base, FNAME_BLOCK, 64, "LGT_IslandBeach");

    // UObject::NamePrivate (+0x18) on Mesh & GrassType
    write_bytes(&mut mem, BASE, MESH_OBJ + 0x18, &mesh_ci.to_le_bytes());
    write_bytes(&mut mem, BASE, GRASS_TYPE + 0x18, &gt_ci.to_le_bytes());

    // Populate ULandscapeComponent::NamedGrassTypes TMap (+0x07F0) with 2 slots, only slot 1 allocated!
    let map_addr = COMP + offsets::COMP_NAMED_GRASS_TYPES;
    write_bytes(
        &mut mem,
        BASE,
        map_addr + offsets::TMAP_ELEMENTS_DATA,
        &MAP_ELEMS.to_le_bytes(),
    );
    write_bytes(
        &mut mem,
        BASE,
        map_addr + offsets::TMAP_ELEMENTS_NUM,
        &2i32.to_le_bytes(),
    );
    write_bytes(
        &mut mem,
        BASE,
        map_addr + offsets::TMAP_ALLOC_INLINE,
        &0b10u32.to_le_bytes(),
    );
    write_bytes(
        &mut mem,
        BASE,
        map_addr + offsets::TMAP_ALLOC_NUM_BITS,
        &2i32.to_le_bytes(),
    );
    let elem1 = MAP_ELEMS + offsets::TMAP_NAME_PTR_STRIDE;
    write_bytes(
        &mut mem,
        BASE,
        elem1 + offsets::TMAP_NAME_PTR_KEY,
        &key_ci.to_le_bytes(),
    );
    write_bytes(
        &mut mem,
        BASE,
        elem1 + offsets::TMAP_NAME_PTR_VALUE,
        &GRASS_TYPE.to_le_bytes(),
    );

    // Populate ULandscapeGrassType -> 1 FGrassVariety
    write_tarray(&mut mem, BASE, GRASS_TYPE + offsets::LGT_GRASS_VARIETIES, VARIETIES, 1);
    write_bytes(&mut mem, BASE, GRASS_TYPE + offsets::LGT_LAYER_ID, &3i32.to_le_bytes());
    write_bytes(
        &mut mem,
        BASE,
        VARIETIES + offsets::GV_GRASS_MESH,
        &MESH_OBJ.to_le_bytes(),
    );
    write_bytes(
        &mut mem,
        BASE,
        VARIETIES + offsets::GV_GRASS_DENSITY,
        &24.5f32.to_le_bytes(),
    );
    write_bytes(&mut mem, BASE, VARIETIES + offsets::GV_USE_GRID, &[1u8]);
    write_bytes(
        &mut mem,
        BASE,
        VARIETIES + offsets::GV_PLACEMENT_JITTER,
        &0.85f32.to_le_bytes(),
    );
    write_bytes(
        &mut mem,
        BASE,
        VARIETIES + offsets::GV_START_CULL_DISTANCE,
        &3500i32.to_le_bytes(),
    );
    write_bytes(
        &mut mem,
        BASE,
        VARIETIES + offsets::GV_END_CULL_DISTANCE,
        &5500i32.to_le_bytes(),
    );
    write_bytes(
        &mut mem,
        BASE,
        VARIETIES + offsets::GV_ALLOWED_DENSITY_RANGE,
        &0.25f32.to_le_bytes(),
    );
    write_bytes(
        &mut mem,
        BASE,
        VARIETIES + offsets::GV_ALLOWED_DENSITY_RANGE + 4,
        &0.95f32.to_le_bytes(),
    );
    write_bytes(&mut mem, BASE, VARIETIES + offsets::GV_SCALING, &[2u8]); // LockXY
    write_bytes(&mut mem, BASE, VARIETIES + offsets::GV_SCALE_X, &0.6f32.to_le_bytes());
    write_bytes(
        &mut mem,
        BASE,
        VARIETIES + offsets::GV_SCALE_X + 4,
        &1.4f32.to_le_bytes(),
    );
    write_bytes(&mut mem, BASE, VARIETIES + offsets::GV_SCALE_Z, &0.5f32.to_le_bytes());
    write_bytes(
        &mut mem,
        BASE,
        VARIETIES + offsets::GV_SCALE_Z + 4,
        &1.2f32.to_le_bytes(),
    );
    write_bytes(&mut mem, BASE, VARIETIES + offsets::GV_RANDOM_ROTATION, &[1u8]);
    write_bytes(&mut mem, BASE, VARIETIES + offsets::GV_ALIGN_TO_SURFACE, &[1u8]);
    write_bytes(&mut mem, BASE, VARIETIES + offsets::GV_SURFACE_FILTER, &[1u8]); // UpFacing

    let tile = LandscapeTilePod {
        component_ptr: COMP,
        _pad0: 0,
        ..Default::default()
    };
    let varieties = read_landscape_grass_varieties(&SliceMemory::new(BASE, &mem), exe_base, &tile);
    assert_eq!(varieties.len(), 1);
    let v = &varieties[0];
    assert_eq!(v.grass_type_name, "LGT_IslandBeach");
    assert_eq!(v.grass_mesh_name, "SM_BeachPebble_01");
    assert_eq!(v.clutter_kind, ClutterKind::BeachPebble);
    assert!((v.grass_density - 24.5).abs() < 1e-4);
    assert_eq!(v.start_cull_distance, 3500);
    assert_eq!(v.end_cull_distance, 5500);
    assert_eq!(v.scaling, GrassScalingMode::LockXY);
    assert!(v.random_rotation && v.align_to_surface);
    assert_eq!(v.surface_filter, GrassSurfaceFilter::UpFacing);
}

#[test]
fn deterministic_clutter_scatter_respects_masks_slope_water_and_normals() {
    // Build a 17x17 (1600 cm x 1600 cm = 16m x 16m) sloping beach heightfield:
    // - y in [0..4] (0..400 cm): underwater (z = -200..0 cm), painted WetSand
    // - y in [4..10] (400..1000 cm): gentle dry beach slope (+15 deg, z = 0..+160 cm), painted DrySand
    // - y in [10..17] (1000..1600 cm): steep cliff (+60 deg, z = 160..+1200 cm), painted DrySand + Rock
    let n = 17usize;
    let step_cm = 100.0f32;
    let mut positions = Vec::with_capacity(n * n);
    let mut uvs = Vec::with_capacity(n * n);
    for iy in 0..n {
        let y = iy as f32 * step_cm;
        let z = if iy <= 4 {
            -200.0 + (iy as f32) * 50.0
        } else if iy <= 10 {
            (iy - 4) as f32 * 26.8 // ~15 deg gentle beach slope
        } else {
            6.0 * 26.8 + (iy - 10) as f32 * 173.2 // ~60 deg cliff!
        };
        for ix in 0..n {
            positions.push([ix as f32 * step_cm, y, z]);
            uvs.push([ix as f32 / 16.0, iy as f32 / 16.0]);
        }
    }
    let mut normals = Vec::with_capacity(n * n);
    for iy in 0..n {
        let y0 = iy.saturating_sub(1);
        let y1 = (iy + 1).min(n - 1);
        for ix in 0..n {
            let x0 = ix.saturating_sub(1);
            let x1 = (ix + 1).min(n - 1);
            let dz_dx = (positions[iy * n + x1][2] - positions[iy * n + x0][2]) / ((x1 - x0).max(1) as f32 * step_cm);
            let dz_dy = (positions[y1 * n + ix][2] - positions[y0 * n + ix][2]) / ((y1 - y0).max(1) as f32 * step_cm);
            normals.push(normalize3([-dz_dx, -dz_dy, 1.0]));
        }
    }
    let mesh = LandscapeMeshData {
        positions,
        normals,
        uvs,
        indices: Vec::new(),
        min_local: [0.0, 0.0, -200.0],
        max_local: [1600.0, 1600.0, 1200.0],
    };

    // Construct a 17x17 real weightmap:
    //   y < 4: 100% WetSand (layer 1)
    //   y in 4..17: 100% DrySand (layer 0) on x < 12, 100% Grass (layer 2) on x >= 12
    let mut splat0 = vec![0u8; n * n * 4];
    for iy in 0..n {
        for ix in 0..n {
            let o = (iy * n + ix) * 4;
            if iy < 4 {
                splat0[o..o + 4].copy_from_slice(&[0, 255, 0, 0]);
            } else if ix < 12 {
                splat0[o..o + 4].copy_from_slice(&[255, 0, 0, 0]);
            } else {
                splat0[o..o + 4].copy_from_slice(&[0, 0, 255, 0]);
            }
        }
    }
    let wm = LandscapeWeightmapTile {
        landscape_component_ptr: 0x5000,
        landscape_proxy_ptr: 0,
        section_base_x: 0,
        section_base_y: 0,
        component_size_quads: 16,
        subsection_size_quads: 16,
        num_subsections: 1,
        weightmap_scale_bias: [1.0 / 17.0, 1.0 / 17.0, 0.5 / 17.0, 0.5 / 17.0],
        weightmap_subsection_offset: 1.0,
        width: n as u32,
        height: n as u32,
        layers: vec![
            WeightmapLayerInfo {
                layer_name: "DrySand".into(),
                layer_kind: LandscapeLayerKind::DrySand,
                layer_info_ptr: 0,
                phys_material_ptr: 0,
                hardness: 0.5,
                blend_method: 0,
                texture_index: 0,
                channel: 0,
                source_readable: true,
            },
            WeightmapLayerInfo {
                layer_name: "WetSand".into(),
                layer_kind: LandscapeLayerKind::WetSand,
                layer_info_ptr: 0,
                phys_material_ptr: 0,
                hardness: 0.5,
                blend_method: 0,
                texture_index: 0,
                channel: 1,
                source_readable: true,
            },
            WeightmapLayerInfo {
                layer_name: "Grass".into(),
                layer_kind: LandscapeLayerKind::Grass,
                layer_info_ptr: 0,
                phys_material_ptr: 0,
                hardness: 0.5,
                blend_method: 0,
                texture_index: 0,
                channel: 2,
                source_readable: true,
            },
        ],
        splat0_rgba8: splat0.clone(),
        splat1_rgba8: Vec::new(),
        semantic_splat_rgba8: splat0,
        referenced_texture_count: 1,
        readable_texture_count: 1,
        used_fallback_weights: false,
    };

    let tile = LandscapeTilePod {
        component_ptr: 0x5000,
        transform: TransformPod {
            rotation_xyzw: [0.0, 0.0, 0.0, 1.0],
            translation_xyz: [1000.0, 2000.0, 0.0],
            scale_xyz: [1.0, 1.0, 1.0],
        },
        component_size_quads: 16,
        subsection_size_quads: 16,
        num_subsections: 1,
        _pad0: 1,
        ..Default::default()
    };

    let rules = default_beach_clutter_rules();
    let b1 = generate_landscape_clutter(&tile, &mesh, &wm, &rules, 0.0, 42).expect("batch 1");
    let b2 = generate_landscape_clutter(&tile, &mesh, &wm, &rules, 0.0, 42).expect("batch 2");
    // 100% deterministic across runs!
    assert_eq!(b1.instances, b2.instances);
    assert!(
        !b1.instances.is_empty(),
        "beach pebbles and grass tufts must spawn on valid dry sand / grass bands"
    );

    let mut saw_pebble = false;
    let mut saw_grass = false;
    for inst in &b1.instances {
        // Underwater cutoff: water_level_z = 0.0, all default rules require z >= +2 cm.
        assert!(
            inst.world_position[2] >= 2.0,
            "underwater clutter leaked at z={}",
            inst.world_position[2]
        );
        // Steep cliff (~60 deg, y > 1050 cm) must reject all beach pebbles/driftwood/grass (max_slope <= 42 deg).
        let local_y = inst.world_position[1] - tile.transform.translation_xyz[1];
        assert!(
            local_y <= 1060.0,
            "clutter spawned on 60 deg cliff at local_y={local_y}, normal={:?}",
            inst.surface_normal
        );
        // DrySand pebbles must stay on DrySand (local_x < 1220 cm); Grass tufts on Grass (local_x > 1100 cm).
        let local_x = inst.world_position[0] - tile.transform.translation_xyz[0];
        if inst.clutter_kind == ClutterKind::BeachPebble {
            saw_pebble = true;
            assert!(local_x < 1220.0, "pebble spawned outside DrySand at local_x={local_x}");
        }
        if inst.clutter_kind == ClutterKind::GrassTuft {
            saw_grass = true;
            assert!(
                local_x > 1080.0,
                "grass tuft spawned outside Grass mask at local_x={local_x}"
            );
        }
        // Verify surface normal alignment: transformed +Z column of tile_relative_rows must align with surface_normal!
        let col_z = normalize3([
            inst.tile_relative_rows[0][2],
            inst.tile_relative_rows[1][2],
            inst.tile_relative_rows[2][2],
        ]);
        let dot =
            col_z[0] * inst.surface_normal[0] + col_z[1] * inst.surface_normal[1] + col_z[2] * inst.surface_normal[2];
        assert!(
            dot > 0.999,
            "instance +Z axis {col_z:?} misaligned with terrain normal {:?} (dot={dot})",
            inst.surface_normal
        );
    }
    assert!(saw_pebble, "expected DrySand BeachPebble instances");
    assert!(saw_grass, "expected Grass GrassTuft instances");
}

/// Stage 3E.2 regression: the camera's real beach tile (Stage 3C.5 proof,
/// `zero_inst=26`) — Island paint layers
/// `["Data_Wetness","Beach_Sands","Cliff_Talus_Gravel","Riverbed",
/// "Grass_and_UW_Grass","Jungle_and_Coral","Data_Rockiness","Data_Fertility"]`,
/// sand-dominant splat, camera ground Z = -14293.64 cm with
/// `water_level_z = -14460.235 cm` (+166 cm above water) — must scatter
/// >50 above-water shoreline pebbles/driftwood instead of 0 instances.

#[test]
fn beach_sands_coastal_tile_scatters_shoreline_clutter_not_zero() {
    // Real Island layer-name classification (root cause #2: gravel/riverbed).
    assert_eq!(
        LandscapeLayerKind::from_layer_name("Beach_Sands"),
        LandscapeLayerKind::DrySand
    );
    assert_eq!(
        LandscapeLayerKind::from_layer_name("Cliff_Talus_Gravel"),
        LandscapeLayerKind::Pebbles
    );
    assert_eq!(
        LandscapeLayerKind::from_layer_name("Riverbed"),
        LandscapeLayerKind::Pebbles
    );
    assert_eq!(
        LandscapeLayerKind::from_layer_name("Data_Wetness"),
        LandscapeLayerKind::Other
    );
    assert_eq!(
        LandscapeLayerKind::from_layer_name("Grass_and_UW_Grass"),
        LandscapeLayerKind::Grass
    );

    let water_level_z = -14_460.235f64;
    let n = 33usize; // 33x33 verts, 100 cm steps -> 3200x3200 cm coastal tile
    let mut positions = Vec::with_capacity(n * n);
    let mut uvs = Vec::with_capacity(n * n);
    for iy in 0..n {
        // Local Z 166..422 cm == +166..+422 cm above water (camera beach +166 cm).
        let z = 166.0 + (iy as f32) * 8.0;
        for ix in 0..n {
            positions.push([ix as f32 * 100.0, iy as f32 * 100.0, z]);
            uvs.push([ix as f32 / 32.0, iy as f32 / 32.0]);
        }
    }
    let mut normals = Vec::with_capacity(n * n);
    for iy in 0..n {
        let y0 = iy.saturating_sub(1);
        let y1 = (iy + 1).min(n - 1);
        for ix in 0..n {
            let x0 = ix.saturating_sub(1);
            let x1 = (ix + 1).min(n - 1);
            let dz_dx = (positions[iy * n + x1][2] - positions[iy * n + x0][2]) / ((x1 - x0).max(1) as f32 * 100.0);
            let dz_dy = (positions[y1 * n + ix][2] - positions[y0 * n + ix][2]) / ((y1 - y0).max(1) as f32 * 100.0);
            normals.push(normalize3([-dz_dx, -dz_dy, 1.0]));
        }
    }
    let mesh = LandscapeMeshData {
        positions,
        normals,
        uvs,
        indices: Vec::new(),
        min_local: [0.0, 0.0, 166.0],
        max_local: [3200.0, 3200.0, 422.0],
    };

    // 8 real Island layers; splat0 = layers 0..4 = 85% Beach_Sands,
    // 10% Cliff_Talus_Gravel, 5% Riverbed (217+25+13 = 255).
    let layer_names = [
        "Data_Wetness",
        "Beach_Sands",
        "Cliff_Talus_Gravel",
        "Riverbed",
        "Grass_and_UW_Grass",
        "Jungle_and_Coral",
        "Data_Rockiness",
        "Data_Fertility",
    ];
    let layers: Vec<WeightmapLayerInfo> = layer_names
        .iter()
        .enumerate()
        .map(|(i, name)| WeightmapLayerInfo {
            layer_name: (*name).to_string(),
            layer_kind: LandscapeLayerKind::from_layer_name(name),
            layer_info_ptr: 0,
            phys_material_ptr: 0,
            hardness: 0.5,
            blend_method: 0,
            texture_index: (i / 4) as u8,
            channel: (i % 4) as u8,
            source_readable: true,
        })
        .collect();
    let mut splat0 = vec![0u8; n * n * 4];
    for px in splat0.chunks_exact_mut(4) {
        px.copy_from_slice(&[0, 217, 25, 13]);
    }
    let wm = LandscapeWeightmapTile {
        landscape_component_ptr: 0x6000,
        landscape_proxy_ptr: 0,
        section_base_x: 0,
        section_base_y: 0,
        component_size_quads: 32,
        subsection_size_quads: 32,
        num_subsections: 1,
        weightmap_scale_bias: [1.0 / 33.0, 1.0 / 33.0, 0.5 / 33.0, 0.5 / 33.0],
        weightmap_subsection_offset: 1.0,
        width: n as u32,
        height: n as u32,
        layers,
        splat0_rgba8: splat0.clone(),
        splat1_rgba8: vec![0u8; n * n * 4],
        semantic_splat_rgba8: splat0,
        referenced_texture_count: 2,
        readable_texture_count: 2,
        used_fallback_weights: false,
    };
    // DrySand family weight = Beach_Sands + gravel + riverbed = 1.0 (root cause #2).
    let dry_w = wm.sample_kind_weight(0.5, 0.5, LandscapeLayerKind::DrySand);
    assert!(dry_w > 0.99, "DrySand family weight at beach center = {dry_w}");
    let pebble_w = wm.sample_kind_weight(0.5, 0.5, LandscapeLayerKind::Pebbles);
    assert!((pebble_w - 38.0 / 255.0).abs() < 0.01, "Pebbles weight = {pebble_w}");

    let tile = LandscapeTilePod {
        component_ptr: 0x6000,
        transform: TransformPod {
            rotation_xyzw: [0.0, 0.0, 0.0, 1.0],
            translation_xyz: [10_000.0, 20_000.0, water_level_z],
            scale_xyz: [1.0, 1.0, 1.0],
        },
        component_size_quads: 32,
        subsection_size_quads: 32,
        num_subsections: 1,
        _pad0: 1,
        ..Default::default()
    };

    let rules = default_beach_clutter_rules();
    let batch = generate_landscape_clutter(&tile, &mesh, &wm, &rules, water_level_z, 42).expect("beach clutter batch");
    assert!(
        batch.instances.len() > 50,
        "sand-dominant beach tile must scatter >50 shoreline instances, got {}",
        batch.instances.len()
    );
    let mut saw_pebble = false;
    let mut saw_driftwood = false;
    for inst in &batch.instances {
        let above = inst.world_position[2] - water_level_z;
        assert!(
            above >= 160.0,
            "instance below the +166 cm beach band at above_water={above}"
        );
        saw_pebble |= inst.clutter_kind == ClutterKind::BeachPebble;
        saw_driftwood |= inst.clutter_kind == ClutterKind::Driftwood;
    }
    assert!(saw_pebble, "expected BeachPebble instances on Beach_Sands");
    assert!(saw_driftwood, "expected Driftwood instances on Beach_Sands");

    // Root causes #1+#3: a legacy variety cooking `SurfaceFilter=None` and a
    // degenerate `[0, 0]` AllowedDensityRange must still scatter (UE5: None =
    // no filtering; unset interval = ungated), not zero the whole tile.
    let variety = LandscapeGrassVarietyDesc {
        grass_type_ptr: 0xAA01,
        grass_type_name: "GT_Island_Beach".into(),
        variety_index: 0,
        layer_id: 1,
        grass_mesh_ptr: 0xBEEF,
        grass_mesh_name: "SM_BeachPebble_01".into(),
        grass_density: 18.0,
        use_grid: true,
        placement_jitter: 0.9,
        min_draw_distance: 0,
        start_cull_distance: 2800,
        end_cull_distance: 4200,
        allowed_density_range: [0.0, 0.0],
        scaling: GrassScalingMode::Uniform,
        scale_x: [0.6, 1.5],
        scale_y: [0.6, 1.5],
        scale_z: [0.5, 1.2],
        weight_attenuates_max_scale: false,
        max_scale_weight_attenuation: 1.0,
        random_rotation: true,
        align_to_surface: true,
        align_to_triangle_normals: false,
        cast_dynamic_shadow: false,
        surface_filter: GrassSurfaceFilter::None,
        clutter_kind: ClutterKind::BeachPebble,
    };
    let rule = ClutterScatterRule::from_grass_variety(&variety, ClutterWeightMask::Kind(LandscapeLayerKind::DrySand));
    assert_eq!(rule.allowed_weight_range, [0.0, 1.0]);
    let legacy =
        generate_landscape_clutter(&tile, &mesh, &wm, &[rule], water_level_z, 7).expect("legacy-variety batch");
    assert!(
        legacy.instances.len() > 50,
        "SurfaceFilter=None + degenerate range variety must scatter >50, got {}",
        legacy.instances.len()
    );
    assert!(legacy.instances.iter().all(|i| i.mesh_ptr == 0xBEEF));
}

/// Stage 3H.2 regression on the real spawn geometry: a full 256 m Island
/// coastal tile (camera `(-105183, 225079, -14294)`, ocean
/// `water_level_z = -14460.235`, +166 cm above water) painted with the 8
/// real layers must scatter hundreds of beach instances — not `zero_inst`
/// — including WetSand-masked shoreline rocks (Island has no WetSand
/// paint layer; the shoreline family is gravel/riverbed/`Data_Wetness`)
/// and a variety cooking a tiny 15 m `EndCullDistance` (floored to 60 m).

#[test]
fn real_island_255m_beach_tile_scatters_hundreds_not_zero() {
    let water_level_z = -14_460.235f64;
    let n = 65usize; // 65x65 verts, 400 cm steps -> 25600x25600 cm tile
    let mut positions = Vec::with_capacity(n * n);
    let mut uvs = Vec::with_capacity(n * n);
    for iy in 0..n {
        // Above-water elevation sweeps the shoreline: -300 cm (ocean floor)
        // through the waterline at iy=12 to +1300 cm (upper beach) at iy=64.
        let above = -300.0 + (iy as f32) * 25.0;
        for ix in 0..n {
            positions.push([ix as f32 * 400.0, iy as f32 * 400.0, above]);
            uvs.push([ix as f32 / 64.0, iy as f32 / 64.0]);
        }
    }
    let mut normals = Vec::with_capacity(n * n);
    for iy in 0..n {
        let y0 = iy.saturating_sub(1);
        let y1 = (iy + 1).min(n - 1);
        for ix in 0..n {
            let x0 = ix.saturating_sub(1);
            let x1 = (ix + 1).min(n - 1);
            let dz_dx = (positions[iy * n + x1][2] - positions[iy * n + x0][2]) / ((x1 - x0).max(1) as f32 * 400.0);
            let dz_dy = (positions[y1 * n + ix][2] - positions[y0 * n + ix][2]) / ((y1 - y0).max(1) as f32 * 400.0);
            normals.push(normalize3([-dz_dx, -dz_dy, 1.0]));
        }
    }
    let mesh = LandscapeMeshData {
        positions,
        normals,
        uvs,
        indices: Vec::new(),
        min_local: [0.0, 0.0, -300.0],
        max_local: [25_600.0, 25_600.0, 1_300.0],
    };

    let layer_names = [
        "Data_Wetness",
        "Beach_Sands",
        "Cliff_Talus_Gravel",
        "Riverbed",
        "Grass_and_UW_Grass",
        "Jungle_and_Coral",
        "Data_Rockiness",
        "Data_Fertility",
    ];
    let layers: Vec<WeightmapLayerInfo> = layer_names
        .iter()
        .enumerate()
        .map(|(i, name)| WeightmapLayerInfo {
            layer_name: (*name).to_string(),
            layer_kind: LandscapeLayerKind::from_layer_name(name),
            layer_info_ptr: 0,
            phys_material_ptr: 0,
            hardness: 0.5,
            blend_method: 0,
            texture_index: (i / 4) as u8,
            channel: (i % 4) as u8,
            source_readable: true,
        })
        .collect();
    let mut splat0 = vec![0u8; n * n * 4];
    for px in splat0.chunks_exact_mut(4) {
        px.copy_from_slice(&[60, 120, 45, 30]);
    }
    let wm = LandscapeWeightmapTile {
        landscape_component_ptr: 0x6000,
        landscape_proxy_ptr: 0,
        section_base_x: 0,
        section_base_y: 0,
        component_size_quads: 64,
        subsection_size_quads: 64,
        num_subsections: 1,
        weightmap_scale_bias: [1.0 / 65.0, 1.0 / 65.0, 0.5 / 65.0, 0.5 / 65.0],
        weightmap_subsection_offset: 1.0,
        width: n as u32,
        height: n as u32,
        layers,
        splat0_rgba8: splat0.clone(),
        splat1_rgba8: vec![0u8; n * n * 4],
        semantic_splat_rgba8: splat0,
        referenced_texture_count: 2,
        readable_texture_count: 2,
        used_fallback_weights: false,
    };
    // WetSand family on Island = Data_Wetness(60) + gravel(45) + riverbed(30).
    let wet_w = wm.sample_kind_weight(0.5, 0.5, LandscapeLayerKind::WetSand);
    assert!(
        wet_w > 0.5,
        "WetSand shoreline family weight at beach = {wet_w} (Island has no WetSand paint layer)"
    );

    // Chaos-style tile (unit scale, positions already cm) positioned so the
    // real spawn camera sits inside it at local (10000, 7200) cm, +150 cm
    // above water on the beach band (camera ground is +166 cm).
    let tile = LandscapeTilePod {
        component_ptr: 0x6000,
        transform: TransformPod {
            rotation_xyzw: [0.0, 0.0, 0.0, 1.0],
            translation_xyz: [-115_183.0, 217_879.0, water_level_z],
            scale_xyz: [1.0, 1.0, 1.0],
        },
        component_size_quads: 64,
        subsection_size_quads: 64,
        num_subsections: 1,
        _pad0: 1,
        ..Default::default()
    };

    let mut rules = default_beach_clutter_rules();
    // Shoreline-rock variety masked WetSand with a tiny cooked 15 m cull.
    let shore_variety = LandscapeGrassVarietyDesc {
        grass_type_ptr: 0xAA77,
        grass_type_name: "GT_Island_ShoreRocks".into(),
        variety_index: 9,
        layer_id: 1,
        grass_mesh_ptr: 0xBEEF,
        grass_mesh_name: "SM_SmallRock_01".into(),
        grass_density: 10.0,
        use_grid: true,
        placement_jitter: 0.85,
        min_draw_distance: 0,
        start_cull_distance: 900,
        end_cull_distance: 1500,
        allowed_density_range: [0.1, 1.0],
        scaling: GrassScalingMode::Uniform,
        scale_x: [0.7, 1.8],
        scale_y: [0.7, 1.8],
        scale_z: [0.5, 1.3],
        weight_attenuates_max_scale: false,
        max_scale_weight_attenuation: 1.0,
        random_rotation: true,
        align_to_surface: true,
        align_to_triangle_normals: false,
        cast_dynamic_shadow: false,
        surface_filter: GrassSurfaceFilter::UpFacing,
        clutter_kind: ClutterKind::ShorelineRock,
    };
    let shore_rule =
        ClutterScatterRule::from_grass_variety(&shore_variety, ClutterWeightMask::Kind(LandscapeLayerKind::WetSand));
    assert_eq!(
        shore_rule.end_cull_cm, MIN_CLUTTER_END_CULL_CM,
        "tiny 1500 cm cooked EndCullDistance must floor to 60 m"
    );
    rules.push(shore_rule);

    let batch = generate_landscape_clutter(&tile, &mesh, &wm, &rules, water_level_z, 42).expect("beach batch");
    assert!(
        batch.instances.len() > 200,
        "256 m Island beach tile must scatter hundreds of instances, got {}",
        batch.instances.len()
    );
    assert!(
        batch.instances.iter().all(|i| i.end_cull_cm >= MIN_CLUTTER_END_CULL_CM),
        "every instance must carry the 60 m end-cull floor"
    );
    assert!(
        batch.instances.iter().any(|i| i.mesh_ptr == 0xBEEF),
        "WetSand-masked shoreline rocks must scatter on gravel/riverbed/wetness shoreline"
    );
    // Instances exist in the camera's real foreground (spawn point inside
    // the tile), not only on distant tile corners.
    let near = batch
        .instances
        .iter()
        .filter(|i| {
            let dx = i.world_position[0] - (-105_183.0);
            let dy = i.world_position[1] - 225_079.0;
            dx * dx + dy * dy < 6_000.0 * 6_000.0
        })
        .count();
    assert!(near > 0, "expected clutter within 60 m of the spawn camera, got {near}");
    // No pebble spawned below the -15 cm shoreline band.
    assert!(
        batch
            .instances
            .iter()
            .filter(|i| i.clutter_kind == ClutterKind::BeachPebble)
            .all(|i| i.world_position[2] - water_level_z >= -15.1),
        "beach pebbles must not scatter below the -15 cm waterline band"
    );
}

/// Stage 3H.4 regression: UE5 `Data_*` procedural masks (`bNoWeightBlend`)
/// flooded the semantic splat — `Data_Sandiness=1.0` painted the jungle
/// hillside bare sand and `Data_Rockiness` added rock — even where the
/// visual paint is grass. Data masks must not classify as DrySand/Rock
/// nor contribute to `semantic_splat`, while staying readable in
/// `splat0`/`splat1` (3H.2 `Data_Wetness` shoreline sampling).

#[test]
fn ism_clutter_diagnostic_flags_gpu_only_hism_and_projected_radius_drop() {
    const BASE: u64 = 0x01_0000_0000;
    let exe_base = (BASE + 0x100) - u64::from(globals::GNAME_POOL_RVA) - 0x10;
    const FNAME_BLOCK: u64 = BASE + 0x200;
    const COMP: u64 = BASE + 0x1000;
    const MESH: u64 = BASE + 0x2000;
    let mut mem = vec![0u8; 0x3000];
    let l = CLIENT_98_15_LAYOUT;

    let mesh_ci = write_fname_pool_entry(&mut mem, BASE, exe_base, FNAME_BLOCK, 2, "SM_BeachTwig_02");
    write_bytes(&mut mem, BASE, MESH + 0x18, &mesh_ci.to_le_bytes());
    write_bytes(&mut mem, BASE, COMP + l.static_mesh_asset as u64, &MESH.to_le_bytes());
    // Empty CPU PerInstanceSMData (0 instances) while HISM has 480 GPU instances to render!
    write_tarray(&mut mem, BASE, COMP + l.ism_per_instance_data as u64, 0, 0);
    write_bytes(
        &mut mem,
        BASE,
        COMP + offsets::HISM_INSTANCE_COUNT_TO_RENDER,
        &480i32.to_le_bytes(),
    );
    write_bytes(
        &mut mem,
        BASE,
        COMP + l.ism_instance_end_cull_distance as u64,
        &4500i32.to_le_bytes(),
    );
    write_bytes(
        &mut mem,
        BASE,
        COMP + offsets::HISM_TRANSLATED_INSTANCE_SPACE_ORIGIN,
        &250.0f64.to_le_bytes(),
    );

    let diag = diagnose_ism_clutter_component(&SliceMemory::new(BASE, &mem), exe_base, COMP, 10.0)
        .expect("diagnose HISM clutter");
    assert_eq!(diag.clutter_kind, ClutterKind::Twig);
    assert_eq!(diag.cpu_instance_count, 0);
    assert_eq!(diag.hism_render_count, 480);
    assert!(diag
        .drop_reasons
        .contains(&ClutterDropReason::GpuOnlyEmptyCpuInstanceBuffer));
    assert!(diag
        .drop_reasons
        .contains(&ClutterDropReason::TranslatedInstanceSpaceOriginOffset));
    assert!(diag
        .drop_reasons
        .contains(&ClutterDropReason::AggressiveProjectedRadiusCull));
    assert!(recommended_clutter_proj_ratio_sq(10.0, 4500.0) < 0.0110 * 0.0110);
}

#[test]
fn clutter_ratio_curve_covers_driftwood_sized_props_to_end_cull() {
    // Stage 3.1: 45..120 cm ground clutter (driftwood, tufts, shoreline rocks)
    // must use the calibrated radius/end curve so projected-size culling lands
    // at EndCullDistance (65 m), not at the coarse 0.011^2 foliage ratio (~55 m).
    let coarse = 0.0110 * 0.0110;
    let driftwood = recommended_clutter_proj_ratio_sq(60.0, 6_500.0);
    assert!(driftwood < coarse && driftwood > 0.0);
    // 60 cm prop at 55 m survives: rad^2 >= d^2 * ratio  (3600 >= 30.25e6 * ratio).
    assert!(60.0 * 60.0 >= 5_500.0 * 5_500.0 * driftwood);
    let tuft = recommended_clutter_proj_ratio_sq(45.0, 4_500.0);
    assert!(tuft < coarse && 45.0 * 45.0 >= 4_400.0 * 4_400.0 * tuft);
    // Large props (>= 120 cm) keep the coarse foliage ratio.
    assert_eq!(recommended_clutter_proj_ratio_sq(200.0, 6_500.0), coarse);
}

#[test]
fn clutter_ratio_respects_150m_host_end_cull_floor_not_80m_cap() {
    // Stage V3.3: `end` must honor 15_000 cm (host floor) instead of the old
    // 8_000 cm clamp that proj-culled shoreline pebbles at 60-150 m.
    let at_150m = recommended_clutter_proj_ratio_sq(60.0, 15_000.0);
    let at_80m_cap = recommended_clutter_proj_ratio_sq(60.0, 8_000.0);
    let expected = (60.0f32 / 15_000.0) * (60.0 / 15_000.0);
    assert!(
        (at_150m - expected).abs() < 1e-12,
        "60 cm driftwood at 150 m: {at_150m} vs {expected}"
    );
    assert!(
        at_150m < at_80m_cap,
        "150 m floor must survive farther than the 80 m cap"
    );
    // 60 cm driftwood at 120 m survives with the 150 m floor, died under the 80 m cap.
    assert!(60.0 * 60.0 >= 12_000.0 * 12_000.0 * at_150m);
    assert!(60.0 * 60.0 < 12_000.0 * 12_000.0 * at_80m_cap);
    // 15 cm pebble with a 150 m end-cull: ratio clamps at the 0.0015 floor and
    // the pebble stays drawn at 90 m (the old 80 m cap killed it well before).
    let pebble = recommended_clutter_proj_ratio_sq(15.0, 15_000.0);
    assert!(15.0 * 15.0 >= 9_000.0 * 9_000.0 * pebble);
}

#[test]
fn landscape_foliage_hism_extraction_dedups_and_bakes_translated_origin() {
    use std::collections::HashSet;

    const BASE: u64 = 0x01_0000_0000;
    let exe_base = (BASE + 0x100) - u64::from(globals::GNAME_POOL_RVA) - 0x10;
    const PROXY: u64 = BASE + 0x4000;
    const FOL1: u64 = BASE + 0x1000;
    const FOL_KNOWN: u64 = BASE + 0x1800;
    const FOL_GPU: u64 = BASE + 0x2000;
    const MESH: u64 = BASE + 0x2800;
    const INST1: u64 = BASE + 0x6000;
    const LIST: u64 = BASE + 0x5000;
    const TILE_COMP: u64 = BASE + 0x3000;
    let mut mem = vec![0u8; 0x7000];
    let l = CLIENT_98_15_LAYOUT;

    // FOL1: CPU-readable HISM, 3 instances, translated origin (100, -50, 25),
    // component-to-world translation (1000, 2000, 3000) at the layout offset.
    write_bytes(&mut mem, BASE, FOL1 + l.static_mesh_asset as u64, &MESH.to_le_bytes());
    write_tarray(&mut mem, BASE, FOL1 + l.ism_per_instance_data as u64, INST1, 3);
    write_bytes(
        &mut mem,
        BASE,
        FOL1 + l.scene_component_to_world as u64 + 32,
        &1000.0f64.to_le_bytes(),
    );
    write_bytes(
        &mut mem,
        BASE,
        FOL1 + l.scene_component_to_world as u64 + 40,
        &2000.0f64.to_le_bytes(),
    );
    write_bytes(
        &mut mem,
        BASE,
        FOL1 + l.scene_component_to_world as u64 + 48,
        &3000.0f64.to_le_bytes(),
    );
    write_bytes(
        &mut mem,
        BASE,
        FOL1 + offsets::HISM_TRANSLATED_INSTANCE_SPACE_ORIGIN,
        &100.0f64.to_le_bytes(),
    );
    write_bytes(
        &mut mem,
        BASE,
        FOL1 + offsets::HISM_TRANSLATED_INSTANCE_SPACE_ORIGIN + 8,
        &(-50.0f64).to_le_bytes(),
    );
    write_bytes(
        &mut mem,
        BASE,
        FOL1 + offsets::HISM_TRANSLATED_INSTANCE_SPACE_ORIGIN + 16,
        &25.0f64.to_le_bytes(),
    );

    // FOL_GPU: empty CPU buffer while HISM renders 480 GPU instances.
    write_bytes(
        &mut mem,
        BASE,
        FOL_GPU + l.static_mesh_asset as u64,
        &MESH.to_le_bytes(),
    );
    write_tarray(&mut mem, BASE, FOL_GPU + l.ism_per_instance_data as u64, 0, 0);
    write_bytes(
        &mut mem,
        BASE,
        FOL_GPU + offsets::HISM_INSTANCE_COUNT_TO_RENDER,
        &480i32.to_le_bytes(),
    );

    // Proxy FoliageComponents: [FOL1, FOL1 (repeat), FOL_KNOWN (actor-discovered), FOL_GPU].
    let mut list = Vec::new();
    for p in [FOL1, FOL1, FOL_KNOWN, FOL_GPU] {
        list.extend_from_slice(&p.to_le_bytes());
    }
    write_bytes(&mut mem, BASE, LIST, &list);
    write_tarray(&mut mem, BASE, PROXY + offsets::PROXY_FOLIAGE_COMPONENTS, LIST, 4);
    // Tile component OuterPrivate (+0x20) points at the proxy.
    write_bytes(
        &mut mem,
        BASE,
        TILE_COMP + offsets::UOBJECT_OUTER_PRIVATE,
        &PROXY.to_le_bytes(),
    );

    let reader = SliceMemory::new(BASE, &mem);
    let tile = LandscapeTilePod {
        component_ptr: TILE_COMP,
        _pad0: 0,
        ..Default::default()
    };
    assert_eq!(landscape_proxy_ptrs_for_tiles(&reader, &[tile]), vec![PROXY]);

    let known: HashSet<u64> = HashSet::from([FOL_KNOWN]);
    let (batches, stats) = read_landscape_foliage_hism_batches(&reader, exe_base, PROXY, &known);
    assert_eq!(stats.comps, 4);
    assert_eq!(stats.added, 1, "only FOL1 is new and CPU-readable");
    assert_eq!(stats.dup, 2, "repeat + actor-discovered known component");
    assert_eq!(stats.gpu_only, 1);
    assert_eq!(stats.translated, 1);
    assert_eq!(stats.total_inst, 3);
    assert_eq!(batches.len(), 1);
    assert_eq!(batches[0].component_ptr, FOL1);
    assert_eq!(batches[0].static_mesh_ptr, MESH);
    assert_eq!(batches[0].instance_count, 3);
    // TranslatedInstanceSpaceOrigin baked into world translation.
    assert_eq!(batches[0].transform.translation_xyz, [1100.0, 1950.0, 3025.0]);
}

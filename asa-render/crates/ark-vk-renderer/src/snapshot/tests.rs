use super::*;

fn sample_v1_snapshot() -> SceneSnapshot {
    let ident = [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0]];
    SceneSnapshot {
        width: 320,
        height: 180,
        meshes: vec![SavedMesh {
            key: 101,
            vertices: vec![
                LiveVertex {
                    pos: [0.0, 100.0, 0.0],
                    normal: [0.0, -1.0, 0.0],
                    uv: [0.0, 0.0],
                    tangent: [1.0, 0.0, 0.0, 1.0],
                },
                LiveVertex {
                    pos: [10.0, 100.0, 0.0],
                    normal: [0.0, -1.0, 0.0],
                    uv: [1.0, 0.0],
                    tangent: [1.0, 0.0, 0.0, 1.0],
                },
                LiveVertex {
                    pos: [5.0, 100.0, 10.0],
                    normal: [0.0, -1.0, 0.0],
                    uv: [0.5, 1.0],
                    tangent: [1.0, 0.0, 0.0, 1.0],
                },
            ],
            indices: vec![0, 1, 2],
        }],
        skinned_meshes: Vec::new(),
        textures: vec![SavedTexture {
            key: 55,
            width: 2,
            height: 2,
            format: LiveTextureFormat::Rgba8Srgb,
            bytes: vec![200u8; 16],
        }],
        packet: LiveFramePacket {
            view_projection: [[1.0; 4]; 4],
            inv_view_projection: [[1.0; 4]; 4],
            camera_world_z: 120.0,
            water_level_rel_z: -50.0,
            water_enabled: true,
            time_seconds: 12.5,
            sun_direction: [0.3, -0.4, 0.86],
            sun_color: [1.0, 0.95, 0.88],
            sun_intensity: 3.1,
            instances: vec![LiveInstance {
                rows: ident,
                tint: [1.0, 1.0, 1.0, 0.0],
                material_params: [0.7, 0.0, 0.0, 0.0],
            }],
            skinned_instances: Vec::new(),
            bone_matrices: Vec::new(),
            lights: Vec::new(),
            draws: vec![LiveMeshDraw {
                mesh_key: 101,
                texture_key: 55,
                indices: 0..3,
                instances: 0..1,
                alpha_masked: false,
                two_sided: false,
                cast_shadow: true,
                near_shadow: true,
                shadow_only: false,
            }],
            skinned_draws: Vec::new(),
            landscape_draws: Vec::new(),
        },
    }
}

#[test]
fn v1_snapshot_reads_cleanly_in_both_v1_and_v2_loaders() {
    let dir = std::env::temp_dir().join(format!("ark_snap_v1_{}", std::process::id()));
    let path = dir.join("scene_v1.bin");
    let mut snap = sample_v1_snapshot();
    snap.skinned_meshes.push(SavedSkinnedMesh {
        key: 202,
        vertices: vec![
            LiveSkinnedVertex {
                pos: [0.0, 100.0, 10.0],
                normal: [0.0, -1.0, 0.0],
                uv: [0.0, 0.0],
                tangent: [0.0; 4], // deliberately zeroed -> v1 read must synthesize real UV tangent!
                joints: [0, 0, 0, 0],
                weights: [1.0, 0.0, 0.0, 0.0],
            },
            LiveSkinnedVertex {
                pos: [10.0, 100.0, 10.0],
                normal: [0.0, -1.0, 0.0],
                uv: [1.0, 0.0],
                tangent: [0.0; 4],
                joints: [0, 0, 0, 0],
                weights: [1.0, 0.0, 0.0, 0.0],
            },
            LiveSkinnedVertex {
                pos: [0.0, 100.0, 0.0],
                normal: [0.0, -1.0, 0.0],
                uv: [0.0, 1.0],
                tangent: [0.0; 4],
                joints: [0, 0, 0, 0],
                weights: [1.0, 0.0, 0.0, 0.0],
            },
        ],
        indices: vec![0, 1, 2],
    });
    snap.save_to_file(&path).expect("save v1");

    let loaded_v1 = SceneSnapshot::load_from_file(&path).expect("load v1");
    assert_eq!(loaded_v1.width, 320);
    assert_eq!(loaded_v1.meshes.len(), 1);
    assert_eq!(loaded_v1.skinned_meshes.len(), 1);
    assert_eq!(loaded_v1.textures.len(), 1);
    for v in &loaded_v1.meshes[0].vertices {
        assert!((v.tangent[0] - 1.0).abs() < 1e-4 && v.tangent[1].abs() < 1e-4 && v.tangent[2].abs() < 1e-4);
        assert_eq!(v.tangent[3], 1.0);
    }
    // Skinned wall facing -Y with +U = +X and +V = -Z => T = (+1, 0, 0), B = cross(N, T) * (-1) = (0, 0, -1)!
    for v in &loaded_v1.skinned_meshes[0].vertices {
        assert!((v.tangent[0] - 1.0).abs() < 1e-4 && v.tangent[1].abs() < 1e-4 && v.tangent[2].abs() < 1e-4);
        assert_eq!(v.tangent[3], -1.0);
    }

    let loaded_v2 = SceneSnapshotV2::load_from_file(&path).expect("load v1 via v2 reader");
    assert_eq!(loaded_v2.version, 1);
    assert_eq!(loaded_v2.base.width, 320);
    assert_eq!(loaded_v2.base.skinned_meshes[0].vertices[0].tangent[3], -1.0);
    assert!(loaded_v2.materials.is_empty());
    assert!(loaded_v2.nanite_meshes.is_empty());
    assert!(loaded_v2.landscape_weightmaps.is_empty());
    assert!(loaded_v2.clutter_batches.is_empty());
    assert!(loaded_v2.slate_overlay.is_none());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn v2_snapshot_roundtrips_all_pillars_and_is_v1_readable() {
    let dir = std::env::temp_dir().join(format!("ark_snap_v2_{}", std::process::id()));
    let path = dir.join("scene_v2.bin");

    let mut v2 = SceneSnapshotV2::from_v1(sample_v1_snapshot());
    v2.materials.push(SavedPbrMaterial {
        material_key: 9001,
        name: "MI_PalmFrond_Tropical".into(),
        albedo_tex_key: 55,
        normal_tex_key: 56,
        orm_tex_key: 57,
        emissive_tex_key: 0,
        base_tint: [0.45, 0.72, 0.22, 1.0],
        emissive_tint: [0.0, 0.0, 0.0, 0.0],
        pbr_scalars: [0.62, 0.0, 0.5, 1.0],
        alpha_cutoff: 0.33,
        flags: 0b111,
    });
    v2.nanite_meshes.push(SavedNaniteMesh {
        key: 7007,
        cluster_count: 14,
        lod_error_px: 0.85,
        vertices: vec![
            LiveVertex {
                pos: [1.0, 2.0, 3.0],
                normal: [0.0, 0.0, 1.0],
                uv: [0.0, 0.0],
                tangent: [1.0, 0.0, 0.0, -1.0],
            },
            LiveVertex {
                pos: [4.0, 2.0, 3.0],
                normal: [0.0, 0.0, 1.0],
                uv: [1.0, 0.0],
                tangent: [1.0, 0.0, 0.0, -1.0],
            },
            LiveVertex {
                pos: [2.0, 5.0, 3.0],
                normal: [0.0, 0.0, 1.0],
                uv: [0.5, 1.0],
                tangent: [1.0, 0.0, 0.0, -1.0],
            },
        ],
        indices: vec![0, 1, 2],
        material_keys: vec![9001],
    });
    v2.landscape_weightmaps.push(SavedLandscapeWeightmap {
        tile_mesh_key: 101,
        width: 4,
        height: 4,
        layer_count: 4,
        layer_names: vec![
            "BeachSand".into(),
            "WetSand".into(),
            "JungleGrass".into(),
            "CliffRock".into(),
        ],
        layer_albedo_keys: vec![1, 2, 3, 4],
        layer_normal_keys: vec![11, 12, 13, 14],
        splat_weights: vec![255, 0, 0, 0].repeat(16),
    });
    v2.clutter_batches.push(SavedClutterBatch {
        mesh_key: 7007,
        material_key: 9001,
        texture_key: 55,
        instances: vec![LiveInstance {
            rows: [[1.0, 0.0, 0.0, 15.0], [0.0, 1.0, 0.0, 25.0], [0.0, 0.0, 1.0, 0.0]],
            tint: [0.8, 0.75, 0.65, 0.0],
            material_params: [0.85, 0.0, 0.0, 0.0],
        }],
        alpha_masked: true,
        two_sided: true,
        cast_shadow: true,
    });
    v2.slate_overlay = Some(SavedSlateOverlay {
        width: 4,
        height: 2,
        blend_mode: 3,
        rgba8: vec![255, 220, 90, 128].repeat(8),
    });
    let mut custom_mat = UniversalMaterialGpu::default();
    custom_mat.tex_primary = [10, 11, 12, 13];
    custom_mat.tex_secondary = [14, 15, 16, 0x0201];
    custom_mat.flags_and_swizzle = [0x1F5, 0x3210, 0x0302_0100, 0xCAFE_BABE];
    custom_mat.base_color_alpha_clip = [0.45, 0.72, 0.22, 0.33];
    custom_mat.pbr_scalars = [0.62, 0.15, 0.95, 1.25];
    custom_mat.emissive_color_intensity = [0.2, 0.8, 1.0, 3.5];
    custom_mat.subsurface_color_strength = [0.4, 0.7, 0.1, 0.6];
    custom_mat.detail_triplanar_wind = [12.0, 0.4, 0.02, 0.35];
    custom_mat.coat_wetness_uv = [0.25, 0.10, 0.8, 2.0];
    v2.universal_materials = vec![UniversalMaterialGpu::default(), custom_mat];
    v2.material_table_hash = 0xDEAD_BEEF_1234_5678;
    v2.material_bindings = vec![SavedMaterialBinding {
        key: 9001,
        binding: LiveMaterialBinding {
            material_slot: 1,
            feature_flags: 0x1F5,
            albedo_tex_key: 55,
            normal_tex_key: 56,
            orm_tex_key: 57,
            emissive_tex_key: 58,
        },
    }];
    v2.frame_params = Some(LiveFrameParams {
        sun_intensity: 8.5,
        sun_color_rgb: [1.0, 0.92, 0.81],
        sky_intensity: 1.35,
        sky_zenith_rgb: [0.13, 0.41, 0.64],
        sky_horizon_rgb: [0.81, 0.86, 0.79],
        lower_hemisphere_rgb: [0.44, 0.32, 0.20],
        fog_density: 0.021,
        fog_height_falloff: 0.23,
        fog_inscattering_rgb: [0.65, 0.77, 0.83],
        fog_start_distance: 3800.0,
        cloud_bottom_km: 1.45,
        cloud_height_km: 3.60,
        exposure_ev100: -0.25,
        bloom_intensity: 0.18,
        ao_intensity: 0.95,
    });

    v2.save_to_file(&path).expect("save v2");
    let bytes_first = std::fs::read(&path).expect("read v2 bytes");

    // Backward-compatible base load from v2 file succeeds
    let base_only = SceneSnapshot::load_from_file(&path).expect("v1 loader reads v2 base");
    assert_eq!(base_only.width, 320);

    // Full v2 roundtrip preserves every pillar cleanly + byte-exact on re-save
    let back = SceneSnapshotV2::load_from_file(&path).expect("load v2");
    assert_eq!(back.version, 2);
    assert_eq!(back.materials, v2.materials);
    assert_eq!(back.nanite_meshes.len(), 1);
    assert_eq!(back.nanite_meshes[0].cluster_count, 14);
    assert_eq!(back.nanite_meshes[0].material_keys, vec![9001]);
    assert_eq!(back.landscape_weightmaps, v2.landscape_weightmaps);
    assert_eq!(back.clutter_batches.len(), 1);
    assert_eq!(back.clutter_batches[0].instances.len(), 1);
    assert_eq!(back.slate_overlay, v2.slate_overlay);
    assert_eq!(back.material_table_hash, v2.material_table_hash);
    assert_eq!(back.universal_materials, v2.universal_materials);
    assert_eq!(back.material_bindings, v2.material_bindings);
    assert_eq!(back.frame_params, v2.frame_params);

    // Verify exact tangents (including custom w = -1.0 on nanite mesh) roundtrip bit-for-bit!
    assert_eq!(back.base.meshes[0].vertices[0].tangent, [1.0, 0.0, 0.0, 1.0]);
    assert_eq!(back.nanite_meshes[0].vertices[0].tangent, [1.0, 0.0, 0.0, -1.0]);

    let path2 = dir.join("scene_v2_resaved.bin");
    back.save_to_file(&path2).expect("resave v2");
    let bytes_second = std::fs::read(&path2).expect("read resaved v2 bytes");
    assert_eq!(
        bytes_first, bytes_second,
        "ARKVKSP2 save -> load -> save must be byte-exact"
    );

    // Backward-compatibility 1: legacy 8-section ARKVKSP2 file (EOF right after frame_params,
    // before Section 9 V2_TANGENT_EXT_TAG) loads cleanly and synthesizes unit UV tangents!
    let tan_ext_len = 1
        + 4
        + v2.base.meshes.iter().map(|m| 4 + m.vertices.len() * 16).sum::<usize>()
        + 4
        + v2.base
            .skinned_meshes
            .iter()
            .map(|m| 4 + m.vertices.len() * 16)
            .sum::<usize>()
        + 4
        + v2.nanite_meshes
            .iter()
            .map(|m| 4 + m.vertices.len() * 16)
            .sum::<usize>();
    let legacy8_path = dir.join("scene_v2_legacy8.bin");
    std::fs::write(&legacy8_path, &bytes_first[..bytes_first.len() - tan_ext_len]).expect("write legacy 8-section v2");
    let legacy8 = SceneSnapshotV2::load_from_file(&legacy8_path).expect("load legacy 8-section v2");
    assert_eq!(legacy8.version, 2);
    assert_eq!(legacy8.universal_materials, v2.universal_materials);
    assert_eq!(legacy8.frame_params, v2.frame_params);
    for v in &legacy8.base.meshes[0].vertices {
        let len_sq = v.tangent[0] * v.tangent[0] + v.tangent[1] * v.tangent[1] + v.tangent[2] * v.tangent[2];
        assert!(
            (len_sq - 1.0).abs() < 1e-4,
            "synthesized tangent must be unit: {:?}",
            v.tangent
        );
        assert!(v.tangent[3].abs() == 1.0);
    }
    for v in &legacy8.nanite_meshes[0].vertices {
        let len_sq = v.tangent[0] * v.tangent[0] + v.tangent[1] * v.tangent[1] + v.tangent[2] * v.tangent[2];
        assert!(
            (len_sq - 1.0).abs() < 1e-4,
            "synthesized nanite tangent must be unit: {:?}",
            v.tangent
        );
    }

    // Backward-compatibility 2: legacy 5-section ARKVKSP2 file (EOF right after slate_overlay)
    // still loads cleanly with empty live PBR sections, frame_params = None, and synthesized tangents.
    // LiveFrameParams has 25 f32 scalars (100 bytes).
    let ext_len = tan_ext_len
        + 1
        + 8
        + 4
        + v2.universal_materials.len() * UniversalMaterialGpu::SIZE_BYTES
        + 4
        + v2.material_bindings.len() * (8 + 4 + 4 + 8 * 4)
        + 1
        + 25 * 4;
    let legacy_path = dir.join("scene_v2_legacy5.bin");
    std::fs::write(&legacy_path, &bytes_first[..bytes_first.len() - ext_len]).expect("write legacy 5-section v2");
    let legacy = SceneSnapshotV2::load_from_file(&legacy_path).expect("load legacy 5-section v2");
    assert_eq!(legacy.version, 2);
    assert_eq!(legacy.landscape_weightmaps, v2.landscape_weightmaps);
    assert_eq!(legacy.slate_overlay, v2.slate_overlay);
    assert!(legacy.universal_materials.is_empty());
    assert_eq!(legacy.material_table_hash, 0);
    assert!(legacy.material_bindings.is_empty());
    assert!(legacy.frame_params.is_none());
    assert!(legacy.base.meshes[0]
        .vertices
        .iter()
        .all(
            |v| (v.tangent[0] * v.tangent[0] + v.tangent[1] * v.tangent[1] + v.tangent[2] * v.tangent[2] - 1.0).abs()
                < 1e-4
        ));

    // Replay packet merges clutter batch cleanly
    let pkt = back.build_replay_packet();
    assert_eq!(pkt.draws.len(), 2);
    assert_eq!(pkt.instances.len(), 2);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn borrowed_snapshot_is_byte_identical_to_v2_save_and_roundtrips() {
    let dir = std::env::temp_dir().join(format!("ark_snap_borrowed_{}", std::process::id()));
    let owned_path = dir.join("scene_owned.bin");
    let borrowed_path = dir.join("scene_borrowed.bin");

    let mut v2 = SceneSnapshotV2::from_v1(sample_v1_snapshot());
    v2.base.skinned_meshes.push(SavedSkinnedMesh {
        key: 202,
        vertices: vec![
            LiveSkinnedVertex {
                pos: [0.0, 100.0, 10.0],
                normal: [0.0, -1.0, 0.0],
                uv: [0.0, 0.0],
                tangent: [1.0, 0.0, 0.0, 1.0],
                joints: [0, 1, 2, 3],
                weights: [0.25, 0.25, 0.25, 0.25],
            },
            LiveSkinnedVertex {
                pos: [10.0, 100.0, 10.0],
                normal: [0.0, -1.0, 0.0],
                uv: [1.0, 0.0],
                tangent: [1.0, 0.0, 0.0, -1.0],
                joints: [4, 5, 6, 7],
                weights: [1.0, 0.0, 0.0, 0.0],
            },
            LiveSkinnedVertex {
                pos: [0.0, 100.0, 0.0],
                normal: [0.0, -1.0, 0.0],
                uv: [0.0, 1.0],
                tangent: [0.0, 1.0, 0.0, 1.0],
                joints: [8, 9, 10, 11],
                weights: [0.0, 1.0, 0.0, 0.0],
            },
        ],
        indices: vec![0, 1, 2],
    });
    // > 8,192 vertices exercises the chunked legacy/tangent scratch paths (>1 chunk).
    let big_vertices: Vec<LiveVertex> = (0..9000u32)
        .map(|i| LiveVertex {
            pos: [i as f32, (i % 7) as f32, (i % 13) as f32],
            normal: [0.0, -1.0, 0.0],
            uv: [(i % 100) as f32 / 100.0, (i % 50) as f32 / 50.0],
            tangent: [1.0, 0.0, 0.0, if i % 2 == 0 { 1.0 } else { -1.0 }],
        })
        .collect();
    v2.base.meshes.push(SavedMesh {
        key: 303,
        vertices: big_vertices,
        indices: vec![0, 1, 2],
    });
    v2.materials.push(SavedPbrMaterial {
        material_key: 9001,
        name: "MI_Borrowed_Rock".into(),
        albedo_tex_key: 55,
        normal_tex_key: 56,
        orm_tex_key: 57,
        emissive_tex_key: 0,
        base_tint: [0.45, 0.72, 0.22, 1.0],
        emissive_tint: [0.0, 0.0, 0.0, 0.0],
        pbr_scalars: [0.62, 0.0, 0.5, 1.0],
        alpha_cutoff: 0.33,
        flags: 0b111,
    });
    v2.nanite_meshes.push(SavedNaniteMesh {
        key: 7007,
        cluster_count: 14,
        lod_error_px: 0.85,
        vertices: vec![LiveVertex {
            pos: [1.0, 2.0, 3.0],
            normal: [0.0, 0.0, 1.0],
            uv: [0.0, 0.0],
            tangent: [1.0, 0.0, 0.0, -1.0],
        }],
        indices: Vec::new(),
        material_keys: vec![9001],
    });
    v2.landscape_weightmaps.push(SavedLandscapeWeightmap {
        tile_mesh_key: 101,
        width: 4,
        height: 4,
        layer_count: 4,
        layer_names: vec![
            "BeachSand".into(),
            "WetSand".into(),
            "JungleGrass".into(),
            "CliffRock".into(),
        ],
        layer_albedo_keys: vec![1, 2, 3, 4],
        layer_normal_keys: vec![11, 12, 13, 14],
        splat_weights: vec![255, 0, 0, 0].repeat(16),
    });
    v2.clutter_batches.push(SavedClutterBatch {
        mesh_key: 7007,
        material_key: 9001,
        texture_key: 55,
        instances: vec![LiveInstance {
            rows: [[1.0, 0.0, 0.0, 15.0], [0.0, 1.0, 0.0, 25.0], [0.0, 0.0, 1.0, 0.0]],
            tint: [0.8, 0.75, 0.65, 0.0],
            material_params: [0.85, 0.0, 0.0, 0.0],
        }],
        alpha_masked: true,
        two_sided: true,
        cast_shadow: true,
    });
    v2.slate_overlay = Some(SavedSlateOverlay {
        width: 4,
        height: 2,
        blend_mode: 3,
        rgba8: vec![255, 220, 90, 128].repeat(8),
    });
    let mut custom_mat = UniversalMaterialGpu::default();
    custom_mat.tex_primary = [10, 11, 12, 13];
    custom_mat.base_color_alpha_clip = [0.45, 0.72, 0.22, 0.33];
    v2.universal_materials = vec![UniversalMaterialGpu::default(), custom_mat];
    v2.material_table_hash = 0xDEAD_BEEF_1234_5678;
    v2.material_bindings = vec![SavedMaterialBinding {
        key: 9001,
        binding: LiveMaterialBinding {
            material_slot: 1,
            feature_flags: 0x1F5,
            albedo_tex_key: 55,
            normal_tex_key: 56,
            orm_tex_key: 57,
            emissive_tex_key: 58,
        },
    }];
    v2.frame_params = Some(LiveFrameParams {
        sun_intensity: 8.5,
        sun_color_rgb: [1.0, 0.92, 0.81],
        sky_intensity: 1.35,
        sky_zenith_rgb: [0.13, 0.41, 0.64],
        sky_horizon_rgb: [0.81, 0.86, 0.79],
        lower_hemisphere_rgb: [0.44, 0.32, 0.20],
        fog_density: 0.021,
        fog_height_falloff: 0.23,
        fog_inscattering_rgb: [0.65, 0.77, 0.83],
        fog_start_distance: 3800.0,
        cloud_bottom_km: 1.45,
        cloud_height_km: 3.60,
        exposure_ev100: -0.25,
        bloom_intensity: 0.18,
        ao_intensity: 0.95,
    });

    v2.save_to_file(&owned_path).expect("save owned v2");

    let meshes: Vec<&SavedMesh> = v2.base.meshes.iter().collect();
    let skinned_meshes: Vec<&SavedSkinnedMesh> = v2.base.skinned_meshes.iter().collect();
    let textures: Vec<&SavedTexture> = v2.base.textures.iter().collect();
    let materials: Vec<&SavedPbrMaterial> = v2.materials.iter().collect();
    let nanite_meshes: Vec<&SavedNaniteMesh> = v2.nanite_meshes.iter().collect();
    let landscape_weightmaps: Vec<&SavedLandscapeWeightmap> = v2.landscape_weightmaps.iter().collect();
    let clutter_batches: Vec<&SavedClutterBatch> = v2.clutter_batches.iter().collect();
    let borrowed = BorrowedSnapshotV2 {
        width: v2.base.width,
        height: v2.base.height,
        meshes: &meshes,
        skinned_meshes: &skinned_meshes,
        textures: &textures,
        packet: &v2.base.packet,
        materials: &materials,
        nanite_meshes: &nanite_meshes,
        landscape_weightmaps: &landscape_weightmaps,
        clutter_batches: &clutter_batches,
        slate_overlay: v2.slate_overlay.as_ref(),
        universal_materials: &v2.universal_materials,
        material_table_hash: v2.material_table_hash,
        material_bindings: &v2.material_bindings,
        frame_params: v2.frame_params,
    };
    write_v2_snapshot_borrowed(&borrowed, &borrowed_path).expect("save borrowed v2");

    let owned_bytes = std::fs::read(&owned_path).expect("read owned bytes");
    let borrowed_bytes = std::fs::read(&borrowed_path).expect("read borrowed bytes");
    assert_eq!(
        owned_bytes, borrowed_bytes,
        "zero-clone borrowed writer must be byte-for-byte identical to SceneSnapshotV2::save_to_file"
    );
    assert!(
        !std::path::Path::new(&format!("{}.tmp", borrowed_path.display())).exists(),
        "atomic .tmp file must not remain after rename"
    );

    let back = SceneSnapshotV2::load_from_file(&borrowed_path).expect("load borrowed v2");
    assert_eq!(back.version, 2);
    assert_eq!(back.base.width, 320);
    assert_eq!(back.base.meshes.len(), 2);
    assert_eq!(back.base.meshes[1].vertices.len(), 9000);
    assert_eq!(back.base.meshes[1].vertices[8192].pos[0], 8192.0);
    assert_eq!(back.base.meshes[1].vertices[8999].tangent[3], -1.0);
    assert_eq!(back.base.skinned_meshes[0].vertices[1].tangent, [1.0, 0.0, 0.0, -1.0]);
    assert_eq!(back.base.skinned_meshes[0].vertices[1].joints, [4, 5, 6, 7]);
    assert_eq!(back.base.textures.len(), 1);
    assert_eq!(back.materials, v2.materials);
    assert_eq!(back.nanite_meshes.len(), 1);
    assert_eq!(back.nanite_meshes[0].vertices[0].tangent, [1.0, 0.0, 0.0, -1.0]);
    assert_eq!(back.landscape_weightmaps, v2.landscape_weightmaps);
    assert_eq!(back.clutter_batches.len(), 1);
    assert_eq!(back.slate_overlay, v2.slate_overlay);
    assert_eq!(back.universal_materials, v2.universal_materials);
    assert_eq!(back.material_table_hash, v2.material_table_hash);
    assert_eq!(back.material_bindings, v2.material_bindings);
    assert_eq!(back.frame_params, v2.frame_params);

    let _ = std::fs::remove_dir_all(&dir);
}

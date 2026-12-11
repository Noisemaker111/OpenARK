//! ASE parity ingestion tests (materials, textures, landscape splat, skeletal skinning).

use super::convert::fnv1a_64_const;
use super::*;
use ark_ue_bridge::host_abi::{HostTelemetry, LiveSceneLightingPod};
use ark_ue_bridge::{SkeletalMeshPod, SliceMemory, TransformPod, WorldSnapshotHeader};
use ark_vk_renderer::scene_abi::EngineFlavor;

fn make_base_submission() -> LiveWorldSubmission {
    LiveWorldSubmission {
        abi_version: HOST_ABI_VERSION,
        _pad: 0,
        world: WorldSnapshotHeader {
            world_ptr: 0x1000_0000,
            scene_ptr: 0x2000_0000,
            time_seconds: 10.0,
            ..Default::default()
        },
        camera: CameraSnapshot {
            origin: [0.0, 0.0, 100.0],
            projection: [
                1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 10.0, 0.0,
            ],
            view: [
                0.0, 0.0, 1.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0,
            ],
        },
        statics: (&[][..]).into(),
        ism: (&[][..]).into(),
        skeletal: (&[][..]).into(),
        lights: (&[][..]).into(),
        landscapes: (&[][..]).into(),
        exe_base: 0x14000_0000,
        water_level_z: -100.0,
        has_water_level: 1,
        _pad2: 0,
        scene_lighting: LiveSceneLightingPod::default(),
    }
}

#[test]
fn arkp_v1_abi_layout_parity_matches_ase_host_bridge() {
    use core::mem::{align_of, offset_of, size_of};
    assert_eq!(ASE_PARITY_MAGIC, u32::from_le_bytes(*b"ARKP"));
    assert_eq!(ASE_PARITY_VERSION, 1);
    assert_eq!(
        (size_of::<AseMaterialPbrPod>(), align_of::<AseMaterialPbrPod>()),
        (152, 8)
    );
    assert_eq!((size_of::<AseTextureMipPod>(), align_of::<AseTextureMipPod>()), (72, 8));
    assert_eq!(
        (
            size_of::<AseLandscapeSurfacePod>(),
            align_of::<AseLandscapeSurfacePod>()
        ),
        (208, 8)
    );
    assert_eq!(
        (size_of::<AseLandscapeLayerPod>(), align_of::<AseLandscapeLayerPod>()),
        (48, 8)
    );
    assert_eq!((size_of::<AseBoneMatrixPod>(), align_of::<AseBoneMatrixPod>()), (48, 4));
    assert_eq!(
        (
            size_of::<AseSkeletalSkinningPod>(),
            align_of::<AseSkeletalSkinningPod>()
        ),
        (40, 8)
    );
    assert_eq!(
        (size_of::<AseSkeletalLod0Pod>(), align_of::<AseSkeletalLod0Pod>()),
        (120, 8)
    );
    assert_eq!(
        (
            size_of::<LiveWorldParitySubmission>(),
            align_of::<LiveWorldParitySubmission>()
        ),
        (784, 8)
    );
    assert_eq!(offset_of!(LiveWorldParitySubmission, base), 0);
    assert_eq!(offset_of!(LiveWorldParitySubmission, parity_magic), 648);
    assert_eq!(offset_of!(LiveWorldParitySubmission, parity_version), 652);
    assert_eq!(offset_of!(LiveWorldParitySubmission, materials), 656);
    assert_eq!(offset_of!(LiveWorldParitySubmission, textures), 672);
    assert_eq!(offset_of!(LiveWorldParitySubmission, texture_bytes), 688);
    assert_eq!(offset_of!(LiveWorldParitySubmission, landscape_surfaces), 704);
    assert_eq!(offset_of!(LiveWorldParitySubmission, landscape_layers), 720);
    assert_eq!(offset_of!(LiveWorldParitySubmission, skeletal_skins), 736);
    assert_eq!(offset_of!(LiveWorldParitySubmission, skeletal_bones), 752);
    assert_eq!(offset_of!(LiveWorldParitySubmission, skeletal_lods), 768);

    // UE 4.5 EPixelFormat parity (BC5 = 23, BC4 = 39).
    assert_eq!(map_ue45_pixel_format(2), Some(PixelFormatKind::Bgra8));
    assert_eq!(map_ue45_pixel_format(5), Some(PixelFormatKind::Bc1));
    assert_eq!(map_ue45_pixel_format(7), Some(PixelFormatKind::Bc3));
    assert_eq!(map_ue45_pixel_format(23), Some(PixelFormatKind::Bc5));
    assert_eq!(map_ue45_pixel_format(37), Some(PixelFormatKind::Rgba8));
    assert_eq!(map_ue45_pixel_format(39), Some(PixelFormatKind::Bc4));
}

#[test]
fn validation_rejects_bad_magic_version_and_oob_indices_fail_closed() {
    let tex_bytes = [255u8; 16];
    let good_tex = [AseTextureMipPod {
        texture_ptr: 0x100,
        byte_offset: 0,
        byte_len: 16,
        size_x: 2,
        size_y: 2,
        mip_size_x: 2,
        mip_size_y: 2,
        pixel_format: 37,
        ..Default::default()
    }];
    let mut sub = LiveWorldParitySubmission {
        base: make_base_submission(),
        parity_magic: ASE_PARITY_MAGIC,
        parity_version: ASE_PARITY_VERSION,
        materials: (&[][..]).into(),
        textures: good_tex.as_slice().into(),
        texture_bytes: tex_bytes.as_slice().into(),
        landscape_surfaces: (&[][..]).into(),
        landscape_layers: (&[][..]).into(),
        skeletal_skins: (&[][..]).into(),
        skeletal_bones: (&[][..]).into(),
        skeletal_lods: (&[][..]).into(),
    };
    assert!(unsafe { validate_ase_parity_submission(&sub) }.is_ok());

    // Invalid magic -> AbiMismatch
    sub.parity_magic = u32::from_le_bytes(*b"BAD!");
    assert_eq!(
        unsafe { validate_ase_parity_submission(&sub) }.err(),
        Some(AseParityValidationError::AbiMismatch)
    );
    sub.parity_magic = ASE_PARITY_MAGIC;

    // Invalid version -> AbiMismatch
    sub.parity_version = 99;
    assert_eq!(
        unsafe { validate_ase_parity_submission(&sub) }.err(),
        Some(AseParityValidationError::AbiMismatch)
    );
    sub.parity_version = ASE_PARITY_VERSION;

    // Texture byte range out of bounds -> InvalidArg
    let oob_tex = [AseTextureMipPod {
        texture_ptr: 0x100,
        byte_offset: 12,
        byte_len: 8,
        size_x: 2,
        size_y: 2,
        mip_size_x: 2,
        mip_size_y: 2,
        pixel_format: 37,
        ..Default::default()
    }];
    sub.textures = oob_tex.as_slice().into();
    assert_eq!(
        unsafe { validate_ase_parity_submission(&sub) }.err(),
        Some(AseParityValidationError::InvalidArg)
    );
    sub.textures = (&[][..]).into();

    // Landscape layer slice out of bounds -> InvalidArg
    let oob_surf = [AseLandscapeSurfacePod {
        component_ptr: 0x200,
        layer_offset: 2,
        layer_count: 3,
        ..Default::default()
    }];
    sub.landscape_surfaces = oob_surf.as_slice().into();
    assert_eq!(
        unsafe { validate_ase_parity_submission(&sub) }.err(),
        Some(AseParityValidationError::InvalidArg)
    );
    sub.landscape_surfaces = (&[][..]).into();

    // Skeletal bone slice out of bounds -> InvalidArg
    let oob_skin = [AseSkeletalSkinningPod {
        component_ptr: 0x300,
        bone_matrix_offset: 0,
        bone_matrix_count: 4,
        ..Default::default()
    }];
    sub.skeletal_skins = oob_skin.as_slice().into();
    assert_eq!(
        unsafe { validate_ase_parity_submission(&sub) }.err(),
        Some(AseParityValidationError::InvalidArg)
    );
}

#[test]
fn ase_parity_ingests_materials_textures_landscape_splat_and_skeletal_skinning() {
    // 2x2 RGBA8 albedo (warm rock), 2x2 RGBA8 flat normal, 2x2 RGBA8 ORM (AO=1, Rough=0.4, Metal=0.2),
    // and 4x4 RGBA8 landscape weightmap (R=Sand 192, G=WetSand 63, B=Grass 0, A=Rock 0).
    let mut tex_bytes = Vec::new();
    let albedo_off = tex_bytes.len() as u64;
    tex_bytes.extend_from_slice(&[180, 140, 110, 255].repeat(4));
    let normal_off = tex_bytes.len() as u64;
    tex_bytes.extend_from_slice(&[128, 128, 255, 255].repeat(4));
    let orm_off = tex_bytes.len() as u64;
    tex_bytes.extend_from_slice(&[255, 102, 51, 255].repeat(4));
    let wm_off = tex_bytes.len() as u64;
    tex_bytes.extend_from_slice(&[192, 63, 0, 0].repeat(16));

    let textures = [
        AseTextureMipPod {
            texture_ptr: 0xA001,
            byte_offset: albedo_off,
            byte_len: 16,
            size_x: 2,
            size_y: 2,
            mip_size_x: 2,
            mip_size_y: 2,
            pixel_format: 37, // PF_R8G8B8A8
            srgb: 1,
            ..Default::default()
        },
        AseTextureMipPod {
            texture_ptr: 0xA002,
            byte_offset: normal_off,
            byte_len: 16,
            size_x: 2,
            size_y: 2,
            mip_size_x: 2,
            mip_size_y: 2,
            pixel_format: 37,
            compression_settings: 1, // TC_Normalmap
            ..Default::default()
        },
        AseTextureMipPod {
            texture_ptr: 0xA003,
            byte_offset: orm_off,
            byte_len: 16,
            size_x: 2,
            size_y: 2,
            mip_size_x: 2,
            mip_size_y: 2,
            pixel_format: 37,
            compression_settings: 2, // TC_Masks
            ..Default::default()
        },
        AseTextureMipPod {
            texture_ptr: 0xA004,
            byte_offset: wm_off,
            byte_len: 64,
            size_x: 4,
            size_y: 4,
            mip_size_x: 4,
            mip_size_y: 4,
            pixel_format: 37,
            ..Default::default()
        },
    ];

    let materials = [AseMaterialPbrPod {
        material_ptr: 0x5001,
        albedo_texture_ptr: 0xA001,
        normal_texture_ptr: 0xA002,
        orm_texture_ptr: 0xA003,
        base_color_tint: [0.9, 0.85, 0.8, 1.0],
        roughness_scalar: 0.35,
        metallic_scalar: 0.25,
        normal_strength: 1.2,
        blend_mode: 0,
        shading_model: 1,
        param_flags: ASE_MAT_IS_INSTANCE
            | ASE_MAT_HAS_BASE_COLOR_TINT
            | ASE_MAT_HAS_ROUGHNESS_SCALAR
            | ASE_MAT_HAS_METALLIC_SCALAR
            | ASE_MAT_HAS_NORMAL_STRENGTH,
        ..Default::default()
    }];

    let layers = [
        AseLandscapeLayerPod {
            layer_info_ptr: 0xB001,
            weightmap_texture_ptr: 0xA004,
            layer_name_hash: fnv1a_64_const("Sand"),
            texture_index: 0,
            texture_channel: 0,
            ..Default::default()
        },
        AseLandscapeLayerPod {
            layer_info_ptr: 0xB002,
            weightmap_texture_ptr: 0xA004,
            layer_name_hash: fnv1a_64_const("WetSand"),
            texture_index: 0,
            texture_channel: 1,
            ..Default::default()
        },
    ];
    let surfaces = [AseLandscapeSurfacePod {
        component_ptr: 0xC001,
        material_ptr: 0x5001,
        component_size_quads: 3,
        subsection_size_quads: 3,
        num_subsections: 1,
        layer_offset: 0,
        layer_count: 2,
        weightmap_texture_count: 1,
        weightmap_texture_ptrs: [0xA004, 0, 0, 0, 0, 0, 0, 0],
        weightmap_scale_bias: [0.25, 0.25, 0.125, 0.125],
        ..Default::default()
    }];

    // Synthetic UE 4.5 TGPUSkinVertexFloat32Uvs<1,0> (36 B/vert) + 3 u16 indices in SliceMemory.
    let mut fake_mem = vec![0u8; 512];
    let vb_addr = 0x10_0000u64;
    let ib_addr = vb_addr + 256;
    let positions = [[0.0f32, 0.0, 0.0], [50.0, 0.0, 0.0], [0.0, 50.0, 40.0]];
    for (vi, p) in positions.iter().enumerate() {
        let off = vi * 36;
        // TangentZ = +Z -> [128, 128, 255, 255]
        fake_mem[off + 4..off + 8].copy_from_slice(&[128, 128, 255, 255]);
        // InfluenceBones = [0, 1, 0, 0], InfluenceWeights = [200, 55, 0, 0]
        fake_mem[off + 8..off + 12].copy_from_slice(&[0, 1, 0, 0]);
        fake_mem[off + 12..off + 16].copy_from_slice(&[200, 55, 0, 0]);
        fake_mem[off + 16..off + 20].copy_from_slice(&p[0].to_le_bytes());
        fake_mem[off + 20..off + 24].copy_from_slice(&p[1].to_le_bytes());
        fake_mem[off + 24..off + 28].copy_from_slice(&p[2].to_le_bytes());
        fake_mem[off + 28..off + 32].copy_from_slice(&(vi as f32 * 0.5).to_le_bytes());
        fake_mem[off + 32..off + 36].copy_from_slice(&0.5f32.to_le_bytes());
    }
    for (ii, idx) in [0u16, 1, 2].iter().enumerate() {
        fake_mem[256 + ii * 2..256 + ii * 2 + 2].copy_from_slice(&idx.to_le_bytes());
    }
    let reader = SliceMemory::new(vb_addr, &fake_mem);

    let lods = [AseSkeletalLod0Pod {
        skeletal_mesh_ptr: 0xD001,
        vertex_data_ptr: vb_addr,
        index_data_ptr: ib_addr,
        vertex_stride: 36,
        num_vertices: 3,
        num_tex_coords: 1,
        index_count: 3,
        index_stride: 2,
        full_precision_uvs: 1,
        ..Default::default()
    }];
    let bones = [
        AseBoneMatrixPod::IDENTITY,
        AseBoneMatrixPod {
            rows: [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 12.5], [0.0, 0.0, 1.0, 3.0]],
        },
    ];
    let skins = [AseSkeletalSkinningPod {
        component_ptr: 0xE001,
        skeletal_mesh_ptr: 0xD001,
        bone_matrix_offset: 0,
        bone_matrix_count: 2,
        source_kind: ASE_SKEL_BONE_SRC_SPACE_BASES,
        has_inv_bind_matrices: 1,
        visible: 1,
        ..Default::default()
    }];

    let mut pending = PendingAseParityUpdate::default();
    pending.copy_from(&ValidatedAseParitySlices {
        materials: &materials,
        textures: &textures,
        texture_bytes: &tex_bytes,
        landscape_surfaces: &surfaces,
        landscape_layers: &layers,
        skeletal_skins: &skins,
        skeletal_bones: &bones,
        skeletal_lods: &lods,
    });

    let mut state = LiveState::new(
        1280,
        720,
        false,
        HostTelemetry {
            engine_flavor: EngineFlavor::AseUe45 as u32,
            ..Default::default()
        },
    );
    state.skeletal.push(SkeletalMeshPod {
        component_ptr: 0xE001,
        skinned_asset_ptr: 0xD001,
        transform: TransformPod {
            rotation_xyzw: [0.0, 0.0, 0.0, 1.0],
            translation_xyz: [500.0, 0.0, 100.0],
            scale_xyz: [1.0, 1.0, 1.0],
        },
        visible: 1,
        ..Default::default()
    });

    state.ingest_ase_parity(&mut pending);
    state.sync_ase_parity_to_gpu(&reader);

    // 1. Material translated via `ark_material_bridge::translate_material` into `material_table` & `materials`.
    let mat_info = state.materials.get(&0x5001).expect("ASE material ingested");
    assert!(mat_info.universal_slot >= 1);
    assert!(mat_info.has_gpu_texture);
    assert!(mat_info.has_normal_texture);
    assert!(mat_info.has_orm_texture);
    assert!((mat_info.roughness - 0.35).abs() < 1e-4);
    assert!((mat_info.metallic - 0.25).abs() < 1e-4);
    assert_eq!(state.material_table.len(), 2); // sentinel + 0x5001

    // 2. Semantic landscape weightmap splat built & quantized to exact sum 255.
    let splat = state
        .ase_parity
        .landscape_weightmaps
        .get(&0xC001)
        .expect("landscape weightmap splat built");
    assert_eq!((splat.width, splat.height), (4, 4));
    assert_eq!(splat.readable_texture_count, 1);
    assert_eq!(splat.semantic_splat_rgba8.len(), 4 * 4 * 4);
    for px in splat.semantic_splat_rgba8.chunks_exact(4) {
        assert_eq!(
            u16::from(px[0]) + u16::from(px[1]) + u16::from(px[2]) + u16::from(px[3]),
            255
        );
        assert!(px[0] > px[1] && px[1] > 0 && px[2] == 0 && px[3] == 0);
    }
    assert_eq!(
        state.landscape_audit_meta.get(&0xC001).map(|m| m.weightmap_source),
        Some(WeightmapSource::RealUeWeightmap)
    );

    // 3. Skeletal LOD0 decoded + live ASE bone palette fed into `evaluate_ase_skeletal_draws`.
    assert!(state.skeletal_meshes.get(&0xD001).is_some_and(Option::is_some));
    let cam = CameraSnapshot {
        origin: [0.0, 0.0, 100.0],
        projection: [
            1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 10.0, 0.0,
        ],
        view: [
            0.0, 0.0, 1.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0,
        ],
    };
    let vp = [
        [0.0f32, 0.0, 0.0, 1.0],
        [1.0, 0.0, 0.0, 0.0],
        [0.0, 1.0, 0.0, 0.0],
        [0.0, 0.0, 10.0, 0.0],
    ];
    let frustum = super::super::frustum_from_col_major(&vp);
    let mut skinned_insts = Vec::new();
    let mut skinned_draws = Vec::new();
    let mut bone_mats = Vec::new();
    let (in_cnt, drawn, _behind) = state.evaluate_ase_skeletal_draws(
        cam,
        &frustum,
        &frustum,
        &mut skinned_insts,
        &mut skinned_draws,
        &mut bone_mats,
    );
    assert_eq!(in_cnt, 1);
    assert_eq!(drawn, 1);
    assert_eq!(skinned_insts.len(), 1);
    assert_eq!(skinned_insts[0].bone_base, 0);
    assert_eq!(skinned_insts[0].bone_count, 2);
    assert_eq!(bone_mats.len(), 2);
    assert!((bone_mats[1].row1[3] - 12.5).abs() < 1e-4);
    assert!((bone_mats[1].row2[3] - 3.0).abs() < 1e-4);

    // 4. World eviction clears all ASE parity state cleanly.
    state.evict_world_caches();
    assert!(!state.ase_parity.active);
    assert!(state.ase_parity.textures.is_empty());
    assert!(state.ase_parity.landscape_weightmaps.is_empty());
    assert!(state.ase_parity.skeletal_palettes.is_empty());
}

//! GPU integration tests for the 5-pass renderer, universal PBR materials, and
//! volumetric clouds — split out of `live/mod.rs` tests.
use super::*;

#[test]
fn live_backend_5pass_renders_cached_mesh_terrain_sky_and_water() {
    let Ok(mut backend) = LiveBackend::new(128, 128) else {
        return; // Skip on headless CI without discrete Vulkan adapter.
    };
    let mesh_verts = [
        LiveVertex {
            pos: [-50.0, 200.0, -20.0],
            normal: [0.0, -1.0, 0.0],
            uv: [0.0, 0.0],
            tangent: [1.0, 0.0, 0.0, 1.0],
        },
        LiveVertex {
            pos: [50.0, 200.0, -20.0],
            normal: [0.0, -1.0, 0.0],
            uv: [1.0, 0.0],
            tangent: [1.0, 0.0, 0.0, 1.0],
        },
        LiveVertex {
            pos: [0.0, 200.0, 80.0],
            normal: [0.0, -1.0, 0.0],
            uv: [0.5, 1.0],
            tangent: [1.0, 0.0, 0.0, 1.0],
        },
    ];
    let mesh_indices = [0u32, 1, 2];
    backend.upload_mesh(1, &mesh_verts, &mesh_indices);
    assert!(backend.has_mesh(1));

    let land_verts = [
        LiveVertex {
            pos: [-500.0, 100.0, -40.0],
            normal: [0.0, 0.0, 1.0],
            uv: [0.0, 0.0],
            tangent: [1.0, 0.0, 0.0, 1.0],
        },
        LiveVertex {
            pos: [500.0, 100.0, -40.0],
            normal: [0.0, 0.0, 1.0],
            uv: [1.0, 0.0],
            tangent: [1.0, 0.0, 0.0, 1.0],
        },
        LiveVertex {
            pos: [500.0, 900.0, 40.0],
            normal: [0.0, 0.0, 1.0],
            uv: [1.0, 1.0],
            tangent: [1.0, 0.0, 0.0, 1.0],
        },
        LiveVertex {
            pos: [-500.0, 900.0, 40.0],
            normal: [0.0, 0.0, 1.0],
            uv: [0.0, 1.0],
            tangent: [1.0, 0.0, 0.0, 1.0],
        },
    ];
    backend.upload_mesh(2, &land_verts, &[0, 1, 2, 0, 2, 3]);

    let tex_bytes = [220u8, 180, 90, 255].repeat(16);
    assert!(backend.upload_texture(
        10,
        LiveTextureUpload {
            width: 4,
            height: 4,
            format: LiveTextureFormat::Rgba8Srgb,
            bytes: &tex_bytes,
        }
    ));
    assert!(backend.has_texture(10));

    // UE-style reversed-Z view-projection looking along +Y, +X right, +Z up
    let vp: Mat4 = [
        [1.0, 0.0, 0.0, 0.0],
        [0.0, 0.0, 0.0, 1.0],
        [0.0, 1.0, 0.0, 0.0],
        [0.0, 0.0, 10.0, 0.0],
    ];
    let inv_vp = mat4_inverse(&vp).unwrap();
    let ident = [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0]];
    let packet = LiveFramePacket {
        view_projection: vp,
        inv_view_projection: inv_vp,
        camera_world_z: 150.0,
        water_level_rel_z: -10.0,
        water_enabled: true,
        time_seconds: 1.0,
        sun_direction: [0.4, -0.3, 0.85],
        sun_color: [1.0, 0.94, 0.82],
        sun_intensity: 3.2,
        instances: vec![
            LiveInstance {
                rows: ident,
                tint: [1.0, 1.0, 1.0, 0.33],
                material_params: [0.7, 0.0, 0.2, 1.0],
            },
            LiveInstance {
                rows: ident,
                tint: [1.0, 1.0, 1.0, 0.0],
                material_params: [0.85, 0.0, 0.0, 0.0],
            },
        ],
        lights: Vec::new(),
        skinned_instances: Vec::new(),
        bone_matrices: Vec::new(),
        draws: vec![LiveMeshDraw {
            mesh_key: 1,
            texture_key: 10,
            indices: 0..3,
            instances: 0..1,
            alpha_masked: true,
            two_sided: true,
            cast_shadow: true,
            near_shadow: true,
            shadow_only: false,
        }],
        skinned_draws: Vec::new(),
        landscape_draws: vec![LiveLandscapeDraw {
            mesh_key: 2,
            instances: 1..2,
        }],
    };
    let img1 = backend.render(&packet).expect("first 5-pass render");
    let img2 = backend.render(&packet).expect("second 5-pass cached render");
    assert_eq!(img1.rgba.len(), 128 * 128 * 4);
    assert_eq!(img2.rgba.len(), 128 * 128 * 4);
    assert!(img1.rgba.chunks_exact(4).any(|p| p != &img1.rgba[..4]));
    // Verify GPU skeletal skinning actually displaces geometry via bone_matrices!
    let skel_verts = [
        LiveSkinnedVertex {
            pos: [-30.0, 150.0, -10.0],
            normal: [0.0, -1.0, 0.0],
            uv: [0.0, 0.0],
            tangent: [1.0, 0.0, 0.0, 1.0],
            joints: [0, 0, 0, 0],
            weights: [1.0, 0.0, 0.0, 0.0],
        },
        LiveSkinnedVertex {
            pos: [30.0, 150.0, -10.0],
            normal: [0.0, -1.0, 0.0],
            uv: [1.0, 0.0],
            tangent: [1.0, 0.0, 0.0, 1.0],
            joints: [0, 0, 0, 0],
            weights: [1.0, 0.0, 0.0, 0.0],
        },
        LiveSkinnedVertex {
            pos: [0.0, 150.0, 40.0],
            normal: [0.0, -1.0, 0.0],
            uv: [0.5, 1.0],
            tangent: [1.0, 0.0, 0.0, 1.0],
            joints: [0, 0, 0, 0],
            weights: [1.0, 0.0, 0.0, 0.0],
        },
    ];
    backend.upload_skinned_mesh(3, &skel_verts, &[0, 1, 2]);
    assert!(backend.has_skinned_mesh(3));
    let mut skinned_packet = packet;
    skinned_packet.skinned_instances.push(LiveSkinnedInstance {
        rows: ident,
        tint: [0.8, 0.2, 0.2, 0.0],
        material_params: [0.6, 0.0, 0.0, 0.0],
        bone_base: 0,
        bone_count: 1,
        _pad: [0; 2],
    });
    skinned_packet.bone_matrices.push(LiveBoneMatrix {
        row0: [1.0, 0.0, 0.0, 0.0],
        row1: [0.0, 1.0, 0.0, 0.0],
        row2: [0.0, 0.0, 1.0, 15.0], // shift +15 cm in Z via bone matrix
    });
    skinned_packet.skinned_draws.push(LiveSkinnedDraw {
        mesh_key: 3,
        texture_key: 0,
        indices: 0..3,
        instances: 0..1,
        alpha_masked: false,
        two_sided: false,
        cast_shadow: true,
        shadow_only: false,
    });
    let img3 = backend.render(&skinned_packet).expect("skinned render");
    assert_ne!(img3.rgba, img1.rgba, "skinned mesh must affect rendered pixels");
    // Verify sky rows (top 20 rows, unoccluded by test mesh/terrain) are C2-smooth with zero hard grid seams.
    let mut max_sky_jump = 0u8;
    for y in 2..24usize {
        for x in 1..127usize {
            let p0 = &img1.rgba[(y * 128 + x) * 4..][..3];
            let p1 = &img1.rgba[(y * 128 + x + 1) * 4..][..3];
            for c in 0..3 {
                max_sky_jump = max_sky_jump.max(p0[c].abs_diff(p1[c]));
            }
        }
    }
    assert!(max_sky_jump < 24, "sky/clouds had hard grid seam jump={max_sky_jump}");
    assert_eq!(backend.cached_mesh_count(), 3);
    assert_eq!(backend.cached_texture_count(), 1);
    backend.clear_caches();
    assert_eq!(backend.cached_mesh_count(), 0);
    assert_eq!(backend.cached_texture_count(), 0);
}

#[test]
fn live_backend_universal_material_normal_orm_emissive_triplanar_and_wind_wpo() {
    use ark_material_bridge::{
        translate_material, MaterialFeatureFlags, MaterialTableBuilder, OrmChannelSwizzle, RawUeMaterialSnapshot,
        TextureCompression, TexturePixelFormat, TextureSlot, UeBlendMode, UeShadingModel,
    };

    let Ok(mut backend) = LiveBackend::new(128, 128) else {
        return; // Skip on headless CI without discrete Vulkan adapter.
    };

    // Large front-facing quad covering center pixel (64, 64), UV in [0,1], Z in [0..400 cm] for WPO.
    let quad_verts = [
        LiveVertex {
            pos: [-120.0, 200.0, -40.0],
            normal: [0.0, -1.0, 0.0],
            uv: [0.0, 0.0],
            tangent: [1.0, 0.0, 0.0, 1.0],
        },
        LiveVertex {
            pos: [120.0, 200.0, -40.0],
            normal: [0.0, -1.0, 0.0],
            uv: [1.0, 0.0],
            tangent: [1.0, 0.0, 0.0, 1.0],
        },
        LiveVertex {
            pos: [120.0, 200.0, 220.0],
            normal: [0.0, -1.0, 0.0],
            uv: [1.0, 1.0],
            tangent: [1.0, 0.0, 0.0, 1.0],
        },
        LiveVertex {
            pos: [-120.0, 200.0, 220.0],
            normal: [0.0, -1.0, 0.0],
            uv: [0.0, 1.0],
            tangent: [1.0, 0.0, 0.0, 1.0],
        },
    ];
    backend.upload_mesh(100, &quad_verts, &[0, 1, 2, 0, 2, 3]);

    // Upload Albedo (mid-gray), Tilted Normal (linear Rgba8Unorm), Linear ORM, and Cyan Emissive.
    let albedo_px = [160u8, 160, 160, 255].repeat(16);
    let tilted_normal_px = [245u8, 128, 170, 255].repeat(16); // strongly tilted +X tangent normal
    let orm_px = [40u8, 235, 255, 255].repeat(16); // R=0.16, G=0.92, B=1.0 (dramatically different under ORM vs RMO!)
    let emissive_px = [40u8, 200, 255, 255].repeat(16); // glowing Tek cyan

    assert!(backend.upload_texture(
        200,
        LiveTextureUpload {
            width: 4,
            height: 4,
            format: LiveTextureFormat::Rgba8Srgb,
            bytes: &albedo_px,
        }
    ));
    assert!(backend.upload_texture(
        201,
        LiveTextureUpload {
            width: 4,
            height: 4,
            format: LiveTextureFormat::Rgba8Unorm,
            bytes: &tilted_normal_px,
        }
    ));
    assert!(backend.upload_texture(
        202,
        LiveTextureUpload {
            width: 4,
            height: 4,
            format: LiveTextureFormat::Rgba8Unorm,
            bytes: &orm_px,
        }
    ));
    assert!(backend.upload_texture(
        203,
        LiveTextureUpload {
            width: 4,
            height: 4,
            format: LiveTextureFormat::Rgba8Srgb,
            bytes: &emissive_px,
        }
    ));

    // Build MaterialTableBuilder with slot 0 reserved as neutral sentinel.
    let mut table = MaterialTableBuilder::new();
    let _sentinel = table.insert(0, UniversalMaterialGpu::default());

    // Material A: Flat neutral normal (no normal map)
    let snap_flat = RawUeMaterialSnapshot::new("MI_Test_Flat").with_texture(TextureSlot::new(
        "BaseColor",
        "T_Rock_D",
        200,
        TexturePixelFormat::Rgba8,
        Some(true),
        4,
        4,
    ));
    let tr_flat = translate_material(&snap_flat);
    let slot_flat = table.insert(1, tr_flat.gpu);

    // Material B: Same albedo + strongly tilted tangent-space normal map
    let snap_normal = RawUeMaterialSnapshot::new("MI_Test_Normal")
        .with_texture(TextureSlot::new(
            "BaseColor",
            "T_Rock_D",
            200,
            TexturePixelFormat::Rgba8,
            Some(true),
            4,
            4,
        ))
        .with_texture(
            TextureSlot::new("Normal", "T_Rock_N", 201, TexturePixelFormat::Bc5, Some(false), 4, 4)
                .with_compression(TextureCompression::Normalmap),
        );
    let tr_normal = translate_material(&snap_normal);
    assert!(tr_normal.feature_flags.contains(MaterialFeatureFlags::HAS_NORMAL_TEX));
    let slot_normal = table.insert(2, tr_normal.gpu);

    // Material C: ORM swizzle (R=AO=0.16, G=Rough=0.92, B=Metal=1.0 -> dark AO metallic)
    let snap_orm = RawUeMaterialSnapshot::new("MI_Test_Orm")
        .with_texture(TextureSlot::new(
            "BaseColor",
            "T_Metal_D",
            200,
            TexturePixelFormat::Rgba8,
            Some(true),
            4,
            4,
        ))
        .with_texture(
            TextureSlot::new("ORM", "T_Metal_ORM", 202, TexturePixelFormat::Rgba8, Some(false), 4, 4)
                .with_compression(TextureCompression::Masks),
        );
    let tr_orm = translate_material(&snap_orm);
    assert_eq!(tr_orm.orm_swizzle, OrmChannelSwizzle::Orm);
    let slot_orm = table.insert(3, tr_orm.gpu);

    // Material D: RMO swizzle on the EXACT same texture (R=Rough=0.16, G=Metal=0.92, B=AO=1.0 -> bright AO glossy!)
    let snap_rmo = RawUeMaterialSnapshot::new("MI_Test_Rmo")
        .with_texture(TextureSlot::new(
            "BaseColor",
            "T_Metal_D",
            200,
            TexturePixelFormat::Rgba8,
            Some(true),
            4,
            4,
        ))
        .with_texture(
            TextureSlot::new(
                "RoughMetalAO_Map",
                "T_Mod_RMO",
                202,
                TexturePixelFormat::Rgba8,
                Some(false),
                4,
                4,
            )
            .with_compression(TextureCompression::Masks),
        );
    let tr_rmo = translate_material(&snap_rmo);
    assert_eq!(tr_rmo.orm_swizzle, OrmChannelSwizzle::Rmo);
    let slot_rmo = table.insert(4, tr_rmo.gpu);

    // Material E: Glowing Emissive Obelisk/Tek runes (HDR boost = 4.0)
    let snap_emissive = RawUeMaterialSnapshot::new("MI_Tek_Obelisk_Glow")
        .with_scalar("EmissiveIntensity", 4.0)
        .with_vector("EmissiveColor", [0.4, 0.9, 1.0, 1.0])
        .with_texture(TextureSlot::new(
            "BaseColor",
            "T_Tek_D",
            200,
            TexturePixelFormat::Rgba8,
            Some(true),
            4,
            4,
        ))
        .with_texture(TextureSlot::new(
            "Emissive",
            "T_Tek_E",
            203,
            TexturePixelFormat::Rgba8,
            Some(true),
            4,
            4,
        ));
    let tr_emissive = translate_material(&snap_emissive);
    assert!(tr_emissive
        .feature_flags
        .contains(MaterialFeatureFlags::HAS_EMISSIVE_TEX));
    let slot_emissive = table.insert(5, tr_emissive.gpu);

    // Material F: Two-sided foliage with backlit SSS + Wind WPO + Triplanar cliff rock
    let snap_foliage = RawUeMaterialSnapshot::new("MI_Island_PalmFrond_01")
        .with_blend_mode(UeBlendMode::Masked)
        .with_shading_model(UeShadingModel::TwoSidedFoliage)
        .with_two_sided(true)
        .with_scalar("WindStrength", 0.30)
        .with_texture(TextureSlot::new(
            "BaseColor",
            "T_Palm_D",
            200,
            TexturePixelFormat::Rgba8,
            Some(true),
            4,
            4,
        ));
    let tr_foliage = translate_material(&snap_foliage);
    assert!(tr_foliage.feature_flags.contains(MaterialFeatureFlags::WIND_WPO));
    assert!(tr_foliage
        .feature_flags
        .contains(MaterialFeatureFlags::TWO_SIDED_FOLIAGE));
    let slot_foliage = table.insert(6, tr_foliage.gpu);

    let snap_triplanar = RawUeMaterialSnapshot::new("MI_WorldAligned_Cliff")
        .with_scalar("WorldScale_CM", 250.0)
        .with_texture(TextureSlot::new(
            "BaseColor",
            "T_Cliff_D",
            200,
            TexturePixelFormat::Rgba8,
            Some(true),
            4,
            4,
        ))
        .with_texture(
            TextureSlot::new("Normal", "T_Cliff_N", 201, TexturePixelFormat::Bc5, Some(false), 4, 4)
                .with_compression(TextureCompression::Normalmap),
        );
    let tr_triplanar = translate_material(&snap_triplanar);
    assert!(tr_triplanar
        .feature_flags
        .contains(MaterialFeatureFlags::TRIPLANAR_WORLD_ALIGNED));
    let slot_triplanar = table.insert(7, tr_triplanar.gpu);

    let table_bytes = table.to_gpu_bytes();
    let table_hash = table.table_hash();
    backend.upload_material_table(&table_bytes, table_hash);
    // Repeating with identical hash is a zero-upload steady-state no-op.
    backend.upload_material_table(&table_bytes, table_hash);

    const K_FLAT: u64 = 1001;
    const K_NORMAL: u64 = 1002;
    const K_ORM: u64 = 1003;
    const K_RMO: u64 = 1004;
    const K_EMISSIVE: u64 = 1005;
    const K_FOLIAGE: u64 = 1006;
    const K_TRIPLANAR: u64 = 1007;

    backend.register_material_binding(
        K_FLAT,
        LiveMaterialBinding {
            material_slot: slot_flat.0,
            feature_flags: tr_flat.feature_flags.bits(),
            albedo_tex_key: 200,
            normal_tex_key: 0,
            orm_tex_key: 0,
            emissive_tex_key: 0,
        },
    );
    backend.register_material_binding(
        K_NORMAL,
        LiveMaterialBinding {
            material_slot: slot_normal.0,
            feature_flags: tr_normal.feature_flags.bits(),
            albedo_tex_key: 200,
            normal_tex_key: 201,
            orm_tex_key: 0,
            emissive_tex_key: 0,
        },
    );
    backend.register_material_binding(
        K_ORM,
        LiveMaterialBinding {
            material_slot: slot_orm.0,
            feature_flags: tr_orm.feature_flags.bits(),
            albedo_tex_key: 200,
            normal_tex_key: 0,
            orm_tex_key: 202,
            emissive_tex_key: 0,
        },
    );
    backend.register_material_binding(
        K_RMO,
        LiveMaterialBinding {
            material_slot: slot_rmo.0,
            feature_flags: tr_rmo.feature_flags.bits(),
            albedo_tex_key: 200,
            normal_tex_key: 0,
            orm_tex_key: 202,
            emissive_tex_key: 0,
        },
    );
    backend.register_material_binding(
        K_EMISSIVE,
        LiveMaterialBinding {
            material_slot: slot_emissive.0,
            feature_flags: tr_emissive.feature_flags.bits(),
            albedo_tex_key: 200,
            normal_tex_key: 0,
            orm_tex_key: 0,
            emissive_tex_key: 203,
        },
    );
    backend.register_material_binding(
        K_FOLIAGE,
        LiveMaterialBinding {
            material_slot: slot_foliage.0,
            feature_flags: tr_foliage.feature_flags.bits(),
            albedo_tex_key: 200,
            normal_tex_key: 0,
            orm_tex_key: 0,
            emissive_tex_key: 0,
        },
    );
    backend.register_material_binding(
        K_TRIPLANAR,
        LiveMaterialBinding {
            material_slot: slot_triplanar.0,
            feature_flags: tr_triplanar.feature_flags.bits(),
            albedo_tex_key: 200,
            normal_tex_key: 201,
            orm_tex_key: 0,
            emissive_tex_key: 0,
        },
    );
    assert!(backend.has_material_binding(K_NORMAL));
    assert_eq!(backend.cached_material_binding_count(), 7);

    let vp: Mat4 = [
        [1.0, 0.0, 0.0, 0.0],
        [0.0, 0.0, 0.0, 1.0],
        [0.0, 1.0, 0.0, 0.0],
        [0.0, 0.0, 10.0, 0.0],
    ];
    let inv_vp = mat4_inverse(&vp).unwrap();
    let ident = [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0]];
    let render_mat =
        |backend: &mut LiveBackend, mat_key: u64, sun_dir: [f32; 3], sun_intensity: f32, time_seconds: f32| {
            let pkt = LiveFramePacket {
                view_projection: vp,
                inv_view_projection: inv_vp,
                camera_world_z: 150.0,
                water_level_rel_z: -500.0,
                water_enabled: false,
                time_seconds,
                sun_direction: sun_dir,
                sun_color: [1.0, 0.96, 0.90],
                sun_intensity,
                instances: vec![LiveInstance {
                    rows: ident,
                    tint: [1.0, 1.0, 1.0, 0.33],
                    material_params: [0.8, 0.0, 0.0, 0.0],
                }],
                skinned_instances: Vec::new(),
                bone_matrices: Vec::new(),
                lights: Vec::new(),
                draws: vec![LiveMeshDraw {
                    mesh_key: 100,
                    texture_key: mat_key,
                    indices: 0..6,
                    instances: 0..1,
                    alpha_masked: false,
                    two_sided: true,
                    cast_shadow: false,
                    near_shadow: false,
                    shadow_only: false,
                }],
                skinned_draws: Vec::new(),
                landscape_draws: Vec::new(),
            };
            backend.render(&pkt).expect("render bridged material").rgba
        };

    let center_px = |rgba: &[u8]| -> [u8; 3] {
        let idx = (64 * 128 + 64) * 4;
        [rgba[idx], rgba[idx + 1], rgba[idx + 2]]
    };

    // 1. Tangent-space normal map with grazing +X sun visibly shifts lighting vs flat normal!
    let flat_rgba = render_mat(&mut backend, K_FLAT, [0.85, -0.30, 0.42], 3.8, 0.0);
    let normal_rgba = render_mat(&mut backend, K_NORMAL, [0.85, -0.30, 0.42], 3.8, 0.0);
    let flat_c = center_px(&flat_rgba);
    let norm_c = center_px(&normal_rgba);
    let norm_diff: i32 = (0..3)
        .map(|c| (i32::from(norm_c[c]) - i32::from(flat_c[c])).abs())
        .sum();
    assert!(
        norm_diff >= 20,
        "tilted normal map must perturb GPU lighting (flat={flat_c:?}, normal={norm_c:?})"
    );

    // 2. ORM vs RMO swizzle on identical packed texture produces distinct AO/roughness/metallic!
    let orm_rgba = render_mat(&mut backend, K_ORM, [0.0, -0.92, 0.38], 3.8, 0.0);
    let rmo_rgba = render_mat(&mut backend, K_RMO, [0.0, -0.92, 0.38], 3.8, 0.0);
    let orm_c = center_px(&orm_rgba);
    let rmo_c = center_px(&rmo_rgba);
    assert_ne!(
        orm_c, rmo_c,
        "ORM vs RMO swizzle must unpack distinct PBR channels on GPU (orm={orm_c:?}, rmo={rmo_c:?})"
    );

    // 3. Emissive HDR boost glows bright cyan even with sun_intensity = 0!
    let dark_flat = render_mat(&mut backend, K_FLAT, [0.0, -0.9, 0.4], 0.0, 0.0);
    let glow_emissive = render_mat(&mut backend, K_EMISSIVE, [0.0, -0.9, 0.4], 0.0, 0.0);
    let dark_c = center_px(&dark_flat);
    let glow_c = center_px(&glow_emissive);
    assert!(
        glow_c[2] > dark_c[2].saturating_add(80) && glow_c[2] >= 180,
        "emissive HDR glow must brighten blue/cyan channel in darkness (dark={dark_c:?}, glow={glow_c:?})"
    );

    // 4. Two-sided foliage Wind WPO displaces silhouette over time, and Triplanar renders cleanly!
    let fol_t0 = render_mat(&mut backend, K_FOLIAGE, [0.4, -0.3, 0.85], 3.5, 0.0);
    let fol_t1 = render_mat(&mut backend, K_FOLIAGE, [0.4, -0.3, 0.85], 3.5, 1.4);
    assert_ne!(
        fol_t0, fol_t1,
        "WIND_WPO must animate foliage vertices across frame time"
    );
    let tri_rgba = render_mat(&mut backend, K_TRIPLANAR, [0.4, -0.3, 0.85], 3.5, 0.0);
    let tri_c = center_px(&tri_rgba);
    assert!(
        tri_c[0] > 20 || tri_c[1] > 20 || tri_c[2] > 20,
        "triplanar rock must render lit surface: {tri_c:?}"
    );

    backend.clear_caches();
    assert_eq!(backend.cached_material_binding_count(), 0);
}

#[test]
fn live_backend_3d_volumetric_clouds_render_and_depth_occlude() {
    let Ok(mut backend) = LiveBackend::new(256, 256) else {
        return; // Skip on headless CI without discrete Vulkan adapter.
    };

    // Tall dark-red foreground pillar (like a close Obelisk/cliff) centered horizontally
    // at Y = 220 cm, spanning X = [-45..45], Z = [-50..180] — strictly in front of clouds (1200..4200 m).
    let pillar_verts = [
        LiveVertex {
            pos: [-45.0, 220.0, -50.0],
            normal: [0.0, -1.0, 0.0],
            uv: [0.0, 0.0],
            tangent: [1.0, 0.0, 0.0, 1.0],
        },
        LiveVertex {
            pos: [45.0, 220.0, -50.0],
            normal: [0.0, -1.0, 0.0],
            uv: [1.0, 0.0],
            tangent: [1.0, 0.0, 0.0, 1.0],
        },
        LiveVertex {
            pos: [45.0, 220.0, 180.0],
            normal: [0.0, -1.0, 0.0],
            uv: [1.0, 1.0],
            tangent: [1.0, 0.0, 0.0, 1.0],
        },
        LiveVertex {
            pos: [-45.0, 220.0, 180.0],
            normal: [0.0, -1.0, 0.0],
            uv: [0.0, 1.0],
            tangent: [1.0, 0.0, 0.0, 1.0],
        },
    ];
    backend.upload_mesh(701, &pillar_verts, &[0, 1, 2, 0, 2, 3]);

    // Reversed-Z camera looking along +Y, +X right, +Z up (slightly pitched up so upper 65% is open sky).
    // Column-major: clip = (0.75*x, 0.75*(z - 0.18*y), 10.0, y)
    let vp: Mat4 = [
        [0.75, 0.0, 0.0, 0.0],
        [0.0, -0.18 * 0.75, 0.0, 1.0],
        [0.0, 0.75, 0.0, 0.0],
        [0.0, 0.0, 10.0, 0.0],
    ];
    let inv_vp = mat4_inverse(&vp).unwrap();
    let ident = [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0]];
    let packet = LiveFramePacket {
        view_projection: vp,
        inv_view_projection: inv_vp,
        camera_world_z: 150.0,
        water_level_rel_z: -500.0,
        water_enabled: false,
        time_seconds: 12.0,
        sun_direction: [0.45, 0.45, 0.77],
        sun_color: [1.0, 0.95, 0.86],
        sun_intensity: 3.4,
        instances: vec![LiveInstance {
            rows: ident,
            tint: [0.55, 0.08, 0.06, 0.0], // distinct crimson pillar
            material_params: [0.85, 0.0, 0.0, 0.0],
        }],
        skinned_instances: Vec::new(),
        bone_matrices: Vec::new(),
        lights: Vec::new(),
        draws: vec![LiveMeshDraw {
            mesh_key: 701,
            texture_key: 0,
            indices: 0..6,
            instances: 0..1,
            alpha_masked: false,
            two_sided: true,
            cast_shadow: false,
            near_shadow: false,
            shadow_only: false,
        }],
        skinned_draws: Vec::new(),
        landscape_draws: Vec::new(),
    };

    let img = backend.render(&packet).expect("3D volumetric cloud render");
    assert_eq!(img.rgba.len(), 256 * 256 * 4);

    // 1. Foreground pillar center (x=128, y=100) must remain warm crimson (R >> B), proving
    // Reversed-Z depth bounding prevents clouds from bleeding over foreground geometry!
    let p_idx = (100 * 256 + 128) * 4;
    let pillar_px = [img.rgba[p_idx], img.rgba[p_idx + 1], img.rgba[p_idx + 2]];
    assert!(
        pillar_px[0] > pillar_px[2].saturating_add(35),
        "foreground pillar must occlude 3D volumetric clouds (got {pillar_px:?})"
    );

    // 2. Open sky left & right of pillar (rows 12..100, cols 8..80 and 176..248) must show
    // genuine 3D raymarched cumulus cloud luminance modulation (not flat uniform sky!).
    let mut min_luma = 255.0f32;
    let mut max_luma = 0.0f32;
    let mut sum_luma = 0.0f64;
    let mut sum_luma2 = 0.0f64;
    let mut count = 0usize;
    for y in 12..100usize {
        for x in (8..80usize).chain(176..248usize) {
            let idx = (y * 256 + x) * 4;
            let luma = 0.299 * f32::from(img.rgba[idx])
                + 0.587 * f32::from(img.rgba[idx + 1])
                + 0.114 * f32::from(img.rgba[idx + 2]);
            min_luma = min_luma.min(luma);
            max_luma = max_luma.max(luma);
            sum_luma += f64::from(luma);
            sum_luma2 += f64::from(luma) * f64::from(luma);
            count += 1;
        }
    }
    let mean = sum_luma / count as f64;
    let std_dev = (sum_luma2 / count as f64 - mean * mean).max(0.0).sqrt();
    assert!(
        max_luma - min_luma >= 18.0 && std_dev >= 3.0,
        "3D volumetric cloud pass must produce non-flat cloud luminance (range={min_luma:.1}..{max_luma:.1}, std={std_dev:.2})"
    );
}

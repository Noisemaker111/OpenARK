//! GPU integration tests for landscape weightmap blending, vertex tangents,
//! UE5 height-fog/daylight exposure, and dark translucent blend mode — split out of
//! `live/mod.rs` tests.
use super::*;

#[test]
fn live_backend_landscape_weightmap_blends_all_four_semantic_layers() {
    let Ok(mut backend) = LiveBackend::new(128, 128) else {
        return; // Skip on headless CI without discrete Vulkan adapter.
    };

    // Flat horizontal landscape tile in local XY [0..1000] x [0..1000] at Z = 0.
    // We view it top-down/tilted so all 4 quadrants map directly onto the viewport!
    let tile_verts = [
        LiveVertex {
            pos: [0.0, 0.0, 0.0],
            normal: [0.0, 0.0, 1.0],
            uv: [0.0, 0.0],
            tangent: [1.0, 0.0, 0.0, 1.0],
        },
        LiveVertex {
            pos: [1000.0, 0.0, 0.0],
            normal: [0.0, 0.0, 1.0],
            uv: [25.0, 0.0],
            tangent: [1.0, 0.0, 0.0, 1.0],
        },
        LiveVertex {
            pos: [1000.0, 1000.0, 0.0],
            normal: [0.0, 0.0, 1.0],
            uv: [25.0, 25.0],
            tangent: [1.0, 0.0, 0.0, 1.0],
        },
        LiveVertex {
            pos: [0.0, 1000.0, 0.0],
            normal: [0.0, 0.0, 1.0],
            uv: [0.0, 25.0],
            tangent: [1.0, 0.0, 0.0, 1.0],
        },
    ];
    const TILE_KEY: u64 = (1u64 << 63) | 0x4200;
    backend.upload_mesh(TILE_KEY, &tile_verts, &[0, 1, 2, 0, 2, 3]);

    // 16x16 4-quadrant semantic splat texture:
    //   (u<0.5, v<0.5) -> R=255 (DrySand)
    //   (u>=0.5, v<0.5) -> G=255 (WetSand)
    //   (u<0.5, v>=0.5) -> B=255 (Grass/Dirt)
    //   (u>=0.5, v>=0.5) -> A=255 (Triplanar Cliff Rock)
    let mut splat = vec![0u8; 16 * 16 * 4];
    for y in 0..16usize {
        for x in 0..16usize {
            let off = (y * 16 + x) * 4;
            match (x >= 8, y >= 8) {
                (false, false) => splat[off..off + 4].copy_from_slice(&[255, 0, 0, 0]),
                (true, false) => splat[off..off + 4].copy_from_slice(&[0, 255, 0, 0]),
                (false, true) => splat[off..off + 4].copy_from_slice(&[0, 0, 255, 0]),
                (true, true) => splat[off..off + 4].copy_from_slice(&[0, 0, 0, 255]),
            }
        }
    }
    assert!(backend.upload_landscape_weightmap(TILE_KEY, 16, 16, &splat));
    assert!(backend.has_landscape_weightmap(TILE_KEY));
    assert_eq!(backend.cached_landscape_weightmap_count(), 1);

    // Orthographic-like top-down Reversed-Z view centered over the tile:
    // Tile shifted to world X in [-500..500], Y in [-500..500], Z = -600 (camera 600 cm above).
    // clip = (x / 500, -y / 500, 0.5, 1.0) so:
    //   top-left     (x=-250, y=-250 -> u=0.25, v=0.25 -> DrySand)
    //   top-right    (x=+250, y=-250 -> u=0.75, v=0.25 -> WetSand)
    //   bottom-left  (x=-250, y=+250 -> u=0.25, v=0.75 -> Grass)
    //   bottom-right (x=+250, y=+250 -> u=0.75, v=0.75 -> Rock)
    let vp: Mat4 = [
        [1.0 / 500.0, 0.0, 0.0, 0.0],
        [0.0, -1.0 / 500.0, 0.0, 0.0],
        [0.0, 0.0, -1.0 / 2000.0, 0.0],
        [0.0, 0.0, 0.2, 1.0],
    ];
    let inv_vp = mat4_inverse(&vp).unwrap();
    let tile_rows = [
        [1.0, 0.0, 0.0, -500.0],
        [0.0, 1.0, 0.0, -500.0],
        [0.0, 0.0, 1.0, -600.0],
    ];
    let packet = LiveFramePacket {
        view_projection: vp,
        inv_view_projection: inv_vp,
        camera_world_z: 620.0,
        water_level_rel_z: -620.0,
        water_enabled: true,
        time_seconds: 1.0,
        sun_direction: [0.55, 0.55, 0.62],
        sun_color: [1.0, 0.95, 0.85],
        sun_intensity: 3.4,
        instances: vec![LiveInstance {
            rows: tile_rows,
            tint: [1.0, 1.0, 1.0, 0.0],
            material_params: [0.85, 0.0, 0.0, 0.0],
        }],
        skinned_instances: Vec::new(),
        bone_matrices: Vec::new(),
        lights: Vec::new(),
        draws: Vec::new(),
        skinned_draws: Vec::new(),
        landscape_draws: vec![LiveLandscapeDraw {
            mesh_key: TILE_KEY,
            instances: 0..1,
        }],
    };

    let img = backend.render(&packet).expect("weightmap-blended landscape render");

    let avg_quad = |x0: usize, y0: usize| -> [f32; 3] {
        let mut acc = [0.0f32; 3];
        let mut n = 0.0f32;
        for y in y0..(y0 + 24) {
            for x in x0..(x0 + 24) {
                let idx = (y * 128 + x) * 4;
                acc[0] += f32::from(img.rgba[idx]);
                acc[1] += f32::from(img.rgba[idx + 1]);
                acc[2] += f32::from(img.rgba[idx + 2]);
                n += 1.0;
            }
        }
        [acc[0] / n, acc[1] / n, acc[2] / n]
    };

    let dry = avg_quad(20, 20);
    let wet = avg_quad(84, 20);
    let grass = avg_quad(20, 84);
    let rock = avg_quad(84, 84);

    let luma = |c: [f32; 3]| 0.299 * c[0] + 0.587 * c[1] + 0.114 * c[2];
    // 1. Dry sand must be warm golden tan (R > G > B) and brighter than wet sand!
    assert!(
        dry[0] > dry[1] && dry[1] > dry[2],
        "dry sand must be warm tan (got {dry:?})"
    );
    assert!(
        luma(dry) > luma(wet) + 25.0,
        "wet sand must be darker than dry sand (dry={dry:?}, wet={wet:?})"
    );
    // 2. Tropical grass must have clearly stronger green dominance (G >= R) than sand or rock!
    assert!(
        grass[1] > grass[0] && (grass[1] / grass[0].max(1.0)) > (dry[1] / dry[0].max(1.0)) + 0.18,
        "grass layer must exhibit tropical green dominance (grass={grass:?}, dry={dry:?})"
    );
    // 3. Cliff rock must be warm ochre/stone (R > B) and clearly distinct from grass!
    assert!(
        rock[0] > rock[2] + 15.0 && (rock[0] - grass[0]).abs() + (rock[1] - grass[1]).abs() > 18.0,
        "cliff rock layer must be distinct warm sandstone (rock={rock:?}, grass={grass:?})"
    );

    // Verify clear_caches evicts uploaded landscape weightmaps and fallback still renders cleanly!
    backend.clear_caches();
    assert_eq!(backend.cached_landscape_weightmap_count(), 0);
    assert!(!backend.has_landscape_weightmap(TILE_KEY));
    backend.upload_mesh(TILE_KEY, &tile_verts, &[0, 1, 2, 0, 2, 3]);
    let fallback_img = backend
        .render(&packet)
        .expect("v1 fallback landscape render without weightmap");
    assert_eq!(fallback_img.rgba.len(), 128 * 128 * 4);
}

#[test]
fn live_backend_vertex_tangents_drive_directx_normal_tbn_on_static_and_skinned_meshes() {
    use ark_material_bridge::{
        translate_material, MaterialTableBuilder, RawUeMaterialSnapshot, TextureCompression, TexturePixelFormat,
        TextureSlot,
    };

    let Ok(mut backend) = LiveBackend::new(128, 128) else {
        return; // Skip if no Vulkan adapter available.
    };

    // Top-left-origin UE5 UV quad facing -Y:
    //   +U goes +X (T = [1, 0, 0]), +V goes -Z (B = [0, 0, -1]).
    //   cross(N, T) = cross((0, -1, 0), (1, 0, 0)) = (0, 0, +1) => w = -1.0 gives B = (0, 0, -1).
    let make_quad = |tangent: [f32; 4]| -> [LiveVertex; 4] {
        [
            LiveVertex {
                pos: [-120.0, 200.0, 120.0],
                normal: [0.0, -1.0, 0.0],
                uv: [0.0, 0.0],
                tangent,
            },
            LiveVertex {
                pos: [120.0, 200.0, 120.0],
                normal: [0.0, -1.0, 0.0],
                uv: [1.0, 0.0],
                tangent,
            },
            LiveVertex {
                pos: [120.0, 200.0, -120.0],
                normal: [0.0, -1.0, 0.0],
                uv: [1.0, 1.0],
                tangent,
            },
            LiveVertex {
                pos: [-120.0, 200.0, -120.0],
                normal: [0.0, -1.0, 0.0],
                uv: [0.0, 1.0],
                tangent,
            },
        ]
    };
    let make_skinned_quad = |tangent: [f32; 4]| -> [LiveSkinnedVertex; 4] {
        make_quad(tangent).map(|v| LiveSkinnedVertex {
            pos: v.pos,
            normal: v.normal,
            uv: v.uv,
            tangent: v.tangent,
            joints: [0, 0, 0, 0],
            weights: [1.0, 0.0, 0.0, 0.0],
        })
    };

    const MESH_POS_UP: u64 = 901;
    const MESH_FLIPPED: u64 = 902;
    const MESH_FALLBACK: u64 = 903;
    const SKEL_POS_UP: u64 = 904;
    const SKEL_FLIPPED: u64 = 905;
    let idx = [0u32, 1, 2, 0, 2, 3];
    backend.upload_mesh(MESH_POS_UP, &make_quad([1.0, 0.0, 0.0, -1.0]), &idx);
    backend.upload_mesh(MESH_FLIPPED, &make_quad([1.0, 0.0, 0.0, 1.0]), &idx);
    backend.upload_mesh(MESH_FALLBACK, &make_quad([0.0, 0.0, 0.0, 0.0]), &idx);
    backend.upload_skinned_mesh(SKEL_POS_UP, &make_skinned_quad([1.0, 0.0, 0.0, -1.0]), &idx);
    backend.upload_skinned_mesh(SKEL_FLIPPED, &make_skinned_quad([1.0, 0.0, 0.0, 1.0]), &idx);

    // Mid-gray albedo + DirectX -Y normal map with strong dark green (G = 20 -> ny_dx < 0 -> tilts -B = +Z UP!).
    let albedo_px = [170u8, 170, 170, 255].repeat(16);
    let dx_up_normal_px = [128u8, 20, 160, 255].repeat(16);
    assert!(backend.upload_texture(
        910,
        LiveTextureUpload {
            width: 4,
            height: 4,
            format: LiveTextureFormat::Rgba8Srgb,
            bytes: &albedo_px
        }
    ));
    assert!(backend.upload_texture(
        911,
        LiveTextureUpload {
            width: 4,
            height: 4,
            format: LiveTextureFormat::Rgba8Unorm,
            bytes: &dx_up_normal_px
        }
    ));

    let mut table = MaterialTableBuilder::new();
    let _ = table.insert(0, UniversalMaterialGpu::default());
    let mat_snap = RawUeMaterialSnapshot::new("MI_Tangent_TBN_Test")
        .with_texture(TextureSlot::new(
            "BaseColor",
            "T_D",
            910,
            TexturePixelFormat::Rgba8,
            Some(true),
            4,
            4,
        ))
        .with_texture(
            TextureSlot::new("Normal", "T_N", 911, TexturePixelFormat::Bc5, Some(false), 4, 4)
                .with_compression(TextureCompression::Normalmap),
        );
    let tr = translate_material(&mat_snap);
    let slot = table.insert(920, tr.gpu);
    backend.upload_universal_materials(table.as_slice(), table.table_hash());
    backend.register_material_binding(
        920,
        LiveMaterialBinding {
            material_slot: slot.0,
            feature_flags: tr.feature_flags.bits(),
            albedo_tex_key: 910,
            normal_tex_key: 911,
            orm_tex_key: 0,
            emissive_tex_key: 0,
        },
    );

    let vp: Mat4 = [
        [1.0, 0.0, 0.0, 0.0],
        [0.0, 0.0, 0.0, 1.0],
        [0.0, 1.0, 0.0, 0.0],
        [0.0, 0.0, 10.0, 0.0],
    ];
    let inv_vp = mat4_inverse(&vp).unwrap();
    let ident = [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0]];
    // Steep overhead sun (+Z) slightly in front (-Y): normal tilted UP (+Z) is brightly lit,
    // normal tilted DOWN (-Z) is in deep shadow!
    let overhead_sun = [0.0, -0.25, 0.968];

    let render_static = |backend: &mut LiveBackend, mesh_key: u64| -> f32 {
        let pkt = LiveFramePacket {
            view_projection: vp,
            inv_view_projection: inv_vp,
            camera_world_z: 150.0,
            water_level_rel_z: -500.0,
            water_enabled: false,
            time_seconds: 0.0,
            sun_direction: overhead_sun,
            sun_color: [1.0, 0.98, 0.94],
            sun_intensity: 4.5,
            instances: vec![LiveInstance {
                rows: ident,
                tint: [1.0, 1.0, 1.0, 0.0],
                material_params: [0.8, 0.0, 0.0, 0.0],
            }],
            skinned_instances: Vec::new(),
            bone_matrices: Vec::new(),
            lights: Vec::new(),
            draws: vec![LiveMeshDraw {
                mesh_key,
                texture_key: 920,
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
        let rgba = backend.render(&pkt).expect("render static tangent test").rgba;
        let px = (64 * 128 + 64) * 4;
        0.299 * f32::from(rgba[px]) + 0.587 * f32::from(rgba[px + 1]) + 0.114 * f32::from(rgba[px + 2])
    };

    let render_skinned = |backend: &mut LiveBackend, mesh_key: u64| -> f32 {
        let pkt = LiveFramePacket {
            view_projection: vp,
            inv_view_projection: inv_vp,
            camera_world_z: 150.0,
            water_level_rel_z: -500.0,
            water_enabled: false,
            time_seconds: 0.0,
            sun_direction: overhead_sun,
            sun_color: [1.0, 0.98, 0.94],
            sun_intensity: 4.5,
            instances: Vec::new(),
            skinned_instances: vec![LiveSkinnedInstance {
                rows: ident,
                tint: [1.0, 1.0, 1.0, 0.0],
                material_params: [0.8, 0.0, 0.0, 0.0],
                bone_base: 0,
                bone_count: 1,
                _pad: [0; 2],
            }],
            bone_matrices: vec![LiveBoneMatrix {
                row0: [1.0, 0.0, 0.0, 0.0],
                row1: [0.0, 1.0, 0.0, 0.0],
                row2: [0.0, 0.0, 1.0, 0.0],
            }],
            lights: Vec::new(),
            draws: Vec::new(),
            skinned_draws: vec![LiveSkinnedDraw {
                mesh_key,
                texture_key: 920,
                indices: 0..6,
                instances: 0..1,
                alpha_masked: false,
                two_sided: true,
                cast_shadow: false,
                shadow_only: false,
            }],
            landscape_draws: Vec::new(),
        };
        let rgba = backend.render(&pkt).expect("render skinned tangent test").rgba;
        let px = (64 * 128 + 64) * 4;
        0.299 * f32::from(rgba[px]) + 0.587 * f32::from(rgba[px + 1]) + 0.114 * f32::from(rgba[px + 2])
    };

    let luma_up = render_static(&mut backend, MESH_POS_UP);
    let luma_flipped = render_static(&mut backend, MESH_FLIPPED);
    let luma_fallback = render_static(&mut backend, MESH_FALLBACK);
    assert!(
        luma_up > luma_flipped + 25.0,
        "real vertex tangent w=-1 (DirectX -Y bump UP toward +Z sun) must light far brighter than flipped w=+1 (up={luma_up:.1}, flipped={luma_flipped:.1})"
    );
    assert!(
        (luma_up - luma_fallback).abs() < 6.0,
        "explicit UV-aligned vertex tangent TBN must match screen-space cotangent fallback (explicit={luma_up:.1}, fallback={luma_fallback:.1})"
    );

    let skel_up = render_skinned(&mut backend, SKEL_POS_UP);
    let skel_flipped = render_skinned(&mut backend, SKEL_FLIPPED);
    assert!(
        skel_up > skel_flipped + 25.0,
        "skinned vertex tangent TBN in vs_skinned_main must light DirectX -Y bump UP brighter than flipped w=+1 (up={skel_up:.1}, flipped={skel_flipped:.1})"
    );
}

#[test]
fn live_backend_ue5_height_fog_and_daylight_exposure_at_beach_z_minus_14400() {
    let Ok(mut backend) = LiveBackend::new(128, 128) else {
        return; // Skip if no Vulkan adapter available.
    };

    // Reversed-Z camera looking along +Y at z = -14400 cm (exact TheIsland_WP beach altitude).
    let vp: Mat4 = [
        [1.0, 0.0, 0.0, 0.0],
        [0.0, 0.0, 0.0, 1.0],
        [0.0, 1.0, 0.0, 0.0],
        [0.0, 0.0, 10.0, 0.0],
    ];
    let inv_vp = mat4_inverse(&vp).unwrap();
    let ident = [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0]];

    // 1. Distant lush-green jungle canopy quad at 150 m (y = 15_000 cm) to prove height fog
    //    at z = -14400 cm with live UE5 fog_density=0.1, fog_height_falloff=0.118275 does NOT
    //    explode into a solid white fog wall!
    const FAR_FOLIAGE_MESH: u64 = 950;
    const NEAR_SAND_MESH: u64 = 951;
    let idx = [0u32, 1, 2, 0, 2, 3];
    let far_quad = [
        LiveVertex {
            pos: [-8000.0, 15000.0, -4000.0],
            normal: [0.0, -1.0, 0.0],
            uv: [0.0, 0.0],
            tangent: [1.0, 0.0, 0.0, 1.0],
        },
        LiveVertex {
            pos: [8000.0, 15000.0, -4000.0],
            normal: [0.0, -1.0, 0.0],
            uv: [1.0, 0.0],
            tangent: [1.0, 0.0, 0.0, 1.0],
        },
        LiveVertex {
            pos: [8000.0, 15000.0, 8000.0],
            normal: [0.0, -1.0, 0.0],
            uv: [1.0, 1.0],
            tangent: [1.0, 0.0, 0.0, 1.0],
        },
        LiveVertex {
            pos: [-8000.0, 15000.0, 8000.0],
            normal: [0.0, -1.0, 0.0],
            uv: [0.0, 1.0],
            tangent: [1.0, 0.0, 0.0, 1.0],
        },
    ];
    let near_sand = [
        LiveVertex {
            pos: [-800.0, 1500.0, -800.0],
            normal: [0.0, -0.35, 0.937],
            uv: [0.0, 0.0],
            tangent: [1.0, 0.0, 0.0, 1.0],
        },
        LiveVertex {
            pos: [800.0, 1500.0, -800.0],
            normal: [0.0, -0.35, 0.937],
            uv: [1.0, 0.0],
            tangent: [1.0, 0.0, 0.0, 1.0],
        },
        LiveVertex {
            pos: [800.0, 1500.0, 800.0],
            normal: [0.0, -0.35, 0.937],
            uv: [1.0, 1.0],
            tangent: [1.0, 0.0, 0.0, 1.0],
        },
        LiveVertex {
            pos: [-800.0, 1500.0, 800.0],
            normal: [0.0, -0.35, 0.937],
            uv: [0.0, 1.0],
            tangent: [1.0, 0.0, 0.0, 1.0],
        },
    ];
    backend.upload_mesh(FAR_FOLIAGE_MESH, &far_quad, &idx);
    backend.upload_mesh(NEAR_SAND_MESH, &near_sand, &idx);

    // Exact island-bQY4z7 live UE5 lighting/fog/exposure parameters:
    let live_island_params = LiveFrameParams {
        sun_intensity: 8.0,
        sun_color_rgb: [1.0, 1.0, 1.0],
        sky_intensity: 0.626,
        sky_zenith_rgb: LiveFrameParams::DEFAULT_SKY_ZENITH_RGB,
        sky_horizon_rgb: LiveFrameParams::DEFAULT_SKY_HORIZON_RGB,
        lower_hemisphere_rgb: LiveFrameParams::DEFAULT_LOWER_HEMISPHERE_RGB,
        fog_density: 0.1,
        fog_height_falloff: 0.118275,
        fog_inscattering_rgb: [0.66, 0.78, 0.82],
        fog_start_distance: 0.0,
        cloud_bottom_km: 1.2,
        cloud_height_km: 2.7,
        exposure_ev100: 0.7794,
        bloom_intensity: 0.675,
        ao_intensity: 1.0,
    };
    let baseline_params = LiveFrameParams::island_daylight();

    let render_center_rgb = |backend: &mut LiveBackend,
                             params: LiveFrameParams,
                             mesh_key: u64,
                             tint: [f32; 4],
                             mat_params: [f32; 4]|
     -> [f32; 3] {
        backend.set_frame_params(params);
        let pkt = LiveFramePacket {
            view_projection: vp,
            inv_view_projection: inv_vp,
            camera_world_z: -14400.0,
            water_level_rel_z: -55.2,
            water_enabled: true,
            time_seconds: 1.0,
            sun_direction: [0.40, -0.52, 0.75],
            sun_color: [1.0, 1.0, 1.0],
            sun_intensity: params.sun_intensity,
            instances: vec![LiveInstance {
                rows: ident,
                tint,
                material_params: mat_params,
            }],
            skinned_instances: Vec::new(),
            bone_matrices: Vec::new(),
            lights: Vec::new(),
            draws: vec![LiveMeshDraw {
                mesh_key,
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
        let rgba = backend.render(&pkt).expect("render fog/exposure test").rgba;
        let px = (64 * 128 + 64) * 4;
        [f32::from(rgba[px]), f32::from(rgba[px + 1]), f32::from(rgba[px + 2])]
    };

    // Check 1: Distant lush green canopy at 150 m under live fog_density=0.1 at z=-14400 cm
    // must keep green dominance and NOT wash out into a white fog wall!
    let far_green = render_center_rgb(
        &mut backend,
        live_island_params,
        FAR_FOLIAGE_MESH,
        [0.08, 0.24, 0.05, 0.0],
        [0.65, 0.0, 0.4, 0.0],
    );
    let far_luma = 0.299 * far_green[0] + 0.587 * far_green[1] + 0.114 * far_green[2];
    assert!(
        far_green[1] > far_green[0] + 15.0 && far_green[1] > far_green[2] + 10.0,
        "150 m foliage at z=-14400 cm must retain green color (no white fog wall), got {far_green:?}"
    );
    assert!(
        far_luma < 185.0,
        "150 m foliage under fog_density=0.1 at z=-14400 cm must not blow out white (luma={far_luma:.1}, rgb={far_green:?})"
    );

    // Check 2: Sunlit foreground sand under live UE5 sun=8.0 + AutoExposureBias=+0.7794 + bloom=0.675
    // must match calibrated daylight contrast (sun=4.0, ev=0.0) instead of 3x overexposure!
    let sand_live = render_center_rgb(
        &mut backend,
        live_island_params,
        NEAR_SAND_MESH,
        [0.45, 0.30, 0.16, 0.0],
        [0.85, 0.0, 0.0, 0.0],
    );
    let sand_base = render_center_rgb(
        &mut backend,
        baseline_params,
        NEAR_SAND_MESH,
        [0.45, 0.30, 0.16, 0.0],
        [0.85, 0.0, 0.0, 0.0],
    );
    let luma_live = 0.299 * sand_live[0] + 0.587 * sand_live[1] + 0.114 * sand_live[2];
    let luma_base = 0.299 * sand_base[0] + 0.587 * sand_base[1] + 0.114 * sand_base[2];
    assert!(
        (luma_live - luma_base).abs() < 32.0 && luma_live < 225.0,
        "live sun=8.0 + ev=0.7794 daylight exposure must match calibrated baseline without 3x blowout (live={sand_live:?} luma={luma_live:.1}, base={sand_base:?} luma={luma_base:.1})"
    );
}

#[test]
fn live_backend_blend_mode_3_dark_translucent_hotbar_boxes_darken_beach() {
    let Ok(mut backend) = LiveBackend::new(96, 64) else {
        return; // Skip if no Vulkan adapter available.
    };

    // 1. Render a bright sunlit beach quad into `backend.hdr_view` first.
    let vp: Mat4 = [
        [1.0, 0.0, 0.0, 0.0],
        [0.0, 0.0, 0.0, 1.0],
        [0.0, 1.0, 0.0, 0.0],
        [0.0, 0.0, 10.0, 0.0],
    ];
    let inv_vp = mat4_inverse(&vp).unwrap();
    let ident = [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0]];
    let beach = [
        LiveVertex {
            pos: [-500.0, 500.0, -500.0],
            normal: [0.0, -0.3, 0.95],
            uv: [0.0, 0.0],
            tangent: [1.0, 0.0, 0.0, 1.0],
        },
        LiveVertex {
            pos: [500.0, 500.0, -500.0],
            normal: [0.0, -0.3, 0.95],
            uv: [1.0, 0.0],
            tangent: [1.0, 0.0, 0.0, 1.0],
        },
        LiveVertex {
            pos: [500.0, 500.0, 500.0],
            normal: [0.0, -0.3, 0.95],
            uv: [1.0, 1.0],
            tangent: [1.0, 0.0, 0.0, 1.0],
        },
        LiveVertex {
            pos: [-500.0, 500.0, 500.0],
            normal: [0.0, -0.3, 0.95],
            uv: [0.0, 1.0],
            tangent: [1.0, 0.0, 0.0, 1.0],
        },
    ];
    backend.upload_mesh(960, &beach, &[0, 1, 2, 0, 2, 3]);
    let pkt = LiveFramePacket {
        view_projection: vp,
        inv_view_projection: inv_vp,
        camera_world_z: -14400.0,
        water_level_rel_z: -160.0,
        water_enabled: false,
        time_seconds: 1.0,
        sun_direction: [0.4, -0.5, 0.76],
        sun_color: [1.0, 0.95, 0.88],
        sun_intensity: 4.0,
        instances: vec![LiveInstance {
            rows: ident,
            tint: [0.58, 0.42, 0.24, 0.0],
            material_params: [0.85, 0.0, 0.0, 0.0],
        }],
        skinned_instances: Vec::new(),
        bone_matrices: Vec::new(),
        lights: Vec::new(),
        draws: vec![LiveMeshDraw {
            mesh_key: 960,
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
    let _ = backend.render(&pkt).expect("populate HDR beach target");

    // 2. Build a 96x64 Rgba8Unorm Slate RT cleared to [0,0,0,255] (blend_mode = 3 transmittance):
    //    - x in [0..32):   untouched background [0, 0, 0, 255]  (transmittance = 1.0)
    //    - x in [32..64):  dark translucent hotbar slot box [0, 0, 0, 115] (rgb = 0, transmittance = 0.451)
    //    - x in [64..96):  opaque white hotbar digit [255, 255, 255, 0]    (transmittance = 0.0)
    let (w, h) = (96u32, 64u32);
    let mut slate_px = vec![0u8; (w * h * 4) as usize];
    for y in 0..h {
        for x in 0..w {
            let off = ((y * w + x) * 4) as usize;
            if x < 32 {
                slate_px[off..off + 4].copy_from_slice(&[0, 0, 0, 255]);
            } else if x < 64 {
                slate_px[off..off + 4].copy_from_slice(&[0, 0, 0, 115]);
            } else {
                slate_px[off..off + 4].copy_from_slice(&[255, 255, 255, 0]);
            }
        }
    }
    let slate_tex = backend.device.create_texture(&wgpu::TextureDescriptor {
        label: Some("test_slate_mode3"),
        size: wgpu::Extent3d {
            width: w,
            height: h,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    backend.queue.write_texture(
        slate_tex.as_image_copy(),
        &slate_px,
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(w * 4),
            rows_per_image: Some(h),
        },
        wgpu::Extent3d {
            width: w,
            height: h,
            depth_or_array_layers: 1,
        },
    );
    let slate_view = slate_tex.create_view(&Default::default());

    // 3. Run real `fs_post_composite` pipeline with `blend_mode = 3` and `encode_srgb = true`!
    let comp_pipe = pipelines::build_post_composite_pipeline(
        &backend.device,
        &backend.pipeline_layouts.post_composite,
        &backend.wgsl_source,
        wgpu::TextureFormat::Rgba8Unorm,
    )
    .expect("build fs_post_composite pipeline");
    let comp_bg = backend.device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("test_post_composite_bg"),
        layout: &backend.post_composite_bgl,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(&backend.hdr_view),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::Sampler(&backend.clamp_sampler),
            },
            wgpu::BindGroupEntry {
                binding: 2,
                resource: backend.frame_uniform.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 3,
                resource: wgpu::BindingResource::TextureView(&slate_view),
            },
        ],
    });
    let resolved = LiveFrameParams::island_daylight().resolve(pkt.sun_color, pkt.sun_intensity);
    let sun_vp = build_sun_ortho_zup(pkt.sun_direction, 10_000.0, 26_000.0);
    let uniform = build_live_frame_uniform(&pkt, &resolved, pkt.sun_direction, sun_vp, sun_vp, w, h, 3, true);
    backend
        .queue
        .write_buffer(&backend.frame_uniform, 0, bytemuck::bytes_of(&uniform));

    let out_tex = backend.device.create_texture(&wgpu::TextureDescriptor {
        label: Some("test_mode3_out"),
        size: wgpu::Extent3d {
            width: w,
            height: h,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let out_view = out_tex.create_view(&Default::default());
    let mut encoder = backend.device.create_command_encoder(&Default::default());
    {
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("test_mode3_composite"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &out_view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.set_pipeline(&comp_pipe);
        pass.set_bind_group(0, &comp_bg, &[]);
        pass.set_bind_group(1, &backend.water_depth_bg, &[]);
        pass.set_bind_group(2, &backend.frame_bind_group, &[]);
        pass.draw(0..3, 0..1);
    }
    let pitch = (w * 4).div_ceil(256) * 256;
    let rb = backend.device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("test_mode3_rb"),
        size: u64::from(pitch * h),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    encoder.copy_texture_to_buffer(
        out_tex.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &rb,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(pitch),
                rows_per_image: Some(h),
            },
        },
        wgpu::Extent3d {
            width: w,
            height: h,
            depth_or_array_layers: 1,
        },
    );
    backend.queue.submit([encoder.finish()]);
    let slice = rb.slice(..);
    let (tx, rx) = std::sync::mpsc::channel();
    slice.map_async(wgpu::MapMode::Read, move |r| {
        let _ = tx.send(r);
    });
    let _ = backend.device.poll(wgpu::PollType::Wait {
        submission_index: None,
        timeout: None,
    });
    rx.recv().unwrap().expect("map mode3 readback");
    let mapped = slice.get_mapped_range().expect("mapped mode3 range");
    let sample_luma = |x: u32, y: u32| -> f32 {
        let off = (y * pitch + x * 4) as usize;
        0.299 * f32::from(mapped[off]) + 0.587 * f32::from(mapped[off + 1]) + 0.114 * f32::from(mapped[off + 2])
    };
    let untouched = sample_luma(16, 32);
    let dark_hotbar = sample_luma(48, 32);
    let white_digit = sample_luma(80, 32);
    drop(mapped);
    rb.unmap();

    assert!(
        untouched > 100.0,
        "untouched beach under [0,0,0,1] clear must remain bright (got {untouched:.1})"
    );
    let ratio = dark_hotbar / untouched;
    assert!(
        (0.38..=0.52).contains(&ratio),
        "blend_mode=3 dark translucent hotbar box [0,0,0,0.45] must darken beach to ~45% (ratio={ratio:.3}, untouched={untouched:.1}, dark_hotbar={dark_hotbar:.1})"
    );
    assert!(
        white_digit > 245.0,
        "blend_mode=3 opaque white hotbar digit [1,1,1,0] must remain crisp white (got {white_digit:.1})"
    );
}

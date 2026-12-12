//! GPU integration tests for the D3D12 interop Pass 6 composite and the `ARKVKSP2`
//! record/save/replay round-trip — split out of `live/mod.rs` tests.
use super::*;
use crate::snapshot::{SceneSnapshot, SceneSnapshotV2};

#[cfg(windows)]
#[test]
fn live_backend_d3d12_interop_pass6_composites_3d_and_slate_zero_leaks() {
    use ark_swapchain_interop::d3d12_export::win32::{
        create_shared_slate_overlay, create_shared_timeline_fence, D3d12HeadlessContext,
    };
    use ark_swapchain_interop::d3d12_export::{generate_slate_test_pattern_rgba8, D3d12SlateSurfaceDesc};
    use ark_swapchain_interop::vk_import::{live_vk_image_count, live_vk_semaphore_count};
    use ark_swapchain_interop::{live_win32_handle_count, InteropFormat};

    let Ok(d3d) = D3d12HeadlessContext::new_hardware(None) else {
        return; // Skip if no hardware D3D12 adapter.
    };
    let handles_before = live_win32_handle_count();
    let vk_imgs_before = live_vk_image_count();
    let vk_sems_before = live_vk_semaphore_count();

    let width = 256u32;
    let height = 256u32;
    let mut backend = LiveBackend::new_for_luid(width, height, d3d.adapter_luid)
        .expect("LUID-matched LiveBackend must open on the same GPU as D3D12");
    assert!(backend.supports_win32_interop());
    assert_eq!(backend.adapter_luid(), d3d.adapter_luid);

    // Bogus LUID must fail closed!
    let bogus = AdapterLuid::from_parts(0xDEAD_BEEF, 0x1337);
    assert!(LiveBackend::new_for_luid(width, height, bogus).is_err());

    let slate_desc = D3d12SlateSurfaceDesc::alpha_cleared_rgba8(width, height).unwrap();
    let slate_tex = create_shared_slate_overlay(&d3d.device, &slate_desc, 1, 0, Some(d3d.adapter_luid))
        .expect("export shared Slate overlay");
    let target_tex0 = create_shared_slate_overlay(&d3d.device, &slate_desc, 1, 0, Some(d3d.adapter_luid))
        .expect("export shared composite target 0");
    let target_tex1 = create_shared_slate_overlay(&d3d.device, &slate_desc, 1, 1, Some(d3d.adapter_luid))
        .expect("export shared composite target 1");
    let fence = create_shared_timeline_fence(&d3d.device, 0, Some(d3d.adapter_luid))
        .expect("export shared D3D12 timeline fence");

    backend
        .configure_swapchain_interop(&SwapchainInteropConfig {
            expected_luid: d3d.adapter_luid,
            resize_epoch: 1,
            width,
            height,
            slate_handle: slate_tex.export.handle.as_raw_u64(),
            slate_format: InteropFormat::R8G8B8A8Unorm,
            backbuffer_handles: vec![
                target_tex0.export.handle.as_raw_u64(),
                target_tex1.export.handle.as_raw_u64(),
            ],
            backbuffer_format: InteropFormat::R8G8B8A8Unorm,
            timeline_fence_handle: fence.export.handle.as_raw_u64(),
            timeline_initial_value: 0,
        })
        .expect("configure_swapchain_interop");

    // Upload a deterministic Slate HUD pattern (transparent top-left, gold badge at (4..20,4..20),
    // crisp white center crosshair) via D3D12 and signal fence = 1.
    let slate_pixels = generate_slate_test_pattern_rgba8(width, height, 7);
    d3d.upload_rgba8_and_signal(&slate_tex, &slate_pixels, &fence, 1)
        .expect("upload Slate via D3D12");

    // Upload a bright 3D triangle visible in top-left/center.
    let mesh_verts = [
        LiveVertex {
            pos: [-180.0, 200.0, -80.0],
            normal: [0.0, -1.0, 0.0],
            uv: [0.0, 0.0],
            tangent: [1.0, 0.0, 0.0, 1.0],
        },
        LiveVertex {
            pos: [180.0, 200.0, -80.0],
            normal: [0.0, -1.0, 0.0],
            uv: [1.0, 0.0],
            tangent: [1.0, 0.0, 0.0, 1.0],
        },
        LiveVertex {
            pos: [0.0, 200.0, 140.0],
            normal: [0.0, -1.0, 0.0],
            uv: [0.5, 1.0],
            tangent: [1.0, 0.0, 0.0, 1.0],
        },
    ];
    backend.upload_mesh(1, &mesh_verts, &[0, 1, 2]);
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
        water_level_rel_z: -200.0,
        water_enabled: false,
        time_seconds: 1.0,
        sun_direction: [0.4, -0.3, 0.85],
        sun_color: [1.0, 0.94, 0.82],
        sun_intensity: 3.2,
        instances: vec![LiveInstance {
            rows: ident,
            tint: [0.9, 0.4, 0.2, 0.0],
            material_params: [0.6, 0.0, 0.0, 0.0],
        }],
        skinned_instances: Vec::new(),
        bone_matrices: Vec::new(),
        lights: Vec::new(),
        draws: vec![LiveMeshDraw {
            mesh_key: 1,
            texture_key: 0,
            indices: 0..3,
            instances: 0..1,
            alpha_masked: false,
            two_sided: true,
            cast_shadow: true,
            near_shadow: true,
            shadow_only: false,
        }],
        skinned_draws: Vec::new(),
        landscape_draws: Vec::new(),
    };

    // Render Pass 1-4 + Pass 6 straight-alpha Slate composite into target_tex0 (wait=1, signal=2)!
    backend
        .render_to_interop_swapchain(&packet, 0, 1, 2, 0)
        .expect("render_to_interop_swapchain");

    // Read back target_tex0 on D3D12 AFTER GPU-waiting on shared fence >= 2!
    let composited = d3d
        .wait_and_readback_rgba8(&target_tex0, &fence, 2)
        .expect("D3D12 wait + readback");
    assert_eq!(composited.len(), (width * height * 4) as usize);

    // 1. Gold Slate badge at (10, 10) must be exact [245, 200, 72, 255] (±1 for filter/rounding)!
    let badge = &composited[((10 * width + 10) * 4) as usize..][..4];
    assert!(
        badge[0].abs_diff(245) <= 2 && badge[1].abs_diff(200) <= 2 && badge[2].abs_diff(72) <= 2 && badge[3] == 255,
        "expected gold Slate badge at (10,10), got {:?}",
        badge
    );

    // 2. White center crosshair at (128, 128) must be [255, 255, 255, 255]!
    let cross = &composited[((128 * width + 128) * 4) as usize..][..4];
    assert!(
        cross[0] >= 250 && cross[1] >= 250 && cross[2] >= 250 && cross[3] == 255,
        "expected crisp white Slate crosshair at center, got {:?}",
        cross
    );

    // 3. Top-left transparent Slate region (64, 32) must show our 3D sky (non-black blue sky, NOT [0,0,0,0])!
    let sky_px = &composited[((32 * width + 64) * 4) as usize..][..4];
    assert!(
        sky_px[2] > 60 && sky_px[3] == 255,
        "expected 3D sky visible through alpha=0 Slate region at (64,32), got {:?}",
        sky_px
    );

    // Teardown interop + drop D3D12 handles and prove ZERO handle/Vulkan leaks!
    backend.teardown_swapchain_interop();
    drop(backend);
    drop(slate_tex);
    drop(target_tex0);
    drop(target_tex1);
    drop(fence);
    assert_eq!(live_vk_image_count(), vk_imgs_before, "leaked VkImportedImage");
    assert_eq!(live_vk_semaphore_count(), vk_sems_before, "leaked VkImportedSemaphore");
    assert_eq!(live_win32_handle_count(), handles_before, "leaked Win32 NT handle");
}

#[test]
fn live_backend_arkvksp2_record_save_and_replay_preserves_bytes_and_pixels() {
    use ark_material_bridge::{
        translate_material, MaterialTableBuilder, RawUeMaterialSnapshot, TextureCompression, TexturePixelFormat,
        TextureSlot,
    };

    let Ok(mut src) = LiveBackend::new(128, 128) else {
        return; // Skip if no Vulkan adapter available.
    };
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
        camera_world_z: 180.0,
        water_level_rel_z: -60.0,
        water_enabled: true,
        time_seconds: 9.25,
        sun_direction: [0.5, -0.35, 0.79],
        sun_color: [1.0, 0.93, 0.82],
        sun_intensity: 4.5,
        instances: vec![
            LiveInstance {
                rows: ident,
                tint: [1.0, 1.0, 1.0, 0.33],
                material_params: [0.65, 0.0, 0.0, 0.0],
            },
            LiveInstance {
                rows: [[1.0, 0.0, 0.0, -500.0], [0.0, 1.0, 0.0, 150.0], [0.0, 0.0, 1.0, -120.0]],
                tint: [1.0, 1.0, 1.0, 0.0],
                material_params: [0.85, 0.0, 0.0, 0.0],
            },
        ],
        skinned_instances: Vec::new(),
        bone_matrices: Vec::new(),
        lights: Vec::new(),
        draws: vec![LiveMeshDraw {
            mesh_key: 100,
            texture_key: 5001,
            indices: 0..6,
            instances: 0..1,
            alpha_masked: false,
            two_sided: true,
            cast_shadow: true,
            near_shadow: true,
            shadow_only: false,
        }],
        skinned_draws: Vec::new(),
        landscape_draws: vec![LiveLandscapeDraw {
            mesh_key: (1u64 << 63) | 0x77,
            instances: 1..2,
        }],
    };

    let dir = std::env::temp_dir().join(format!("ark_vksp2_live_rt_{}", std::process::id()));
    let path = dir.join("scene_v2_live.bin");

    // Capture disabled by default -> save_snapshot fails with zero recording overhead.
    assert!(src.save_snapshot(&packet, &path).is_err());

    src.enable_snapshot_capture();
    let quad_verts = [
        LiveVertex {
            pos: [-90.0, 220.0, -30.0],
            normal: [0.0, -1.0, 0.0],
            uv: [0.0, 0.0],
            tangent: [1.0, 0.0, 0.0, 1.0],
        },
        LiveVertex {
            pos: [90.0, 220.0, -30.0],
            normal: [0.0, -1.0, 0.0],
            uv: [1.0, 0.0],
            tangent: [1.0, 0.0, 0.0, 1.0],
        },
        LiveVertex {
            pos: [90.0, 220.0, 140.0],
            normal: [0.0, -1.0, 0.0],
            uv: [1.0, 1.0],
            tangent: [1.0, 0.0, 0.0, 1.0],
        },
        LiveVertex {
            pos: [-90.0, 220.0, 140.0],
            normal: [0.0, -1.0, 0.0],
            uv: [0.0, 1.0],
            tangent: [1.0, 0.0, 0.0, 1.0],
        },
    ];
    src.upload_mesh(100, &quad_verts, &[0, 1, 2, 0, 2, 3]);
    const TILE_KEY: u64 = (1u64 << 63) | 0x77;
    let land_verts = [
        LiveVertex {
            pos: [0.0, 0.0, 0.0],
            normal: [0.0, 0.0, 1.0],
            uv: [0.0, 0.0],
            tangent: [1.0, 0.0, 0.0, 1.0],
        },
        LiveVertex {
            pos: [1000.0, 0.0, 0.0],
            normal: [0.0, 0.0, 1.0],
            uv: [10.0, 0.0],
            tangent: [1.0, 0.0, 0.0, 1.0],
        },
        LiveVertex {
            pos: [1000.0, 1000.0, 0.0],
            normal: [0.0, 0.0, 1.0],
            uv: [10.0, 10.0],
            tangent: [1.0, 0.0, 0.0, 1.0],
        },
        LiveVertex {
            pos: [0.0, 1000.0, 0.0],
            normal: [0.0, 0.0, 1.0],
            uv: [0.0, 10.0],
            tangent: [1.0, 0.0, 0.0, 1.0],
        },
    ];
    src.upload_mesh(TILE_KEY, &land_verts, &[0, 1, 2, 0, 2, 3]);

    let albedo_px = [175u8, 150, 120, 255].repeat(16);
    let normal_px = [235u8, 128, 180, 255].repeat(16);
    let orm_px = [180u8, 90, 200, 255].repeat(16);
    let emissive_px = [30u8, 180, 240, 255].repeat(16);
    assert!(src.upload_texture(
        200,
        LiveTextureUpload {
            width: 4,
            height: 4,
            format: LiveTextureFormat::Rgba8Srgb,
            bytes: &albedo_px
        }
    ));
    assert!(src.upload_texture(
        201,
        LiveTextureUpload {
            width: 4,
            height: 4,
            format: LiveTextureFormat::Rgba8Unorm,
            bytes: &normal_px
        }
    ));
    assert!(src.upload_texture(
        202,
        LiveTextureUpload {
            width: 4,
            height: 4,
            format: LiveTextureFormat::Rgba8Unorm,
            bytes: &orm_px
        }
    ));
    assert!(src.upload_texture(
        203,
        LiveTextureUpload {
            width: 4,
            height: 4,
            format: LiveTextureFormat::Rgba8Srgb,
            bytes: &emissive_px
        }
    ));

    let mut table = MaterialTableBuilder::new();
    let _ = table.insert(0, UniversalMaterialGpu::default());
    let mat_snap = RawUeMaterialSnapshot::new("MI_RoundTrip_Rock")
        .with_scalar("EmissiveIntensity", 1.75)
        .with_vector("EmissiveColor", [0.3, 0.85, 1.0, 1.0])
        .with_texture(TextureSlot::new(
            "BaseColor",
            "T_D",
            200,
            TexturePixelFormat::Rgba8,
            Some(true),
            4,
            4,
        ))
        .with_texture(
            TextureSlot::new("Normal", "T_N", 201, TexturePixelFormat::Bc5, Some(false), 4, 4)
                .with_compression(TextureCompression::Normalmap),
        )
        .with_texture(
            TextureSlot::new("ORM", "T_ORM", 202, TexturePixelFormat::Rgba8, Some(false), 4, 4)
                .with_compression(TextureCompression::Masks),
        )
        .with_texture(TextureSlot::new(
            "Emissive",
            "T_E",
            203,
            TexturePixelFormat::Rgba8,
            Some(true),
            4,
            4,
        ));
    let tr = translate_material(&mat_snap);
    let slot = table.insert(5001, tr.gpu);
    let table_hash = table.table_hash();
    src.upload_universal_materials(table.as_slice(), table_hash);
    let binding = LiveMaterialBinding {
        material_slot: slot.0,
        feature_flags: tr.feature_flags.bits(),
        albedo_tex_key: 200,
        normal_tex_key: 201,
        orm_tex_key: 202,
        emissive_tex_key: 203,
    };
    src.register_material_binding(5001, binding);

    let splat = [180u8, 40, 25, 10].repeat(16);
    assert!(src.upload_landscape_weightmap(TILE_KEY, 4, 4, &splat));

    let custom_params = LiveFrameParams {
        sun_intensity: 7.25,
        sun_color_rgb: [1.0, 0.91, 0.78],
        sky_intensity: 1.45,
        sky_zenith_rgb: [0.11, 0.39, 0.66],
        sky_horizon_rgb: [0.82, 0.87, 0.77],
        lower_hemisphere_rgb: [0.42, 0.31, 0.19],
        fog_density: 0.025,
        fog_height_falloff: 0.22,
        fog_inscattering_rgb: [0.64, 0.76, 0.81],
        fog_start_distance: 4100.0,
        cloud_bottom_km: 1.35,
        cloud_height_km: 3.40,
        exposure_ev100: 0.25,
        bloom_intensity: 0.19,
        ao_intensity: 0.92,
    };
    src.set_frame_params(custom_params);

    let live_img = src.render(&packet).expect("live render before save");
    src.save_snapshot(&packet, &path).expect("save ARKVKSP2");

    // Verify file magic is ARKVKSP2 and backward-compatible with v1 loader.
    let raw_bytes = std::fs::read(&path).expect("read saved snapshot bytes");
    assert_eq!(&raw_bytes[..8], b"ARKVKSP2");
    let base_only = SceneSnapshot::load_from_file(&path).expect("v1 loader reads v2");
    assert_eq!(base_only.width, 128);

    // Verify full v2 load preserves all sections byte-exact.
    let loaded = SceneSnapshotV2::load_from_file(&path).expect("load ARKVKSP2");
    assert_eq!(loaded.version, 2);
    assert_eq!(loaded.material_table_hash, table_hash);
    assert_eq!(loaded.universal_materials, table.as_slice());
    assert_eq!(loaded.material_bindings.len(), 1);
    assert_eq!(loaded.material_bindings[0].key, 5001);
    assert_eq!(loaded.material_bindings[0].binding, binding);
    assert_eq!(loaded.landscape_weightmaps.len(), 1);
    assert_eq!(loaded.landscape_weightmaps[0].tile_mesh_key, TILE_KEY);
    assert_eq!(loaded.landscape_weightmaps[0].splat_weights, splat);
    assert_eq!(loaded.frame_params, Some(custom_params));

    // Replay into a fresh LiveBackend and prove pixel-exact reproduction!
    let mut dst = LiveBackend::new(loaded.base.width, loaded.base.height).expect("dst backend");
    for m in &loaded.base.meshes {
        dst.upload_mesh(m.key, &m.vertices, &m.indices);
    }
    for t in &loaded.base.textures {
        assert!(dst.upload_texture(
            t.key,
            LiveTextureUpload {
                width: t.width,
                height: t.height,
                format: t.format,
                bytes: &t.bytes,
            }
        ));
    }
    dst.upload_universal_materials(&loaded.universal_materials, loaded.material_table_hash);
    for mb in &loaded.material_bindings {
        dst.register_material_binding(mb.key, mb.binding);
    }
    for lw in &loaded.landscape_weightmaps {
        assert!(dst.upload_landscape_weightmap(lw.tile_mesh_key, lw.width, lw.height, &lw.splat_weights));
    }
    if let Some(fp) = loaded.frame_params {
        dst.set_frame_params(fp);
    }
    assert_eq!(dst.material_table_hash(), table_hash);
    assert_eq!(dst.frame_params(), custom_params);
    let replay_img = dst.render(&loaded.base.packet).expect("replay render");
    assert_eq!(
        replay_img.rgba, live_img.rgba,
        "ARKVKSP2 replay must reproduce live render pixels identically"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

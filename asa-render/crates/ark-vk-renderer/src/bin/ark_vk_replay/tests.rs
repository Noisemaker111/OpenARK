use super::*;
use ark_vk_renderer::live::{
    mat4_inverse, LiveFramePacket, LiveFrameParams, LiveInstance, LiveLandscapeDraw, LiveMaterialBinding, LiveMeshDraw,
    LiveTextureFormat, LiveTextureUpload, LiveVertex, UniversalMaterialGpu,
};

#[test]
fn replay_apply_snapshot_v2_roundtrip_preserves_bytes_and_state() {
    let Ok(mut src) = LiveBackend::new(64, 64) else {
        return; // Skip if no Vulkan adapter available.
    };
    src.enable_snapshot_capture();

    let mesh_verts = [
        LiveVertex {
            pos: [-40.0, 180.0, -20.0],
            normal: [0.0, -1.0, 0.0],
            uv: [0.0, 0.0],
            tangent: [1.0, 0.0, 0.0, 1.0],
        },
        LiveVertex {
            pos: [40.0, 180.0, -20.0],
            normal: [0.0, -1.0, 0.0],
            uv: [1.0, 0.0],
            tangent: [1.0, 0.0, 0.0, 1.0],
        },
        LiveVertex {
            pos: [0.0, 180.0, 60.0],
            normal: [0.0, -1.0, 0.0],
            uv: [0.5, 1.0],
            tangent: [1.0, 0.0, 0.0, 1.0],
        },
    ];
    src.upload_mesh(11, &mesh_verts, &[0, 1, 2]);
    const TILE_KEY: u64 = (1u64 << 63) | 0x99;
    let tile_verts = [
        LiveVertex {
            pos: [0.0, 0.0, 0.0],
            normal: [0.0, 0.0, 1.0],
            uv: [0.0, 0.0],
            tangent: [1.0, 0.0, 0.0, 1.0],
        },
        LiveVertex {
            pos: [500.0, 0.0, 0.0],
            normal: [0.0, 0.0, 1.0],
            uv: [5.0, 0.0],
            tangent: [1.0, 0.0, 0.0, 1.0],
        },
        LiveVertex {
            pos: [500.0, 500.0, 0.0],
            normal: [0.0, 0.0, 1.0],
            uv: [5.0, 5.0],
            tangent: [1.0, 0.0, 0.0, 1.0],
        },
        LiveVertex {
            pos: [0.0, 500.0, 0.0],
            normal: [0.0, 0.0, 1.0],
            uv: [0.0, 5.0],
            tangent: [1.0, 0.0, 0.0, 1.0],
        },
    ];
    src.upload_mesh(TILE_KEY, &tile_verts, &[0, 1, 2, 0, 2, 3]);

    let albedo = [190u8, 160, 120, 255].repeat(4);
    let normal = [200u8, 128, 220, 255].repeat(4);
    let orm = [210u8, 140, 20, 255].repeat(4);
    let emissive = [10u8, 220, 255, 255].repeat(4);
    assert!(src.upload_texture(
        300,
        LiveTextureUpload {
            width: 2,
            height: 2,
            format: LiveTextureFormat::Rgba8Srgb,
            bytes: &albedo
        }
    ));
    assert!(src.upload_texture(
        301,
        LiveTextureUpload {
            width: 2,
            height: 2,
            format: LiveTextureFormat::Rgba8Unorm,
            bytes: &normal
        }
    ));
    assert!(src.upload_texture(
        302,
        LiveTextureUpload {
            width: 2,
            height: 2,
            format: LiveTextureFormat::Rgba8Unorm,
            bytes: &orm
        }
    ));
    assert!(src.upload_texture(
        303,
        LiveTextureUpload {
            width: 2,
            height: 2,
            format: LiveTextureFormat::Rgba8Srgb,
            bytes: &emissive
        }
    ));

    let mut custom_mat = UniversalMaterialGpu::default();
    custom_mat.flags_and_swizzle[0] = 0b1111;
    custom_mat.base_color_alpha_clip = [0.85, 0.75, 0.65, 0.33];
    custom_mat.pbr_scalars = [0.55, 0.1, 0.9, 1.0];
    custom_mat.emissive_color_intensity = [0.2, 0.8, 1.0, 2.0];
    let mats = vec![UniversalMaterialGpu::default(), custom_mat];
    let table_hash = 0x1122_3344_5566_7788u64;
    src.upload_universal_materials(&mats, table_hash);

    let binding = LiveMaterialBinding {
        material_slot: 1,
        feature_flags: 0b1111,
        albedo_tex_key: 300,
        normal_tex_key: 301,
        orm_tex_key: 302,
        emissive_tex_key: 303,
    };
    src.register_material_binding(4001, binding);

    let splat = [220u8, 20, 10, 5].repeat(16);
    assert!(src.upload_landscape_weightmap(TILE_KEY, 4, 4, &splat));

    let fp = LiveFrameParams {
        sun_intensity: 6.25,
        sun_color_rgb: [1.0, 0.90, 0.76],
        sky_intensity: 1.5,
        sky_zenith_rgb: [0.14, 0.42, 0.65],
        sky_horizon_rgb: [0.83, 0.86, 0.78],
        lower_hemisphere_rgb: [0.40, 0.30, 0.18],
        fog_density: 0.019,
        fog_height_falloff: 0.21,
        fog_inscattering_rgb: [0.63, 0.75, 0.80],
        fog_start_distance: 3600.0,
        cloud_bottom_km: 1.30,
        cloud_height_km: 3.20,
        exposure_ev100: 0.125,
        bloom_intensity: 0.16,
        ao_intensity: 0.95,
    };
    src.set_frame_params(fp);

    let vp = [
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
        camera_world_z: 120.0,
        water_level_rel_z: -50.0,
        water_enabled: true,
        time_seconds: 5.5,
        sun_direction: [0.4, -0.3, 0.86],
        sun_color: [1.0, 0.92, 0.84],
        sun_intensity: 4.0,
        instances: vec![
            LiveInstance {
                rows: ident,
                tint: [1.0, 1.0, 1.0, 0.33],
                material_params: [0.6, 0.0, 0.0, 0.0],
            },
            LiveInstance {
                rows: [[1.0, 0.0, 0.0, -250.0], [0.0, 1.0, 0.0, 120.0], [0.0, 0.0, 1.0, -90.0]],
                tint: [1.0, 1.0, 1.0, 0.0],
                material_params: [0.85, 0.0, 0.0, 0.0],
            },
        ],
        skinned_instances: Vec::new(),
        bone_matrices: Vec::new(),
        lights: Vec::new(),
        draws: vec![LiveMeshDraw {
            mesh_key: 11,
            texture_key: 4001,
            indices: 0..3,
            instances: 0..1,
            alpha_masked: false,
            two_sided: true,
            cast_shadow: true,
            near_shadow: true,
            shadow_only: false,
        }],
        skinned_draws: Vec::new(),
        landscape_draws: vec![LiveLandscapeDraw {
            mesh_key: TILE_KEY,
            instances: 1..2,
        }],
    };

    let expected_img = src.render(&packet).expect("src render");

    let dir = std::env::temp_dir().join(format!("ark_replay_v2_rt_{}", std::process::id()));
    let path1 = dir.join("snap1.bin");
    let path2 = dir.join("snap2.bin");
    src.save_snapshot(&packet, &path1).expect("save snap1");

    let loaded = SceneSnapshotV2::load_from_file(&path1).expect("load snap1");
    assert_eq!(loaded.version, 2);
    assert_eq!(loaded.universal_materials, mats);
    assert_eq!(loaded.material_table_hash, table_hash);
    assert_eq!(loaded.material_bindings.len(), 1);
    assert_eq!(loaded.material_bindings[0].binding, binding);
    assert_eq!(loaded.landscape_weightmaps.len(), 1);
    assert_eq!(loaded.landscape_weightmaps[0].splat_weights, splat);
    assert_eq!(loaded.frame_params, Some(fp));

    let mut dst = LiveBackend::new(loaded.base.width, loaded.base.height).expect("dst backend");
    dst.enable_snapshot_capture();
    apply_snapshot_v2(&mut dst, &loaded);
    assert_eq!(dst.material_table_hash(), table_hash);
    assert!(dst.has_material_binding(4001));
    assert!(dst.has_landscape_weightmap(TILE_KEY));
    assert_eq!(dst.frame_params(), fp);

    // Re-save from replayed backend -> byte-exact match with original file!
    dst.save_snapshot(&loaded.base.packet, &path2).expect("save snap2");
    assert_eq!(
        std::fs::read(&path1).unwrap(),
        std::fs::read(&path2).unwrap(),
        "replay -> re-save ARKVKSP2 file must be byte-exact"
    );

    let replayed_img = dst.render(&loaded.base.packet).expect("dst render");
    assert_eq!(replayed_img.rgba, expected_img.rgba);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn pass_gpu_snapshot_formats_finite_line_and_valid_json_field() {
    // pass_gpu_ms order: [shadow, opaque_total, sky_clouds, water, z_prepass, post].
    let snap = PassGpuSnapshot::from_parts([1.234, 5.678, 0.5, 0.25, 2.0, 0.126], 2.0, 3.678, 42, true, 7);
    for v in [
        snap.shadow_ms,
        snap.opaque_total_ms,
        snap.sky_clouds_ms,
        snap.water_ms,
        snap.z_prepass_ms,
        snap.post_ms,
        snap.opaque_shade_ms,
    ] {
        assert!(v.is_finite() && v >= 0.0, "pass ms must be finite/non-negative: {v}");
    }
    assert_eq!(
        snap.format_line(),
        "passes_ms: shadow=1.23 z_prepass=2.00 opaque_shade=3.68 sky_clouds=0.50 water=0.25 post=0.13 | state_saved=42 far_shadow_skips=7"
    );

    let field = snap.to_json_field();
    assert!(field.starts_with("\"pass_gpu_ms\":{"), "{field}");
    assert!(field.ends_with('}'), "{field}");
    for needle in [
        "\"shadow_ms\":1.23",
        "\"z_prepass_ms\":2.00",
        "\"opaque_shade_ms\":3.68",
        "\"opaque_total_ms\":5.68",
        "\"sky_clouds_ms\":0.50",
        "\"water_ms\":0.25",
        "\"post_ms\":0.13",
        "\"state_changes_saved\":42",
        "\"far_shadow_skips\":7",
        "\"far_shadow_skipped\":true",
    ] {
        assert!(field.contains(needle), "missing {needle} in {field}");
    }
    assert!(!field.contains("NaN") && !field.contains("inf"), "{field}");

    // Injection into a parity-style JSON object keeps existing fields intact.
    let json = inject_pass_gpu_ms("{\"gpu_ms\":1.234,\"regions\":[]}", &snap);
    assert!(json.starts_with("{\"gpu_ms\":1.234,\"regions\":[]"), "{json}");
    assert!(json.contains(",\"pass_gpu_ms\":{"), "{json}");
    assert!(json.ends_with("}}"), "{json}");
    assert_eq!(json.matches('{').count(), json.matches('}').count(), "{json}");

    // Injection preserves the summary JSON's trailing newline.
    let summary = inject_pass_gpu_ms("{\"width\":64}\n", &snap);
    assert!(
        summary.ends_with("}\n") && summary.contains("\"pass_gpu_ms\":"),
        "{summary}"
    );

    // Non-finite / negative inputs sanitize to finite zeros (valid JSON).
    let bad = PassGpuSnapshot::from_parts(
        [f32::NAN, f32::INFINITY, -1.0, f32::NEG_INFINITY, f32::NAN, -0.5],
        f32::NAN,
        f32::INFINITY,
        0,
        false,
        0,
    );
    assert_eq!(bad.shadow_ms, 0.0);
    assert_eq!(bad.opaque_total_ms, 0.0);
    assert_eq!(bad.sky_clouds_ms, 0.0);
    assert_eq!(bad.water_ms, 0.0);
    assert_eq!(bad.z_prepass_ms, 0.0);
    assert_eq!(bad.post_ms, 0.0);
    assert_eq!(bad.opaque_shade_ms, 0.0);
    let bad_json = bad.to_json_field();
    assert!(!bad_json.contains("NaN") && !bad_json.contains("inf"), "{bad_json}");
    assert!(!bad.format_line().contains("NaN"), "{}", bad.format_line());
}

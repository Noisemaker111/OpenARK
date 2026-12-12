use super::*;

#[test]
fn live_parity_audit_roundtrip_and_lint_diagnostics() {
    use ark_material_bridge::OrmChannelSwizzle;
    use ark_render_lint::rules::lint_audit;
    use ark_ue_bridge::host_abi::{
        SCENE_LIGHTING_HAS_HEIGHT_FOG, SCENE_LIGHTING_HAS_POST_PROCESS, SCENE_LIGHTING_HAS_SKY_ATMOSPHERE,
        SCENE_LIGHTING_HAS_SKY_LIGHT, SCENE_LIGHTING_HAS_SUN, SCENE_LIGHTING_HAS_VOLUMETRIC_CLOUD,
        SCENE_LIGHTING_HAS_WATER_LEVEL,
    };
    use ark_ue_bridge::live_mesh::material_vt::OrmChannelLayout;
    use ark_ue_bridge::SliceMemory;

    let mut state = LiveState::new(
        1920,
        1080,
        false,
        HostTelemetry {
            frame_index: 42,
            ..Default::default()
        },
    );
    state.scene_lighting = LiveSceneLightingPod {
        present_flags: SCENE_LIGHTING_HAS_SUN
            | SCENE_LIGHTING_HAS_SKY_LIGHT
            | SCENE_LIGHTING_HAS_SKY_ATMOSPHERE
            | SCENE_LIGHTING_HAS_VOLUMETRIC_CLOUD
            | SCENE_LIGHTING_HAS_HEIGHT_FOG
            | SCENE_LIGHTING_HAS_POST_PROCESS
            | SCENE_LIGHTING_HAS_WATER_LEVEL,
        sun_dir: [0.412, -0.585, 0.699],
        sun_intensity: 11.4,
        sun_color: [1.0, 0.94, 0.84],
        sky_intensity: 1.35,
        sky_color: [0.68, 0.82, 1.0],
        fog_density: 0.018,
        fog_height_falloff: 0.22,
        fog_color: [0.55, 0.72, 0.90],
        cloud_bottom_km: 1.6,
        cloud_height_km: 4.5,
        exposure_ev100: 0.45,
        water_level_z: -14455.2,
        ..Default::default()
    };
    state.last_vulkan_lighting = LightingState {
        sun_dir: [0.577, -0.577, 0.577],
        sun_intensity: 4.2,
        sun_color: [1.0, 1.0, 1.0],
        sky_intensity: 0.60,
        fog_density: 0.000_003_2,
        fog_height_falloff: 0.08,
        cloud_bottom_km: 1.2,
        cloud_height_km: 3.0,
        exposure_ev100: 0.11,
        water_level_z: -14420.0,
    };
    state.interop_configured = true;
    state.interop_slate_format = Some(InteropFormat::R10G10B10A2Unorm);
    state.landscape_audit_meta.insert(
        0x5000,
        LandscapeTileAuditMeta {
            tile_key: "LandscapeTile_X-4_Y8".to_string(),
            weightmap_source: WeightmapSource::SyntheticSlopeFallback,
            layer_names: vec!["BeachSand".to_string(), "CliffRock".to_string()],
            missing_layer_textures: vec![],
            ue_grass_varieties: 6,
            ue_foliage_instances: 1200,
        },
    );
    state.last_clutter_tile_stats.insert(0x5000, (0, 1200));
    state.materials.insert(
        0x7000,
        CachedMaterialInfo {
            blend_mode: BlendModeKind::Opaque,
            two_sided: false,
            opacity_mask_clip: 0.333,
            base_color: Some([0.8, 0.7, 0.6, 1.0]),
            albedo_texture_ptr: 0x8000,
            has_gpu_texture: true,
            skip_material: false,
            is_foliage: false,
            is_obelisk: false,
            shading_model: ShadingModelKind::DefaultLit,
            normal_texture_ptr: 0x8001,
            normal_vt_layer: None,
            orm_texture_ptr: 0x8002,
            orm_vt_layer: None,
            orm_layout: OrmChannelLayout::Orm,
            emissive_texture_ptr: 0,
            subsurface_texture_ptr: 0,
            has_normal_texture: false,
            has_orm_texture: false,
            has_emissive_texture: false,
            albedo_dims: [128, 128],
            albedo_is_vt: true,
            color_tint: None,
            foliage_tint: None,
            subsurface_color: None,
            emissive_color: None,
            roughness: 0.84,
            metallic: 0.0,
            ao: 1.0,
            subsurface: 0.0,
            emissive_intensity: 0.0,
            normal_strength: 1.0,
            universal_slot: 1,
            universal_flags: 0,
            orm_swizzle: OrmChannelSwizzle::default(),
            gpu_material_bind_key: 0x7000,
        },
    );

    let empty_mem = SliceMemory::new(0, &[]);
    let audit = state.build_parity_audit_with_reader(&empty_mem);
    let json = serde_json::to_string_pretty(&audit).expect("serialize RenderParityAudit");
    let parsed = RenderParityAudit::from_json_str(&json).expect("parse RenderParityAudit");
    assert_eq!(parsed.schema_version, AUDIT_SCHEMA_VERSION);
    assert_eq!(parsed.frame_index, 42);
    assert_eq!(parsed.landscape.len(), 1);
    assert_eq!(parsed.materials.len(), 1);
    assert!(parsed.textures.len() >= 3);

    let lint = lint_audit(&parsed);
    let codes: Vec<&str> = lint.diagnostics.iter().map(|d| d.code.as_str()).collect();
    assert!(
        codes.contains(&"E002"),
        "expected E002 for missing normal/ORM: {codes:?}"
    );
    assert!(
        codes.contains(&"E004"),
        "expected E004 for synthetic weightmap: {codes:?}"
    );
    assert!(codes.contains(&"E005"), "expected E005 for 0/1200 clutter: {codes:?}");
    assert!(
        codes.contains(&"E006"),
        "expected E006 for UE5 vs Vulkan lighting drift: {codes:?}"
    );
    assert!(
        codes.contains(&"E007"),
        "expected E007 for R10G10B10A2 Slate fallback: {codes:?}"
    );

    // Verify write_parity_audit writes valid JSON on disk and parses cleanly.
    let tmp = std::env::temp_dir().join("ark_live_parity_audit_unit_test.json");
    state.write_parity_audit(&tmp).expect("write_parity_audit");
    let on_disk = RenderParityAudit::from_file(&tmp).expect("from_file");
    assert_eq!(on_disk.frame_index, 42);
    let _ = std::fs::remove_file(&tmp);
}

#[test]
fn parity_audit_water_truth_uses_resolved_ocean_level() {
    // Stage 3.1 regression: pod water = -5000.0 (AWaterZone reference) while the
    // resolved ocean surface is -14460.2. UE truth must report the resolved
    // ocean level (the value bound on GPU), not the zone reference.
    use ark_ue_bridge::host_abi::SCENE_LIGHTING_HAS_WATER_LEVEL;
    use ark_ue_bridge::SliceMemory;

    let mut state = LiveState::new(128, 128, false, HostTelemetry::default());
    state.scene_lighting = LiveSceneLightingPod {
        present_flags: SCENE_LIGHTING_HAS_WATER_LEVEL,
        water_level_z: -5_000.0,
        ..Default::default()
    };
    state.static_index.water_plane_z = Some(-14_460.2);
    state.last_vulkan_lighting.water_level_z = -14_460.2;

    let audit = state.build_parity_audit_with_reader(&SliceMemory::new(0, &[]));
    let sl = &audit.scene_lighting;
    assert!(
        (sl.ue_truth.water_level_z - (-14_460.2)).abs() < 0.1,
        "UE truth water_level_z must be resolved ocean -14460.2, got {}",
        sl.ue_truth.water_level_z
    );
    assert!(
        (sl.ue_truth.water_level_z - sl.vulkan_uniforms.water_level_z).abs() <= 5.0,
        "water_level_z drift must be <= 5.0 cm (ue={} vk={})",
        sl.ue_truth.water_level_z,
        sl.vulkan_uniforms.water_level_z
    );
}

#[test]
fn live_scene_lighting_pod_updates_frame_params_and_clears_e006_drift() {
    use ark_render_lint::rules::lint_audit;
    use ark_ue_bridge::host_abi::{
        LiveCutoverAuditPod, CUTOVER_SLATE_MODE_BACKBUFFER_FALLBACK, CUTOVER_SLATE_MODE_DEDICATED_RGBA8,
        HOST_ABI_VERSION,
    };
    use ark_ue_bridge::SliceMemory;
    use ark_vk_renderer::live::build_live_frame_uniform;

    let mut state = LiveState::new(
        1920,
        1080,
        false,
        HostTelemetry {
            frame_index: 99,
            ..Default::default()
        },
    );
    let pod = LiveSceneLightingPod {
        present_flags: SCENE_LIGHTING_HAS_SUN
            | SCENE_LIGHTING_HAS_SKY_LIGHT
            | SCENE_LIGHTING_HAS_SKY_ATMOSPHERE
            | SCENE_LIGHTING_HAS_VOLUMETRIC_CLOUD
            | SCENE_LIGHTING_HAS_HEIGHT_FOG
            | SCENE_LIGHTING_HAS_POST_PROCESS
            | SCENE_LIGHTING_HAS_WATER_LEVEL,
        sun_dir: [0.412, -0.585, 0.699],
        sun_intensity: 11.4,
        sun_color: [1.0, 0.94, 0.84],
        sky_intensity: 1.35,
        sky_color: [0.22, 0.52, 0.78],
        sky_lower_hemisphere_color: [0.42, 0.31, 0.19],
        sky_luminance_factor: [1.0, 1.0, 1.0],
        fog_density: 0.018,
        fog_height_falloff: 0.22,
        fog_start_distance: 4200.0,
        fog_color: [0.64, 0.76, 0.84],
        cloud_bottom_km: 1.6,
        cloud_height_km: 4.5,
        exposure_ev100: 0.45,
        bloom_intensity: 0.18,
        water_level_z: -14455.2,
        ..Default::default()
    };

    state.apply_scene_lighting(pod);

    // 1. Verify LiveFrameParams fields updated accurately from LiveSceneLightingPod.
    let fp = state.active_frame_params();
    assert!((fp.sun_intensity - 11.4).abs() < 1e-4);
    assert_eq!(fp.sun_color_rgb, [1.0, 0.94, 0.84]);
    assert!((fp.sky_intensity - 1.35).abs() < 1e-4);
    assert_eq!(fp.sky_zenith_rgb, [0.22, 0.52, 0.78]);
    assert_eq!(fp.sky_horizon_rgb, [0.64, 0.76, 0.84]);
    assert_eq!(fp.lower_hemisphere_rgb, [0.42, 0.31, 0.19]);
    assert!((fp.fog_density - 0.018).abs() < 1e-6);
    assert!((fp.fog_height_falloff - 0.22).abs() < 1e-5);
    assert_eq!(fp.fog_inscattering_rgb, [0.64, 0.76, 0.84]);
    assert!((fp.fog_start_distance - 4200.0).abs() < 1e-3);
    assert!((fp.cloud_bottom_km - 1.6).abs() < 1e-4);
    assert!((fp.cloud_height_km - 4.5).abs() < 1e-4);
    assert!((fp.exposure_ev100 - 0.45).abs() < 1e-4);
    assert!((fp.bloom_intensity - 0.18).abs() < 1e-4);
    assert!((fp.ao_intensity - LiveFrameParams::DEFAULT_AO_INTENSITY).abs() < 1e-4);
    assert!(state.has_water_level);
    assert!((state.water_level_z - (-14455.2)).abs() < 0.05);

    // 2. Verify LiveFrameUniform resolves identically with zero NaN/Inf.
    let resolved = fp.resolve(pod.sun_color, pod.sun_intensity);
    let ident: Mat4 = [
        [1.0, 0.0, 0.0, 0.0],
        [0.0, 1.0, 0.0, 0.0],
        [0.0, 0.0, 1.0, 0.0],
        [0.0, 0.0, 0.0, 1.0],
    ];
    let pkt = LiveFramePacket {
        view_projection: ident,
        inv_view_projection: ident,
        camera_world_z: -14000.0,
        water_level_rel_z: -455.2,
        water_enabled: true,
        time_seconds: 12.0,
        sun_direction: pod.sun_dir,
        sun_color: pod.sun_color,
        sun_intensity: pod.sun_intensity,
        instances: Vec::new(),
        skinned_instances: Vec::new(),
        bone_matrices: Vec::new(),
        lights: Vec::new(),
        draws: Vec::new(),
        skinned_draws: Vec::new(),
        landscape_draws: Vec::new(),
    };
    let uniform = build_live_frame_uniform(&pkt, &resolved, pod.sun_dir, ident, ident, 1920, 1080, 3, true);
    assert!((uniform.sun_dir_intensity[3] - 11.4).abs() < 1e-4);
    assert!((uniform.sky_horizon_fog[3] - 0.018).abs() < 1e-6);
    assert!((uniform.sky_lower_hemi_intensity[3] - 1.35).abs() < 1e-4);
    assert!((uniform.fog_inscatter_falloff[3] - 0.22).abs() < 1e-5);
    assert!((uniform.fog_start_cloud_bounds[0] - 4200.0).abs() < 1e-2);
    assert!((uniform.fog_start_cloud_bounds[1] - 1600.0).abs() < 1e-2);
    assert!((uniform.fog_start_cloud_bounds[2] - 6100.0).abs() < 1e-2);
    assert!((uniform.post_params[0] - 0.45).abs() < 1e-4);
    assert!((uniform.post_params[1] - 0.18).abs() < 1e-4);

    // 3. Push live cutover telemetry (DedicatedRgba8Redirect) and verify 0 E006 & 0 E007 errors!
    state.set_cutover_audit(LiveCutoverAuditPod {
        abi_version: HOST_ABI_VERSION,
        slate_rt_mode: CUTOVER_SLATE_MODE_DEDICATED_RGBA8,
        slate_dxgi_format: ark_swapchain_interop::dxgi_format::R8G8B8A8_UNORM,
        redirect_hits: 48,
        interop_errors: 0,
        ..Default::default()
    });
    let empty_mem = SliceMemory::new(0, &[]);
    let audit = state.build_parity_audit_with_reader(&empty_mem);
    let lint = lint_audit(&audit);
    let e006_count = lint.diagnostics.iter().filter(|d| d.code == "E006").count();
    let w005_count = lint.diagnostics.iter().filter(|d| d.code == "W005").count();
    let e007_count = lint.diagnostics.iter().filter(|d| d.code == "E007").count();
    assert_eq!(
        e006_count, 0,
        "expected 0 E006 lighting/atmosphere/cloud/fog drift errors, got: {:?}",
        lint.diagnostics
    );
    assert_eq!(w005_count, 0, "expected 0 W005 minor lighting drift warnings");
    assert_eq!(e007_count, 0, "expected 0 E007 errors with live DedicatedRgba8Redirect");
    assert_eq!(audit.cutover.slate_draws_redirected, 48);

    // 4. Verify client fallback reason propagates verbatim into E007.
    let mut fb = LiveCutoverAuditPod {
        abi_version: HOST_ABI_VERSION,
        slate_rt_mode: CUTOVER_SLATE_MODE_BACKBUFFER_FALLBACK,
        slate_dxgi_format: ark_swapchain_interop::dxgi_format::R10G10B10A2_UNORM,
        redirect_hits: 0,
        interop_errors: 1,
        ..Default::default()
    };
    fb.set_fallback_reason(Some("0 redirect hits across 4 active Slate frames"));
    state.set_cutover_audit(fb);
    let audit_fb = state.build_parity_audit_with_reader(&empty_mem);
    assert_eq!(
        audit_fb.cutover.fallback_reason.as_deref(),
        Some("0 redirect hits across 4 active Slate frames")
    );
    assert_eq!(audit_fb.cutover.interop_errors, 1);
    let lint_fb = lint_audit(&audit_fb);
    assert!(lint_fb.diagnostics.iter().any(|d| d.code == "E007"));
}

#[test]
fn universal_pbr_wgsl_reports_directx_minus_y_normal_convention() {
    assert_eq!(
        detect_wgsl_normal_y_convention(UNIVERSAL_PBR_WGSL),
        NormalYConvention::DirectXMinusY,
        "universal_pbr.wgsl implements UE5 DirectX -Y tangent-space normal decoding (E008)"
    );
    assert_eq!(
        detect_wgsl_normal_y_convention("fn shade() -> vec3<f32> { return vec3<f32>(0.0, 0.0, 1.0); }"),
        NormalYConvention::OpenGLPlusY
    );
}

#[test]
fn unset_zero_cloud_bottom_preserves_vulkan_default_without_e006_drift() {
    use ark_render_lint::rules::lint_audit;
    use ark_ue_bridge::SliceMemory;

    let mut state = LiveState::new(1920, 1080, false, HostTelemetry::default());
    let pod = LiveSceneLightingPod {
        present_flags: SCENE_LIGHTING_HAS_SUN
            | SCENE_LIGHTING_HAS_SKY_LIGHT
            | SCENE_LIGHTING_HAS_VOLUMETRIC_CLOUD
            | SCENE_LIGHTING_HAS_HEIGHT_FOG
            | SCENE_LIGHTING_HAS_POST_PROCESS
            | SCENE_LIGHTING_HAS_WATER_LEVEL,
        sun_dir: [0.6, 0.2, 0.7745967],
        sun_intensity: 8.0,
        sun_color: [1.0, 1.0, 1.0],
        sky_intensity: 0.65,
        sky_color: [0.4, 0.6, 1.0],
        cloud_bottom_km: 0.0, // unset in UE5 -> Vulkan preserves 1.2 km default
        cloud_height_km: 2.7,
        fog_density: 0.025,
        fog_height_falloff: 0.2,
        exposure_ev100: 0.55,
        water_level_z: -14455.2,
        ..Default::default()
    };
    state.apply_scene_lighting(pod);
    let empty_mem = SliceMemory::new(0, &[]);
    let audit = state.build_parity_audit_with_reader(&empty_mem);
    assert!((audit.scene_lighting.vulkan_uniforms.cloud_bottom_km - 1.2).abs() < 1e-4);
    assert!((audit.scene_lighting.ue_truth.cloud_bottom_km - 1.2).abs() < 1e-4);
    assert!((audit.scene_lighting.ue_truth.fog_density - 0.025).abs() < 1e-5);
    assert!((audit.scene_lighting.vulkan_uniforms.fog_density - 0.025).abs() < 1e-5);
    let lint = lint_audit(&audit);
    let e006: Vec<_> = lint.diagnostics.iter().filter(|d| d.code == "E006").collect();
    assert!(e006.is_empty(), "expected 0 E006 diagnostics, got: {e006:?}");
    assert_eq!(
        audit.shader_invariants.normal_y_convention,
        NormalYConvention::DirectXMinusY
    );
}

#[test]
fn render_interop_audit_cadence_dedups_repeated_f10_and_saves_arkvksp2_snapshot() {
    // 1. Simulate 240 RHIThread interop presents while GameThread stays at frame_index = 10,
    //    followed by frames 11..180: f10 must emit ONCE (not 240x), then f60, f120, f180 once each!
    let mut flushed = Vec::new();
    let mut has_flushed = false;
    let mut last_flushed = 0u64;
    for f in [1u64, 2, 3, 3, 10]
        .into_iter()
        .chain(std::iter::repeat(10u64).take(240))
        .chain(11u64..=180)
    {
        if should_flush_parity_audit(f, has_flushed, last_flushed) {
            flushed.push(f);
            has_flushed = true;
            last_flushed = f;
        }
    }
    assert_eq!(
        flushed,
        vec![1, 3, 10, 60, 120, 180],
        "parity audit cadence must fire once per milestone frame without f10 spam"
    );

    // 2. Snapshot trigger activates on frame_index >= 3 OR interop_frames_rendered >= 3, once only.
    assert!(!should_save_scene_snapshot(false, 2, 2));
    assert!(should_save_scene_snapshot(false, 3, 0));
    assert!(should_save_scene_snapshot(false, 1, 3));
    assert!(!should_save_scene_snapshot(true, 10, 10));

    // 3. Neutral white USkyLightComponent::LightColor ([1,1,1]) must preserve Rayleigh blue zenith!
    let white_sky_pod = LiveSceneLightingPod {
        present_flags: SCENE_LIGHTING_HAS_SKY_LIGHT | SCENE_LIGHTING_HAS_SKY_ATMOSPHERE,
        sky_intensity: 0.626,
        sky_color: [1.0, 1.0, 1.0],
        sky_luminance_factor: [1.0, 1.0, 1.0],
        ..Default::default()
    };
    let fp = live_frame_params_from_scene_lighting(&white_sky_pod);
    assert_eq!(
        fp.sky_zenith_rgb,
        LiveFrameParams::DEFAULT_SKY_ZENITH_RGB,
        "neutral white USkyLightComponent::LightColor must not wash blue sky zenith into white"
    );

    // 4. resolve_water_plane_z selects lowest ocean plane (-14455.2) even if one source has -5000.0.
    let mut state = LiveState::new(128, 128, false, HostTelemetry::default());
    state.scene_lighting = LiveSceneLightingPod {
        present_flags: SCENE_LIGHTING_HAS_WATER_LEVEL,
        water_level_z: -5000.0,
        ..Default::default()
    };
    state.static_index.water_plane_z = Some(-14455.2);
    assert_eq!(state.resolve_water_plane_z(), Some(-14455.2));

    // 5. Real ARKVKSP2 snapshot save via LiveState::maybe_save_scene_snapshot_at (works on Lavapipe!).
    let Ok(mut backend) = LiveBackend::new(64, 64) else {
        return;
    };
    backend.enable_snapshot_capture();
    backend.upload_mesh(
        77,
        &[
            LiveVertex {
                pos: [-10.0, 100.0, -10.0],
                normal: [0.0, -1.0, 0.0],
                uv: [0.0, 0.0],
                tangent: [1.0, 0.0, 0.0, 1.0],
            },
            LiveVertex {
                pos: [10.0, 100.0, -10.0],
                normal: [0.0, -1.0, 0.0],
                uv: [1.0, 0.0],
                tangent: [1.0, 0.0, 0.0, 1.0],
            },
            LiveVertex {
                pos: [0.0, 100.0, 10.0],
                normal: [0.0, -1.0, 0.0],
                uv: [0.5, 1.0],
                tangent: [1.0, 0.0, 0.0, 1.0],
            },
        ],
        &[0, 1, 2],
    );
    state.backend = Some(backend);
    state.telemetry.frame_index = 1;
    state.interop_frames_rendered = 3;
    let ident: Mat4 = [
        [1.0, 0.0, 0.0, 0.0],
        [0.0, 1.0, 0.0, 0.0],
        [0.0, 0.0, 1.0, 0.0],
        [0.0, 0.0, 0.0, 1.0],
    ];
    let pkt = LiveFramePacket {
        view_projection: ident,
        inv_view_projection: ident,
        camera_world_z: -14293.6,
        water_level_rel_z: -161.6,
        water_enabled: true,
        time_seconds: 5.0,
        sun_direction: [0.77, 0.20, 0.60],
        sun_color: [1.0, 1.0, 1.0],
        sun_intensity: 8.0,
        instances: vec![LiveInstance {
            rows: [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0]],
            tint: [1.0, 1.0, 1.0, 0.0],
            material_params: [0.7, 0.0, 0.0, 0.0],
        }],
        skinned_instances: Vec::new(),
        bone_matrices: Vec::new(),
        lights: Vec::new(),
        draws: vec![LiveMeshDraw {
            mesh_key: 77,
            texture_key: 0,
            indices: 0..3,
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
    let tmp = std::env::temp_dir().join(format!("ark_interop_dump_test_{}.bin", std::process::id()));
    let _ = std::fs::remove_file(&tmp);
    assert!(state.maybe_save_scene_snapshot_at(&pkt, &tmp).expect("save ARKVKSP2"));
    assert!(!state
        .maybe_save_scene_snapshot_at(&pkt, &tmp)
        .expect("dedup second save"));
    let bytes = std::fs::read(&tmp).expect("read saved ARKVKSP2");
    assert_eq!(&bytes[..8], b"ARKVKSP2", "cutover snapshot must emit ARKVKSP2 magic");
    let _ = std::fs::remove_file(&tmp);
}

/// Stage V3.1 integration (lives here to keep `cull_static.rs` under the hygiene
/// line cap): camera looks +X; palms BEHIND at -10 m and -70 m are outside the
/// camera frustum but inside the sun frustum. The 10 m caster must land in
/// `shadow_only_near`, the 70 m in far.
#[test]
fn behind_camera_palm_at_10m_uses_near_shadow_only_and_70m_far() {
    use super::cull_static::{cull_static_scene, StaticIndexEntry, StaticSceneIndex};
    use ark_simd::aligned::AlignedBuf;
    use ark_simd::frustum::AabbSoa;
    use ark_vk_renderer::live::build_sun_ortho_zup;
    use ark_vk_renderer::math::Mat4;

    let distances_cm = [-1_000.0f32, -7_000.0];
    let n = distances_cm.len();
    let mut aabbs = AabbSoa::zeroed(n);
    let mut rad_sq = AlignedBuf::zeroed(n);
    let mut pool = FlatBucketPool::default();
    let mk = |pool: &mut FlatBucketPool, near_shadow: bool, shadow_only: bool, mesh_key: u64| {
        pool.intern(DrawBucketKey {
            alpha_masked: false,
            cast_shadow: true,
            near_shadow,
            shadow_only,
            mesh_key,
            section_first_index: 0,
            section_index_count: 12,
            texture_key: 0,
            two_sided: false,
        })
    };
    let near_idx = mk(&mut pool, true, true, 0x4000);
    let far_idx = mk(&mut pool, false, true, 0x4001);
    let vis_idx = mk(&mut pool, true, false, 0x4002);
    let bref = |bucket_idx| PrecomputedBucketRef {
        bucket_idx,
        tint: [1.0; 4],
        mat_params: [0.0; 4],
    };
    let mut entries = Vec::with_capacity(n);
    for (i, &x) in distances_cm.iter().enumerate() {
        aabbs.cx[i] = x;
        aabbs.ex[i] = 300.0;
        aabbs.ey[i] = 300.0;
        aabbs.ez[i] = 700.0;
        rad_sq[i] = 900.0 * 900.0;
        entries.push(StaticIndexEntry {
            source_idx: i,
            local_center: [0.0; 3],
            local_extent: [300.0; 3],
            rel_rows: [[1.0, 0.0, 0.0, x], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0]],
            is_underwater_prop: false,
            is_hlod: false,
            is_giant_dome: false,
            has_mid_lod: false,
            near_tri_count: 0,
            close_shadow_buckets: vec![bref(vis_idx)],
            near_shadow_buckets: vec![bref(vis_idx)],
            near_noshadow_buckets: vec![bref(vis_idx)],
            mid_shadow_buckets: Vec::new(),
            mid_noshadow_buckets: Vec::new(),
            far_shadow_buckets: Vec::new(),
            far_noshadow_buckets: vec![bref(vis_idx)],
            shadow_only_near_buckets: vec![bref(near_idx)],
            shadow_only_mid_buckets: Vec::new(),
            shadow_only_far_buckets: vec![bref(far_idx)],
        });
    }
    let static_index = StaticSceneIndex {
        source_keys: Vec::new(),
        table_origin: [0.0; 3],
        aabbs,
        rad_sq,
        entries,
        water_plane_z: None,
        visible_input_count: n as u32,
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
    let mut cmask = Vec::new();
    let mut smask = Vec::new();
    let (drawn, behind, _) = cull_static_scene(
        &static_index,
        cam,
        &cam_frustum,
        &sun_frustum,
        None,
        &mut cmask,
        &mut smask,
        &mut pool,
    );
    assert_eq!(drawn, 0, "both palms sit behind the camera frustum");
    assert_eq!(behind, 2, "both palms are sun-frustum shadow-only casters");
    let near_xs: Vec<f32> = pool.vecs[near_idx as usize].iter().map(|i| i.rows[0][3]).collect();
    let far_xs: Vec<f32> = pool.vecs[far_idx as usize].iter().map(|i| i.rows[0][3]).collect();
    assert_eq!(near_xs, vec![-1_000.0], "10 m behind-camera palm -> shadow_only_near");
    assert_eq!(far_xs, vec![-7_000.0], "70 m behind-camera palm -> shadow_only_far");
}

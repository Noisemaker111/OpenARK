use super::*;

fn channel_stats(data: &[u8], stride: usize, ch: usize) -> (u8, u8, f64, f64) {
    let mut min_v = u8::MAX;
    let mut max_v = u8::MIN;
    let mut sum = 0.0f64;
    let mut sum2 = 0.0f64;
    let mut count = 0usize;
    for px in data.chunks_exact(stride) {
        let v = px[ch];
        if v < min_v {
            min_v = v;
        }
        if v > max_v {
            max_v = v;
        }
        let vf = f64::from(v) / 255.0;
        sum += vf;
        sum2 += vf * vf;
        count += 1;
    }
    let mean = sum / count as f64;
    let var = (sum2 / count as f64 - mean * mean).max(0.0);
    (min_v, max_v, mean, var.sqrt())
}

fn verify_3d_tileable(data: &[u8], dim: usize, stride: usize, ch: usize, label: &str) {
    let at = |x: usize, y: usize, z: usize| -> f64 { f64::from(data[((z * dim + y) * dim + x) * stride + ch]) / 255.0 };
    let mut seam_x = 0.0;
    let mut interior_x = 0.0;
    let mut seam_y = 0.0;
    let mut interior_y = 0.0;
    let mut seam_z = 0.0;
    let mut interior_z = 0.0;
    let pairs = (dim * dim) as f64;
    for a in 0..dim {
        for b in 0..dim {
            seam_x += (at(0, a, b) - at(dim - 1, a, b)).abs();
            interior_x += (at(dim / 2, a, b) - at(dim / 2 - 1, a, b)).abs();
            seam_y += (at(a, 0, b) - at(a, dim - 1, b)).abs();
            interior_y += (at(a, dim / 2, b) - at(a, dim / 2 - 1, b)).abs();
            seam_z += (at(a, b, 0) - at(a, b, dim - 1)).abs();
            interior_z += (at(a, b, dim / 2) - at(a, b, dim / 2 - 1)).abs();
        }
    }
    let sx = seam_x / pairs;
    let ix = interior_x / pairs;
    let sy = seam_y / pairs;
    let iy = interior_y / pairs;
    let sz = seam_z / pairs;
    let iz = interior_z / pairs;
    assert!(
        sx < ix * 1.45 + 0.015,
        "{label} ch={ch} X seam discontinuity: seam={sx:.4} vs interior={ix:.4}"
    );
    assert!(
        sy < iy * 1.45 + 0.015,
        "{label} ch={ch} Y seam discontinuity: seam={sy:.4} vs interior={iy:.4}"
    );
    assert!(
        sz < iz * 1.45 + 0.015,
        "{label} ch={ch} Z seam discontinuity: seam={sz:.4} vs interior={iz:.4}"
    );
}

fn verify_2d_tileable(data: &[u8], dim: usize, stride: usize, ch: usize, label: &str) {
    let at = |x: usize, y: usize| -> f64 { f64::from(data[(y * dim + x) * stride + ch]) / 255.0 };
    let mut seam_x = 0.0;
    let mut int_x = 0.0;
    let mut seam_y = 0.0;
    let mut int_y = 0.0;
    for i in 0..dim {
        seam_x += (at(0, i) - at(dim - 1, i)).abs();
        int_x += (at(dim / 2, i) - at(dim / 2 - 1, i)).abs();
        seam_y += (at(i, 0) - at(i, dim - 1)).abs();
        int_y += (at(i, dim / 2) - at(i, dim / 2 - 1)).abs();
    }
    let d = dim as f64;
    assert!(
        seam_x / d < (int_x / d) * 1.6 + 0.02,
        "{label} ch={ch} X seam discontinuity: {:.4} vs {:.4}",
        seam_x / d,
        int_x / d
    );
    assert!(
        seam_y / d < (int_y / d) * 1.6 + 0.02,
        "{label} ch={ch} Y seam discontinuity: {:.4} vs {:.4}",
        seam_y / d,
        int_y / d
    );
}

#[test]
fn uniform_struct_layout_matches_wgsl_std140() {
    assert_eq!(std::mem::size_of::<VolumetricCloudUniforms>(), 192);
    assert_eq!(std::mem::align_of::<VolumetricCloudUniforms>(), 4);
    let ident = [
        [1.0, 0.0, 0.0, 0.0],
        [0.0, 1.0, 0.0, 0.0],
        [0.0, 0.0, 1.0, 0.0],
        [0.0, 0.0, 0.0, 1.0],
    ];
    let u = VolumetricCloudUniforms::island_daylight(
        ident,
        [100.0, -50.0, 12.0],
        [0.45, -0.35, 0.82],
        [1.0, 0.94, 0.84],
        3.2,
        10.0,
        7,
        2560,
        1440,
    );
    assert_eq!(u.camera_pos_planet_radius[3], 6_371_000.0);
    assert!(u.sky_horizon_top_m[3] > u.sky_zenith_bottom_m[3]);
    let bytes = bytemuck::bytes_of(&u);
    assert_eq!(bytes.len(), 192);
}

#[test]
fn cloud_luts_are_strictly_linear_and_uniforms_wire_live_ue5_params() {
    for (label, fmt) in cloud_lut_texture_formats() {
        assert!(
            !fmt.is_srgb(),
            "E008 violation: cloud LUT `{label}` must be linear, got {fmt:?}"
        );
    }

    let ident = [
        [1.0, 0.0, 0.0, 0.0],
        [0.0, 1.0, 0.0, 0.0],
        [0.0, 0.0, 1.0, 0.0],
        [0.0, 0.0, 0.0, 1.0],
    ];
    let params = super::super::LiveFrameParams {
        sun_intensity: 9.5,
        sun_color_rgb: [1.0, 0.88, 0.72],
        sky_intensity: 1.4,
        sky_zenith_rgb: [0.10, 0.30, 0.58],
        sky_horizon_rgb: [0.92, 0.78, 0.66],
        fog_density: 0.024,
        cloud_bottom_km: 1.60,
        cloud_height_km: 4.50,
        ..Default::default()
    }
    .resolve([1.0, 1.0, 1.0], 3.0);

    let u = VolumetricCloudUniforms::from_resolved_params(
        ident,
        [0.0, 0.0, 15.0],
        [0.3, -0.4, 0.85],
        &params,
        5.0,
        3,
        1920,
        1080,
    );
    assert!((u.sky_zenith_bottom_m[3] - 1600.0).abs() < 1e-3);
    assert!((u.sky_horizon_top_m[3] - 6100.0).abs() < 1e-3);
    assert_eq!(
        [
            u.sky_zenith_bottom_m[0],
            u.sky_zenith_bottom_m[1],
            u.sky_zenith_bottom_m[2]
        ],
        [0.10, 0.30, 0.58]
    );
    assert_eq!(
        [u.sky_horizon_top_m[0], u.sky_horizon_top_m[1], u.sky_horizon_top_m[2]],
        [0.92, 0.78, 0.66]
    );
    assert!((u.sun_dir_intensity[3] - 9.5).abs() < 1e-4);

    // NaN/Inf inputs produce zero non-finite floats across all 48 uniform scalars.
    let bad_inv = [[f32::NAN; 4]; 4];
    let u_clean = VolumetricCloudUniforms::from_resolved_params(
        bad_inv,
        [f32::NAN, f32::INFINITY, f32::NEG_INFINITY],
        [f32::NAN, 0.0, 0.0],
        &params,
        f32::INFINITY,
        0,
        0,
        0,
    );
    let floats: &[f32] = bytemuck::cast_slice(bytemuck::bytes_of(&u_clean));
    assert_eq!(floats.len(), 48);
    assert!(floats.iter().all(|v| v.is_finite()));
}

#[test]
fn base_shape_64_cubed_tileable_non_degenerate_and_deterministic() {
    let v1 = generate_base_shape_volume_rgba8(BASE_SHAPE_DIM);
    let v2 = generate_base_shape_volume_rgba8(BASE_SHAPE_DIM);
    assert_eq!(v1.len(), 64 * 64 * 64 * 4);
    assert_eq!(fnv1a_64(&v1), fnv1a_64(&v2), "base shape LUT must be deterministic");

    for ch in 0..4 {
        let (min_v, max_v, mean, std_dev) = channel_stats(&v1, 4, ch);
        assert!(
            max_v - min_v >= 120,
            "base shape ch={ch} collapsed range [{min_v}, {max_v}]"
        );
        assert!(
            mean > 0.15 && mean < 0.85,
            "base shape ch={ch} degenerate mean {mean:.3}"
        );
        assert!(std_dev > 0.07, "base shape ch={ch} low variance stddev={std_dev:.4}");
        verify_3d_tileable(&v1, 64, 4, ch, "base_shape_64");
    }
}

#[test]
fn detail_erosion_32_cubed_rgb8_tileable_and_expandable() {
    let d1 = generate_detail_erosion_volume_rgb8(DETAIL_EROSION_DIM);
    let d2 = generate_detail_erosion_volume_rgb8(DETAIL_EROSION_DIM);
    assert_eq!(d1.len(), 32 * 32 * 32 * 3);
    assert_eq!(fnv1a_64(&d1), fnv1a_64(&d2));

    for ch in 0..3 {
        let (min_v, max_v, mean, std_dev) = channel_stats(&d1, 3, ch);
        assert!(
            max_v - min_v >= 140,
            "detail ch={ch} collapsed range [{min_v}, {max_v}]"
        );
        assert!(mean > 0.15 && mean < 0.80, "detail ch={ch} mean={mean:.3}");
        assert!(std_dev > 0.08, "detail ch={ch} stddev={std_dev:.4}");
        verify_3d_tileable(&d1, 32, 3, ch, "detail_erosion_32");
    }

    let rgba = expand_rgb8_to_rgba8(&d1);
    assert_eq!(rgba.len(), 32 * 32 * 32 * 4);
    assert!(rgba.chunks_exact(4).all(|px| px[3] == 255));
}

#[test]
fn weather_map_256_tileable_and_rich_coverage_distribution() {
    let w1 = generate_weather_map_rgba8(WEATHER_MAP_DIM);
    let w2 = generate_weather_map_rgba8(WEATHER_MAP_DIM);
    assert_eq!(w1.len(), 256 * 256 * 4);
    assert_eq!(fnv1a_64(&w1), fnv1a_64(&w2));

    for ch in 0..4 {
        let (min_v, max_v, mean, std_dev) = channel_stats(&w1, 4, ch);
        assert!(
            max_v - min_v >= 90,
            "weather ch={ch} collapsed range [{min_v}, {max_v}]"
        );
        assert!(std_dev > 0.05, "weather ch={ch} low variance stddev={std_dev:.4}");
        assert!(mean > 0.05 && mean < 0.90, "weather ch={ch} mean={mean:.3}");
        verify_2d_tileable(&w1, 256, 4, ch, "weather_256");
    }
}

#[test]
fn blue_noise_64_has_uniform_histogram_and_blue_spectrum() {
    let bn1 = generate_blue_noise_lut_r8(BLUE_NOISE_DIM);
    let bn2 = generate_blue_noise_lut_r8(BLUE_NOISE_DIM);
    assert_eq!(bn1.len(), 64 * 64);
    assert_eq!(fnv1a_64(&bn1), fnv1a_64(&bn2));

    let (min_v, max_v, mean, std_dev) = channel_stats(&bn1, 1, 0);
    assert_eq!(min_v, 0);
    assert_eq!(max_v, 255);
    assert!((mean - 0.5).abs() < 0.02, "blue noise mean={mean:.4}");
    assert!(
        (std_dev - (1.0 / 12.0_f64.sqrt())).abs() < 0.02,
        "blue noise stddev={std_dev:.4} should match uniform ~0.2887"
    );

    // Verify genuine blue-noise property: local 4x4 block averages must have MUCH lower
    // variance than uncorrelated white noise (1/16 of pixel variance = ~0.0052).
    let mut block_means = Vec::with_capacity(256);
    for by in 0..16 {
        for bx in 0..16 {
            let mut acc = 0.0;
            for dy in 0..4 {
                for dx in 0..4 {
                    let v = bn1[(by * 4 + dy) * 64 + (bx * 4 + dx)];
                    acc += f64::from(v) / 255.0;
                }
            }
            block_means.push(acc / 16.0);
        }
    }
    let bmean = block_means.iter().sum::<f64>() / block_means.len() as f64;
    let bvar = block_means.iter().map(|x| (x - bmean) * (x - bmean)).sum::<f64>() / block_means.len() as f64;
    let white_expected_var = (1.0 / 12.0) / 16.0;
    assert!(
        bvar < white_expected_var * 0.35,
        "blue noise low-freq 4x4 block variance {bvar:.6} should be << white noise {white_expected_var:.6}"
    );
}

#[test]
fn volumetric_clouds_wgsl_parses_and_validates_cleanly_with_naga() {
    let module = wgpu::naga::front::wgsl::parse_str(VOLUMETRIC_CLOUDS_WGSL).unwrap_or_else(|e| {
        panic!(
            "volumetric_clouds.wgsl parse failed:\n{}",
            e.emit_to_string(VOLUMETRIC_CLOUDS_WGSL)
        )
    });

    let mut validator = wgpu::naga::valid::Validator::new(
        wgpu::naga::valid::ValidationFlags::all(),
        wgpu::naga::valid::Capabilities::all(),
    );
    let info = validator
        .validate(&module)
        .unwrap_or_else(|e| panic!("volumetric_clouds.wgsl naga validation failed:\n{e:#?}"));

    // Verify both render entry points exist and validate cleanly.
    let entry_names: Vec<&str> = module.entry_points.iter().map(|e| e.name.as_str()).collect();
    assert!(
        entry_names.contains(&"vs_volumetric_clouds"),
        "missing vs_volumetric_clouds entry point: {entry_names:?}"
    );
    assert!(
        entry_names.contains(&"fs_volumetric_clouds"),
        "missing fs_volumetric_clouds entry point: {entry_names:?}"
    );
    assert_eq!(module.entry_points.len(), 2);
    // Zero uniform-control-flow requirements (all sampling uses textureSampleLevel / textureLoad).
    assert!(info.get_entry_point(0).uniformity.requirements.is_empty());
    assert!(info.get_entry_point(1).uniformity.requirements.is_empty());

    // Verify reusable Pass 2 ground-shadow helper is present in the validated module.
    let fn_names: Vec<&str> = module.functions.iter().filter_map(|(_, f)| f.name.as_deref()).collect();
    assert!(
        fn_names.contains(&"sample_cloud_shadow_transmittance"),
        "missing sample_cloud_shadow_transmittance helper: {fn_names:?}"
    );

    // Verify Uniform struct size in naga matches Rust #[repr(C)] size (192 bytes).
    let uniform_ty = module
        .types
        .iter()
        .find(|(_, ty)| ty.name.as_deref() == Some("VolumetricCloudUniforms"))
        .expect("VolumetricCloudUniforms struct in WGSL");
    if let wgpu::naga::TypeInner::Struct { span, .. } = uniform_ty.1.inner {
        assert_eq!(
            span as usize,
            std::mem::size_of::<VolumetricCloudUniforms>(),
            "WGSL VolumetricCloudUniforms span must match Rust #[repr(C)] size"
        );
    } else {
        panic!("VolumetricCloudUniforms is not a struct");
    }
}

#[test]
fn cloud_sun_scaling_is_physically_bounded_no_raw_435x_blowout() {
    // The pre-3H.1 shader multiplied raw UE5 sun_intensity by 4.35
    // (8.0 -> 34.8 HDR), clipping 92.7% of cloud-tile pixels to solid white.
    assert!(
        !VOLUMETRIC_CLOUDS_WGSL.contains("* 4.35"),
        "volumetric_clouds.wgsl must not reintroduce the raw 4.35x sun blowout"
    );
    assert!(
        VOLUMETRIC_CLOUDS_WGSL.contains("effective_cloud_sun_intensity"),
        "volumetric_clouds.wgsl must soft-cap sun intensity like live.wgsl"
    );
    assert!(
        VOLUMETRIC_CLOUDS_WGSL.contains("eff_sun * 2.35"),
        "volumetric_clouds.wgsl direct sun must use the calibrated 2.35 scale"
    );
    assert!(
        VOLUMETRIC_CLOUDS_WGSL.contains("clamp(cloud.cloud_params.w, 0.0, 0.90)"),
        "volumetric_clouds.wgsl must clamp ambient bounce defensively"
    );

    // Soft-cap mirror: physical daylight 8.0-11.4 lands ~4.74-4.81, asymptote ~4.91.
    let at_8 = effective_cloud_sun_intensity(8.0);
    let at_114 = effective_cloud_sun_intensity(11.4);
    assert!((at_8 - 4.740_741).abs() < 1e-4, "eff(8.0) = {at_8}");
    assert!((at_114 - 4.809_629).abs() < 1e-4, "eff(11.4) = {at_114}");
    assert!(
        effective_cloud_sun_intensity(1_000.0) < 4.91,
        "eff must asymptote below 4.91"
    );
    assert_eq!(effective_cloud_sun_intensity(-3.0), 0.0);
    assert_eq!(effective_cloud_sun_intensity(3.2), 3.2);

    // Direct radiance scale stays bounded (~11.1 HDR pre-HG vs old 34.8-50 raw blowout),
    // keeping HG-scattered typical cumulus luminance (~0.14 phase * 1.15 powder) in ~1.5-2.0 HDR!
    for raw in [8.0_f32, 11.4] {
        let sun_col = effective_cloud_sun_intensity(raw) * CLOUD_SUN_DIRECT_SCALE;
        assert!(
            sun_col > 10.5 && sun_col < 12.0,
            "bounded sun_col for raw {raw} = {sun_col}, expected ~11.1 (never raw*4.35)"
        );
        let typical_direct = sun_col * 0.14 * 1.15;
        let knee = typical_direct / (1.0 + typical_direct * 0.14);
        assert!(
            knee > 1.2 && knee < 2.0,
            "post-knee typical direct for raw {raw} = {knee}"
        );
    }

    // Host bounce defaults are bounded: island daylight fixed at 0.72, and the
    // resolved-params path clamps any sky_intensity to <= 0.85 (was up to 3.0).
    let ident = [
        [1.0, 0.0, 0.0, 0.0],
        [0.0, 1.0, 0.0, 0.0],
        [0.0, 0.0, 1.0, 0.0],
        [0.0, 0.0, 0.0, 1.0],
    ];
    let daylight = VolumetricCloudUniforms::island_daylight(
        ident,
        [0.0, 0.0, 15.0],
        [0.45, -0.35, 0.82],
        [1.0, 0.94, 0.84],
        8.0,
        5.0,
        3,
        1920,
        1080,
    );
    assert_eq!(daylight.cloud_params[3], 0.72);
    assert!(daylight.cloud_params[3] <= 0.85);

    let params = super::super::LiveFrameParams {
        sun_intensity: 11.4,
        sky_intensity: 10.0,
        ..Default::default()
    }
    .resolve([1.0, 1.0, 1.0], 3.0);
    let u = VolumetricCloudUniforms::from_resolved_params(
        ident,
        [0.0, 0.0, 15.0],
        [0.3, -0.4, 0.85],
        &params,
        5.0,
        3,
        1920,
        1080,
    );
    assert!(
        u.cloud_params[3] <= 0.85,
        "resolved ambient bounce must stay <= 0.85, got {}",
        u.cloud_params[3]
    );
}

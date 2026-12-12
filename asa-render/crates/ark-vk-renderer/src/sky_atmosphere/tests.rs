use super::*;

fn approx(a: f32, b: f32, tol: f32) -> bool {
    (a - b).abs() <= tol
}

#[test]
fn transmittance_uv_roundtrip() {
    let p = SkyAtmosphereParams::default();
    for &(mu, r) in &[(1.0, 6360.0), (0.5, 6400.0), (0.0, 6420.0), (-0.05, 6420.0)] {
        let (u, v) = transmittance_params_to_uv(&p, mu, r);
        let (mu2, r2) = transmittance_uv_to_params(&p, u, v);
        assert!(approx(mu2, mu, 1e-4), "mu {mu} -> {mu2}");
        assert!(approx(r2, r, 0.05), "r {r} -> {r2}");
    }
}

#[test]
fn densities_at_surface_and_ozone_peak() {
    let p = SkyAtmosphereParams::default();
    assert!(approx(rayleigh_density(&p, 0.0), 1.0, 1e-6));
    assert!(approx(mie_density(&p, 0.0), 1.0, 1e-6));
    assert!(approx(ozone_density(&p, 25.0), 1.0, 1e-6));
    assert!(approx(ozone_density(&p, 0.0), 0.0, 1e-6));
    assert!(approx(ozone_density(&p, 40.0), 0.0, 1e-6));
    assert!(rayleigh_density(&p, 8.0) < rayleigh_density(&p, 0.0) * 0.5);
}

#[test]
fn transmittance_zenith_ordering_and_range() {
    let p = SkyAtmosphereParams::default();
    let zenith = transmittance_at(&p, p.bottom_radius_km, 1.0);
    // Standard Hillaire zenith-from-ground: B most attenuated, then G, then R.
    assert!(zenith[0] > zenith[1] && zenith[1] > zenith[2], "{zenith:?}");
    assert!(approx(zenith[2], 0.762, 0.03), "B zenith {zenith:?}");
    assert!(approx(zenith[0], 0.940, 0.03), "R zenith {zenith:?}");
    let top = transmittance_at(&p, p.top_radius_km, 1.0);
    assert!(top.iter().all(|&v| v > 0.99), "{top:?}");
    let horizon = transmittance_at(&p, p.bottom_radius_km, horizon_mu(&p, p.bottom_radius_km));
    assert!(horizon[2] < zenith[2] * 0.2, "horizon {horizon:?} vs zenith {zenith:?}");
}

#[test]
fn transmittance_lut_shape_and_monotonicity() {
    let p = SkyAtmosphereParams::default();
    let lut = generate_transmittance_lut(&p);
    assert_eq!((lut.width, lut.height), (TRANSMITTANCE_WIDTH, TRANSMITTANCE_HEIGHT));
    for row in lut.data.chunks(lut.width) {
        for px in row {
            assert!(px.iter().all(|&v| (0.0..=1.0).contains(&v)), "{px:?}");
        }
    }
    // Ground row: transmittance decreases from zenith (left) to horizon (right).
    let y = 0;
    assert!(lut.at(0, y)[2] > lut.at(128, y)[2] && lut.at(128, y)[2] > lut.at(255, y)[2]);
    // Zenith column increases with altitude.
    assert!(lut.at(0, 63)[2] > lut.at(0, 0)[2]);
}

#[test]
fn multi_scattering_night_zero_and_growth() {
    let p = SkyAtmosphereParams::default();
    let night = multi_scattering_at(&p, p.bottom_radius_km, -0.5);
    assert_eq!(night, [0.0; 3]);
    let low = multi_scattering_at(&p, p.bottom_radius_km, 0.2);
    let high = multi_scattering_at(&p, p.bottom_radius_km, 1.0);
    assert!(high[0] > low[0] && low[0] > 0.0, "{low:?} {high:?}");
    assert!(high.iter().all(|&v| v > 0.02 && v < 1.0), "{high:?}");
    let lut = generate_multi_scattering_lut(&p);
    assert_eq!(lut.at(0, 16), [0.0; 3]);
    assert!(lut.at(31, 0)[0] > lut.at(16, 0)[0]);
}

#[test]
fn sky_view_zenith_uniform_and_ground_dimmer() {
    let p = SkyAtmosphereParams::default();
    let ms = generate_multi_scattering_lut(&p);
    let lut = generate_sky_view_lut(&p, &ms);
    assert_eq!((lut.width, lut.height), (SKY_VIEW_WIDTH, SKY_VIEW_HEIGHT));
    // Zenith row: azimuth has almost no effect near the pole.
    let row0: Vec<[f32; 3]> = (0..lut.width).map(|x| lut.at(x, 0)).collect();
    let spread = (0..3).map(|c| row0.iter().map(|px| px[c]).fold(f32::MIN, f32::max) - row0.iter().map(|px| px[c]).fold(f32::MAX, f32::min)).fold(0f32, f32::max);
    assert!(spread < 0.05, "zenith spread {spread}");
    // Ground (last row) is dimmer than the sky horizon row.
    let sky_mean: f32 = (0..lut.width).map(|x| lut.at(x, 51)[0]).sum::<f32>() / lut.width as f32;
    let ground_mean: f32 = (0..lut.width).map(|x| lut.at(x, 103)[0]).sum::<f32>() / lut.width as f32;
    assert!(ground_mean < sky_mean, "{ground_mean} vs {sky_mean}");
    assert!(lut.data.iter().all(|px| px.iter().all(|&v| v.is_finite() && v >= 0.0)));
}

#[test]
fn sky_sh_up_faces_sky_down_faces_ground() {
    let p = SkyAtmosphereParams::default();
    let ms = generate_multi_scattering_lut(&p);
    let lut = generate_sky_view_lut(&p, &ms);
    let coeffs = sky_sh_from_lut(&lut);
    assert!(coeffs[0][0] > 0.0 && coeffs[0][1] > 0.0 && coeffs[0][2] > 0.0);
    let up = eval_sky_sh_irradiance(&coeffs, [0.0, 0.0, 1.0]);
    let down = eval_sky_sh_irradiance(&coeffs, [0.0, 0.0, -1.0]);
    assert!(up[0] > down[0] && up[1] > down[1], "up {up:?} down {down:?}");
    let raw = eval_sky_sh(&coeffs, [0.0, 0.0, 1.0]);
    assert!(raw.iter().all(|&v| v.is_finite()));
}

#[test]
fn gpu_transmittance_matches_cpu() {
    let p = SkyAtmosphereParams::default();
    let cpu = generate_transmittance_lut(&p);
    match wgsl::generate_transmittance_gpu(&p) {
        Ok(gpu) => {
            let mut max_err = 0f32;
            for (a, b) in cpu.data.iter().zip(&gpu.data) {
                for c in 0..3 {
                    max_err = max_err.max((a[c] - b[c]).abs());
                }
            }
            assert!(max_err < 1e-3, "GPU/CPU transmittance max_abs_err {max_err}");
        }
        Err(e) => eprintln!("SKIP gpu parity (no Vulkan adapter): {e}"),
    }
}

#[test]
fn gpu_multi_scattering_matches_cpu() {
    let p = SkyAtmosphereParams::default();
    let cpu = generate_multi_scattering_lut(&p);
    match wgsl::generate_multi_scattering_gpu(&p) {
        Ok(gpu) => {
            let mut max_err = 0f32;
            for (a, b) in cpu.data.iter().zip(&gpu.data) {
                for c in 0..3 {
                    max_err = max_err.max((a[c] - b[c]).abs());
                }
            }
            assert!(max_err < 1e-3, "GPU/CPU multi-scattering max_abs_err {max_err}");
        }
        Err(e) => eprintln!("SKIP gpu parity (no Vulkan adapter): {e}"),
    }
}

#[test]
fn captured_luts_compare_loosely() {
    let dir = std::env::var("OPENARK_AOV_REF").unwrap_or_else(|_| r"C:\Users\Jk101\.cache\openark\aov-ref".to_string());
    let p = SkyAtmosphereParams::default();
    let cases = [
        ("transmittance_lut", generate_transmittance_lut(&p), 0.25f32, 0.9f32),
        ("multi_scattering_lut", generate_multi_scattering_lut(&p), 0.08f32, 0.9f32),
    ];
    for (name, generated, max_rmse, min_cos) in cases {
        let raw = format!(r"{dir}\{name}.raw.bin");
        let meta = format!(r"{dir}\{name}.meta.json");
        if !std::path::Path::new(&raw).exists() {
            eprintln!("SKIP captured {name}: {raw} missing");
            continue;
        }
        let reference = load_captured_lut(&raw, &meta).expect("decode captured LUT");
        let score = score_lut(&generated, &reference).expect("score LUT");
        eprintln!("captured {name}: rmse={:.4} cosine={:.4} ssim={:.4} mean_ratio={:?}", score.rmse, score.cosine_similarity, score.ssim, score.mean_rgb_ratio);
        assert!(score.rmse < max_rmse, "{name} rmse {} >= {max_rmse}", score.rmse);
        assert!(score.cosine_similarity > min_cos, "{name} cosine {} <= {min_cos}", score.cosine_similarity);
    }
    // Sky-view comparison is reported by sky_lut_test; here only check shape
    // agreement when present (sun/parameter fit is intentionally loose).
    let raw = format!(r"{dir}\sky_view_lut.raw.bin");
    let meta = format!(r"{dir}\sky_view_lut.meta.json");
    if std::path::Path::new(&raw).exists() {
        let reference = load_captured_lut(&raw, &meta).expect("decode captured sky-view");
        assert_eq!((reference.width, reference.height), (SKY_VIEW_WIDTH, SKY_VIEW_HEIGHT));
        let ms = generate_multi_scattering_lut(&p);
        let generated = generate_sky_view_lut(&p, &ms);
        let score = score_lut(&generated, &reference).expect("score sky-view");
        eprintln!("captured sky_view_lut: rmse={:.4} cosine={:.4} ssim={:.4} mean_ratio={:?}", score.rmse, score.cosine_similarity, score.ssim, score.mean_rgb_ratio);
        assert!(score.cosine_similarity > 0.3, "sky-view cosine {}", score.cosine_similarity);
    }
}

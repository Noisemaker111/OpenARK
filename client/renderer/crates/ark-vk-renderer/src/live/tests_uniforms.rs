//! Pure (GPU-free) unit tests for frame-uniform resolution, matrix math, timestamp
//! aggregation, shadow culling, and the water grid — split out of `live/mod.rs` tests.
use super::*;
use crate::math::mat4_mul_vec4;

#[test]
fn mat4_inverse_recovers_identity() {
    let m: Mat4 = [
        [1.5, 0.0, 0.0, 0.0],
        [0.0, 2.2, 0.0, 0.0],
        [0.0, 0.0, 0.0, 1.0],
        [10.0, -5.0, 100.0, 0.0],
    ];
    let inv = mat4_inverse(&m).expect("invertible reversed-Z projection");
    let p = [4.0, -3.0, 250.0, 1.0];
    let clip = mat4_mul_vec4(&m, p);
    let back = mat4_mul_vec4(&inv, clip);
    for i in 0..4 {
        assert!((back[i] - p[i]).abs() < 1e-4, "axis {i}: {:?} vs {:?}", back, p);
    }
}

#[test]
fn half_res_cloud_extent_halves_and_clamps() {
    assert_eq!(half_res_cloud_extent(1920, 1080), (960, 540));
    assert_eq!(half_res_cloud_extent(1919, 1079), (960, 540));
    assert_eq!(half_res_cloud_extent(128, 128), (64, 64));
    assert_eq!(half_res_cloud_extent(1, 1), (1, 1));
    assert_eq!(half_res_cloud_extent(0, 0), (1, 1));
    // 4x fewer raymarch pixels at 1080p.
    let (hw, hh) = half_res_cloud_extent(1920, 1080);
    assert_eq!(hw * hh * 4, 1920 * 1080);
}

#[test]
fn pass_gpu_ms_aggregation_merges_sky_and_clouds_and_guards_garbage() {
    // period = 1000 ns/tick => 1 tick = 0.001 ms; segments in ticks (14-slot layout):
    // shadow 2000, z-prepass 1500, opaque shade 3500, sky 1000, clouds 3000,
    // water 500, post 800.
    let ts: [u64; 14] = [
        0, 2000, // shadow begin/end
        2000, 3500, // Pass 2A z-prepass
        3500, 7000, // Pass 2B opaque shading
        7000, 8000, // sky
        8000, 11_000, // clouds
        11_000, 11_500, // water
        11_500, 12_300, // post
    ];
    let got = pass_gpu_ms_from_timestamps(&ts, 1000.0);
    // Slot 1 stays total opaque (1.5 + 3.5); slot 4 is z-prepass alone.
    assert_eq!(got, [2.0, 5.0, 4.0, 0.5, 1.5, 0.8]);
    assert_eq!(got.len(), PASS_GPU_LABELS.len());
    assert!((total_gpu_ms_from_timestamps(&ts, 1000.0) - 12.3).abs() < 1e-9);

    // Disabled water segment (end == begin) and unwritten/garbage segments report 0.0.
    let mut ts2 = ts;
    ts2[11] = ts2[10];
    ts2[13] = ts2[12].saturating_add(u64::MAX / 2); // implausible post span
    let got2 = pass_gpu_ms_from_timestamps(&ts2, 1000.0);
    assert_eq!(got2[3], 0.0);
    assert_eq!(got2[5], 0.0);
    assert_eq!(total_gpu_ms_from_timestamps(&ts2, 1000.0), 0.0);

    // Short slices and dead/NaN periods never panic and report zeros.
    assert_eq!(pass_gpu_ms_from_timestamps(&ts[..4], 1000.0)[2], 0.0);
    assert_eq!(pass_gpu_ms_from_timestamps(&ts, f32::NAN), [0.0; 6]);
    assert_eq!(pass_gpu_ms_from_timestamps(&ts, 0.0), [0.0; 6]);
    assert_eq!(TIMESTAMP_QUERY_COUNT, 14);
    assert_eq!(TIMESTAMP_READBACK_BYTES, 112);
}

#[test]
fn pass2_split_separates_z_prepass_from_opaque_shade() {
    // 14-slot: z-prepass 1500 ticks (1.5 ms), shading 3500 ticks (3.5 ms).
    let ts14: [u64; 14] = [
        0, 2000, 2000, 3500, 3500, 7000, 7000, 8000, 8000, 11_000, 11_000, 11_500, 11_500, 12_300,
    ];
    assert_eq!(pass2_split_ms_from_timestamps(&ts14, 1000.0), (1.5, 3.5));
    let got = pass_gpu_ms_from_timestamps(&ts14, 1000.0);
    assert_eq!(got[1], 5.0); // total opaque unchanged for ABI consumers
    assert_eq!(got[4], 1.5);

    // Garbage z-prepass segment contributes 0.0; shading still reports alone.
    let mut ts_bad_z = ts14;
    ts_bad_z[3] = ts_bad_z[2];
    assert_eq!(pass2_split_ms_from_timestamps(&ts_bad_z, 1000.0), (0.0, 3.5));
    assert_eq!(pass_gpu_ms_from_timestamps(&ts_bad_z, 1000.0)[1], 3.5);

    // Legacy 12-slot layout: one shared Pass 2 segment -> (0.0, total), slot 4 stays 0.0.
    let ts12: [u64; 12] = [
        0, 2000, 2000, 7000, 7000, 8000, 8000, 11_000, 11_000, 11_500, 11_500, 12_300,
    ];
    assert_eq!(pass2_split_ms_from_timestamps(&ts12, 1000.0), (0.0, 5.0));
    assert_eq!(
        pass_gpu_ms_from_timestamps(&ts12, 1000.0),
        [2.0, 5.0, 4.0, 0.5, 0.0, 0.8]
    );
    assert!((total_gpu_ms_from_timestamps(&ts12, 1000.0) - 12.3).abs() < 1e-9);
    assert_eq!(pass2_split_ms_from_timestamps(&ts12, f32::NAN), (0.0, 0.0));
    assert_eq!(pass2_split_ms_from_timestamps(&[], 1000.0), (0.0, 0.0));
}

#[test]
fn shadow_instance_culling_is_conservative() {
    // Far cascade: +-100 m (10_000 cm), 2048 texels.
    assert!(shadow_instance_culled(9_000.0, 3.0, 10_000.0, 2048.0)); // tiny + distant
    assert!(!shadow_instance_culled(500.0, 3.0, 10_000.0, 2048.0)); // tiny but near camera
    assert!(!shadow_instance_culled(9_000.0, 500.0, 10_000.0, 2048.0)); // large distant
    assert!(!shadow_instance_culled(9_000.0, 3.0, 10_000.0, 0.0)); // degenerate map size
    assert!(!shadow_instance_culled(f32::NAN, 3.0, 10_000.0, 2048.0));
    assert!(!shadow_instance_culled(9_000.0, f32::INFINITY, 10_000.0, 2048.0));
    // Near cascade: +-28 m finer texels keep more casters.
    assert!(!shadow_instance_culled(2_600.0, 3.0, 2_800.0, 2048.0));
    assert!(shadow_instance_culled(2_600.0, 1.0, 2_800.0, 2048.0));
}

#[test]
fn water_grid_has_valid_indices() {
    let (v, idx) = build_water_grid(16, 100_000.0);
    assert_eq!(v.len(), 17 * 17);
    assert_eq!(idx.len(), 16 * 16 * 6);
    assert!(idx.iter().all(|&i| (i as usize) < v.len()));
}

#[test]
fn live_frame_params_defaults_custom_overrides_and_nan_sanitization() {
    assert_eq!(std::mem::size_of::<LiveFrameUniform>(), 576);

    // 1. Default (all 0.0 / unset) resolves to physical TheIsland_WP defaults + packet sun.
    let def = LiveFrameParams::default().resolve([1.0, 0.92, 0.80], 3.8);
    assert!((def.sun_intensity - 3.8).abs() < 1e-5);
    assert_eq!(def.sun_color_rgb, [1.0, 0.92, 0.80]);
    assert!((def.sky_intensity - LiveFrameParams::DEFAULT_SKY_INTENSITY).abs() < 1e-5);
    assert_eq!(def.sky_zenith_rgb, LiveFrameParams::DEFAULT_SKY_ZENITH_RGB);
    assert_eq!(def.sky_horizon_rgb, LiveFrameParams::DEFAULT_SKY_HORIZON_RGB);
    assert_eq!(def.lower_hemisphere_rgb, LiveFrameParams::DEFAULT_LOWER_HEMISPHERE_RGB);
    assert!((def.fog_density - LiveFrameParams::DEFAULT_FOG_DENSITY).abs() < 1e-6);
    assert!((def.fog_height_falloff - LiveFrameParams::DEFAULT_FOG_HEIGHT_FALLOFF).abs() < 1e-6);
    assert!((def.cloud_bottom_km - LiveFrameParams::DEFAULT_CLOUD_BOTTOM_KM).abs() < 1e-5);
    assert!((def.cloud_height_km - LiveFrameParams::DEFAULT_CLOUD_HEIGHT_KM).abs() < 1e-5);
    assert!((def.linear_exposure - LiveFrameParams::DEFAULT_BASE_EXPOSURE).abs() < 1e-5);

    // 2. Explicit live UE5 overrides flow verbatim into LiveFrameUniform.
    let custom = LiveFrameParams {
        sun_intensity: 11.4,
        sun_color_rgb: [1.0, 0.94, 0.84],
        sky_intensity: 1.35,
        sky_zenith_rgb: [0.12, 0.38, 0.68],
        sky_horizon_rgb: [0.80, 0.86, 0.78],
        lower_hemisphere_rgb: [0.38, 0.28, 0.16],
        fog_density: 0.022,
        fog_height_falloff: 0.24,
        fog_inscattering_rgb: [0.62, 0.74, 0.80],
        fog_start_distance: 4200.0,
        cloud_bottom_km: 1.60,
        cloud_height_km: 4.50,
        exposure_ev100: 0.5,
        bloom_intensity: 0.22,
        ao_intensity: 0.85,
    };
    let res = custom.resolve([1.0, 1.0, 1.0], 3.0);
    let ident: Mat4 = [
        [1.0, 0.0, 0.0, 0.0],
        [0.0, 1.0, 0.0, 0.0],
        [0.0, 0.0, 1.0, 0.0],
        [0.0, 0.0, 0.0, 1.0],
    ];
    let pkt = LiveFramePacket {
        view_projection: ident,
        inv_view_projection: ident,
        camera_world_z: 120.0,
        water_level_rel_z: -50.0,
        water_enabled: true,
        time_seconds: 12.5,
        sun_direction: [0.4, -0.5, 0.7],
        sun_color: [1.0, 1.0, 1.0],
        sun_intensity: 3.0,
        instances: Vec::new(),
        skinned_instances: Vec::new(),
        bone_matrices: Vec::new(),
        lights: Vec::new(),
        draws: Vec::new(),
        skinned_draws: Vec::new(),
        landscape_draws: Vec::new(),
    };
    let u = build_live_frame_uniform(&pkt, &res, pkt.sun_direction, ident, ident, 1920, 1080, 3, true);
    assert!((u.sun_dir_intensity[3] - 11.4).abs() < 1e-4);
    assert_eq!(
        [u.sky_zenith_time[0], u.sky_zenith_time[1], u.sky_zenith_time[2]],
        [0.12, 0.38, 0.68]
    );
    assert!((u.sky_horizon_fog[3] - 0.022).abs() < 1e-5);
    assert!((u.sky_lower_hemi_intensity[3] - 1.35).abs() < 1e-5);
    assert!((u.fog_inscatter_falloff[3] - 0.24).abs() < 1e-5);
    assert!((u.fog_start_cloud_bounds[0] - 4200.0).abs() < 1e-3);
    assert!((u.fog_start_cloud_bounds[1] - 1600.0).abs() < 1e-3);
    assert!((u.fog_start_cloud_bounds[2] - 6100.0).abs() < 1e-3);
    assert!((u.post_params[0] - 0.5).abs() < 1e-5);
    assert!((u.post_params[1] - 0.22).abs() < 1e-5);
    assert!((u.post_params[2] - 0.85).abs() < 1e-5);
    assert!((u.sun_color_exposure[3] - LiveFrameParams::DEFAULT_BASE_EXPOSURE * 2.0_f32.sqrt()).abs() < 1e-4);

    // 3. E008 numeric hygiene: NaN / +Inf / -Inf inputs must produce ZERO non-finite floats!
    let poison = LiveFrameParams {
        sun_intensity: f32::NAN,
        sun_color_rgb: [f32::INFINITY, f32::NAN, -1.0],
        sky_intensity: f32::NEG_INFINITY,
        sky_zenith_rgb: [f32::NAN; 3],
        sky_horizon_rgb: [f32::INFINITY; 3],
        lower_hemisphere_rgb: [-5.0, f32::NAN, 0.0],
        fog_density: f32::NAN,
        fog_height_falloff: f32::INFINITY,
        fog_inscattering_rgb: [f32::NAN; 3],
        fog_start_distance: f32::NEG_INFINITY,
        cloud_bottom_km: f32::NAN,
        cloud_height_km: f32::INFINITY,
        exposure_ev100: f32::NAN,
        bloom_intensity: f32::INFINITY,
        ao_intensity: f32::NAN,
    };
    let mut poison_pkt = pkt;
    poison_pkt.time_seconds = f32::NAN;
    poison_pkt.camera_world_z = f32::INFINITY;
    poison_pkt.water_level_rel_z = f32::NEG_INFINITY;
    poison_pkt.sun_direction = [f32::NAN, f32::INFINITY, 0.0];
    poison_pkt.view_projection[0][0] = f32::NAN;
    let res_clean = poison.resolve([f32::NAN; 3], f32::INFINITY);
    let u_clean = build_live_frame_uniform(
        &poison_pkt,
        &res_clean,
        poison_pkt.sun_direction,
        ident,
        ident,
        1920,
        1080,
        0,
        false,
    );
    let floats: &[f32] = bytemuck::cast_slice(bytemuck::bytes_of(&u_clean));
    assert_eq!(floats.len(), 144);
    assert!(
        floats.iter().all(|v| v.is_finite()),
        "E008 violation: non-finite float leaked into LiveFrameUniform"
    );
}

#[test]
fn sky_atmosphere_params_from_live_sun_and_dirty_key() {
    use crate::sky_atmosphere::SkyAtmosphereParams;
    // Snapshot sun (35.07 deg elevation): elevation derives from direction alone.
    let p = SkyAtmosphereParams::from_live_sun([0.7999517, 0.1730561, 0.57456857], 4.0, [1.0, 0.94, 0.84], 1.2);
    assert!(
        (p.sun_elevation_deg - 35.069).abs() < 0.01,
        "elev {}",
        p.sun_elevation_deg
    );
    assert_eq!(p.sun_irradiance, 1.0);
    // Azimuth-only change (same elevation): NOT dirty (LUTs are sun-relative).
    let az2 = SkyAtmosphereParams::from_live_sun([-0.7999517, -0.1730561, 0.57456857], 4.0, [1.0, 1.0, 1.0], 1.2);
    assert!(!p.needs_regenerate(&az2));
    // Sub-threshold elevation wobble (~0.01 deg): NOT dirty.
    let wobble = SkyAtmosphereParams::from_live_sun([0.7999517, 0.1730561, 0.57475], 4.0, [1.0, 1.0, 1.0], 1.2);
    assert!(!p.needs_regenerate(&wobble), "wobble elev {}", wobble.sun_elevation_deg);
    // Real elevation move (sunset): dirty.
    let sunset = SkyAtmosphereParams::from_live_sun([0.9, 0.1, 0.05], 4.0, [1.0, 1.0, 1.0], 1.2);
    assert!(p.needs_regenerate(&sunset));
    // Degenerate direction falls back to the 45 deg default elevation.
    let fallback = SkyAtmosphereParams::from_live_sun([f32::NAN, 0.0, 0.0], 4.0, [1.0, 1.0, 1.0], 1.2);
    assert_eq!(fallback.sun_elevation_deg, 45.0);
}

#[test]
fn fill_sky_atmosphere_sanitizes_and_sets_valid_flag() {
    let ident: Mat4 = [
        [1.0, 0.0, 0.0, 0.0],
        [0.0, 1.0, 0.0, 0.0],
        [0.0, 0.0, 1.0, 0.0],
        [0.0, 0.0, 0.0, 1.0],
    ];
    let pkt = LiveFramePacket {
        view_projection: ident,
        inv_view_projection: ident,
        camera_world_z: 0.0,
        water_level_rel_z: -50.0,
        water_enabled: false,
        time_seconds: 0.0,
        sun_direction: [0.4, -0.5, 0.7],
        sun_color: [1.0, 1.0, 1.0],
        sun_intensity: 3.0,
        instances: Vec::new(),
        skinned_instances: Vec::new(),
        bone_matrices: Vec::new(),
        lights: Vec::new(),
        draws: Vec::new(),
        skinned_draws: Vec::new(),
        landscape_draws: Vec::new(),
    };
    let res = LiveFrameParams::default().resolve([1.0, 1.0, 1.0], 4.0);
    let mut u = build_live_frame_uniform(&pkt, &res, pkt.sun_direction, ident, ident, 1920, 1080, 0, false);
    // Builder alone leaves the LUT-valid flag clear (shader legacy fallback).
    assert_eq!(u.sky_atmo_params, [0.0; 4]);
    assert_eq!(u.sky_sh, [[0.0; 4]; 9]);

    let mut sh = [[0.25f32, 0.5, 0.75]; 9];
    sh[3] = [f32::NAN, f32::INFINITY, -1.0];
    let factors = sky_atmo_factors(&res);
    fill_sky_atmosphere(&mut u, &sh, factors);
    assert_eq!(u.sky_atmo_params, [factors[0], factors[1], factors[2], 1.0]);
    assert_eq!(u.sky_sh[0], [0.25, 0.5, 0.75, 0.0]);
    // Non-finite coefficients sanitize to 0.0 (negative stays clamped-finite).
    assert_eq!(u.sky_sh[3], [0.0, 0.0, -1.0, 0.0]);
    // Default resolved params: luminance = base x sky_rel(1) x sun_rel(1).
    assert!((factors[0] - 2.3).abs() < 1e-5, "luminance {}", factors[0]);
    assert!((factors[1] - 0.25).abs() < 1e-5, "sh scale {}", factors[1]);
    assert!((factors[2] - 1.5).abs() < 1e-5, "disc scale {}", factors[2]);
    let floats: &[f32] = bytemuck::cast_slice(bytemuck::bytes_of(&u));
    assert!(
        floats.iter().all(|v| v.is_finite()),
        "E008 violation in filled sky uniform"
    );
}

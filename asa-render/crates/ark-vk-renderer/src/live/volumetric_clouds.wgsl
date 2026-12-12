// Real 3D Raymarched Volumetric Clouds for `ark-vk-renderer` (UE5 `VolumetricCloud` visual parity).
//
// Coordinate conventions (matching `live.wgsl`):
// - Z-up world space. Camera-relative geometry & depth reconstruction are in centimeters (100 cm = 1 m).
// - All atmospheric shell intersection, altitude, wind, and optical-depth math runs in exact SI meters,
//   using cancellation-free f32 spherical-shell algebra (`R_planet = 6,371,000 m`).
// - Reversed-Z scene depth (`z = 1.0` near, `z = 0.0` infinite far) bounds primary raymarch distance
//   so 3D cumulus volumes wrap naturally behind/around tall landmarks (e.g. distant Obelisks) without
//   cutting through foreground terrain, trees, or structures.
//
// Entry points:
// - `vs_volumetric_clouds`: Fullscreen triangle (depth test disabled; depth-bounded in fragment shader).
// - `fs_volumetric_clouds`: Returns premultiplied HDR `vec4f(in_scattered_radiance_rgb, 1.0 - transmittance)`
//   for compositing over the Rayleigh/Mie sky (`BlendFactor::One`, `BlendFactor::OneMinusSrcAlpha`).
//
// Reusable Pass 2 helper:
// - `sample_cloud_shadow_transmittance(world_pos_cm, sun_dir) -> f32`: Fast 2-tap volumetric shadow
//   transmittance for terrain, water, and foliage ground cloud shadows.

const CLOUD_PI: f32 = 3.14159265359;
const CLOUD_INV_4PI: f32 = 0.07957747154594767;
const CM_TO_M: f32 = 0.01;

struct VolumetricCloudUniforms {
    /// Inverse view-projection matrix (camera-relative Z-up cm world space -> clip space inverse).
    inv_view_proj: mat4x4f,
    /// `[cam_world_x_m, cam_world_y_m, cam_world_z_m, planet_radius_m (6_371_000.0)]`.
    camera_pos_planet_radius: vec4f,
    /// `[sun_dir.x, sun_dir.y, sun_dir.z (unit, toward sun), sun_intensity]`.
    sun_dir_intensity: vec4f,
    /// `[sun_color.r, sun_color.g, sun_color.b, global_coverage (0..1)]`.
    sun_color_coverage: vec4f,
    /// `[sky_zenith.r, sky_zenith.g, sky_zenith.b, cloud_bottom_m]`.
    sky_zenith_bottom_m: vec4f,
    /// `[sky_horizon.r, sky_horizon.g, sky_horizon.b, cloud_top_m]`.
    sky_horizon_top_m: vec4f,
    /// `[wind_offset_x_m, wind_offset_y_m, wind_offset_z_m, time_seconds]`.
    wind_offset_time: vec4f,
    /// `[screen_width, screen_height, temporal_frame_index, aerial_perspective_density]`.
    screen_res_frame_aerial: vec4f,
    /// `[density_scale, detail_erosion_strength, silver_lining_intensity, ambient_bounce_strength]`.
    cloud_params: vec4f,
};

@group(0) @binding(0) var<uniform> cloud: VolumetricCloudUniforms;
/// 64x64x64 RGBA8 tileable 3D Perlin-Worley base shape volume (`R`=PW FBM, `G/B/A`=inverted Worley octaves).
@group(0) @binding(1) var cloud_shape_tex: texture_3d<f32>;
/// 32x32x32 RGBA8 tileable 3D high-frequency Worley detail erosion volume (`RGB`=Worley octaves).
@group(0) @binding(2) var cloud_detail_tex: texture_3d<f32>;
/// 256x256 RGBA8 tileable 2D weather map (`R`=coverage, `G`=cloud type/anvil, `B`=rain absorption, `A`=height shift).
@group(0) @binding(3) var cloud_weather_tex: texture_2d<f32>;
/// 64x64 tileable blue-noise jitter LUT for temporal/spatial raymarch dithering.
@group(0) @binding(4) var cloud_blue_noise_tex: texture_2d<f32>;
/// Linear + Repeat 3D/2D sampler.
@group(0) @binding(5) var cloud_linear_sampler: sampler;
/// Reversed-Z scene depth buffer (`0.0` = sky, `> 0.0` = occluded geometry).
@group(0) @binding(6) var scene_depth_tex: texture_depth_2d;
/// Stage V2.3: physical SkyAtmosphere LUTs (same resident textures the live
/// renderer binds at frame bindings 8/9; sun transmittance + sky ambient here).
@group(1) @binding(0) var cloud_sky_view_lut: texture_2d<f32>;
@group(1) @binding(1) var cloud_transmittance_lut: texture_2d<f32>;
@group(1) @binding(2) var cloud_sky_lut_sampler: sampler;

/// Base multiplier from captured `SkyViewLUT` radiance to live scene HDR scale,
/// mirroring `live.wgsl`'s `SKY_LUMINANCE_BASE` (calibrated on the island snapshot).
const CLOUD_SKY_LUMINANCE_BASE: f32 = 2.3;
/// Multiple-scattering ambient boost: UE cloud ambient integrates the whole sky,
/// far brighter than the single zenith-radiance sample.
const CLOUD_AMBIENT_MS_BOOST: f32 = 2.5;

struct CloudVertOut {
    @builtin(position) clip: vec4f,
    @location(0) ndc: vec2f,
};

@vertex fn vs_volumetric_clouds(@builtin(vertex_index) vid: u32) -> CloudVertOut {
    var pos = array<vec2f, 3>(
        vec2f(-1.0, -1.0),
        vec2f(3.0, -1.0),
        vec2f(-1.0, 3.0),
    );
    let p = pos[vid];
    var out: CloudVertOut;
    out.clip = vec4f(p, 0.0, 1.0);
    out.ndc = p;
    return out;
}

fn remap(val: f32, old_min: f32, old_max: f32, new_min: f32, new_max: f32) -> f32 {
    let denom = max(old_max - old_min, 1e-5);
    return new_min + ((val - old_min) / denom) * (new_max - new_min);
}

fn remap_sat(val: f32, old_min: f32, old_max: f32, new_min: f32, new_max: f32) -> f32 {
    return clamp(remap(val, old_min, old_max, new_min, new_max), min(new_min, new_max), max(new_min, new_max));
}

/// Cancellation-free f32 ray-sphere intersection for a ray starting at camera-relative `(0, 0, 0)`
/// at altitude `cam_alt_m` above a planet of radius `planet_r_m`, against a concentric shell at
/// altitude `shell_alt_m`. Returns `vec2f(t_near, t_far)` in meters, or `vec2f(-1.0, -1.0)` on miss.
fn intersect_concentric_shell(cam_alt_m: f32, rd: vec3f, planet_r_m: f32, shell_alt_m: f32) -> vec2f {
    // oc = (0, 0, planet_r_m + cam_alt_m), so dot(oc, rd) = (planet_r_m + cam_alt_m) * rd.z
    let r_cam = planet_r_m + cam_alt_m;
    let b = r_cam * rd.z;
    // Algebraically exact: r_cam^2 - (R + shell_alt)^2 = (cam_alt - shell_alt) * (2R + cam_alt + shell_alt)
    let c = (cam_alt_m - shell_alt_m) * (2.0 * planet_r_m + cam_alt_m + shell_alt_m);
    let disc = b * b - c;
    if (disc < 0.0) {
        return vec2f(-1.0, -1.0);
    }
    let sqrt_d = sqrt(disc);
    return vec2f(-b - sqrt_d, -b + sqrt_d);
}

/// Computes the exact primary raymarch `[t_start, t_end]` interval (in meters) through the curved
/// spherical cloud shell `[cloud_bottom_m, cloud_top_m]`. Returns `vec2f(0.0, 0.0)` if the ray does
/// not intersect the cloud layer or is blocked by the planet horizon.
fn intersect_cloud_layer(cam_alt_m: f32, rd: vec3f, planet_r_m: f32, bot_m: f32, top_m: f32) -> vec2f {
    let hit_ground = intersect_concentric_shell(cam_alt_m, rd, planet_r_m, -50.0);
    let hit_bot = intersect_concentric_shell(cam_alt_m, rd, planet_r_m, bot_m);
    let hit_top = intersect_concentric_shell(cam_alt_m, rd, planet_r_m, top_m);

    var t_start = 0.0;
    var t_end = 0.0;

    if (cam_alt_m < bot_m) {
        // Below cloud layer: enter through bottom shell, exit through top shell (unless planet blocks).
        if (hit_ground.x > 0.0 && rd.z < -0.02) {
            return vec2f(0.0, 0.0);
        }
        if (hit_bot.y <= 0.0 || hit_top.y <= 0.0) {
            return vec2f(0.0, 0.0);
        }
        t_start = max(hit_bot.y, 0.0);
        t_end = hit_top.y;
    } else if (cam_alt_m <= top_m) {
        // Inside cloud layer: start immediately at camera, exit either top or bottom shell.
        t_start = 0.0;
        if (hit_bot.x > 0.0) {
            t_end = hit_bot.x;
        } else {
            t_end = max(hit_top.y, 0.0);
        }
    } else {
        // Above cloud layer: enter through top shell, exit through bottom shell or far side of top shell.
        if (hit_top.y <= 0.0) {
            return vec2f(0.0, 0.0);
        }
        t_start = max(hit_top.x, 0.0);
        if (hit_bot.x > 0.0) {
            t_end = hit_bot.x;
        } else {
            t_end = hit_top.y;
        }
    }

    // Cap horizon march distance to 75 km so shallow rays remain sharp and fast.
    t_end = min(t_end, 75000.0);
    if (t_end <= t_start) {
        return vec2f(0.0, 0.0);
    }
    return vec2f(t_start, t_end);
}

/// Cancellation-free spherical altitude (in meters above sea level) of camera-relative point `p_rel_m`.
fn point_altitude_m(p_rel_m: vec3f, cam_alt_m: f32, planet_r_m: f32) -> f32 {
    let z_rel = cam_alt_m + p_rel_m.z;
    let horiz2 = dot(p_rel_m.xy, p_rel_m.xy);
    let r_z = planet_r_m + z_rel;
    let r_pt = sqrt(r_z * r_z + horiz2);
    // Exact rationalized difference: r_pt - R = (2*R*z_rel + z_rel^2 + horiz2) / (r_pt + R)
    return (2.0 * planet_r_m * z_rel + z_rel * z_rel + horiz2) / max(r_pt + planet_r_m, 1.0);
}

/// Height density profile shaped by weather map `cloud_type` (0 = flat stratus, 0.5 = cumulus, 1 = anvil).
fn cloud_height_gradient(h: f32, cloud_type: f32) -> f32 {
    let stratus = smoothstep(0.0, 0.08, h) * (1.0 - smoothstep(0.22, 0.38, h));
    let cumulus = smoothstep(0.0, 0.12, h) * (1.0 - smoothstep(0.58, 0.85, h));
    let anvil = smoothstep(0.0, 0.10, h) * (1.0 - smoothstep(0.78, 0.98, h));

    let low_blend = mix(stratus, cumulus, clamp(cloud_type * 2.0, 0.0, 1.0));
    return mix(low_blend, anvil, clamp(cloud_type * 2.0 - 1.0, 0.0, 1.0));
}

struct CloudSample {
    density: f32,
    rain_absorption: f32,
    height_frac: f32,
};

/// Evaluates 3D volumetric cloud density at camera-relative world position `p_rel_m` (meters).
/// `detail_weight` in `[0, 1]` band-limits the 32^3 detail erosion volume against pixel footprint
/// (full crisp detail at 1080p, smooth Nyquist anti-aliasing at distant horizon / low-res targets).
fn sample_cloud_volume_aa(p_rel_m: vec3f, detail_weight: f32) -> CloudSample {
    let planet_r_m = cloud.camera_pos_planet_radius.w;
    let cam_alt_m = cloud.camera_pos_planet_radius.z;
    let bot_m = cloud.sky_zenith_bottom_m.w;
    let top_m = cloud.sky_horizon_top_m.w;
    let thickness_m = max(top_m - bot_m, 100.0);

    let alt_m = point_altitude_m(p_rel_m, cam_alt_m, planet_r_m);
    let h = (alt_m - bot_m) / thickness_m;
    if (h <= 0.0 || h >= 1.0) {
        return CloudSample(0.0, 0.0, clamp(h, 0.0, 1.0));
    }

    // World-space horizontal meters with subtle wind-shear tilt along altitude.
    let world_xy_m = cloud.camera_pos_planet_radius.xy + p_rel_m.xy;
    let wind_m = cloud.wind_offset_time.xyz;
    let shear_xy_m = wind_m.xy + vec2f(0.14, 0.06) * (h * thickness_m);

    // 2D weather map tiles every 36 km across the island sky.
    let weather_uv = (world_xy_m + wind_m.xy * 0.35) * (1.0 / 36000.0);
    let weather = textureSampleLevel(cloud_weather_tex, cloud_linear_sampler, weather_uv, 0.0);

    let global_cov = clamp(cloud.sun_color_coverage.w, 0.0, 1.0);
    let local_cov = clamp(mix(weather.r * 0.85, 1.0, max(global_cov - 0.5, 0.0) * 1.4) * (global_cov * 1.65), 0.0, 1.0);
    let cloud_type = clamp(weather.g, 0.0, 1.0);
    let rain_abs = weather.b;

    let h_grad = cloud_height_gradient(h, cloud_type);
    if (local_cov * h_grad < 0.02) {
        return CloudSample(0.0, rain_abs, h);
    }

    // 64^3 Perlin-Worley base shape volume (~5.2 km tile scale horizontally, thickness vertically).
    let shape_uvw = vec3f(
        (world_xy_m.x + shear_xy_m.x) * (1.0 / 5200.0),
        (world_xy_m.y + shear_xy_m.y) * (1.0 / 5200.0),
        h * 0.92 + wind_m.z * 0.0001,
    );
    let shape = textureSampleLevel(cloud_shape_tex, cloud_linear_sampler, shape_uvw, 0.0);
    let low_freq_fbm = shape.g * 0.625 + shape.b * 0.25 + shape.a * 0.125;
    let base_cloud = remap_sat(shape.r, -(1.0 - low_freq_fbm), 1.0, 0.0, 1.0);
    let shaped = base_cloud * h_grad;

    // Coverage carving: preserves puffy cumulus islands with crisp negative space between them.
    var d = remap_sat(shaped, 1.0 - local_cov, 1.0, 0.0, 1.0) * local_cov;
    if (d <= 0.001) {
        return CloudSample(0.0, rain_abs, h);
    }

    if (detail_weight > 0.02) {
        // 32^3 high-frequency Worley detail erosion (~850 m tile scale) carves cauliflower wisps!
        let detail_uvw = vec3f(
            (world_xy_m.x + shear_xy_m.x * 1.45) * (1.0 / 850.0),
            (world_xy_m.y + shear_xy_m.y * 1.45) * (1.0 / 850.0),
            (alt_m - bot_m) * (1.0 / 850.0) - cloud.wind_offset_time.w * 0.015,
        );
        let detail = textureSampleLevel(cloud_detail_tex, cloud_linear_sampler, detail_uvw, 0.0).rgb;
        let high_freq_fbm = detail.r * 0.625 + detail.g * 0.25 + detail.b * 0.125;
        // Stage 3.2: softer erosion (pinched 0.28->0.14, softened curve) kills speckled alpha-cutout edges (HFx=10x).
        let detail_mod = mix(high_freq_fbm, 1.0 - high_freq_fbm, clamp(h * 8.0, 0.0, 1.0));
        let erode_strength = cloud.cloud_params.y * detail_weight;
        let eroded = remap_sat(d, detail_mod * 0.14 * erode_strength, 1.0, 0.0, 1.0);
        d = eroded * eroded * (3.0 - 2.0 * eroded);
    }

    // Soft bottom feathering + configurable global density scale.
    let density = d * smoothstep(0.0, 0.08, h) * cloud.cloud_params.x;
    return CloudSample(density, rain_abs, h);
}

fn sample_cloud_volume(p_rel_m: vec3f, sample_detail: bool) -> CloudSample {
    return sample_cloud_volume_aa(p_rel_m, select(0.0, 1.0, sample_detail));
}

/// Standard Henyey-Greenstein phase function normalized to integrate to 1 over the sphere.
fn henyey_greenstein(cos_theta: f32, g: f32) -> f32 {
    let g2 = g * g;
    let denom = max(1.0 + g2 - 2.0 * g * cos_theta, 1e-4);
    return CLOUD_INV_4PI * (1.0 - g2) / (denom * sqrt(denom));
}

/// Dual-lobe Henyey-Greenstein phase: crisp sunlit silver lining (`g_fwd`) + soft isotropic/back lobe (`g_back`).
fn dual_lobe_phase(cos_theta: f32, silver_boost: f32) -> f32 {
    let fwd = henyey_greenstein(cos_theta, 0.78);
    let back = henyey_greenstein(cos_theta, -0.28);
    let lobe = mix(back, fwd, 0.62);
    // Extra tight forward silver-lining crest when looking near the sun disk.
    let silver = henyey_greenstein(cos_theta, 0.90) * 0.35 * silver_boost;
    return max(lobe + silver, 0.04);
}

/// Mirrors `live.wgsl`'s `effective_sun_intensity`: raw UE5 `sun_intensity` (8.0-11.4 in
/// captured daylight) is soft-capped above 4.0 so it asymptotes to ~4.91 instead of
/// scaling direct radiance linearly into clipped-white blowout (Stage 3H.1).
fn effective_cloud_sun_intensity(raw_intensity: f32) -> f32 {
    let r = max(raw_intensity, 0.0);
    let excess = max(r - 4.0, 0.0);
    return min(r, 4.0) + excess / (1.0 + excess * 1.10);
}

/// Live sky luminance factor for the LUT radiance, derived from the resolved
/// horizon color carried in the cloud uniforms (its luminance ratio against the
/// captured LUT horizon mean ~1.13 tracks `sky_intensity`) x sun-intensity ratio.
fn cloud_sky_luminance() -> f32 {
    let horizon_lum = dot(cloud.sky_horizon_top_m.rgb, vec3f(0.299, 0.587, 0.114));
    let sky_rel = clamp(horizon_lum / 1.13, 0.05, 4.0);
    let sun_rel = clamp(cloud.sun_dir_intensity.w / 4.0, 0.25, 1.75);
    return CLOUD_SKY_LUMINANCE_BASE * sky_rel * sun_rel;
}

fn cloud_sun_frame_dir(dir: vec3f, sun_dir: vec3f) -> vec3f {
    var az = vec2f(sun_dir.x, sun_dir.y);
    let az_len = length(az);
    az = select(vec2f(1.0, 0.0), az / max(az_len, 1e-4), az_len > 1e-3);
    return vec3f(dot(dir.xy, az), dot(dir.xy, vec2f(-az.y, az.x)), dir.z);
}

fn cloud_sample_sky_view_lut(dir: vec3f, sun_dir: vec3f) -> vec3f {
    let dl = cloud_sun_frame_dir(normalize(dir), sun_dir);
    let sin_lat = clamp(dl.z, -1.0, 1.0);
    let lat = asin(sin_lat);
    var phi = atan2(dl.y, dl.x);
    if (phi > 0.0) { phi -= CLOUD_PI * 2.0; }
    let u = phi / (CLOUD_PI * 2.0) + 1.0;
    let v = select(0.5 + sqrt(max(-sin_lat, 0.0)) * 0.5, sqrt(max(1.0 - sin_lat, 0.0)) * 0.5, lat >= 0.0);
    return textureSampleLevel(cloud_sky_view_lut, cloud_sky_lut_sampler, vec2f(u, v), 0.0).rgb;
}

fn cloud_sample_transmittance_lut(sun_dir: vec3f) -> vec3f {
    let mu = clamp(normalize(sun_dir).z, 0.0, 1.0);
    let uv = vec2f(1.0 - sqrt(mu), 0.008);
    return textureSampleLevel(cloud_transmittance_lut, cloud_sky_lut_sampler, uv, 0.0).rgb;
}

/// 3-step sun-direction optical-depth march with Beer-Powder multiple-scattering approximation
/// (3-octave energy-conserving multi-scatter sum calibrated to UE5's luminous tropical `VolumetricCloud` look).
fn march_sun_light(p_rel_m: vec3f, sun_dir: vec3f, cos_theta: f32, local_sample: CloudSample, jitter: f32) -> vec3f {
    let thickness_m = max(cloud.sky_horizon_top_m.w - cloud.sky_zenith_bottom_m.w, 100.0);
    let base_step_m = thickness_m * 0.085;

    // 3 exponentially increasing macro optical-depth taps (fast, smooth, zero single-frame speckle!).
    var step_mults = array<f32, 3>(0.75, 2.35, 6.40);
    var optical_depth = 0.0;
    var prev_t = 0.0;

    for (var i = 0; i < 3; i++) {
        let t_dist = step_mults[i] * base_step_m * (0.97 + 0.06 * jitter);
        let seg_len = max(t_dist - prev_t, base_step_m * 0.45);
        prev_t = t_dist;

        let sample_pos = p_rel_m + sun_dir * t_dist;
        let s = sample_cloud_volume(sample_pos, false);
        optical_depth += s.density * seg_len;
    }

    // Gentle extinction keeps tropical cumulus bellies luminous silver-blue instead of charcoal gray.
    let sigma_t = 0.0125 * (1.0 + local_sample.rain_absorption * 0.30);
    let tau = optical_depth * sigma_t;

    // Beer-Powder term: bright sunlit cumulus rims while preserving soft volume in shaded troughs.
    let powder = 1.0 - exp(-2.0 * max(local_sample.density * 85.0, 0.04));
    let powder_mix = mix(0.84, 1.22, powder);

    // 3-octave multiple scattering approximation (Oz/Wrenninge/UE5 style):
    // Octave k attenuates optical depth by b^k, luminance by a^k, and anisotropy by c^k.
    let silver_boost = cloud.cloud_params.z;
    var direct_scatter = 0.0;
    var a_pow = 1.0;
    var b_pow = 1.0;
    var c_pow = 1.0;
    for (var oct = 0; oct < 3; oct++) {
        let beer_oct = exp(-tau * b_pow);
        let g_fwd = 0.72 * c_pow;
        let g_back = -0.22 * c_pow;
        let ph = mix(henyey_greenstein(cos_theta, g_back), henyey_greenstein(cos_theta, g_fwd), 0.60);
        let silver = select(0.0, henyey_greenstein(cos_theta, 0.88) * 0.25 * silver_boost, oct == 0);
        direct_scatter += a_pow * beer_oct * (ph + silver);
        a_pow *= 0.60;
        b_pow *= 0.36;
        c_pow *= 0.55;
    }

    // Stage 3H.1: physical sun calibration. The previous raw 4.35x multiplier
    // (raw 8.0 -> 34.8 HDR) blew every sunlit voxel to solid clipped white (+91pp).
    // Soft-capped intensity (~4.74 at raw 8.0, ~4.81 at raw 11.4) times 0.62 keeps
    // sunlit cumulus tops at HDR ~0.95-1.55 after phase/powder, with a soft knee so
    // the forward-scatter silver-lining peak rolls off instead of hard-clipping.
    let eff_sun = effective_cloud_sun_intensity(cloud.sun_dir_intensity.w);
    // Stage V2.3: direct sunlight reaching the cloud deck through the physical
    // TransmittanceLUT (warm attenuation grows toward sunset automatically).
    let sun_col = cloud.sun_color_coverage.rgb * cloud_sample_transmittance_lut(sun_dir) * (eff_sun * 2.35);
    let direct_raw = sun_col * direct_scatter * powder_mix;
    let direct_lum = direct_raw / (1.0 + direct_raw * 0.14);

    // Stage 3H: luminous tropical cumulus ambient — crisp sunlit tops (~1.3-1.7 HDR, zero 255 blowout)
    // and soft cool blue-gray shadowed bellies (~0.55-0.85 HDR, matching REF cloud_top 189,197,193).
    let h = local_sample.height_frac;
    let bounce = clamp(cloud.cloud_params.w, 0.0, 0.90);
    // Stage V2.3: ambient from the physical sky — zenith radiance (multiple-
    // scattering boosted) up top, horizon radiance at the base, both at the
    // live luminance scale instead of the old uniform-color mixes.
    let sky_lum = cloud_sky_luminance();
    let sky_top = cloud_sample_sky_view_lut(vec3f(0.0, 0.0, 1.0), sun_dir) * sky_lum * CLOUD_AMBIENT_MS_BOOST
        * (0.95 + 0.35 * bounce);
    let horizon_dir = normalize(vec3f(sun_dir.xy, 0.02));
    let cool_bottom = cloud_sample_sky_view_lut(horizon_dir, sun_dir) * sky_lum
        * vec3f(0.88, 0.94, 1.04) * (0.58 + 0.45 * bounce) * 0.55;
    let ambient_tint = mix(cool_bottom, sky_top, smoothstep(0.05, 0.78, h));
    let ambient_ao = mix(0.76, 1.0, smoothstep(0.0, 0.65, h)) * exp(-tau * 0.04);
    let ambient_lum = ambient_tint * (1.10 * ambient_ao);

    return direct_lum + ambient_lum;
}

/// Evaluates tropical Rayleigh/Mie horizon haze color for depth-gated aerial perspective blending.
fn eval_cloud_aerial_sky(rd: vec3f, sun_dir: vec3f) -> vec3f {
    // Stage V2.3: physical SkyViewLUT radiance at the view ray (horizon haze,
    // forward-scatter glow and sun-side brightening all come from the bake).
    return cloud_sample_sky_view_lut(rd, sun_dir) * cloud_sky_luminance();
}

/// Fast reusable volumetric cloud shadow transmittance for Pass 2 terrain, water, and foliage!
/// Projects `world_pos_cm` (camera-relative Z-up cm) along `sun_dir` into the 3D cloud shell
/// and evaluates a 2-tap Beer-Lambert cloud shadow (`1.0` = full sun, `0.38` = deep cloud shadow).
fn sample_cloud_shadow_transmittance(world_pos_cm: vec3f, sun_dir: vec3f) -> f32 {
    if (sun_dir.z <= 0.03) {
        return 1.0;
    }
    let bot_m = cloud.sky_zenith_bottom_m.w;
    let top_m = cloud.sky_horizon_top_m.w;
    let thickness_m = max(top_m - bot_m, 100.0);
    let pos_m = world_pos_cm * CM_TO_M;
    let cam_alt_m = cloud.camera_pos_planet_radius.z;
    let pos_alt_m = cam_alt_m + pos_m.z;

    let inv_sz = 1.0 / max(sun_dir.z, 0.08);
    let t_low = max((bot_m + thickness_m * 0.28 - pos_alt_m) * inv_sz, 0.0);
    let t_high = max((bot_m + thickness_m * 0.62 - pos_alt_m) * inv_sz, 0.0);

    // Early fade out near extreme sun grazing angles to avoid horizon stretching artifacts.
    let sun_fade = smoothstep(0.03, 0.16, sun_dir.z);
    let s0 = sample_cloud_volume(pos_m + sun_dir * t_low, false);
    let s1 = sample_cloud_volume(pos_m + sun_dir * t_high, false);

    let od = (s0.density * 0.6 + s1.density * 0.4) * (thickness_m * 0.016);
    let trans = exp(-od);
    return mix(1.0, clamp(trans, 0.38, 1.0), sun_fade);
}

@fragment fn fs_volumetric_clouds(in: CloudVertOut) -> @location(0) vec4f {
    // Fast early-out on foreground Reversed-Z scene geometry before spherical-shell raymarch!
    let depth_dims = textureDimensions(scene_depth_tex);
    let max_px = vec2i(i32(max(depth_dims.x, 1u) - 1u), i32(max(depth_dims.y, 1u) - 1u));
    let px = clamp(vec2i(in.clip.xy), vec2i(0, 0), max_px);
    let raw_depth = textureLoad(scene_depth_tex, px, 0);

    let planet_r_m = cloud.camera_pos_planet_radius.w;
    let cam_alt_m = cloud.camera_pos_planet_radius.z;
    let bot_m = cloud.sky_zenith_bottom_m.w;
    let top_m = cloud.sky_horizon_top_m.w;

    var max_scene_dist_m = 1e9;
    if (raw_depth > 1e-6) {
        let scene_clip = cloud.inv_view_proj * vec4f(in.ndc, raw_depth, 1.0);
        let scene_rel_cm = scene_clip.xyz / max(abs(scene_clip.w), 1e-9);
        max_scene_dist_m = length(scene_rel_cm) * CM_TO_M;
        // When camera is below the cloud deck, any geometry closer than (bot_m - cam_alt_m) strictly occludes clouds!
        if (cam_alt_m < bot_m && max_scene_dist_m <= (bot_m - cam_alt_m)) {
            return vec4f(0.0, 0.0, 0.0, 0.0);
        }
    }

    // Reconstruct exact camera ray direction (Z-up, cm -> unit direction) from Reversed-Z inv_view_proj.
    let p_near = cloud.inv_view_proj * vec4f(in.ndc, 1.0, 1.0);
    let p_far = cloud.inv_view_proj * vec4f(in.ndc, 0.0005, 1.0);
    let ray_dir = normalize(p_far.xyz / max(abs(p_far.w), 1e-9) - p_near.xyz / max(abs(p_near.w), 1e-9));

    // Intersect curved planetary cloud shell.
    let shell_t = intersect_cloud_layer(cam_alt_m, ray_dir, planet_r_m, bot_m, top_m);
    if (shell_t.y <= shell_t.x || max_scene_dist_m <= shell_t.x) {
        return vec4f(0.0, 0.0, 0.0, 0.0);
    }

    let t_start = shell_t.x;
    let t_end = min(shell_t.y, min(max_scene_dist_m, t_start + 24000.0));
    let march_len = t_end - t_start;
    if (march_len <= 1.0) {
        return vec4f(0.0, 0.0, 0.0, 0.0);
    }

    // Full-step blue-noise jitter breaks low-horizon slice banding cleanly (half-res bilateral upsample
    // smooths any micro-dither); capping march_len to 24 km halves grazing step length.
    let bn_dims = textureDimensions(cloud_blue_noise_tex);
    let bn_px = vec2i(
        i32(u32(max(in.clip.x, 0.0)) % max(bn_dims.x, 1u)),
        i32(u32(max(in.clip.y, 0.0)) % max(bn_dims.y, 1u)),
    );
    let bn_base = textureLoad(cloud_blue_noise_tex, bn_px, 0).r;
    let frame_idx = u32(max(cloud.screen_res_frame_aerial.z, 0.0)) & 63u;
    let jitter = fract(bn_base + f32(frame_idx) * 0.61803399);

    let sun_dir = normalize(cloud.sun_dir_intensity.xyz);
    let cos_theta = dot(ray_dir, sun_dir);

    // Smooth 20..28 uniform step count: branch-coherent, zero coarse-rewind seams, fast (<1 ms at 1080p)!
    let elev_abs = abs(ray_dir.z);
    let base_steps = i32(mix(28.0, 20.0, clamp(elev_abs * 2.5, 0.0, 1.0)));
    let step_m = march_len / f32(base_steps);
    // Angular pixel footprint (rad/px) for exact Nyquist band-limiting of sub-pixel detail.
    let pixel_rad = 2.0 / max(cloud.screen_res_frame_aerial.y, 1.0);
    let start_footprint_m = t_start * pixel_rad;
    let jitter_aa = 1.0 - smoothstep(14.0, 36.0, start_footprint_m);

    var t = t_start + step_m * (0.85 * jitter);
    var transmittance = 1.0;
    var scattered = vec3f(0.0);
    var t_weight_sum = 0.0;
    var weight_sum = 0.0;

    for (var step = 0; step < 28; step++) {
        if (step >= base_steps || t >= t_end || transmittance < 0.02) {
            break;
        }
        let p_rel_m = ray_dir * t;
        let dt = min(step_m, t_end - t);
        let coarse = sample_cloud_volume_aa(p_rel_m, 0.0);
        if (coarse.density > 0.002) {
            // Nyquist band-limit 32^3 detail erosion (Stage 3.2: wider fade 14->72 m kills horizon speckle HFx=10x).
            let footprint_m = t * pixel_rad;
            let detail_aa = 1.0 - smoothstep(14.0, 72.0, footprint_m);
            var sample_c = coarse;
            if (detail_aa > 0.02) {
                sample_c = sample_cloud_volume_aa(p_rel_m, detail_aa);
            }
            if (sample_c.density > 0.001) {
                let light_rad = march_sun_light(p_rel_m, sun_dir, cos_theta, sample_c, jitter * jitter_aa);
                let sigma_e = sample_c.density * mix(0.011, 0.024, detail_aa);
                let step_trans = exp(-sigma_e * dt);
                // Energy-conserving analytical step integration (Sebastian Hillaire, Frostbite / UE5).
                let step_scatter = (light_rad - light_rad * step_trans) / max(sigma_e, 1e-5);
                scattered += transmittance * step_scatter * sigma_e;

                let w = transmittance * (1.0 - step_trans);
                t_weight_sum += t * w;
                weight_sum += w;
                transmittance *= step_trans;
            }
        }
        t += step_m;
    }

    let opacity = clamp(1.0 - transmittance, 0.0, 1.0);
    if (opacity < 0.001) {
        return vec4f(0.0, 0.0, 0.0, 0.0);
    }

    // Depth-gated aerial perspective: blend distant horizon clouds smoothly into tropical coastal haze.
    let mean_t_m = t_weight_sum / max(weight_sum, 1e-4);
    let aerial_density = max(cloud.screen_res_frame_aerial.w, 0.0);
    let aerial_factor = clamp(1.0 - exp(-max(mean_t_m - 2400.0, 0.0) * aerial_density), 0.0, 0.78);
    let aerial_sky = eval_cloud_aerial_sky(ray_dir, sun_dir);
    let final_rgb = mix(scattered, aerial_sky * opacity, aerial_factor);

    // Soft horizon extinction prevents hard edge pop and grazing slice bands at low angles.
    let horizon_soft = smoothstep(0.015, 0.145, ray_dir.z);
    return vec4f(final_rgb * horizon_soft, opacity * horizon_soft);
}

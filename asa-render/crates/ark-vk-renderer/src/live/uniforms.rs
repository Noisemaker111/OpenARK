//! Frame-uniform assembly: `LiveFrameParams` / `ResolvedFrameParams` environment resolution,
//! `LiveFrameUniform` WGSL layout, matrix math (`build_sun_ortho_zup`, `mat4_inverse`), shadow
//! cascade culling, and the `LiveBackend` frame-params accessors.

use bytemuck::{Pod, Zeroable};

use crate::math::{mat4_mul, Mat4};

use super::{LiveBackend, LiveFramePacket};

/// Physical UE5 `TheIsland_WP` environment defaults & live overrides fed into `LiveFrameUniform`
/// and `VolumetricCloudUniforms`.
///
/// Any field left at `0.0` (or `[0.0; 3]`, e.g. `LiveFrameParams::default()` on v1 snapshots or
/// callers that don't yet extract live UE5 atmosphere components) automatically resolves to
/// calibrated physical `TheIsland_WP` daylight defaults while sanitizing all `NaN`/`Inf` values
/// (`E008` numeric hygiene).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct LiveFrameParams {
    // --- UDirectionalLightComponent ---
    /// Directional sun intensity (e.g. `3.4..11.4`; `0.0` falls back to `LiveFramePacket::sun_intensity`).
    pub sun_intensity: f32,
    /// Linear sun RGB color (`[0.0; 3]` falls back to `LiveFramePacket::sun_color`).
    pub sun_color_rgb: [f32; 3],

    // --- USkyLightComponent / USkyAtmosphereComponent ---
    /// SkyLight indirect irradiance intensity (`0.0` -> `1.20` default).
    pub sky_intensity: f32,
    /// Linear zenith sky color (`[0.0; 3]` -> `[0.15, 0.44, 0.61]` TheIsland daylight).
    pub sky_zenith_rgb: [f32; 3],
    /// Linear horizon sky color (`[0.0; 3]` -> `[0.84, 0.88, 0.80]` TheIsland daylight).
    pub sky_horizon_rgb: [f32; 3],
    /// Linear lower-hemisphere ground bounce color (`[0.0; 3]` -> `[0.46, 0.34, 0.21]` warm sand bounce).
    pub lower_hemisphere_rgb: [f32; 3],

    // --- UExponentialHeightFogComponent ---
    /// UE5 `FogDensity` (`0.0` -> `0.018` TheIsland tropical haze).
    pub fog_density: f32,
    /// UE5 `FogHeightFalloff` (`0.0` -> `0.20` -> `50 m` scale height).
    pub fog_height_falloff: f32,
    /// UE5 `FogInscatteringLuminance` / `FogInscatteringColor` linear RGB (`[0.0; 3]` -> `[0.66, 0.78, 0.82]`).
    pub fog_inscattering_rgb: [f32; 3],
    /// UE5 `StartDistance` in cm (`0.0` -> `3500.0` cm = `35 m` crisp foreground).
    pub fog_start_distance: f32,

    // --- UVolumetricCloudComponent ---
    /// UE5 `LayerBottomAltitude` in km (`0.0` -> `1.20` km).
    pub cloud_bottom_km: f32,
    /// UE5 `LayerHeight` in km (`0.0` -> `3.00` km).
    pub cloud_height_km: f32,

    // --- APostProcessVolume / FPostProcessSettings ---
    /// UE5 `AutoExposureBias` + `GlobalExposureCompensationOffset` in EV100 stops (`0.0` -> neutral `1.08x` ACES baseline).
    pub exposure_ev100: f32,
    /// UE5 `BloomIntensity` weight (`0.0` -> `0.14` default).
    pub bloom_intensity: f32,
    /// UE5 `AmbientOcclusionIntensity` scalar (`0.0` -> `1.0` default).
    pub ao_intensity: f32,
}

/// Sanitized, guaranteed-finite physical environment parameters ready for `LiveFrameUniform`
/// and `VolumetricCloudUniforms`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ResolvedFrameParams {
    pub sun_intensity: f32,
    pub sun_color_rgb: [f32; 3],
    pub sky_intensity: f32,
    pub sky_zenith_rgb: [f32; 3],
    pub sky_horizon_rgb: [f32; 3],
    pub lower_hemisphere_rgb: [f32; 3],
    pub fog_density: f32,
    pub fog_height_falloff: f32,
    pub fog_inscattering_rgb: [f32; 3],
    pub fog_start_distance_cm: f32,
    pub cloud_bottom_km: f32,
    pub cloud_height_km: f32,
    pub exposure_ev100: f32,
    pub linear_exposure: f32,
    pub bloom_intensity: f32,
    pub ao_intensity: f32,
}

impl LiveFrameParams {
    pub const DEFAULT_SUN_INTENSITY: f32 = 4.0;
    pub const DEFAULT_SUN_COLOR_RGB: [f32; 3] = [1.0, 0.94, 0.84];
    pub const DEFAULT_SKY_INTENSITY: f32 = 1.20;
    pub const DEFAULT_SKY_ZENITH_RGB: [f32; 3] = [0.15, 0.44, 0.61];
    pub const DEFAULT_SKY_HORIZON_RGB: [f32; 3] = [0.84, 0.88, 0.80];
    pub const DEFAULT_LOWER_HEMISPHERE_RGB: [f32; 3] = [0.46, 0.34, 0.21];
    pub const DEFAULT_FOG_DENSITY: f32 = 0.018;
    pub const DEFAULT_FOG_HEIGHT_FALLOFF: f32 = 0.20;
    pub const DEFAULT_FOG_INSCATTERING_RGB: [f32; 3] = [0.66, 0.78, 0.82];
    pub const DEFAULT_FOG_START_DISTANCE_CM: f32 = 3_500.0;
    pub const DEFAULT_CLOUD_BOTTOM_KM: f32 = 1.20;
    pub const DEFAULT_CLOUD_HEIGHT_KM: f32 = 3.00;
    pub const DEFAULT_BASE_EXPOSURE: f32 = 1.08;
    pub const DEFAULT_BLOOM_INTENSITY: f32 = 0.14;
    pub const DEFAULT_AO_INTENSITY: f32 = 1.0;

    /// Returns explicit physical UE5 `TheIsland_WP` daylight defaults for every parameter.
    #[must_use]
    pub const fn island_daylight() -> Self {
        Self {
            sun_intensity: Self::DEFAULT_SUN_INTENSITY,
            sun_color_rgb: Self::DEFAULT_SUN_COLOR_RGB,
            sky_intensity: Self::DEFAULT_SKY_INTENSITY,
            sky_zenith_rgb: Self::DEFAULT_SKY_ZENITH_RGB,
            sky_horizon_rgb: Self::DEFAULT_SKY_HORIZON_RGB,
            lower_hemisphere_rgb: Self::DEFAULT_LOWER_HEMISPHERE_RGB,
            fog_density: Self::DEFAULT_FOG_DENSITY,
            fog_height_falloff: Self::DEFAULT_FOG_HEIGHT_FALLOFF,
            fog_inscattering_rgb: Self::DEFAULT_FOG_INSCATTERING_RGB,
            fog_start_distance: Self::DEFAULT_FOG_START_DISTANCE_CM,
            cloud_bottom_km: Self::DEFAULT_CLOUD_BOTTOM_KM,
            cloud_height_km: Self::DEFAULT_CLOUD_HEIGHT_KM,
            exposure_ev100: 0.0,
            bloom_intensity: Self::DEFAULT_BLOOM_INTENSITY,
            ao_intensity: Self::DEFAULT_AO_INTENSITY,
        }
    }

    /// Resolves unset (`0.0`) and non-finite fields to calibrated physical UE5 `TheIsland_WP`
    /// defaults, using `packet_sun_color` / `packet_sun_intensity` when the directional overrides
    /// on `LiveFrameParams` are unset.
    #[must_use]
    pub fn resolve(&self, packet_sun_color: [f32; 3], packet_sun_intensity: f32) -> ResolvedFrameParams {
        let sanitize_pos = |v: f32, default: f32, lo: f32, hi: f32| -> f32 {
            if v.is_finite() && v > 0.0 {
                v.clamp(lo, hi)
            } else {
                default
            }
        };
        let sanitize_rgb = |c: [f32; 3], default: [f32; 3]| -> [f32; 3] {
            if c.iter().all(|v| v.is_finite() && *v >= 0.0) && (c[0] + c[1] + c[2]) > 1e-5 {
                [c[0].clamp(0.0, 16.0), c[1].clamp(0.0, 16.0), c[2].clamp(0.0, 16.0)]
            } else {
                default
            }
        };

        let pkt_sun_int = if packet_sun_intensity.is_finite() && packet_sun_intensity >= 0.0 {
            packet_sun_intensity.clamp(0.0, 64.0)
        } else {
            Self::DEFAULT_SUN_INTENSITY
        };
        let sun_intensity = if self.sun_intensity.is_finite() && self.sun_intensity > 0.0 {
            self.sun_intensity.clamp(0.0, 64.0)
        } else {
            pkt_sun_int
        };
        let pkt_sun_col = sanitize_rgb(packet_sun_color, Self::DEFAULT_SUN_COLOR_RGB);
        let sun_color_rgb = sanitize_rgb(self.sun_color_rgb, pkt_sun_col);

        let sky_intensity = sanitize_pos(self.sky_intensity, Self::DEFAULT_SKY_INTENSITY, 0.05, 8.0);
        let sky_zenith_rgb = sanitize_rgb(self.sky_zenith_rgb, Self::DEFAULT_SKY_ZENITH_RGB);
        let sky_horizon_rgb = sanitize_rgb(self.sky_horizon_rgb, Self::DEFAULT_SKY_HORIZON_RGB);
        let lower_hemisphere_rgb = sanitize_rgb(self.lower_hemisphere_rgb, Self::DEFAULT_LOWER_HEMISPHERE_RGB);

        let fog_density = sanitize_pos(self.fog_density, Self::DEFAULT_FOG_DENSITY, 1e-5, 0.5);
        let fog_height_falloff = sanitize_pos(self.fog_height_falloff, Self::DEFAULT_FOG_HEIGHT_FALLOFF, 0.005, 4.0);
        let fog_inscattering_rgb = sanitize_rgb(self.fog_inscattering_rgb, Self::DEFAULT_FOG_INSCATTERING_RGB);
        let fog_start_distance_cm = sanitize_pos(
            self.fog_start_distance,
            Self::DEFAULT_FOG_START_DISTANCE_CM,
            0.0,
            200_000.0,
        );

        let cloud_bottom_km = sanitize_pos(self.cloud_bottom_km, Self::DEFAULT_CLOUD_BOTTOM_KM, 0.1, 20.0);
        let cloud_height_km = sanitize_pos(self.cloud_height_km, Self::DEFAULT_CLOUD_HEIGHT_KM, 0.2, 20.0);

        let exposure_ev100 = if self.exposure_ev100.is_finite() {
            self.exposure_ev100.clamp(-6.0, 6.0)
        } else {
            0.0
        };
        let linear_exposure = (Self::DEFAULT_BASE_EXPOSURE * 2.0_f32.powf(exposure_ev100)).clamp(0.05, 16.0);
        let bloom_intensity = sanitize_pos(self.bloom_intensity, Self::DEFAULT_BLOOM_INTENSITY, 0.0, 2.0);
        let ao_intensity = sanitize_pos(self.ao_intensity, Self::DEFAULT_AO_INTENSITY, 0.0, 2.0);

        ResolvedFrameParams {
            sun_intensity,
            sun_color_rgb,
            sky_intensity,
            sky_zenith_rgb,
            sky_horizon_rgb,
            lower_hemisphere_rgb,
            fog_density,
            fog_height_falloff,
            fog_inscattering_rgb,
            fog_start_distance_cm,
            cloud_bottom_km,
            cloud_height_km,
            exposure_ev100,
            linear_exposure,
            bloom_intensity,
            ao_intensity,
        }
    }
}

/// GPU frame uniform shared by shadow, PBR, terrain, sky, water, and post passes (576 bytes, 16B aligned).
/// Byte-for-byte matched to WGSL `struct FrameUniform` in `live.wgsl` (verified offline via `naga`).
///
/// Stage V2.3 tail (`sky_sh` + `sky_atmo_params`, appended after `post_params`):
/// the 9-coefficient Sky SH irradiance fit of the baked `SkyViewLUT` (sun-local
/// frame: x = sun azimuth, y = cross, z = up) plus `[sky_luminance, sh_scale,
/// sun_disc_scale, lut_valid]`. When `lut_valid < 0.5` (zero-filled by
/// [`build_live_frame_uniform`]) the shaders fall back to the legacy synthetic
/// sky gradient / analytic sun transmittance / hemisphere ambient.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Pod, Zeroable)]
pub struct LiveFrameUniform {
    pub view_proj: Mat4,
    pub inv_view_proj: Mat4,
    pub sun_view_proj: Mat4,
    pub sun_view_proj_near: Mat4,
    /// Unit vector pointing TOWARD the sun (Z-up world space) + sun intensity in `.w`.
    pub sun_dir_intensity: [f32; 4],
    /// Linear sun RGB + ACES linear exposure (`base_exposure * exp2(exposure_ev100)`) in `.w`.
    pub sun_color_exposure: [f32; 4],
    /// Zenith linear RGB + `time_seconds` in `.w`.
    pub sky_zenith_time: [f32; 4],
    /// Horizon linear RGB + UE5 `ExponentialHeightFog::FogDensity` in `.w`.
    pub sky_horizon_fog: [f32; 4],
    /// `[water_level_rel_z, water_enabled (0 or 1), camera_world_z, viewport_width]`.
    pub water_and_cam: [f32; 4],
    /// `[viewport_height, light_count_f32, slate_blend_mode_f32, encode_srgb_f32]`.
    pub viewport_and_lights: [f32; 4],
    /// Lower-hemisphere linear bounce RGB (`USkyLightComponent::LowerHemisphereColor`) + `sky_intensity` in `.w`.
    pub sky_lower_hemi_intensity: [f32; 4],
    /// UE5 `FogInscatteringLuminance` linear RGB + `FogHeightFalloff` in `.w`.
    pub fog_inscatter_falloff: [f32; 4],
    /// `[fog_start_distance_cm, cloud_bottom_m, cloud_top_m, cloud_coverage]`.
    pub fog_start_cloud_bounds: [f32; 4],
    /// `[exposure_ev100, bloom_intensity, ao_intensity, fog_origin_rel_z]`.
    pub post_params: [f32; 4],
    /// 9 Sky SH coefficients (RGB each, sun-local frame; `.w` unused padding).
    pub sky_sh: [[f32; 4]; 9],
    /// `[sky_luminance_factor, sh_irradiance_scale, sun_disc_scale, lut_valid (0/1)]`.
    pub sky_atmo_params: [f32; 4],
}

#[inline]
fn sanitize_mat4(m: Mat4) -> Mat4 {
    let mut out = m;
    for col in &mut out {
        for v in col {
            if !v.is_finite() {
                *v = 0.0;
            }
        }
    }
    out
}

#[inline]
fn sanitize_f32(v: f32, default: f32) -> f32 {
    if v.is_finite() {
        v
    } else {
        default
    }
}

/// Builds a sanitized, guaranteed-finite [`LiveFrameUniform`] from a [`LiveFramePacket`] and
/// [`LiveFrameParams`] (used by Pass 1–6 and offline numeric-hygiene/parity verification).
#[allow(clippy::too_many_arguments)]
#[must_use]
pub fn build_live_frame_uniform(
    packet: &LiveFramePacket,
    resolved: &ResolvedFrameParams,
    sun_dir: [f32; 3],
    sun_view_proj: Mat4,
    sun_view_proj_near: Mat4,
    viewport_width: u32,
    viewport_height: u32,
    slate_blend_mode: u32,
    encode_srgb: bool,
) -> LiveFrameUniform {
    let sdir = normalize3(sun_dir);
    let safe_time = sanitize_f32(packet.time_seconds, 0.0);
    let safe_water_z = sanitize_f32(packet.water_level_rel_z, -1000.0);
    let safe_cam_z = sanitize_f32(packet.camera_world_z, 0.0);
    let cloud_bottom_m = resolved.cloud_bottom_km * 1000.0;
    let cloud_top_m = (resolved.cloud_bottom_km + resolved.cloud_height_km) * 1000.0;
    LiveFrameUniform {
        view_proj: sanitize_mat4(packet.view_projection),
        inv_view_proj: sanitize_mat4(packet.inv_view_projection),
        sun_view_proj: sanitize_mat4(sun_view_proj),
        sun_view_proj_near: sanitize_mat4(sun_view_proj_near),
        sun_dir_intensity: [sdir[0], sdir[1], sdir[2], resolved.sun_intensity],
        sun_color_exposure: [
            resolved.sun_color_rgb[0],
            resolved.sun_color_rgb[1],
            resolved.sun_color_rgb[2],
            resolved.linear_exposure,
        ],
        sky_zenith_time: [
            resolved.sky_zenith_rgb[0],
            resolved.sky_zenith_rgb[1],
            resolved.sky_zenith_rgb[2],
            safe_time,
        ],
        sky_horizon_fog: [
            resolved.sky_horizon_rgb[0],
            resolved.sky_horizon_rgb[1],
            resolved.sky_horizon_rgb[2],
            resolved.fog_density,
        ],
        water_and_cam: [
            safe_water_z,
            if packet.water_enabled { 1.0 } else { 0.0 },
            safe_cam_z,
            viewport_width.max(1) as f32,
        ],
        viewport_and_lights: [
            viewport_height.max(1) as f32,
            packet.lights.len() as f32,
            slate_blend_mode as f32,
            if encode_srgb { 1.0 } else { 0.0 },
        ],
        sky_lower_hemi_intensity: [
            resolved.lower_hemisphere_rgb[0],
            resolved.lower_hemisphere_rgb[1],
            resolved.lower_hemisphere_rgb[2],
            resolved.sky_intensity,
        ],
        fog_inscatter_falloff: [
            resolved.fog_inscattering_rgb[0],
            resolved.fog_inscattering_rgb[1],
            resolved.fog_inscattering_rgb[2],
            resolved.fog_height_falloff,
        ],
        fog_start_cloud_bounds: [resolved.fog_start_distance_cm, cloud_bottom_m, cloud_top_m, 0.44],
        post_params: [
            resolved.exposure_ev100,
            resolved.bloom_intensity,
            resolved.ao_intensity,
            if packet.water_enabled {
                safe_water_z.min(0.0)
            } else {
                0.0
            },
        ],
        // Zero-filled: `sky_atmo_params.w = 0` selects the shader legacy fallback
        // until the backend fills the baked Sky SH via `fill_sky_atmosphere`.
        sky_sh: [[0.0; 4]; 9],
        sky_atmo_params: [0.0; 4],
    }
}

/// Base multiplier converting captured-UE5-scale `SkyViewLUT` radiance (baked at
/// `sun_irradiance = 1.0`, mean RGB ~[0.15, 0.22, 0.33]) into the live scene HDR
/// scale (captured `scene_color_hdr` clear-sky radiance ~[0.55, 1.15, 1.39] at
/// 20–35° elevation). Calibrated on `island-snapshot.arkvksp2` (sun elev 35.1°).
pub(crate) const SKY_LUMINANCE_BASE: f32 = 2.3;
/// Scale applied to the raw SH irradiance (`sum c_k Y_k A_k`, up-normal value
/// ~[0.44, 0.77, 1.31] for the island bake) to land diffuse sky irradiance on the
/// same magnitude the legacy hemisphere ambient used (~[0.28, 0.39, 0.40]).
pub(crate) const SKY_SH_SCALE_BASE: f32 = 0.25;
/// Sun-disc radiance scale (multiplied in-shader by transmittance, sun color and
/// the soft-capped effective sun intensity).
pub(crate) const SKY_SUN_DISC_SCALE: f32 = 1.5;

/// Derives `[sky_luminance_factor, sh_irradiance_scale, sun_disc_scale]` from the
/// sanitized live parameters: sky luminance tracks SkyLight intensity and the
/// directional sun intensity (relative to the `4.0` calibration point), the SH
/// scale tracks SkyLight intensity only.
#[must_use]
pub fn sky_atmo_factors(resolved: &ResolvedFrameParams) -> [f32; 3] {
    let sky_rel = (resolved.sky_intensity / LiveFrameParams::DEFAULT_SKY_INTENSITY).clamp(0.05, 8.0);
    let sun_rel = (resolved.sun_intensity / LiveFrameParams::DEFAULT_SUN_INTENSITY).clamp(0.25, 1.75);
    [
        SKY_LUMINANCE_BASE * sky_rel * sun_rel,
        SKY_SH_SCALE_BASE * sky_rel,
        SKY_SUN_DISC_SCALE,
    ]
}

/// Fills the Stage V2.3 Sky SH + atmosphere factors into a built [`LiveFrameUniform`]
/// (sanitizing every value so the E008 no-non-finite invariant holds).
pub fn fill_sky_atmosphere(uniform: &mut LiveFrameUniform, sh: &crate::sky_atmosphere::SkySh, factors: [f32; 3]) {
    let clean = |v: f32, max: f32| if v.is_finite() { v.clamp(-max, max) } else { 0.0 };
    for (dst, coeff) in uniform.sky_sh.iter_mut().zip(sh.iter()) {
        *dst = [clean(coeff[0], 64.0), clean(coeff[1], 64.0), clean(coeff[2], 64.0), 0.0];
    }
    uniform.sky_atmo_params = [
        clean(factors[0], 64.0).max(0.0),
        clean(factors[1], 64.0).max(0.0),
        clean(factors[2], 64.0).max(0.0),
        1.0,
    ];
}

/// Conservative distance-based shadow culling predicate for one static instance (camera-relative
/// cm): cull only when the caster is far beyond the inner cascade (`dist > 3/4` of the cascade
/// half-extent) AND sub-texel from the shadow camera (`radius/dist < 1/map_size`, i.e. its
/// angular radius is below half a shadow texel at the cascade edge). Near-camera and large
/// casters are never culled; non-finite/degenerate inputs keep the caster. Units: cm.
#[must_use]
pub fn shadow_instance_culled(dist_cm: f32, radius_cm: f32, cascade_half_cm: f32, map_size: f32) -> bool {
    if !dist_cm.is_finite()
        || !radius_cm.is_finite()
        || !cascade_half_cm.is_finite()
        || !map_size.is_finite()
        || dist_cm <= 0.0
        || radius_cm < 0.0
        || cascade_half_cm <= 0.0
        || map_size <= 0.0
    {
        return false;
    }
    dist_cm > 0.75 * cascade_half_cm && radius_cm / dist_cm < 1.0 / map_size
}

impl LiveBackend {
    /// Updates live UE5 lighting/atmosphere/fog/cloud/exposure parameters consumed by subsequent
    /// [`LiveBackend::render`] and [`LiveBackend::render_to_interop_swapchain`] calls.
    #[inline]
    pub fn set_frame_params(&mut self, params: LiveFrameParams) {
        self.frame_params = params;
    }

    /// Returns the currently configured [`LiveFrameParams`].
    #[inline]
    #[must_use]
    pub fn frame_params(&self) -> LiveFrameParams {
        self.frame_params
    }
}

pub(crate) fn normalize3(v: [f32; 3]) -> [f32; 3] {
    if v.iter().all(|c| c.is_finite()) {
        let len = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
        if len > 1e-5 && len.is_finite() {
            return [v[0] / len, v[1] / len, v[2] / len];
        }
    }
    [0.45, -0.35, 0.82]
}

fn cross3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn dot3(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

/// Camera-centered orthographic sun view-projection matrix for Z-up world coordinates (`[0, 1]` Z depth).
pub fn build_sun_ortho_zup(sun_dir_to_sun: [f32; 3], half_extent: f32, depth_range: f32) -> Mat4 {
    let forward = normalize3([-sun_dir_to_sun[0], -sun_dir_to_sun[1], -sun_dir_to_sun[2]]);
    let up_hint = if forward[2].abs() > 0.95 {
        [0.0, 1.0, 0.0]
    } else {
        [0.0, 0.0, 1.0]
    };
    let right = normalize3(cross3(up_hint, forward));
    let up = cross3(forward, right);
    let eye = [
        sun_dir_to_sun[0] * depth_range * 0.5,
        sun_dir_to_sun[1] * depth_range * 0.5,
        sun_dir_to_sun[2] * depth_range * 0.5,
    ];
    // Column-major view matrix mapping world -> sun view (+Z along forward into scene)
    let view: Mat4 = [
        [right[0], up[0], forward[0], 0.0],
        [right[1], up[1], forward[1], 0.0],
        [right[2], up[2], forward[2], 0.0],
        [-dot3(right, eye), -dot3(up, eye), -dot3(forward, eye), 1.0],
    ];
    let inv_e = 1.0 / half_extent.max(1.0);
    let inv_d = 1.0 / depth_range.max(1.0);
    let ortho: Mat4 = [
        [inv_e, 0.0, 0.0, 0.0],
        [0.0, inv_e, 0.0, 0.0],
        [0.0, 0.0, inv_d, 0.0],
        [0.0, 0.0, 0.0, 1.0],
    ];
    mat4_mul(&ortho, &view)
}

/// Invert a general 4x4 column-major matrix (used once per frame for exact sky/water ray reconstruction).
pub fn mat4_inverse(m: &Mat4) -> Option<Mat4> {
    let mut a = [[0.0f64; 8]; 4];
    for r in 0..4 {
        for c in 0..4 {
            a[r][c] = f64::from(m[c][r]);
        }
        a[r][r + 4] = 1.0;
    }
    for col in 0..4 {
        let mut pivot = col;
        let mut best = a[col][col].abs();
        for r in (col + 1)..4 {
            let v = a[r][col].abs();
            if v > best {
                best = v;
                pivot = r;
            }
        }
        if best < 1e-18 {
            return None;
        }
        a.swap(col, pivot);
        let div = a[col][col];
        for c in col..8 {
            a[col][c] /= div;
        }
        for r in 0..4 {
            if r == col {
                continue;
            }
            let factor = a[r][col];
            for c in col..8 {
                a[r][c] -= factor * a[col][c];
            }
        }
    }
    let mut out = [[0.0f32; 4]; 4];
    for r in 0..4 {
        for c in 0..4 {
            out[c][r] = a[r][c + 4] as f32;
        }
    }
    Some(out)
}

pub(crate) fn build_water_grid(divisions: usize, half_extent: f32) -> (Vec<[f32; 3]>, Vec<u32>) {
    let n = divisions + 1;
    let mut verts = Vec::with_capacity(n * n);
    for iy in 0..n {
        let fy = (iy as f32 / divisions as f32) * 2.0 - 1.0;
        // Non-linear spacing concentrates vertices near the camera while stretching to ±half_extent!
        let y = fy.signum() * fy * fy * half_extent;
        for ix in 0..n {
            let fx = (ix as f32 / divisions as f32) * 2.0 - 1.0;
            let x = fx.signum() * fx * fx * half_extent;
            verts.push([x, y, 0.0]);
        }
    }
    let mut indices = Vec::with_capacity(divisions * divisions * 6);
    for iy in 0..divisions {
        for ix in 0..divisions {
            let i00 = (iy * n + ix) as u32;
            let i10 = (iy * n + ix + 1) as u32;
            let i01 = ((iy + 1) * n + ix) as u32;
            let i11 = ((iy + 1) * n + ix + 1) as u32;
            indices.extend_from_slice(&[i00, i01, i10, i10, i01, i11]);
        }
    }
    (verts, indices)
}

//! `LiveSceneLightingPod` -> `LiveFrameParams` sync and water/atmosphere resolution.

use super::*;

/// Converts a live UE 5.8.3 [`LiveSceneLightingPod`] into [`LiveFrameParams`] consumed by
/// `LiveBackend::set_frame_params` (and `LiveFrameUniform` / `VolumetricCloudUniforms`).
///
/// Unset components (missing `SCENE_LIGHTING_HAS_*` flags) or non-finite values remain `0.0` so
/// [`LiveFrameParams::resolve`] fills them with calibrated physical `TheIsland_WP` defaults.
#[must_use]
pub fn live_frame_params_from_scene_lighting(pod: &LiveSceneLightingPod) -> LiveFrameParams {
    let mut params = LiveFrameParams::default();

    if pod.has_flag(SCENE_LIGHTING_HAS_SUN) {
        if pod.sun_intensity.is_finite() && pod.sun_intensity > 0.0 {
            params.sun_intensity = pod.sun_intensity;
        }
        if valid_positive_rgb(pod.sun_color) {
            params.sun_color_rgb = pod.sun_color;
        }
    }

    let atmo_factor = if pod.has_flag(SCENE_LIGHTING_HAS_SKY_ATMOSPHERE) && valid_positive_rgb(pod.sky_luminance_factor)
    {
        Some(pod.sky_luminance_factor)
    } else {
        None
    };

    if pod.has_flag(SCENE_LIGHTING_HAS_SKY_LIGHT) {
        if pod.sky_intensity.is_finite() && pod.sky_intensity > 0.0 {
            params.sky_intensity = pod.sky_intensity;
        }
        if valid_positive_rgb(pod.sky_color) {
            let f = atmo_factor.unwrap_or([1.0, 1.0, 1.0]);
            let max_c = pod.sky_color[0].max(pod.sky_color[1]).max(pod.sky_color[2]).max(1e-5);
            let min_c = pod.sky_color[0].min(pod.sky_color[1]).min(pod.sky_color[2]);
            let sat = (max_c - min_c) / max_c;
            if sat < 0.08 {
                // UE5 USkyLightComponent::LightColor defaults to neutral white [1,1,1] as a
                // tint multiplier on USkyAtmosphere's real-time Rayleigh capture — never overwrite
                // tropical blue sky zenith with flat white!
                params.sky_zenith_rgb = [
                    LiveFrameParams::DEFAULT_SKY_ZENITH_RGB[0] * pod.sky_color[0] * f[0],
                    LiveFrameParams::DEFAULT_SKY_ZENITH_RGB[1] * pod.sky_color[1] * f[1],
                    LiveFrameParams::DEFAULT_SKY_ZENITH_RGB[2] * pod.sky_color[2] * f[2],
                ];
            } else {
                params.sky_zenith_rgb = [
                    pod.sky_color[0] * f[0],
                    pod.sky_color[1] * f[1],
                    pod.sky_color[2] * f[2],
                ];
            }
        }
        if valid_positive_rgb(pod.sky_lower_hemisphere_color) {
            params.lower_hemisphere_rgb = pod.sky_lower_hemisphere_color;
        }
    } else if let Some(f) = atmo_factor {
        params.sky_zenith_rgb = [
            LiveFrameParams::DEFAULT_SKY_ZENITH_RGB[0] * f[0],
            LiveFrameParams::DEFAULT_SKY_ZENITH_RGB[1] * f[1],
            LiveFrameParams::DEFAULT_SKY_ZENITH_RGB[2] * f[2],
        ];
    }

    if pod.has_flag(SCENE_LIGHTING_HAS_HEIGHT_FOG) {
        if pod.fog_density.is_finite() && pod.fog_density > 0.0 {
            params.fog_density = pod.fog_density;
        }
        if pod.fog_height_falloff.is_finite() && pod.fog_height_falloff > 0.0 {
            params.fog_height_falloff = pod.fog_height_falloff;
        }
        if valid_positive_rgb(pod.fog_color) {
            params.fog_inscattering_rgb = pod.fog_color;
            let f = atmo_factor.unwrap_or([1.0, 1.0, 1.0]);
            params.sky_horizon_rgb = [
                pod.fog_color[0] * f[0],
                pod.fog_color[1] * f[1],
                pod.fog_color[2] * f[2],
            ];
        }
        if pod.fog_start_distance.is_finite() && pod.fog_start_distance > 0.0 {
            params.fog_start_distance = pod.fog_start_distance;
        }
    }

    if !valid_positive_rgb(params.sky_horizon_rgb) {
        if pod.has_flag(SCENE_LIGHTING_HAS_SKY_LIGHT) && valid_positive_rgb(pod.sky_color) {
            let f = atmo_factor.unwrap_or([1.0, 1.0, 1.0]);
            params.sky_horizon_rgb = [
                (pod.sky_color[0] * 0.6 + LiveFrameParams::DEFAULT_SKY_HORIZON_RGB[0] * 0.4) * f[0],
                (pod.sky_color[1] * 0.6 + LiveFrameParams::DEFAULT_SKY_HORIZON_RGB[1] * 0.4) * f[1],
                (pod.sky_color[2] * 0.6 + LiveFrameParams::DEFAULT_SKY_HORIZON_RGB[2] * 0.4) * f[2],
            ];
        } else if let Some(f) = atmo_factor {
            params.sky_horizon_rgb = [
                LiveFrameParams::DEFAULT_SKY_HORIZON_RGB[0] * f[0],
                LiveFrameParams::DEFAULT_SKY_HORIZON_RGB[1] * f[1],
                LiveFrameParams::DEFAULT_SKY_HORIZON_RGB[2] * f[2],
            ];
        }
    }

    if pod.has_flag(SCENE_LIGHTING_HAS_VOLUMETRIC_CLOUD) {
        if pod.cloud_bottom_km.is_finite() && pod.cloud_bottom_km > 0.0 {
            params.cloud_bottom_km = pod.cloud_bottom_km;
        }
        if pod.cloud_height_km.is_finite() && pod.cloud_height_km > 0.0 {
            params.cloud_height_km = pod.cloud_height_km;
        }
    }

    if pod.has_flag(SCENE_LIGHTING_HAS_POST_PROCESS) {
        if pod.exposure_ev100.is_finite() {
            params.exposure_ev100 = pod.exposure_ev100;
        }
        if pod.bloom_intensity.is_finite() && pod.bloom_intensity > 0.0 {
            params.bloom_intensity = pod.bloom_intensity;
        }
    }

    // AO intensity defaults cleanly via LiveFrameParams::resolve() (1.0).
    params.ao_intensity = LiveFrameParams::DEFAULT_AO_INTENSITY;
    params
}

/// Converts resolved active Vulkan [`ResolvedFrameParams`] + directional sun + water plane Z into
/// `ark-render-lint`'s [`LightingState`] so `parity-audit.json` reflects the exact uniforms bound on GPU.
#[must_use]
pub(crate) fn lighting_state_from_resolved(
    resolved: &ResolvedFrameParams,
    sun_dir: [f32; 3],
    water_level_z: f32,
) -> LightingState {
    LightingState {
        sun_dir: normalize_finite_dir(sun_dir).unwrap_or([0.42, -0.32, 0.85]),
        sun_intensity: resolved.sun_intensity,
        sun_color: resolved.sun_color_rgb,
        sky_intensity: resolved.sky_intensity,
        fog_density: resolved.fog_density,
        fog_height_falloff: resolved.fog_height_falloff,
        cloud_bottom_km: resolved.cloud_bottom_km,
        cloud_height_km: resolved.cloud_height_km,
        exposure_ev100: resolved.exposure_ev100,
        water_level_z: if water_level_z.is_finite() { water_level_z } else { 0.0 },
    }
}

/// Active Vulkan shader/pass lighting constants matching `LiveFrameParams::default()`
/// so `parity-audit.json` reports the honest values actually bound on GPU.
pub(crate) fn default_vulkan_lighting_state() -> LightingState {
    let resolved = LiveFrameParams::default().resolve(
        LiveFrameParams::DEFAULT_SUN_COLOR_RGB,
        LiveFrameParams::DEFAULT_SUN_INTENSITY,
    );
    let mut state = lighting_state_from_resolved(&resolved, [0.42, -0.32, 0.85], 0.0);
    // Keep explicit reference to cloud shell constants to guarantee cloud default alignment.
    state.cloud_bottom_km = DEFAULT_CLOUD_BOTTOM_M / 1000.0;
    state.cloud_height_km = (DEFAULT_CLOUD_TOP_M - DEFAULT_CLOUD_BOTTOM_M) / 1000.0;
    state
}

impl LiveState {
    /// Applies a newly arrived live UE 5.8.3 [`LiveSceneLightingPod`] into `active_frame_params`,
    /// pushes it immediately to [`LiveBackend::set_frame_params`] when the Vulkan backend is live,
    /// and synchronizes `last_vulkan_lighting` so `build_parity_audit` reflects the exact GPU state.
    pub fn apply_scene_lighting(&mut self, pod: LiveSceneLightingPod) {
        self.scene_lighting = pod;
        if pod.has_flag(SCENE_LIGHTING_HAS_WATER_LEVEL) && pod.water_level_z.is_finite() {
            self.water_level_z = f64::from(pod.water_level_z);
            self.has_water_level = true;
        }
        let params = live_frame_params_from_scene_lighting(&pod);
        self.active_frame_params = params;
        if let Some(backend) = self.backend.as_mut() {
            backend.set_frame_params(params);
        }

        let sun_dir = if pod.has_flag(SCENE_LIGHTING_HAS_SUN) {
            normalize_finite_dir(pod.sun_dir).unwrap_or(self.last_vulkan_lighting.sun_dir)
        } else {
            self.last_vulkan_lighting.sun_dir
        };
        let fallback_sun_color = if pod.has_flag(SCENE_LIGHTING_HAS_SUN) && valid_positive_rgb(pod.sun_color) {
            pod.sun_color
        } else {
            self.last_vulkan_lighting.sun_color
        };
        let fallback_sun_intensity =
            if pod.has_flag(SCENE_LIGHTING_HAS_SUN) && pod.sun_intensity.is_finite() && pod.sun_intensity > 0.0 {
                pod.sun_intensity
            } else {
                self.last_vulkan_lighting.sun_intensity
            };
        let water_z = if pod.has_flag(SCENE_LIGHTING_HAS_WATER_LEVEL) && pod.water_level_z.is_finite() {
            pod.water_level_z
        } else if self.has_water_level && self.water_level_z.is_finite() {
            self.water_level_z as f32
        } else {
            self.last_vulkan_lighting.water_level_z
        };
        let resolved = params.resolve(fallback_sun_color, fallback_sun_intensity);
        self.last_vulkan_lighting = lighting_state_from_resolved(&resolved, sun_dir, water_z);
    }

    /// Returns the active [`LiveFrameParams`] pushed to Vulkan (preferring the live backend's
    /// bound state when initialized).
    #[inline]
    #[must_use]
    pub fn active_frame_params(&self) -> LiveFrameParams {
        self.backend
            .as_ref()
            .map(|b| b.frame_params())
            .unwrap_or(self.active_frame_params)
    }

    /// Extracts real UE5 multi-layer weightmaps (falling back cleanly to elevation/slope synthesis
    /// when raw weightmap mips are absent/CPU-stripped), uploads `semantic_splat_rgba8` per tile to
    /// `LiveBackend`, and caches deterministic `ULandscapeGrassType` beach/ground clutter batches.
    /// Runs at most once per unique `(component_ptr, heightmap_texture_ptr)` — zero steady-state cost!
    /// Resolves the active ocean water surface elevation in cm by preferring the lowest finite
    /// elevation among live `LiveSceneLightingPod`, submitted `water_level_z`, and any static
    /// ocean/water plane mesh in `static_index` so an inland lake/zone Z (`-5000.0`) never hides
    /// a lower ocean surface (`-14455.2`).
    pub(crate) fn resolve_water_plane_z(&self) -> Option<f64> {
        let mut best: Option<f64> = None;
        let mut consider = |z: f64| {
            if z.is_finite() {
                best = Some(match best {
                    Some(prev) => prev.min(z),
                    None => z,
                });
            }
        };
        if self.scene_lighting.has_flag(SCENE_LIGHTING_HAS_WATER_LEVEL) {
            consider(f64::from(self.scene_lighting.water_level_z));
        }
        if self.has_water_level {
            consider(self.water_level_z);
        }
        if let Some(z) = self.static_index.water_plane_z {
            consider(z);
        }
        best
    }
}

/// Resolves directional sun parameters preferring live UE 5.8.3 [`LiveSceneLightingPod`]
/// truth (`SCENE_LIGHTING_HAS_SUN`) over legacy clamped `LightPod` heuristics, while still
/// extracting all local point/spot lights from `lights`.
pub(crate) fn resolve_live_sun_and_lights(
    scene_lighting: &LiveSceneLightingPod,
    lights: &[LightPod],
    camera_origin: [f64; 3],
) -> ([f32; 3], [f32; 3], f32, Vec<LiveLight>) {
    let (mut sun_dir, mut sun_color, mut sun_intensity, local_lights) = extract_sun_and_lights(lights, camera_origin);
    if scene_lighting.has_flag(SCENE_LIGHTING_HAS_SUN) {
        if let Some(dir) = normalize_finite_dir(scene_lighting.sun_dir) {
            sun_dir = dir;
        }
        if valid_positive_rgb(scene_lighting.sun_color) {
            sun_color = scene_lighting.sun_color;
        }
        if scene_lighting.sun_intensity.is_finite() && scene_lighting.sun_intensity > 0.0 {
            sun_intensity = scene_lighting.sun_intensity;
        }
    }
    (sun_dir, sun_color, sun_intensity, local_lights)
}

pub(crate) fn extract_sun_and_lights(
    lights: &[LightPod],
    camera_origin: [f64; 3],
) -> ([f32; 3], [f32; 3], f32, Vec<LiveLight>) {
    let mut sun_dir = [0.42f32, -0.32, 0.85];
    let mut sun_color = [1.0f32, 0.94, 0.82];
    let mut sun_intensity = 4.2f32;
    let mut best_dir_intensity = -1.0f32;
    let mut local_lights = Vec::new();
    let has_explicit_dir = lights.iter().any(|l| l.visible != 0 && l._pad == 1);

    for light in lights {
        if light.visible == 0 {
            continue;
        }
        let rows = transform_rows(light.transform, camera_origin);
        let (_, t, _) = light.transform.to_camera_relative_f32(camera_origin);
        // Strictly select UDirectionalLightComponent (`_pad == 1`, e.g. `Sun`) so `USkyLightComponent`
        // (`_pad == 0`, `attenuation_radius == 0`) never hijacks the sun direction!
        let is_dir = if has_explicit_dir {
            light._pad == 1
        } else {
            light.attenuation_radius <= 0.0
        };
        if is_dir {
            let to_sun = [-rows[0][0], -rows[1][0], -rows[2][0]];
            let len = (to_sun[0] * to_sun[0] + to_sun[1] * to_sun[1] + to_sun[2] * to_sun[2]).sqrt();
            if len > 1e-4 && light.intensity > best_dir_intensity {
                let candidate = [to_sun[0] / len, to_sun[1] / len, to_sun[2] / len];
                if candidate[2] > 0.05 {
                    best_dir_intensity = light.intensity;
                    sun_dir = candidate;
                    let c = light.color_linear;
                    if c[0] + c[1] + c[2] > 0.1 {
                        let max_c = c[0].max(c[1]).max(c[2]).max(1e-3);
                        sun_color = [
                            (c[0] / max_c).clamp(0.4, 1.0),
                            (c[1] / max_c).clamp(0.4, 1.0),
                            (c[2] / max_c).clamp(0.4, 1.0),
                        ];
                    }
                    sun_intensity = (light.intensity.max(1.0) * 0.85).clamp(3.6, 5.2);
                }
            }
        } else if light.attenuation_radius > 0.0 {
            local_lights.push(LiveLight {
                position_radius: [t[0], t[1], t[2], light.attenuation_radius],
                direction_intensity: [
                    rows[0][0],
                    rows[1][0],
                    rows[2][0],
                    (light.intensity.max(0.0) / 5.0).min(3.0),
                ],
                color: light.color_linear,
            });
        }
    }
    (sun_dir, sun_color, sun_intensity, local_lights)
}

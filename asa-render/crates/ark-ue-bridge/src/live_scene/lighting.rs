//! Live `UDirectionalLight`/`USkyLight`/`USkyAtmosphere`/`UVolumetricCloud`/height-fog/
//! post-process truth extraction and ocean water-level resolution.

use ark_render_lint::ue5_scene_truth::{
    directional_light, exponential_height_fog, light_component, light_component_base, post_process_settings,
    post_process_volume, scene_component, sky_atmosphere, sky_light, volumetric_cloud,
};

use super::*;
use crate::MemoryReader;
use crate::host_abi::{
    LiveSceneLightingPod, SCENE_LIGHTING_HAS_FOG_ORIGIN_Z, SCENE_LIGHTING_HAS_HEIGHT_FOG,
    SCENE_LIGHTING_HAS_POST_PROCESS, SCENE_LIGHTING_HAS_SKY_ATMOSPHERE, SCENE_LIGHTING_HAS_SKY_LIGHT,
    SCENE_LIGHTING_HAS_SUN, SCENE_LIGHTING_HAS_VOLUMETRIC_CLOUD, SCENE_LIGHTING_HAS_WATER_LEVEL,
};

#[inline]
fn srgb_u8_to_linear(v: u8) -> f32 {
    let s = f32::from(v) / 255.0;
    if s <= 0.04045 {
        s / 12.92
    } else {
        ((s + 0.055) / 1.055).powf(2.4)
    }
}

/// Converts a Kelvin color temperature (`1000K..20000K`) into a normalized linear RGB tint
/// (matching UE5's white-balanced blackbody curve where `6500K ≈ [1.0, 1.0, 1.0]`).
fn kelvin_to_linear_rgb(kelvin: f32) -> [f32; 3] {
    let temp = kelvin.clamp(1_000.0, 20_000.0) / 100.0;
    let r = if temp <= 66.0 {
        1.0
    } else {
        (329.698_73 * (temp - 60.0).powf(-0.133_204_76) / 255.0).clamp(0.0, 1.0)
    };
    let g = if temp <= 66.0 {
        ((99.470_8 * temp.ln() - 161.119_57) / 255.0).clamp(0.0, 1.0)
    } else {
        (288.122_16 * (temp - 60.0).powf(-0.075_514_85) / 255.0).clamp(0.0, 1.0)
    };
    let b = if temp >= 66.0 {
        1.0
    } else if temp <= 19.0 {
        0.0
    } else {
        ((138.517_73 * (temp - 10.0).ln() - 305.044_8) / 255.0).clamp(0.0, 1.0)
    };
    // Approximate sRGB -> linear on blackbody curve
    [r.powf(2.2), g.powf(2.2), b.powf(2.2)]
}

fn read_linear_color(reader: &impl MemoryReader, addr: u64) -> Option<[f32; 4]> {
    let mut b = [0u8; 16];
    if !reader.read_bytes(addr, &mut b) {
        return None;
    }
    let c = [
        f32::from_le_bytes(b[0..4].try_into().unwrap()),
        f32::from_le_bytes(b[4..8].try_into().unwrap()),
        f32::from_le_bytes(b[8..12].try_into().unwrap()),
        f32::from_le_bytes(b[12..16].try_into().unwrap()),
    ];
    c.iter().all(|v| v.is_finite()).then_some(c)
}

fn read_fcolor_linear_rgb(reader: &impl MemoryReader, addr: u64) -> Option<[f32; 3]> {
    let mut bgra = [0u8; 4];
    if !reader.read_bytes(addr, &mut bgra) {
        return None;
    }
    Some([
        srgb_u8_to_linear(bgra[2]),
        srgb_u8_to_linear(bgra[1]),
        srgb_u8_to_linear(bgra[0]),
    ])
}

#[inline]
fn effective_light_intensity(intensity: f32, intensity_scale: f32, final_scale: f32) -> f32 {
    if !intensity.is_finite() {
        return 0.0;
    }
    if final_scale.is_finite() && final_scale > 0.0 {
        intensity * final_scale
    } else if intensity_scale.is_finite() && intensity_scale > 0.0 {
        intensity * intensity_scale
    } else {
        intensity
    }
}

fn quat_neg_x_axis_unit(q: [f64; 4]) -> Option<[f32; 3]> {
    if !q.iter().all(|v| v.is_finite()) {
        return None;
    }
    let [x, y, z, w] = q;
    let qlen2 = x * x + y * y + z * z + w * w;
    if qlen2 <= 1e-12 {
        return None;
    }
    let inv = qlen2.sqrt().recip();
    let (x, y, z, w) = (x * inv, y * inv, z * inv, w * inv);
    // UE5 directional light shines along local +X -> vector pointing toward the sun is -X.
    let fx = 1.0 - 2.0 * (y * y + z * z);
    let fy = 2.0 * (x * y + z * w);
    let fz = 2.0 * (x * z - y * w);
    let to_sun = [-fx as f32, -fy as f32, -fz as f32];
    let len = (to_sun[0] * to_sun[0] + to_sun[1] * to_sun[1] + to_sun[2] * to_sun[2]).sqrt();
    if len <= 1e-5 || !len.is_finite() {
        return None;
    }
    Some([to_sun[0] / len, to_sun[1] / len, to_sun[2] / len])
}

/// Extracted live ground truth from a UE 5.8.3 `UDirectionalLightComponent`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DirectionalLightTruth {
    pub sun_dir: [f32; 3],
    pub sun_intensity: f32,
    pub sun_color: [f32; 3],
    pub source_angle_deg: f32,
    pub is_atmosphere_sun: bool,
    pub atmosphere_sun_index: i32,
    pub affects_world: bool,
}

/// Extracted live ground truth from a UE 5.8.3 `USkyLightComponent`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SkyLightTruth {
    pub intensity: f32,
    pub color: [f32; 3],
    pub lower_hemisphere_color: [f32; 3],
    pub affects_world: bool,
}

/// Extracted live ground truth from a UE 5.8.3 `USkyAtmosphereComponent`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SkyAtmosphereTruth {
    pub bottom_radius_km: f32,
    pub atmosphere_height_km: f32,
    pub rayleigh_scattering_scale: f32,
    pub mie_scattering_scale: f32,
    pub mie_anisotropy: f32,
    pub sky_luminance_factor: [f32; 3],
    pub aerial_perspective_scale: f32,
}

/// Extracted live ground truth from a UE 5.8.3 `UVolumetricCloudComponent`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VolumetricCloudTruth {
    pub layer_bottom_km: f32,
    pub layer_height_km: f32,
    pub tracing_max_dist_km: f32,
    pub planet_radius_km: f32,
}

/// Extracted live ground truth from a UE 5.8.3 `UExponentialHeightFogComponent`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HeightFogTruth {
    pub priority: f32,
    pub fog_density: f32,
    pub fog_height_falloff: f32,
    pub fog_color: [f32; 3],
    pub fog_max_opacity: f32,
    pub start_distance: f32,
    pub fog_origin_z_cm: f32,
    pub volumetric_fog_enabled: bool,
}

/// Resolves the authoritative ocean water surface elevation in cm from discovered UE5 water sources.
///
/// Priority:
/// 1. Explicit `UWaterBodyOceanComponent` (lowest finite Z — authoritative ocean plane).
/// 2. Lowest finite Z across `UWaterBodyComponent` and `UWaterMeshComponent`:
///    - On `TheIsland_WP`, `AWaterZone`'s `UWaterMeshComponent` sits at `-5000.0 cm` (the zone
///      reference volume), while the ocean `UWaterBodyOceanComponent` / `UWaterBodyComponent` sits
///      at `-14455.2 cm`. Taking `min(body_z, mesh_z)` ensures neither an inland river/lake nor a
///      higher `AWaterZone` reference transform can ever override the true ocean surface!
/// 3. Fallback to `APostProcessVolume` (`bWaterPP`) lowest `MaterialWaterLineParameterValue`.
#[must_use]
pub fn resolve_ocean_water_level_z(
    water_ocean_z: Option<f64>,
    water_body_z: Option<f64>,
    water_mesh_z: Option<f64>,
    pp_waterline_z: Option<f64>,
) -> Option<f64> {
    let finite = |o: Option<f64>| o.filter(|z| z.is_finite());
    if let Some(oz) = finite(water_ocean_z) {
        return Some(oz);
    }
    match (finite(water_body_z), finite(water_mesh_z)) {
        (Some(bz), Some(mz)) => Some(bz.min(mz)),
        (Some(bz), None) => Some(bz),
        (None, Some(mz)) => Some(mz),
        (None, None) => finite(pp_waterline_z),
    }
}

/// Extracted live ground truth from a UE 5.8.3 `APostProcessVolume` actor.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PostProcessVolumeTruth {
    pub enabled: bool,
    pub unbound: bool,
    pub is_water_pp: bool,
    pub priority: f32,
    pub blend_weight: f32,
    pub exposure_ev100: f32,
    pub exposure_min_brightness: f32,
    pub exposure_max_brightness: f32,
    pub bloom_intensity: f32,
    pub film_slope: f32,
    pub film_toe: f32,
    pub film_shoulder: f32,
    pub film_black_clip: f32,
    pub film_white_clip: f32,
    pub white_temp: f32,
    pub white_tint: f32,
    pub vignette_intensity: f32,
    pub waterline_z: Option<f32>,
}

impl Default for PostProcessVolumeTruth {
    fn default() -> Self {
        Self {
            enabled: false,
            unbound: false,
            is_water_pp: false,
            priority: 0.0,
            blend_weight: 1.0,
            exposure_ev100: 0.0,
            exposure_min_brightness: 0.0,
            exposure_max_brightness: 0.0,
            bloom_intensity: 0.675,
            film_slope: 0.88,
            film_toe: 0.55,
            film_shoulder: 0.26,
            film_black_clip: 0.0,
            film_white_clip: 0.04,
            white_temp: 6500.0,
            white_tint: 0.0,
            vignette_intensity: 0.4,
            waterline_z: None,
        }
    }
}

/// Reads verified client UE 5.8.3 `UDirectionalLightComponent` ground truth using
/// `ark_render_lint::ue5_scene_truth::{scene_component, light_component_base, light_component, directional_light}`.
pub fn read_directional_light_truth(reader: &impl MemoryReader, component: u64) -> Option<DirectionalLightTruth> {
    let mut buf = [0u8; directional_light::CLASS_SIZE];
    if !reader.read_bytes(component, &mut buf) {
        return None;
    }
    let mem = SliceMemory::new(component, &buf);
    let layout = CLIENT_98_15_LAYOUT;
    let visible = mem
        .read_bool_bitfield(component, layout.scene_b_visible)
        .unwrap_or(true);
    let hidden = mem
        .read_bool_bitfield(component, layout.scene_b_hidden_in_game)
        .unwrap_or(false);
    if !visible || hidden {
        return None;
    }
    let affects_byte = mem
        .read_u8(component + light_component_base::B_AFFECTS_WORLD_OFFSET as u64)
        .unwrap_or(light_component_base::B_AFFECTS_WORLD_MASK);
    let affects_world = (affects_byte & light_component_base::B_AFFECTS_WORLD_MASK) != 0;

    let ex = SceneExtractor::client_98_15(&mem);
    let tr = ex.read_ftransform(component + scene_component::COMPONENT_TO_WORLD_NON_REFLECTED as u64)?;
    let sun_dir = quat_neg_x_axis_unit(tr.rotation_xyzw)?;

    let raw_intensity = mem
        .read_f32(component + light_component_base::INTENSITY as u64)?
        .max(0.0);
    let intensity_scale = mem
        .read_f32(component + light_component_base::INTENSITY_SCALE as u64)
        .unwrap_or(1.0);
    let final_scale = mem
        .read_f32(component + light_component_base::FINAL_INTENSITY_SCALE as u64)
        .unwrap_or(1.0);
    let sun_intensity = effective_light_intensity(raw_intensity, intensity_scale, final_scale);

    let mut sun_color =
        read_fcolor_linear_rgb(&mem, component + light_component_base::LIGHT_COLOR as u64).unwrap_or([1.0, 1.0, 1.0]);
    if sun_color[0] + sun_color[1] + sun_color[2] <= 1e-4 {
        if let Some(ci) = read_linear_color(&mem, component + light_component_base::COLOR_INTENSITY as u64) {
            if ci[0] + ci[1] + ci[2] > 1e-4 {
                let max_c = ci[0].max(ci[1]).max(ci[2]).max(1e-4);
                sun_color = [ci[0] / max_c, ci[1] / max_c, ci[2] / max_c];
            } else {
                sun_color = [1.0, 1.0, 1.0];
            }
        } else {
            sun_color = [1.0, 1.0, 1.0];
        }
    }
    let use_temp = (mem
        .read_u8(component + light_component::B_USE_TEMPERATURE_OFFSET as u64)
        .unwrap_or(0)
        & light_component::B_USE_TEMPERATURE_MASK)
        != 0;
    if use_temp {
        if let Some(temp_k) = mem.read_f32(component + light_component::TEMPERATURE as u64) {
            if temp_k.is_finite() && (1_000.0..=20_000.0).contains(&temp_k) {
                let kt = kelvin_to_linear_rgb(temp_k);
                sun_color = [sun_color[0] * kt[0], sun_color[1] * kt[1], sun_color[2] * kt[2]];
            }
        }
    }

    let source_angle_deg = mem
        .read_f32(component + directional_light::LIGHT_SOURCE_ANGLE as u64)
        .filter(|v| v.is_finite() && *v >= 0.0)
        .unwrap_or(0.5357);
    let atmo_flags = mem
        .read_u8(component + directional_light::B_ATMOSPHERE_SUN_LIGHT_OFFSET as u64)
        .unwrap_or(0);
    let is_atmosphere_sun = (atmo_flags
        & (directional_light::B_ATMOSPHERE_SUN_LIGHT_MASK | directional_light::B_USED_AS_ATMOSPHERE_SUN_LIGHT_MASK))
        != 0;
    let atmosphere_sun_index = mem
        .read_i32(component + directional_light::ATMOSPHERE_SUN_LIGHT_INDEX as u64)
        .unwrap_or(0);

    Some(DirectionalLightTruth {
        sun_dir,
        sun_intensity,
        sun_color,
        source_angle_deg,
        is_atmosphere_sun,
        atmosphere_sun_index,
        affects_world,
    })
}

/// Reads verified client UE 5.8.3 `USkyLightComponent` ground truth.
pub fn read_sky_light_truth(reader: &impl MemoryReader, component: u64) -> Option<SkyLightTruth> {
    let mut buf = [0u8; sky_light::CLASS_SIZE];
    if !reader.read_bytes(component, &mut buf) {
        return None;
    }
    let mem = SliceMemory::new(component, &buf);
    let layout = CLIENT_98_15_LAYOUT;
    let visible = mem
        .read_bool_bitfield(component, layout.scene_b_visible)
        .unwrap_or(true);
    let hidden = mem
        .read_bool_bitfield(component, layout.scene_b_hidden_in_game)
        .unwrap_or(false);
    if !visible || hidden {
        return None;
    }
    let affects_world = (mem
        .read_u8(component + light_component_base::B_AFFECTS_WORLD_OFFSET as u64)
        .unwrap_or(light_component_base::B_AFFECTS_WORLD_MASK)
        & light_component_base::B_AFFECTS_WORLD_MASK)
        != 0;
    let raw_intensity = mem.read_f32(component + sky_light::INTENSITY as u64)?;
    if !raw_intensity.is_finite() || raw_intensity < 0.0 {
        return None;
    }
    let intensity_scale = mem
        .read_f32(component + light_component_base::INTENSITY_SCALE as u64)
        .unwrap_or(1.0);
    let final_scale = mem
        .read_f32(component + light_component_base::FINAL_INTENSITY_SCALE as u64)
        .unwrap_or(1.0);
    let intensity = effective_light_intensity(raw_intensity, intensity_scale, final_scale);

    let mut color = read_fcolor_linear_rgb(&mem, component + sky_light::LIGHT_COLOR as u64).unwrap_or([1.0; 3]);
    if color[0] + color[1] + color[2] <= 1e-4 {
        if let Some(ci) = read_linear_color(&mem, component + light_component_base::COLOR_INTENSITY as u64) {
            if ci[0] + ci[1] + ci[2] > 1e-4 {
                color = [ci[0], ci[1], ci[2]];
            } else {
                color = [1.0, 1.0, 1.0];
            }
        } else {
            color = [1.0, 1.0, 1.0];
        }
    }
    let lower_hemisphere_color = read_linear_color(&mem, component + sky_light::LOWER_HEMISPHERE_COLOR as u64)
        .map(|c| [c[0], c[1], c[2]])
        .unwrap_or([0.0, 0.0, 0.0]);

    Some(SkyLightTruth {
        intensity,
        color,
        lower_hemisphere_color,
        affects_world,
    })
}

/// Reads verified client UE 5.8.3 `USkyAtmosphereComponent` ground truth.
pub fn read_sky_atmosphere_truth(reader: &impl MemoryReader, component: u64) -> Option<SkyAtmosphereTruth> {
    let mut buf = [0u8; sky_atmosphere::CLASS_SIZE];
    if !reader.read_bytes(component, &mut buf) {
        return None;
    }
    let mem = SliceMemory::new(component, &buf);
    let layout = CLIENT_98_15_LAYOUT;
    let visible = mem
        .read_bool_bitfield(component, layout.scene_b_visible)
        .unwrap_or(true);
    let hidden = mem
        .read_bool_bitfield(component, layout.scene_b_hidden_in_game)
        .unwrap_or(false);
    if !visible || hidden {
        return None;
    }
    let bottom_radius_km = mem
        .read_f32(component + sky_atmosphere::BOTTOM_RADIUS as u64)
        .filter(|v| v.is_finite() && *v > 0.0)?;
    let atmosphere_height_km = mem
        .read_f32(component + sky_atmosphere::ATMOSPHERE_HEIGHT as u64)
        .filter(|v| v.is_finite() && *v > 0.0)?;
    let rayleigh_scattering_scale = mem
        .read_f32(component + sky_atmosphere::RAYLEIGH_SCATTERING_SCALE as u64)
        .filter(|v| v.is_finite() && *v >= 0.0)
        .unwrap_or(0.0331);
    let mie_scattering_scale = mem
        .read_f32(component + sky_atmosphere::MIE_SCATTERING_SCALE as u64)
        .filter(|v| v.is_finite() && *v >= 0.0)
        .unwrap_or(0.003996);
    let mie_anisotropy = mem
        .read_f32(component + sky_atmosphere::MIE_ANISOTROPY as u64)
        .filter(|v| v.is_finite() && (-1.0..=1.0).contains(v))
        .unwrap_or(0.8);
    let sky_luminance_factor = read_linear_color(&mem, component + sky_atmosphere::SKY_LUMINANCE_FACTOR as u64)
        .map(|c| [c[0], c[1], c[2]])
        .unwrap_or([1.0, 1.0, 1.0]);
    let aerial_perspective_scale = mem
        .read_f32(component + sky_atmosphere::AERIAL_PERSPECTIVE_VIEW_DISTANCE_SCALE as u64)
        .filter(|v| v.is_finite() && *v >= 0.0)
        .unwrap_or(1.0);

    Some(SkyAtmosphereTruth {
        bottom_radius_km,
        atmosphere_height_km,
        rayleigh_scattering_scale,
        mie_scattering_scale,
        mie_anisotropy,
        sky_luminance_factor,
        aerial_perspective_scale,
    })
}

/// Reads verified client UE 5.8.3 `UVolumetricCloudComponent` ground truth.
pub fn read_volumetric_cloud_truth(reader: &impl MemoryReader, component: u64) -> Option<VolumetricCloudTruth> {
    let mut buf = [0u8; volumetric_cloud::CLASS_SIZE];
    if !reader.read_bytes(component, &mut buf) {
        return None;
    }
    let mem = SliceMemory::new(component, &buf);
    let layout = CLIENT_98_15_LAYOUT;
    let visible = mem
        .read_bool_bitfield(component, layout.scene_b_visible)
        .unwrap_or(true);
    let hidden = mem
        .read_bool_bitfield(component, layout.scene_b_hidden_in_game)
        .unwrap_or(false);
    if !visible || hidden {
        return None;
    }
    let layer_bottom_km = mem
        .read_f32(component + volumetric_cloud::LAYER_BOTTOM_ALTITUDE as u64)
        .filter(|v| v.is_finite() && *v >= 0.0)?;
    let layer_height_km = mem
        .read_f32(component + volumetric_cloud::LAYER_HEIGHT as u64)
        .filter(|v| v.is_finite() && *v > 0.0)?;
    let tracing_max_dist_km = mem
        .read_f32(component + volumetric_cloud::TRACING_MAX_DISTANCE as u64)
        .filter(|v| v.is_finite() && *v >= 0.0)
        .unwrap_or(50.0);
    let planet_radius_km = mem
        .read_f32(component + volumetric_cloud::PLANET_RADIUS as u64)
        .filter(|v| v.is_finite() && *v > 0.0)
        .unwrap_or(6360.0);

    Some(VolumetricCloudTruth {
        layer_bottom_km,
        layer_height_km,
        tracing_max_dist_km,
        planet_radius_km,
    })
}

/// Reads verified client UE 5.8.3 `UExponentialHeightFogComponent` ground truth.
pub fn read_exponential_height_fog_truth(reader: &impl MemoryReader, component: u64) -> Option<HeightFogTruth> {
    let mut buf = [0u8; exponential_height_fog::CLASS_SIZE];
    if !reader.read_bytes(component, &mut buf) {
        return None;
    }
    let mem = SliceMemory::new(component, &buf);
    let layout = CLIENT_98_15_LAYOUT;
    let visible = mem
        .read_bool_bitfield(component, layout.scene_b_visible)
        .unwrap_or(true);
    let hidden = mem
        .read_bool_bitfield(component, layout.scene_b_hidden_in_game)
        .unwrap_or(false);
    if !visible || hidden {
        return None;
    }
    let priority = mem
        .read_f32(component + 0x0298) // UExponentialHeightFogComponent::Priority (+0x0298)
        .filter(|v| v.is_finite())
        .unwrap_or(0.0);
    let fog_density = mem
        .read_f32(component + exponential_height_fog::FOG_DENSITY as u64)
        .filter(|v| v.is_finite() && *v >= 0.0)?;
    let fog_height_falloff = mem
        .read_f32(component + exponential_height_fog::FOG_HEIGHT_FALLOFF as u64)
        .filter(|v| v.is_finite() && *v >= 0.0)?;
    let ex = SceneExtractor::client_98_15(&mem);
    let fog_origin_z_cm = ex
        .read_ftransform(component + scene_component::COMPONENT_TO_WORLD_NON_REFLECTED as u64)
        .map(|tr| tr.translation_xyz[2] as f32)
        .filter(|z| z.is_finite())
        .unwrap_or(0.0);
    let lum = read_linear_color(
        &mem,
        component + exponential_height_fog::FOG_INSCATTERING_LUMINANCE as u64,
    );
    let col = read_linear_color(&mem, component + exponential_height_fog::FOG_INSCATTERING_COLOR as u64);
    let fog_color = lum
        .filter(|c| c[0] + c[1] + c[2] > 1e-5)
        .or(col)
        .map(|c| [c[0], c[1], c[2]])
        .unwrap_or([0.447, 0.638, 1.0]);
    let fog_max_opacity = mem
        .read_f32(component + exponential_height_fog::FOG_MAX_OPACITY as u64)
        .filter(|v| v.is_finite() && *v >= 0.0)
        .unwrap_or(1.0);
    let start_distance = mem
        .read_f32(component + exponential_height_fog::START_DISTANCE as u64)
        .filter(|v| v.is_finite() && *v >= 0.0)
        .unwrap_or(0.0);
    let volumetric_fog_enabled = mem
        .read_u8(component + exponential_height_fog::B_ENABLE_VOLUMETRIC_FOG as u64)
        .unwrap_or(0)
        != 0;

    Some(HeightFogTruth {
        priority,
        fog_density,
        fog_height_falloff,
        fog_color,
        fog_max_opacity,
        start_distance,
        fog_origin_z_cm,
        volumetric_fog_enabled,
    })
}

/// Reads verified client UE 5.8.3 `APostProcessVolume` exposure, tonemap, and waterline truth.
pub fn read_post_process_volume_truth(reader: &impl MemoryReader, actor: u64) -> Option<PostProcessVolumeTruth> {
    let flags = reader.read_u8(actor + post_process_volume::B_ENABLED_OFFSET as u64)?;
    let enabled = (flags & post_process_volume::B_ENABLED_MASK) != 0;
    let unbound = (flags & post_process_volume::B_UNBOUND_MASK) != 0;
    let priority = reader
        .read_f32(actor + post_process_volume::PRIORITY as u64)
        .filter(|v| v.is_finite())
        .unwrap_or(0.0);
    let blend_weight = reader
        .read_f32(actor + post_process_volume::BLEND_WEIGHT as u64)
        .filter(|v| v.is_finite())
        .unwrap_or(1.0);
    let settings = actor + post_process_volume::SETTINGS as u64;
    let auto_exposure_bias = reader
        .read_f32(settings + post_process_settings::AUTO_EXPOSURE_BIAS as u64)
        .filter(|v| v.is_finite())
        .unwrap_or(0.0);
    let global_exposure_offset = reader
        .read_f32(actor + post_process_volume::GLOBAL_EXPOSURE_COMPENSATION_OFFSET as u64)
        .filter(|v| v.is_finite())
        .unwrap_or(0.0);
    let exposure_min_brightness = reader
        .read_f32(settings + post_process_settings::AUTO_EXPOSURE_MIN_BRIGHTNESS as u64)
        .filter(|v| v.is_finite())
        .unwrap_or(0.0);
    let exposure_max_brightness = reader
        .read_f32(settings + post_process_settings::AUTO_EXPOSURE_MAX_BRIGHTNESS as u64)
        .filter(|v| v.is_finite())
        .unwrap_or(0.0);
    let bloom_intensity = reader
        .read_f32(settings + post_process_settings::BLOOM_INTENSITY as u64)
        .filter(|v| v.is_finite())
        .unwrap_or(0.675);
    let film_slope = reader
        .read_f32(settings + post_process_settings::FILM_SLOPE as u64)
        .filter(|v| v.is_finite() && *v > 0.0)
        .unwrap_or(0.88);
    let film_toe = reader
        .read_f32(settings + post_process_settings::FILM_TOE as u64)
        .filter(|v| v.is_finite())
        .unwrap_or(0.55);
    let film_shoulder = reader
        .read_f32(settings + post_process_settings::FILM_SHOULDER as u64)
        .filter(|v| v.is_finite())
        .unwrap_or(0.26);
    let film_black_clip = reader
        .read_f32(settings + post_process_settings::FILM_BLACK_CLIP as u64)
        .filter(|v| v.is_finite())
        .unwrap_or(0.0);
    let film_white_clip = reader
        .read_f32(settings + post_process_settings::FILM_WHITE_CLIP as u64)
        .filter(|v| v.is_finite())
        .unwrap_or(0.04);
    let white_temp = reader
        .read_f32(settings + post_process_settings::WHITE_TEMP as u64)
        .filter(|v| v.is_finite() && *v > 0.0)
        .unwrap_or(6500.0);
    let white_tint = reader
        .read_f32(settings + post_process_settings::WHITE_TINT as u64)
        .filter(|v| v.is_finite())
        .unwrap_or(0.0);
    let vignette_intensity = reader
        .read_f32(settings + post_process_settings::VIGNETTE_INTENSITY as u64)
        .filter(|v| v.is_finite())
        .unwrap_or(0.4);
    let is_water_pp = (reader
        .read_u8(actor + post_process_volume::B_WATER_PP_OFFSET as u64)
        .unwrap_or(0)
        & post_process_volume::B_WATER_PP_MASK)
        != 0;
    let waterline_z = reader
        .read_f32(actor + post_process_volume::MATERIAL_WATER_LINE_PARAMETER_VALUE as u64)
        .filter(|v| v.is_finite() && v.abs() > 1e-3);

    Some(PostProcessVolumeTruth {
        enabled,
        unbound,
        is_water_pp,
        priority,
        blend_weight,
        exposure_ev100: auto_exposure_bias + global_exposure_offset,
        exposure_min_brightness,
        exposure_max_brightness,
        bloom_intensity,
        film_slope,
        film_toe,
        film_shoulder,
        film_black_clip,
        film_white_clip,
        white_temp,
        white_tint,
        vignette_intensity,
        waterline_z,
    })
}

impl LiveSceneScratch {
    pub(super) fn refresh_scene_lighting(&mut self, reader: &impl MemoryReader) {
        let mut out = LiveSceneLightingPod::default();

        // 1. UDirectionalLightComponent: prefer active atmosphere sun (index 0, above horizon)
        //    with highest effective intensity, falling back to best active directional light.
        let mut best_sun: Option<(u8, f32, DirectionalLightTruth)> = None;
        for &ptr in &self.components.dir_light_ptrs {
            let Some(truth) = read_directional_light_truth(reader, ptr) else {
                continue;
            };
            if !truth.affects_world {
                continue;
            }
            let tier = if truth.is_atmosphere_sun && truth.atmosphere_sun_index == 0 && truth.sun_dir[2] > 0.0 {
                3
            } else if truth.is_atmosphere_sun && truth.atmosphere_sun_index == 0 {
                2
            } else if truth.sun_dir[2] > 0.0 {
                1
            } else {
                0
            };
            let take = match best_sun {
                None => true,
                Some((best_tier, best_int, _)) => {
                    tier > best_tier || (tier == best_tier && truth.sun_intensity > best_int)
                }
            };
            if take {
                best_sun = Some((tier, truth.sun_intensity, truth));
            }
        }
        if let Some((_, _, sun)) = best_sun {
            out.present_flags |= SCENE_LIGHTING_HAS_SUN;
            out.sun_atmosphere_index = sun.atmosphere_sun_index;
            out.sun_dir = sun.sun_dir;
            out.sun_intensity = sun.sun_intensity;
            out.sun_color = sun.sun_color;
            out.sun_source_angle_deg = sun.source_angle_deg;
        }

        // 2. USkyLightComponent
        let mut best_sky: Option<SkyLightTruth> = None;
        for &ptr in &self.components.sky_light_ptrs {
            let Some(sky) = read_sky_light_truth(reader, ptr) else {
                continue;
            };
            if !sky.affects_world {
                continue;
            }
            if best_sky.is_none_or(|prev| sky.intensity > prev.intensity) {
                best_sky = Some(sky);
            }
        }
        if let Some(sky) = best_sky {
            out.present_flags |= SCENE_LIGHTING_HAS_SKY_LIGHT;
            out.sky_intensity = sky.intensity;
            out.sky_color = sky.color;
            out.sky_lower_hemisphere_color = sky.lower_hemisphere_color;
        }

        // 3. USkyAtmosphereComponent
        for &ptr in &self.components.sky_atmosphere_ptrs {
            if let Some(atmo) = read_sky_atmosphere_truth(reader, ptr) {
                out.present_flags |= SCENE_LIGHTING_HAS_SKY_ATMOSPHERE;
                out.atmosphere_bottom_radius_km = atmo.bottom_radius_km;
                out.atmosphere_height_km = atmo.atmosphere_height_km;
                out.rayleigh_scattering_scale = atmo.rayleigh_scattering_scale;
                out.mie_scattering_scale = atmo.mie_scattering_scale;
                out.mie_anisotropy = atmo.mie_anisotropy;
                out.sky_luminance_factor = atmo.sky_luminance_factor;
                out.aerial_perspective_scale = atmo.aerial_perspective_scale;
                break;
            }
        }

        // 4. UVolumetricCloudComponent (prefer visible component with non-zero LayerBottomAltitude)
        let mut best_cloud: Option<VolumetricCloudTruth> = None;
        for &ptr in &self.components.volumetric_cloud_ptrs {
            let Some(cloud) = read_volumetric_cloud_truth(reader, ptr) else {
                continue;
            };
            let take = match best_cloud {
                None => true,
                Some(prev) => prev.layer_bottom_km <= 0.0 && cloud.layer_bottom_km > 0.0,
            };
            if take {
                best_cloud = Some(cloud);
                if cloud.layer_bottom_km > 0.0 {
                    break;
                }
            }
        }
        if let Some(cloud) = best_cloud {
            out.present_flags |= SCENE_LIGHTING_HAS_VOLUMETRIC_CLOUD;
            out.cloud_bottom_km = cloud.layer_bottom_km;
            out.cloud_height_km = cloud.layer_height_km;
            out.cloud_tracing_max_dist_km = cloud.tracing_max_dist_km;
            out.cloud_planet_radius_km = cloud.planet_radius_km;
        }

        // 5. UExponentialHeightFogComponent: prefer visible outdoor atmospheric fog
        //    (`0.0 < fog_density <= 0.5`) over dense cave/underwater fog volumes (`fog_density > 0.5`).
        //    Among outdoor fog components, prefer higher UE5 Priority, then clearer (lower) outdoor
        //    fog density so dense localized swamp/valley fog volumes do not override the main sky fog.
        const MAX_OUTDOOR_FOG_DENSITY: f32 = 0.5;
        let mut best_fog: Option<HeightFogTruth> = None;
        for &ptr in &self.components.height_fog_ptrs {
            let Some(fog) = read_exponential_height_fog_truth(reader, ptr) else {
                continue;
            };
            if fog.fog_density <= 0.0 {
                continue;
            }
            let fog_outdoor = fog.fog_density <= MAX_OUTDOOR_FOG_DENSITY;
            let take = match best_fog {
                None => true,
                Some(prev) => {
                    let prev_outdoor = prev.fog_density <= MAX_OUTDOOR_FOG_DENSITY;
                    match (fog_outdoor, prev_outdoor) {
                        (true, false) => true,
                        (false, true) => false,
                        (true, true) => {
                            if (fog.priority - prev.priority).abs() > 1e-4 {
                                fog.priority > prev.priority
                            } else {
                                fog.fog_density < prev.fog_density
                            }
                        }
                        (false, false) => fog.fog_density < prev.fog_density,
                    }
                }
            };
            if take {
                best_fog = Some(fog);
            }
        }
        if let Some(fog) = best_fog {
            out.present_flags |= SCENE_LIGHTING_HAS_HEIGHT_FOG;
            out.fog_density = fog.fog_density.min(MAX_OUTDOOR_FOG_DENSITY);
            out.fog_height_falloff = fog.fog_height_falloff;
            out.fog_max_opacity = fog.fog_max_opacity;
            out.fog_start_distance = fog.start_distance;
            out.fog_color = fog.fog_color;
            out.volumetric_fog_enabled = u32::from(fog.volumetric_fog_enabled);
            if fog.fog_origin_z_cm.is_finite() {
                out.fog_origin_z_cm = fog.fog_origin_z_cm;
                out.present_flags |= SCENE_LIGHTING_HAS_FOG_ORIGIN_Z;
            }
        }

        // 6. APostProcessVolume (prefer enabled, unbound, non-water volume with highest Priority)
        let mut best_pp: Option<(u8, f32, PostProcessVolumeTruth)> = None;
        let mut pp_waterline_z: Option<f32> = None;
        for &actor in &self.components.post_process_actors {
            let Some(pp) = read_post_process_volume_truth(reader, actor) else {
                continue;
            };
            if pp.is_water_pp {
                if let Some(wz) = pp.waterline_z {
                    pp_waterline_z = Some(match pp_waterline_z {
                        Some(prev) => prev.min(wz),
                        None => wz,
                    });
                }
            }
            if !pp.enabled || pp.blend_weight <= 0.0 {
                continue;
            }
            let tier = if pp.unbound && !pp.is_water_pp {
                2
            } else if pp.unbound {
                1
            } else {
                0
            };
            let take = match best_pp {
                None => true,
                Some((best_tier, best_prio, _)) => tier > best_tier || (tier == best_tier && pp.priority >= best_prio),
            };
            if take {
                best_pp = Some((tier, pp.priority, pp));
            }
        }
        if let Some((_, _, pp)) = best_pp {
            out.present_flags |= SCENE_LIGHTING_HAS_POST_PROCESS;
            out.exposure_ev100 = pp.exposure_ev100;
            out.exposure_min_brightness = pp.exposure_min_brightness;
            out.exposure_max_brightness = pp.exposure_max_brightness;
            out.post_process_priority = pp.priority;
            out.bloom_intensity = pp.bloom_intensity;
            out.film_slope = pp.film_slope;
        }

        // 7. Water surface Z: UWaterBodyOceanComponent authoritative, then lowest of
        //    (UWaterBodyComponent, UWaterMeshComponent), then APostProcessVolume waterline.
        let resolved_water_z = resolve_ocean_water_level_z(
            self.components.water_ocean_z,
            self.components.water_body_z,
            self.components.water_mesh_z,
            pp_waterline_z.map(f64::from),
        );
        if let Some(wz) = resolved_water_z {
            out.present_flags |= SCENE_LIGHTING_HAS_WATER_LEVEL;
            out.water_level_z = wz as f32;
            self.components.water_level_z = Some(wz);
        }

        self.components.scene_lighting = out;
    }
}

//! ASA 98.15 GameThread view-family and live world extraction.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use ark_render_lint::ue5_scene_truth::{
    directional_light, exponential_height_fog, light_component, light_component_base,
    post_process_settings, post_process_volume, scene_component, sky_atmosphere, sky_light,
    volumetric_cloud, water,
};

use crate::extract::{is_valid_user_range, TArrayHeader};
use crate::host_abi::{
    CameraSnapshot, LiveSceneLightingPod, LiveWorldSubmission, HOST_ABI_VERSION,
    SCENE_LIGHTING_HAS_FOG_ORIGIN_Z, SCENE_LIGHTING_HAS_HEIGHT_FOG,
    SCENE_LIGHTING_HAS_POST_PROCESS, SCENE_LIGHTING_HAS_SKY_ATMOSPHERE,
    SCENE_LIGHTING_HAS_SKY_LIGHT, SCENE_LIGHTING_HAS_SUN, SCENE_LIGHTING_HAS_VOLUMETRIC_CLOUD,
    SCENE_LIGHTING_HAS_WATER_LEVEL,
};
use crate::{
    InstancedStaticMeshBatchPod, LandscapeTilePod, LightPod, MemoryReader, SceneExtractor,
    SkeletalMeshPod, SliceMemory, StaticMeshInstancePod, WorldSnapshotHeader, CLIENT_98_15_LAYOUT,
};

const FAMILY_VIEWS: u64 = 0x08; // Draw at 0x02F2C0A3; family base rbp+2F0 at 0x02F2C5A6.
const FAMILY_SCENE: u64 = 0x40; // BeginRenderingViewFamilies at 0x04027029.
const VIEW_MATRICES: u64 = 0x3C0; // FSceneView constructor at 0x0350315F.
const PROJECTION_MATRIX: u64 = 0; // FViewMatrices constructor at 0x03501BDC.
const VIEW_MATRIX: u64 = 0x180; // FViewMatrices constructor at 0x03501ECA.
const VIEW_ORIGIN: u64 = 0x898; // FViewMatrices constructor at 0x035021B0.
const CLASS_PRIVATE: u64 = 0x10;
const SUPER_STRUCT: u64 = 0x40;
// The gather/clear paths in UWorld at 0x03129493 and 0x031295C9 select these
// three TArrays before the renderer drains them (0x04027099).
const END_OF_FRAME_COMPONENTS: [u64; 3] = [0x638, 0x648, 0x658];
const DISCOVERY_SLICE: Duration = Duration::from_micros(350);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ComponentKind {
    Scene,
    Static,
    Ism,
    Skeletal,
    Light,
    DirectionalLight,
    SkyLight,
    SkyAtmosphere,
    VolumetricCloud,
    ExponentialHeightFog,
    Landscape,
    LandscapeCollision,
    WaterMesh,
    WaterBodyOcean,
    WaterBody,
}

pub struct ComponentClasses {
    pub exe_base: u64,
    scene: u64,
    statics: u64,
    ism: u64,
    skeletal: u64,
    light: u64,
    directional_light: u64,
    sky_light: u64,
    sky_atmosphere: u64,
    volumetric_cloud: u64,
    exponential_height_fog: u64,
    post_process_volume: u64,
    landscape: u64,
    landscape_collision: u64,
    water_mesh: u64,
    water_body_ocean: u64,
    water_body: u64,
    water_body_actor: u64,
    shooter_character: u64,
}

impl ComponentClasses {
    /// Read registered UClass pointers from the fast paths of the compiled class getters.
    pub fn read(reader: &impl MemoryReader, base: u64) -> Option<Self> {
        let class = |rva| reader.read_u64(base + rva).filter(|p| *p != 0);
        Some(Self {
            exe_base: base,
            scene: class(0x0DED_6FC8)?,                             // 0x02CF662F.
            statics: class(0x0DED_9958)?,                           // 0x02D8945F.
            ism: class(0x0DEC_9470)?,                               // 0x029028FF.
            skeletal: class(0x0DED_86D0)?,                          // 0x02D1BD7F.
            light: class(0x0DED_66C0)?,                             // 0x02C9424F.
            directional_light: class(0x0DED_6C68).unwrap_or(0),     // 0x02C736CF.
            sky_light: class(0x0DED_8200).unwrap_or(0),             // 0x02D46B6F.
            sky_atmosphere: class(0x0DED_8298).unwrap_or(0),        // 0x02D4386F.
            volumetric_cloud: class(0x0DED_9618).unwrap_or(0),      // 0x02D9E3BF.
            exponential_height_fog: class(0x0DED_6B28).unwrap_or(0), // 0x02C7C17F.
            post_process_volume: class(0x0DEE_A8C0).unwrap_or(0),   // 0x03436E1F.
            landscape: class(0x0DF5_49C8).unwrap_or(0),             // 0x049D0BDF.
            landscape_collision: class(0x0DF5_4540).unwrap_or(0),   // 0x049B4DE0.
            water_mesh: class(0x0DF9_7DD0).unwrap_or(0),            // 0x0710C65F.
            water_body_ocean: class(0x0DF9_66D0).unwrap_or(0),      // 0x070F1A6F.
            water_body: class(0x0DF9_67F8).unwrap_or(0),            // 0x070E536F.
            water_body_actor: class(0x0DF9_6948).unwrap_or(0),      // 0x070E0E8F.
            shooter_character: class(0x0DF8_C7D0).unwrap_or(0),     // 0x05DE704F (AShooterCharacter::Mesh1P +0x21B0).
        })
    }

    fn is_subclass(&self, reader: &impl MemoryReader, mut class: u64, target: u64) -> bool {
        if target == 0 {
            return false;
        }
        for _ in 0..64 {
            if class == 0 {
                return false;
            }
            if class == target {
                return true;
            }
            class = match reader.read_u64(class.checked_add(SUPER_STRUCT).unwrap_or(0)) {
                Some(next) => next,
                None => return false,
            };
        }
        false
    }

    fn is_shooter_character(&self, reader: &impl MemoryReader, class: u64) -> bool {
        self.is_subclass(reader, class, self.shooter_character)
    }

    fn is_post_process_volume(&self, reader: &impl MemoryReader, class: u64) -> bool {
        self.is_subclass(reader, class, self.post_process_volume)
    }

    fn is_water_body_actor(&self, reader: &impl MemoryReader, class: u64) -> bool {
        self.is_subclass(reader, class, self.water_body_actor)
    }

    fn classify(&self, reader: &impl MemoryReader, mut class: u64) -> Option<ComponentKind> {
        for _ in 0..128 {
            match class {
                0 => break,
                cls if cls == self.ism => return Some(ComponentKind::Ism),
                cls if cls == self.statics => return Some(ComponentKind::Static),
                cls if cls == self.skeletal => return Some(ComponentKind::Skeletal),
                cls if self.directional_light != 0 && cls == self.directional_light => {
                    return Some(ComponentKind::DirectionalLight);
                }
                cls if self.sky_light != 0 && cls == self.sky_light => {
                    return Some(ComponentKind::SkyLight);
                }
                cls if cls == self.light => return Some(ComponentKind::Light),
                cls if self.sky_atmosphere != 0 && cls == self.sky_atmosphere => {
                    return Some(ComponentKind::SkyAtmosphere);
                }
                cls if self.volumetric_cloud != 0 && cls == self.volumetric_cloud => {
                    return Some(ComponentKind::VolumetricCloud);
                }
                cls if self.exponential_height_fog != 0 && cls == self.exponential_height_fog => {
                    return Some(ComponentKind::ExponentialHeightFog);
                }
                cls if self.landscape_collision != 0 && cls == self.landscape_collision => {
                    return Some(ComponentKind::LandscapeCollision);
                }
                cls if self.landscape_collision == 0
                    && self.landscape != 0
                    && cls == self.landscape =>
                {
                    return Some(ComponentKind::Landscape);
                }
                cls if self.water_mesh != 0 && cls == self.water_mesh => {
                    return Some(ComponentKind::WaterMesh);
                }
                cls if self.water_body_ocean != 0 && cls == self.water_body_ocean => {
                    return Some(ComponentKind::WaterBodyOcean);
                }
                cls if self.water_body != 0 && cls == self.water_body => {
                    return Some(ComponentKind::WaterBody);
                }
                cls if cls == self.scene => return Some(ComponentKind::Scene),
                _ => class = reader.read_u64(class.checked_add(SUPER_STRUCT)?)?,
            }
        }
        None
    }
}

fn read_doubles<const N: usize>(reader: &impl MemoryReader, address: u64) -> Option<[f64; N]> {
    let mut bytes = [0u8; 128];
    if !reader.read_bytes(address, bytes.get_mut(..N * 8)?) {
        return None;
    }
    let result =
        std::array::from_fn(|i| f64::from_le_bytes(bytes[i * 8..i * 8 + 8].try_into().unwrap()));
    result.iter().all(|v| v.is_finite()).then_some(result)
}

fn read_camera(reader: &impl MemoryReader, family: u64, scene: u64) -> Option<CameraSnapshot> {
    if scene == 0 || reader.read_u64(family.checked_add(FAMILY_SCENE)?)? != scene {
        return None;
    }
    let views = reader.read_tarray_header(family.checked_add(FAMILY_VIEWS)?)?;
    if views.num != 1 {
        return None;
    }
    let view = reader.read_u64(views.data)?.checked_add(VIEW_MATRICES)?;
    let origin = read_doubles(reader, view.checked_add(VIEW_ORIGIN)?)?;
    let projection = read_doubles(reader, view.checked_add(PROJECTION_MATRIX)?)?;
    let matrix: [f64; 16] = read_doubles(reader, view.checked_add(VIEW_MATRIX)?)?;
    if projection[0] <= 0.0 || projection[5] <= 0.0 || matrix[15] != 1.0 {
        return None;
    }
    Some(CameraSnapshot {
        origin,
        projection,
        view: matrix,
    })
}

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
    pub waterline_z: Option<f32>,
}

/// Reads verified client UE 5.8.3 `UDirectionalLightComponent` ground truth using
/// `ark_render_lint::ue5_scene_truth::{scene_component, light_component_base, light_component, directional_light}`.
pub fn read_directional_light_truth(
    reader: &impl MemoryReader,
    component: u64,
) -> Option<DirectionalLightTruth> {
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

    let mut sun_color = read_fcolor_linear_rgb(
        &mem,
        component + light_component_base::LIGHT_COLOR as u64,
    )
    .unwrap_or([1.0, 1.0, 1.0]);
    if sun_color[0] + sun_color[1] + sun_color[2] <= 1e-4 {
        if let Some(ci) =
            read_linear_color(&mem, component + light_component_base::COLOR_INTENSITY as u64)
        {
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
                sun_color = [
                    sun_color[0] * kt[0],
                    sun_color[1] * kt[1],
                    sun_color[2] * kt[2],
                ];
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
        & (directional_light::B_ATMOSPHERE_SUN_LIGHT_MASK
            | directional_light::B_USED_AS_ATMOSPHERE_SUN_LIGHT_MASK))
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

    let mut color =
        read_fcolor_linear_rgb(&mem, component + sky_light::LIGHT_COLOR as u64).unwrap_or([1.0; 3]);
    if color[0] + color[1] + color[2] <= 1e-4 {
        if let Some(ci) =
            read_linear_color(&mem, component + light_component_base::COLOR_INTENSITY as u64)
        {
            if ci[0] + ci[1] + ci[2] > 1e-4 {
                color = [ci[0], ci[1], ci[2]];
            } else {
                color = [1.0, 1.0, 1.0];
            }
        } else {
            color = [1.0, 1.0, 1.0];
        }
    }
    let lower_hemisphere_color = read_linear_color(
        &mem,
        component + sky_light::LOWER_HEMISPHERE_COLOR as u64,
    )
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
pub fn read_sky_atmosphere_truth(
    reader: &impl MemoryReader,
    component: u64,
) -> Option<SkyAtmosphereTruth> {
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
    let sky_luminance_factor = read_linear_color(
        &mem,
        component + sky_atmosphere::SKY_LUMINANCE_FACTOR as u64,
    )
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
pub fn read_volumetric_cloud_truth(
    reader: &impl MemoryReader,
    component: u64,
) -> Option<VolumetricCloudTruth> {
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
pub fn read_exponential_height_fog_truth(
    reader: &impl MemoryReader,
    component: u64,
) -> Option<HeightFogTruth> {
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
    let col = read_linear_color(
        &mem,
        component + exponential_height_fog::FOG_INSCATTERING_COLOR as u64,
    );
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
pub fn read_post_process_volume_truth(
    reader: &impl MemoryReader,
    actor: u64,
) -> Option<PostProcessVolumeTruth> {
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
        waterline_z,
    })
}

#[derive(Default)]
struct Components {
    statics: Vec<StaticMeshInstancePod>,
    ism: Vec<InstancedStaticMeshBatchPod>,
    skeletal: Vec<SkeletalMeshPod>,
    lights: Vec<LightPod>,
    landscapes: Vec<LandscapeTilePod>,
    water_ocean_z: Option<f64>,
    water_mesh_z: Option<f64>,
    water_body_z: Option<f64>,
    water_level_z: Option<f64>,
    dir_light_ptrs: Vec<u64>,
    sky_light_ptrs: Vec<u64>,
    sky_atmosphere_ptrs: Vec<u64>,
    volumetric_cloud_ptrs: Vec<u64>,
    height_fog_ptrs: Vec<u64>,
    post_process_actors: Vec<u64>,
    scene_lighting: LiveSceneLightingPod,
}

#[derive(Default)]
struct CachedLevel {
    header: TArrayHeader,
    next_actor: u32,
    scanned: bool,
    published: bool,
    seen: HashSet<u64>,
    pending: Vec<u64>,
    components: Components,
}

#[derive(Clone, Copy)]
enum ComponentSlot {
    Static(usize),
    Ism(usize),
    Skeletal(usize),
    Light(usize, bool),
    Landscape(usize, bool),
}

#[derive(Default)]
pub struct LiveSceneScratch {
    scene: (u64, u64, u64),
    active_levels: Vec<u64>,
    levels: HashMap<u64, CachedLevel>,
    kinds: HashMap<u64, Option<ComponentKind>>,
    slots: HashMap<u64, ComponentSlot>,
    components: Components,
    previous_slots: HashMap<u64, ComponentSlot>,
    previous_components: Components,
    dirty: Vec<u64>,
    needs_publish: bool,
    discovery_started: Option<Instant>,
    discovery_cpu: Duration,
    pub warmup_ms: f64,
    pub discovery_ms: f64,
    pub topology_rebuilt: bool,
}

impl LiveSceneScratch {
    fn add_pointers(reader: &impl MemoryReader, array: TArrayHeader, out: &mut Vec<u64>) {
        let mut part = [0; 512];
        for start in (0..array.num as usize).step_by(part.len() / 8) {
            let bytes = ((array.num as usize - start) * 8).min(part.len());
            let Some(address) = array.data.checked_add((start * 8) as u64) else {
                break;
            };
            if !reader.read_bytes(address, &mut part[..bytes]) {
                break;
            }
            out.extend(
                part[..bytes]
                    .chunks_exact(8)
                    .map(|p| u64::from_le_bytes(p.try_into().unwrap()))
                    .filter(|p| *p != 0),
            );
        }
    }

    fn collect_component(
        level: &mut CachedLevel,
        kinds: &mut HashMap<u64, Option<ComponentKind>>,
        reader: &impl MemoryReader,
        classes: &ComponentClasses,
        component: u64,
    ) {
        if !level.seen.insert(component) {
            return;
        }
        let layout = CLIENT_98_15_LAYOUT;
        let mut prefix = [0; CLIENT_98_15_LAYOUT.scene_attach_children + 16];
        if !reader.read_bytes(component, &mut prefix) {
            return;
        }
        let fields = SliceMemory::new(component, &prefix);
        let Some(class) = fields.read_u64(component + CLASS_PRIVATE) else {
            return;
        };
        let Some(kind) = *kinds
            .entry(class)
            .or_insert_with(|| classes.classify(reader, class))
        else {
            return;
        };
        if let Some(children) =
            fields.read_tarray_header(component + layout.scene_attach_children as u64)
        {
            Self::add_pointers(reader, children, &mut level.pending);
        }
        Self::read_component(reader, component, kind, &mut level.components, None);
    }

    fn read_component(
        reader: &impl MemoryReader,
        component: u64,
        kind: ComponentKind,
        components: &mut Components,
        slot: Option<ComponentSlot>,
    ) {
        let layout = CLIENT_98_15_LAYOUT;
        let end = match kind {
            ComponentKind::Scene => return,
            ComponentKind::SkyLight => {
                if slot.is_none() && !components.sky_light_ptrs.contains(&component) {
                    components.sky_light_ptrs.push(component);
                }
                return;
            }
            ComponentKind::SkyAtmosphere => {
                if slot.is_none() && !components.sky_atmosphere_ptrs.contains(&component) {
                    components.sky_atmosphere_ptrs.push(component);
                }
                return;
            }
            ComponentKind::VolumetricCloud => {
                if slot.is_none() && !components.volumetric_cloud_ptrs.contains(&component) {
                    components.volumetric_cloud_ptrs.push(component);
                }
                return;
            }
            ComponentKind::ExponentialHeightFog => {
                if slot.is_none() && !components.height_fog_ptrs.contains(&component) {
                    components.height_fog_ptrs.push(component);
                }
                return;
            }
            ComponentKind::Static => layout.static_mesh_asset + 8,
            ComponentKind::Ism => layout.ism_per_instance_custom_data + 16,
            ComponentKind::Skeletal => layout.skel_global_anim_rate_scale + 4,
            ComponentKind::Light => (layout.local_light_attenuation_radius + 4)
                .max(layout.light_temperature + 4)
                .max(layout.light_b_use_temperature.byte_offset + 1),
            ComponentKind::DirectionalLight => directional_light::CLASS_SIZE,
            ComponentKind::Landscape => layout.landscape_comp_heightmap_texture + 8,
            ComponentKind::LandscapeCollision => 0x770, // HeightfieldRef at +0x768 (0x049CAE9F)
            ComponentKind::WaterMesh
            | ComponentKind::WaterBodyOcean
            | ComponentKind::WaterBody => (water::FAR_DISTANCE_MESH_HEIGHT_WITHOUT_OCEAN + 8)
                .max(layout.water_mesh_far_height + 8),
        };
        let begin = layout.scene_b_visible.byte_offset & !7;
        let mut component_fields = [0; 0xC80];
        let bytes = &mut component_fields[..end - begin];
        let address = component + begin as u64;
        // One guarded read covers an object's requested fields. The original scalar
        // readers decode the local bytes, keeping their TArray and bone-buffer checks.
        let available = reader.read_bytes(address, bytes);
        let fields = SliceMemory::new(address, bytes);
        let ex = SceneExtractor::client_98_15(&fields);
        macro_rules! update {
            ($kind:ident, $list:ident, $pod:expr $(,)?) => {
                match (slot, available.then(|| $pod).flatten()) {
                    (Some(ComponentSlot::$kind(index)), Some(pod)) => components.$list[index] = pod,
                    (Some(ComponentSlot::$kind(index)), None) => {
                        components.$list[index].visible = 0
                    }
                    (None, Some(pod)) => components.$list.push(pod),
                    _ => {}
                }
            };
        }
        match kind {
            ComponentKind::Scene
            | ComponentKind::SkyLight
            | ComponentKind::SkyAtmosphere
            | ComponentKind::VolumetricCloud
            | ComponentKind::ExponentialHeightFog => {}
            ComponentKind::Static => update!(
                Static,
                statics,
                ex.read_static_mesh_component(component)
                    .filter(|p| is_valid_user_range(p.static_mesh_ptr, 8)),
            ),
            ComponentKind::Ism => update!(
                Ism,
                ism,
                ex.read_ism_component(component).filter(|p| {
                    is_valid_user_range(p.static_mesh_ptr, 8)
                        && p.instance_count != 0
                        && is_valid_user_range(
                            p.instance_data_ptr,
                            p.instance_count as usize * layout.ism_instance_stride,
                        )
                }),
            ),
            ComponentKind::Skeletal => update!(
                Skeletal,
                skeletal,
                ex.read_skeletal_mesh_component(component)
                    .filter(|p| is_valid_user_range(p.skinned_asset_ptr, 8)),
            ),
            ComponentKind::Light | ComponentKind::DirectionalLight => {
                let is_dir = kind == ComponentKind::DirectionalLight;
                if is_dir && slot.is_none() && !components.dir_light_ptrs.contains(&component) {
                    components.dir_light_ptrs.push(component);
                }
                let pod = available
                    .then(|| {
                        let mut p = ex.read_light_component(component)?;
                        if is_dir {
                            p.attenuation_radius = 0.0;
                            p._pad = 1; // Explicit directional light marker.
                            // Use client-verified +0x0498 (server +0x0478 is CascadeDistributionExponent!).
                            if let Some(angle) = fields
                                .read_f32(component + directional_light::LIGHT_SOURCE_ANGLE as u64)
                                .filter(|v| v.is_finite() && *v >= 0.0)
                            {
                                p.light_source_angle = angle;
                            }
                        }
                        Some(p)
                    })
                    .flatten();
                match (slot, pod) {
                    (Some(ComponentSlot::Light(index, _)), Some(p)) => {
                        components.lights[index] = p
                    }
                    (Some(ComponentSlot::Light(index, _)), None) => {
                        components.lights[index].visible = 0
                    }
                    (None, Some(p)) => components.lights.push(p),
                    _ => {}
                }
            }
            ComponentKind::Landscape => {
                // Skip ULandscapeComponent when ULandscapeHeightfieldCollisionComponent provides
                // the 100% CPU-resident Chaos FHeightField (HeightmapTexture CPU bulk data is
                // discarded after UE5 GPU upload on cooked builds).
                let pod = available
                    .then(|| {
                        let visible = fields
                            .read_bool_bitfield(component, layout.scene_b_visible)
                            .unwrap_or(true);
                        let hidden = fields
                            .read_bool_bitfield(component, layout.scene_b_hidden_in_game)
                            .unwrap_or(false);
                        if !visible || hidden {
                            return None;
                        }
                        ex.read_landscape_component(component).filter(|p| {
                            p.component_size_quads > 0
                                && p.component_size_quads <= 512
                                && p.num_subsections > 0
                                && p.num_subsections <= 4
                                && is_valid_user_range(p.heightmap_texture_ptr, 0x168)
                        })
                    })
                    .flatten();
                match (slot, pod) {
                    (Some(ComponentSlot::Landscape(index, false)), Some(p)) => {
                        components.landscapes[index] = p
                    }
                    (Some(ComponentSlot::Landscape(index, false)), None) => {
                        components.landscapes[index].heightmap_texture_ptr = 0
                    }
                    (None, Some(p)) => components.landscapes.push(p),
                    _ => {}
                }
            }
            ComponentKind::LandscapeCollision => {
                // ULandscapeHeightfieldCollisionComponent::HeightfieldRef at +0x768 (verified at
                // 0x049CAE9F & 0x049CB3AB in ArkAscended.exe). Chaos::FHeightField stays 100%
                // CPU-resident in RAM for physics queries even when HeightmapTexture drops CPU mips.
                // Verified in sdk-client.json: ComponentLayerInfos is +0x6B0 (TArray, 16 B),
                // SectionBaseX = +0x6C0, SectionBaseY = +0x6C4, CollisionSizeQuads = +0x6C8.
                const COLLISION_HEIGHTFIELD_REF: u64 = 0x768;
                const COLLISION_SECTION_BASE_X: u64 = 0x6C0;
                const COLLISION_SECTION_BASE_Y: u64 = 0x6C4;
                const COLLISION_SIZE_QUADS: u64 = 0x6C8;
                let pod = available
                    .then(|| {
                        let hf_ref = fields.read_u64(component + COLLISION_HEIGHTFIELD_REF)?;
                        if !is_valid_user_range(hf_ref, 0x40) {
                            return None;
                        }
                        let transform = ex.read_ftransform(
                            component + layout.scene_component_to_world as u64,
                        )?;
                        let section_base_x =
                            fields.read_i32(component + COLLISION_SECTION_BASE_X).unwrap_or(0);
                        let section_base_y =
                            fields.read_i32(component + COLLISION_SECTION_BASE_Y).unwrap_or(0);
                        let size_quads =
                            fields.read_i32(component + COLLISION_SIZE_QUADS).unwrap_or(255);
                        Some(LandscapeTilePod {
                            component_ptr: component,
                            heightmap_texture_ptr: hf_ref,
                            transform,
                            section_base_x,
                            section_base_y,
                            component_size_quads: size_quads,
                            subsection_size_quads: size_quads,
                            num_subsections: 1,
                            _pad0: 1, // Marks Chaos FHeightFieldRef mode
                            heightmap_scale_bias: [0.0; 4],
                            weightmap_scale_bias: [0.0; 4],
                        })
                    })
                    .flatten();
                match (slot, pod) {
                    (Some(ComponentSlot::Landscape(index, true)), Some(p)) => {
                        components.landscapes[index] = p
                    }
                    (Some(ComponentSlot::Landscape(index, true)), None) => {
                        components.landscapes[index].heightmap_texture_ptr = 0
                    }
                    (None, Some(p)) => components.landscapes.push(p),
                    _ => {}
                }
            }
            ComponentKind::WaterMesh
            | ComponentKind::WaterBodyOcean
            | ComponentKind::WaterBody => {
                if available {
                    // UE5's Water Plugin renders water surfaces via UWaterMeshComponent and
                    // frequently marks UWaterBodyOceanComponent / UWaterBodyComponent non-visible
                    // or bHiddenInGame=true. Do NOT filter water elevation components on visibility!
                    let mut z_opt = ex
                        .read_ftransform(component + layout.scene_component_to_world as u64)
                        .map(|tr| tr.translation_xyz[2])
                        .filter(|z| z.is_finite());
                    if kind == ComponentKind::WaterMesh && z_opt.is_none() {
                        z_opt = fields
                            .read_f64(component + layout.water_mesh_far_height as u64)
                            .filter(|z| z.is_finite());
                    }
                    if let Some(z) = z_opt {
                        let slot_z = match kind {
                            ComponentKind::WaterBodyOcean => &mut components.water_ocean_z,
                            ComponentKind::WaterMesh => &mut components.water_mesh_z,
                            _ => &mut components.water_body_z,
                        };
                        *slot_z = Some(match *slot_z {
                            Some(prev) => prev.min(z),
                            None => z,
                        });
                        components.water_level_z = resolve_ocean_water_level_z(
                            components.water_ocean_z,
                            components.water_body_z,
                            components.water_mesh_z,
                            None,
                        );
                    }
                }
            }
        }
    }

    fn refresh_levels(&mut self, reader: &impl MemoryReader, world: WorldSnapshotHeader) {
        let layout = CLIENT_98_15_LAYOUT;
        self.active_levels.clear();
        Self::add_pointers(
            reader,
            TArrayHeader {
                data: world.levels_data_ptr,
                num: world.level_count,
                max: world.level_count,
            },
            &mut self.active_levels,
        );
        // Shared attachments can appear in multiple actor/level walks. Preserve the same
        // deterministic order when selecting the source for each component.
        self.active_levels.sort_unstable();
        self.active_levels.dedup();
        let old_count = self.levels.len();
        self.levels
            .retain(|level, _| self.active_levels.binary_search(level).is_ok());
        self.needs_publish |= old_count != self.levels.len();
        for &level in &self.active_levels {
            let Some(header) = reader.read_tarray_header(level + layout.level_actors as u64) else {
                self.needs_publish |= self.levels.remove(&level).is_some();
                continue;
            };
            if self
                .levels
                .get(&level)
                .is_some_and(|entry| entry.header == header)
            {
                continue;
            }
            if reader.read_u64(level + layout.level_owning_world as u64) != Some(world.world_ptr) {
                self.needs_publish |= self.levels.remove(&level).is_some();
                continue;
            }
            let entry = self.levels.entry(level).or_default();
            *entry = CachedLevel {
                header,
                ..Default::default()
            };
            self.needs_publish = true;
        }
    }

    fn discover(&mut self, reader: &impl MemoryReader, classes: &ComponentClasses) -> bool {
        let start = Instant::now();
        let layout = CLIENT_98_15_LAYOUT;
        for address in &self.active_levels {
            let Some(level) = self.levels.get_mut(address) else {
                continue;
            };
            if level.scanned {
                continue;
            }
            loop {
                if start.elapsed() >= DISCOVERY_SLICE {
                    self.discovery_cpu += start.elapsed();
                    return false;
                }
                if let Some(component) = level.pending.pop() {
                    Self::collect_component(level, &mut self.kinds, reader, classes, component);
                    continue;
                }
                if level.next_actor == level.header.num {
                    level.scanned = true;
                    break;
                }
                let actor_slot = level.header.data + u64::from(level.next_actor) * 8;
                level.next_actor += 1;
                let Some(actor) = reader.read_u64(actor_slot).filter(|&p| p != 0) else {
                    continue;
                };
                // Record APostProcessVolume and AWaterBody BEFORE bHidden skip: UE5 AVolume and
                // AWaterBodyOcean actors frequently have bHidden=true in-game while still actively
                // driving global exposure/tonemap and ocean elevation!
                if classes.post_process_volume != 0 || classes.water_body_actor != 0 {
                    if let Some(actor_cls) = reader.read_u64(actor + CLASS_PRIVATE) {
                        if classes.post_process_volume != 0
                            && classes.is_post_process_volume(reader, actor_cls)
                            && !level.components.post_process_actors.contains(&actor)
                        {
                            level.components.post_process_actors.push(actor);
                        }
                        if classes.water_body_actor != 0
                            && classes.is_water_body_actor(reader, actor_cls)
                        {
                            if let Some(wb_comp) = reader
                                .read_u64(actor + water::WATER_BODY_COMPONENT as u64)
                                .filter(|&p| p != 0)
                            {
                                level.pending.push(wb_comp);
                            }
                            if let Some(root) = reader
                                .read_u64(actor + layout.actor_root_component as u64)
                                .filter(|&p| p != 0)
                            {
                                level.pending.push(root);
                            }
                        }
                    }
                }
                // Skip actors marked bHidden=true (HLOD proxies, hidden collision/volume actors).
                if reader
                    .read_bool_bitfield(actor, layout.actor_b_hidden)
                    .unwrap_or(false)
                {
                    continue;
                }
                if let Some(root) = reader
                    .read_u64(actor + layout.actor_root_component as u64)
                    .filter(|&p| p != 0)
                {
                    level.pending.push(root);
                }
                if let Some(instances) =
                    reader.read_tarray_header(actor + layout.actor_instance_components as u64)
                {
                    Self::add_pointers(reader, instances, &mut level.pending);
                }
                // AShooterCharacter::Mesh1P (+0x21B0, verified at 0x062F2FDD) is a C++ subobject
                // not attached to RootComponent in the constructor; push it explicitly for 1P arms!
                if classes.shooter_character != 0 {
                    if let Some(actor_cls) = reader.read_u64(actor + CLASS_PRIVATE) {
                        if classes.is_shooter_character(reader, actor_cls) {
                            if let Some(mesh_1p) =
                                reader.read_u64(actor + 0x21B0).filter(|&p| p != 0)
                            {
                                level.pending.push(mesh_1p);
                            }
                        }
                    }
                }
            }
        }
        self.discovery_cpu += start.elapsed();
        true
    }

    fn publish(&mut self) {
        std::mem::swap(&mut self.slots, &mut self.previous_slots);
        std::mem::swap(&mut self.components, &mut self.previous_components);
        self.slots.clear();
        self.components.statics.clear();
        self.components.ism.clear();
        self.components.skeletal.clear();
        self.components.lights.clear();
        self.components.landscapes.clear();
        self.components.water_ocean_z = None;
        self.components.water_mesh_z = None;
        self.components.water_body_z = None;
        self.components.water_level_z = None;
        self.components.dir_light_ptrs.clear();
        self.components.sky_light_ptrs.clear();
        self.components.sky_atmosphere_ptrs.clear();
        self.components.volumetric_cloud_ptrs.clear();
        self.components.height_fog_ptrs.clear();
        self.components.post_process_actors.clear();
        self.components.scene_lighting = LiveSceneLightingPod::default();
        for address in &self.active_levels {
            let Some(level) = self.levels.get_mut(address) else {
                continue;
            };
            macro_rules! append {
                ($kind:ident, $list:ident) => {
                    for &pod in &level.components.$list {
                        if let std::collections::hash_map::Entry::Vacant(entry) =
                            self.slots.entry(pod.component_ptr)
                        {
                            entry.insert(ComponentSlot::$kind(self.components.$list.len()));
                            let latest = if level.published {
                                match self.previous_slots.get(&pod.component_ptr) {
                                    Some(ComponentSlot::$kind(index)) => {
                                        self.previous_components.$list[*index]
                                    }
                                    _ => pod,
                                }
                            } else {
                                pod
                            };
                            self.components.$list.push(latest);
                        }
                    }
                };
            }
            append!(Static, statics);
            append!(Ism, ism);
            append!(Skeletal, skeletal);
            for &pod in &level.components.lights {
                if let std::collections::hash_map::Entry::Vacant(entry) =
                    self.slots.entry(pod.component_ptr)
                {
                    let is_dir = pod._pad == 1;
                    entry.insert(ComponentSlot::Light(self.components.lights.len(), is_dir));
                    let latest = if level.published {
                        match self.previous_slots.get(&pod.component_ptr) {
                            Some(ComponentSlot::Light(index, _)) => {
                                self.previous_components.lights[*index]
                            }
                            _ => pod,
                        }
                    } else {
                        pod
                    };
                    self.components.lights.push(latest);
                }
            }
            for &pod in &level.components.landscapes {
                if let std::collections::hash_map::Entry::Vacant(entry) =
                    self.slots.entry(pod.component_ptr)
                {
                    let is_collision = pod._pad0 == 1;
                    entry.insert(ComponentSlot::Landscape(
                        self.components.landscapes.len(),
                        is_collision,
                    ));
                    let latest = if level.published {
                        match self.previous_slots.get(&pod.component_ptr) {
                            Some(ComponentSlot::Landscape(index, _)) => {
                                self.previous_components.landscapes[*index]
                            }
                            _ => pod,
                        }
                    } else {
                        pod
                    };
                    self.components.landscapes.push(latest);
                }
            }
            if let Some(z) = level.components.water_ocean_z {
                self.components.water_ocean_z = Some(match self.components.water_ocean_z {
                    Some(prev) => prev.min(z),
                    None => z,
                });
            }
            if let Some(z) = level.components.water_mesh_z {
                self.components.water_mesh_z = Some(match self.components.water_mesh_z {
                    Some(prev) => prev.min(z),
                    None => z,
                });
            }
            if let Some(z) = level.components.water_body_z {
                self.components.water_body_z = Some(match self.components.water_body_z {
                    Some(prev) => prev.min(z),
                    None => z,
                });
            }
            self.components.water_level_z = resolve_ocean_water_level_z(
                self.components.water_ocean_z,
                self.components.water_body_z,
                self.components.water_mesh_z,
                None,
            );
            macro_rules! merge_ptrs {
                ($field:ident) => {
                    for &ptr in &level.components.$field {
                        if !self.components.$field.contains(&ptr) {
                            self.components.$field.push(ptr);
                        }
                    }
                };
            }
            merge_ptrs!(dir_light_ptrs);
            merge_ptrs!(sky_light_ptrs);
            merge_ptrs!(sky_atmosphere_ptrs);
            merge_ptrs!(volumetric_cloud_ptrs);
            merge_ptrs!(height_fog_ptrs);
            merge_ptrs!(post_process_actors);
            level.published = true;
        }
    }

    fn refresh_scene_lighting(&mut self, reader: &impl MemoryReader) {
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
            let tier = if truth.is_atmosphere_sun
                && truth.atmosphere_sun_index == 0
                && truth.sun_dir[2] > 0.0
            {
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
                Some((best_tier, best_prio, _)) => {
                    tier > best_tier || (tier == best_tier && pp.priority >= best_prio)
                }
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

    fn refresh_components(&mut self, reader: &impl MemoryReader, world: u64) {
        self.dirty.clear();
        for offset in END_OF_FRAME_COMPONENTS {
            if let Some(array) = reader.read_tarray_header(world + offset) {
                Self::add_pointers(reader, array, &mut self.dirty);
            }
        }
        for &component in &self.dirty {
            let Some(&slot) = self.slots.get(&component) else {
                continue;
            };
            let kind = match slot {
                ComponentSlot::Static(_) => ComponentKind::Static,
                ComponentSlot::Ism(_) => ComponentKind::Ism,
                ComponentSlot::Light(_, true) => ComponentKind::DirectionalLight,
                ComponentSlot::Light(_, false) => ComponentKind::Light,
                ComponentSlot::Landscape(_, false) => ComponentKind::Landscape,
                ComponentSlot::Landscape(_, true) => ComponentKind::LandscapeCollision,
                ComponentSlot::Skeletal(_) => continue,
            };
            Self::read_component(reader, component, kind, &mut self.components, Some(slot));
        }
        // Pose buffer selection can flip without a primitive transform notification.
        for index in 0..self.components.skeletal.len() {
            let component = self.components.skeletal[index].component_ptr;
            Self::read_component(
                reader,
                component,
                ComponentKind::Skeletal,
                &mut self.components,
                Some(ComponentSlot::Skeletal(index)),
            );
        }
        // Keep live time-of-day lighting/atmosphere/cloud/fog/exposure fresh every frame (<2 us).
        self.refresh_scene_lighting(reader);
    }

    pub fn capture(
        &mut self,
        reader: &impl MemoryReader,
        classes: &ComponentClasses,
        world: u64,
        family: u64,
    ) -> Result<LiveWorldSubmission, &'static str> {
        self.topology_rebuilt = false;
        let ex = SceneExtractor::client_98_15(reader);
        let world = ex.read_world(world).ok_or("invalid_world")?;
        let camera =
            read_camera(reader, family, world.scene_ptr).ok_or("unsupported_view_family")?;
        let identity = (world.world_ptr, world.persistent_level_ptr, world.scene_ptr);
        if self.scene != identity {
            *self = Self {
                scene: identity,
                discovery_started: Some(Instant::now()),
                ..Default::default()
            };
        }
        self.refresh_levels(reader, world);
        if self.needs_publish {
            if !self.discover(reader, classes) {
                self.refresh_components(reader, world.world_ptr);
                return Err("discovering_scene");
            }
            self.publish();
            self.needs_publish = false;
            self.topology_rebuilt = true;
            if let Some(start) = self.discovery_started.take() {
                self.warmup_ms = start.elapsed().as_secs_f64() * 1000.0;
                self.discovery_ms = self.discovery_cpu.as_secs_f64() * 1000.0;
            }
        }
        self.refresh_components(reader, world.world_ptr);
        if self.components.statics.is_empty()
            && self.components.ism.is_empty()
            && self.components.skeletal.is_empty()
            && self.components.lights.is_empty()
            && self.components.landscapes.is_empty()
            && self.components.scene_lighting.present_flags == 0
        {
            return Err("no_scene_components");
        }
        Ok(self.submission(world, camera, classes.exe_base))
    }

    fn submission(
        &self,
        world: WorldSnapshotHeader,
        camera: CameraSnapshot,
        exe_base: u64,
    ) -> LiveWorldSubmission {
        LiveWorldSubmission {
            abi_version: HOST_ABI_VERSION,
            _pad: 0,
            world,
            camera,
            statics: self.components.statics.as_slice().into(),
            ism: self.components.ism.as_slice().into(),
            skeletal: self.components.skeletal.as_slice().into(),
            lights: self.components.lights.as_slice().into(),
            landscapes: self.components.landscapes.as_slice().into(),
            exe_base,
            water_level_z: self.components.water_level_z.unwrap_or(0.0),
            has_water_level: u32::from(self.components.water_level_z.is_some()),
            _pad2: 0,
            scene_lighting: self.components.scene_lighting,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SliceMemory;

    #[test]
    fn view_family_rejects_wrong_world_and_truncated_matrices() {
        let base = 0x10000;
        let view = base + 0x100;
        let scene = base + 0x40;
        let mut bytes = [0; 0x1200];
        bytes[0x08..0x10].copy_from_slice(&(base + 0x60u64).to_le_bytes());
        bytes[0x10..0x14].copy_from_slice(&1u32.to_le_bytes());
        bytes[0x14..0x18].copy_from_slice(&1u32.to_le_bytes());
        bytes[0x40..0x48].copy_from_slice(&scene.to_le_bytes());
        bytes[0x60..0x68].copy_from_slice(&view.to_le_bytes());
        let matrices = (view - base + VIEW_MATRICES) as usize;
        for (offset, value) in [
            (0, 1.25f64),
            (40, 2.5),
            (VIEW_MATRIX as usize + 120, 1.0),
            (VIEW_ORIGIN as usize, 42_000_000.125),
        ] {
            bytes[matrices + offset..matrices + offset + 8].copy_from_slice(&value.to_le_bytes());
        }
        let mem = SliceMemory::new(base, &bytes);
        let camera = read_camera(&mem, base, scene).unwrap();
        assert_eq!(camera.origin[0], 42_000_000.125);
        assert_eq!(camera.projection[5], 2.5);
        assert!(read_camera(&mem, base, scene + 8).is_none());
        let truncated = SliceMemory::new(base, &bytes[..matrices + VIEW_ORIGIN as usize + 16]);
        assert!(read_camera(&truncated, base, scene).is_none());
    }

    #[test]
    fn batched_light_read_includes_the_temperature_flag() {
        let base = 0x10000u64;
        let class = base + 0x1000;
        let layout = CLIENT_98_15_LAYOUT;
        let mut bytes = [0; 0x600];
        bytes[CLASS_PRIVATE as usize..CLASS_PRIVATE as usize + 8]
            .copy_from_slice(&class.to_le_bytes());
        bytes[layout.light_temperature..layout.light_temperature + 4]
            .copy_from_slice(&6200.0f32.to_le_bytes());
        bytes[layout.light_b_use_temperature.byte_offset] = layout.light_b_use_temperature.mask;
        let classes = ComponentClasses {
            exe_base: 0,
            scene: 0,
            statics: 0,
            ism: 0,
            skeletal: 0,
            light: class,
            directional_light: 0,
            sky_light: 0,
            sky_atmosphere: 0,
            volumetric_cloud: 0,
            exponential_height_fog: 0,
            post_process_volume: 0,
            landscape: 0,
            landscape_collision: 0,
            water_mesh: 0,
            water_body_ocean: 0,
            water_body: 0,
            water_body_actor: 0,
            shooter_character: 0,
        };
        let mut level = CachedLevel::default();
        LiveSceneScratch::collect_component(
            &mut level,
            &mut HashMap::new(),
            &SliceMemory::new(base, &bytes),
            &classes,
            base,
        );
        assert_eq!(level.components.lights.len(), 1);
        assert_eq!(level.components.lights[0].temperature, 6200.0);
        assert_eq!(level.components.lights[0].use_temperature, 1);
    }

    #[test]
    fn stable_levels_skip_discovery_but_dirty_transforms_and_level_removal_are_observed() {
        const BASE: u64 = 0x10000;
        const LEVELS: u64 = BASE + 0x1000;
        const LEVEL: u64 = BASE + 0x1100;
        const ACTORS: u64 = BASE + 0x1400;
        const ACTOR: u64 = BASE + 0x1500;
        const COMPONENT: u64 = BASE + 0x1a00;
        const FAMILY: u64 = BASE + 0x2400;
        const VIEW: u64 = BASE + 0x2500;
        const SCENE: u64 = BASE + 0x3900;
        const LIGHT: u64 = BASE + 0x3a00;
        const DIRTY: u64 = BASE + 0x3b00;
        let mut mem = [0; 0x4000];
        fn write(mem: &mut [u8], address: u64, val: &[u8]) {
            let offset = (address - BASE) as usize;
            mem[offset..offset + val.len()].copy_from_slice(val);
        }
        fn header(mem: &mut [u8], address: u64, data: u64) {
            write(mem, address, &data.to_le_bytes());
            write(mem, address + 8, &1u32.to_le_bytes());
            write(mem, address + 12, &1u32.to_le_bytes());
        }
        let l = CLIENT_98_15_LAYOUT;
        header(&mut mem, BASE + l.world_levels as u64, LEVELS);
        write(&mut mem, BASE + l.world_scene as u64, &SCENE.to_le_bytes());
        write(&mut mem, LEVELS, &LEVEL.to_le_bytes());
        write(
            &mut mem,
            LEVEL + l.level_owning_world as u64,
            &BASE.to_le_bytes(),
        );
        header(&mut mem, LEVEL + l.level_actors as u64, ACTORS);
        write(&mut mem, ACTORS, &ACTOR.to_le_bytes());
        write(
            &mut mem,
            ACTOR + l.actor_root_component as u64,
            &COMPONENT.to_le_bytes(),
        );
        write(&mut mem, COMPONENT + CLASS_PRIVATE, &LIGHT.to_le_bytes());
        header(&mut mem, FAMILY + FAMILY_VIEWS, FAMILY + 0x60);
        write(&mut mem, FAMILY + 0x60, &VIEW.to_le_bytes());
        write(&mut mem, FAMILY + FAMILY_SCENE, &SCENE.to_le_bytes());
        let matrices = VIEW + VIEW_MATRICES;
        for offset in [0, 40, VIEW_MATRIX + 120] {
            write(&mut mem, matrices + offset, &1.0f64.to_le_bytes());
        }
        let classes = ComponentClasses {
            exe_base: 0,
            scene: 0,
            statics: 0,
            ism: 0,
            skeletal: 0,
            light: LIGHT,
            directional_light: 0,
            sky_light: 0,
            sky_atmosphere: 0,
            volumetric_cloud: 0,
            exponential_height_fog: 0,
            post_process_volume: 0,
            landscape: 0,
            landscape_collision: 0,
            water_mesh: 0,
            water_body_ocean: 0,
            water_body: 0,
            water_body_actor: 0,
            shooter_character: 0,
        };
        let mut scratch = LiveSceneScratch::default();
        while matches!(
            scratch.capture(&SliceMemory::new(BASE, &mem), &classes, BASE, FAMILY),
            Err("discovering_scene")
        ) {}
        assert!(scratch.topology_rebuilt);
        assert_eq!(scratch.components.lights.len(), 1);

        let translation = COMPONENT + l.scene_component_to_world as u64 + 32;
        write(&mut mem, translation, &123.0f64.to_le_bytes());
        header(&mut mem, BASE + END_OF_FRAME_COMPONENTS[0], DIRTY);
        write(&mut mem, DIRTY, &COMPONENT.to_le_bytes());
        scratch
            .capture(&SliceMemory::new(BASE, &mem), &classes, BASE, FAMILY)
            .unwrap();
        assert!(!scratch.topology_rebuilt);
        assert_eq!(
            scratch.components.lights[0].transform.translation_xyz[0],
            123.0
        );

        write(&mut mem, LEVELS, &0u64.to_le_bytes());
        assert!(matches!(
            scratch.capture(&SliceMemory::new(BASE, &mem), &classes, BASE, FAMILY),
            Err("no_scene_components")
        ));
        assert!(scratch.components.lights.is_empty());
    }

    #[test]
    fn extracts_live_ue583_scene_lighting_atmosphere_clouds_fog_and_post_process_truth() {
        const BASE: u64 = 0x10000;
        const LEVELS: u64 = BASE + 0x0C00;
        const LEVEL: u64 = BASE + 0x0D00;
        const ACTORS: u64 = BASE + 0x1100;
        const FAMILY: u64 = BASE + 0x1200;
        const VIEW: u64 = BASE + 0x1300;
        const SCENE: u64 = BASE + 0x2800;

        // Distinct fake UClass pointers for all 6 UE 5.8.3 scene environment classes + water.
        const CLS_DIR: u64 = BASE + 0x2900;
        const CLS_SKY: u64 = BASE + 0x2980;
        const CLS_ATMO: u64 = BASE + 0x2A00;
        const CLS_CLOUD: u64 = BASE + 0x2A80;
        const CLS_FOG: u64 = BASE + 0x2B00;
        const CLS_PP: u64 = BASE + 0x2B80;
        const CLS_WATER: u64 = BASE + 0x2C00;

        // Actor pointers (7 actors in ULevel::Actors: sun, moon, skylight, skyatmo, cloud, fog, pp_main, pp_low, water)
        const A_SUN: u64 = BASE + 0x3000;
        const A_MOON: u64 = BASE + 0x3500;
        const A_SKY: u64 = BASE + 0x3A00;
        const A_ATMO: u64 = BASE + 0x3F00;
        const A_CLOUD: u64 = BASE + 0x4400;
        const A_FOG: u64 = BASE + 0x4900;
        const A_WATER: u64 = BASE + 0x4E00;
        const A_PP_HIGH: u64 = BASE + 0x5400; // size 0x2030 -> ends at 0x7430
        const A_PP_LOW: u64 = BASE + 0x7600; // size 0x2030 -> ends at 0x9630

        // Component pointers
        const C_SUN: u64 = BASE + 0xA000; // size 0x518
        const C_MOON: u64 = BASE + 0xA800; // size 0x518
        const C_SKY: u64 = BASE + 0xB000; // size 0x4F0
        const C_ATMO: u64 = BASE + 0xB800; // size 0x3C0
        const C_CLOUD: u64 = BASE + 0xC000; // size 0x338
        const C_FOG: u64 = BASE + 0xC800; // size 0x398
        const C_WATER: u64 = BASE + 0xD000; // size 0x950

        let mut mem = vec![0u8; 0x10000];
        let write = |mem: &mut [u8], address: u64, val: &[u8]| {
            let off = (address - BASE) as usize;
            mem[off..off + val.len()].copy_from_slice(val);
        };
        let write_f32 = |mem: &mut [u8], address: u64, val: f32| {
            write(mem, address, &val.to_le_bytes());
        };
        let write_linear = |mem: &mut [u8], address: u64, rgba: [f32; 4]| {
            for (i, ch) in rgba.iter().enumerate() {
                write_f32(mem, address + (i * 4) as u64, *ch);
            }
        };
        let header = |mem: &mut [u8], address: u64, data: u64, n: u32| {
            write(mem, address, &data.to_le_bytes());
            write(mem, address + 8, &n.to_le_bytes());
            write(mem, address + 12, &n.to_le_bytes());
        };

        let l = CLIENT_98_15_LAYOUT;
        header(&mut mem, BASE + l.world_levels as u64, LEVELS, 1);
        write(&mut mem, BASE + l.world_scene as u64, &SCENE.to_le_bytes());
        write(&mut mem, LEVELS, &LEVEL.to_le_bytes());
        write(
            &mut mem,
            LEVEL + l.level_owning_world as u64,
            &BASE.to_le_bytes(),
        );

        let actor_list = [
            A_SUN, A_MOON, A_SKY, A_ATMO, A_CLOUD, A_FOG, A_WATER, A_PP_HIGH, A_PP_LOW,
        ];
        header(
            &mut mem,
            LEVEL + l.level_actors as u64,
            ACTORS,
            actor_list.len() as u32,
        );
        for (i, &a) in actor_list.iter().enumerate() {
            write(&mut mem, ACTORS + (i * 8) as u64, &a.to_le_bytes());
        }

        // Link actors -> root components
        for (actor, comp, cls) in [
            (A_SUN, C_SUN, CLS_DIR),
            (A_MOON, C_MOON, CLS_DIR),
            (A_SKY, C_SKY, CLS_SKY),
            (A_ATMO, C_ATMO, CLS_ATMO),
            (A_CLOUD, C_CLOUD, CLS_CLOUD),
            (A_FOG, C_FOG, CLS_FOG),
            (A_WATER, C_WATER, CLS_WATER),
        ] {
            write(
                &mut mem,
                actor + l.actor_root_component as u64,
                &comp.to_le_bytes(),
            );
            write(&mut mem, comp + CLASS_PRIVATE, &cls.to_le_bytes());
            write(
                &mut mem,
                comp + l.scene_b_visible.byte_offset as u64,
                &[l.scene_b_visible.mask],
            );
        }

        // 1A. Primary Sun UDirectionalLightComponent (pitch -45 deg -> local +X points down, so -X points up!)
        // Quaternion for rotation around Y by +45 deg: q = [0, sin(22.5 deg), 0, cos(22.5 deg)]
        // Local +X = [cos(45), 0, -sin(45)] -> to_sun = -X = [-0.7071, 0, +0.7071]
        let half = std::f64::consts::FRAC_PI_8;
        let q_sun = [0.0f64, half.sin(), 0.0, half.cos()];
        for (i, v) in q_sun.iter().enumerate() {
            write(
                &mut mem,
                C_SUN + scene_component::COMPONENT_TO_WORLD_NON_REFLECTED as u64 + (i * 8) as u64,
                &v.to_le_bytes(),
            );
        }
        write_f32(&mut mem, C_SUN + light_component_base::INTENSITY as u64, 10.0);
        write_f32(
            &mut mem,
            C_SUN + light_component_base::FINAL_INTENSITY_SCALE as u64,
            1.14,
        );
        // FColor BGRA8: R=255, G=245, B=225, A=255
        write(
            &mut mem,
            C_SUN + light_component_base::LIGHT_COLOR as u64,
            &[225, 245, 255, 255],
        );
        write(
            &mut mem,
            C_SUN + light_component_base::B_AFFECTS_WORLD_OFFSET as u64,
            &[light_component_base::B_AFFECTS_WORLD_MASK],
        );
        write_f32(
            &mut mem,
            C_SUN + directional_light::LIGHT_SOURCE_ANGLE as u64,
            0.72,
        );
        write(
            &mut mem,
            C_SUN + directional_light::B_ATMOSPHERE_SUN_LIGHT_OFFSET as u64,
            &[directional_light::B_ATMOSPHERE_SUN_LIGHT_MASK],
        );
        write(
            &mut mem,
            C_SUN + directional_light::ATMOSPHERE_SUN_LIGHT_INDEX as u64,
            &0i32.to_le_bytes(),
        );

        // 1B. Moon UDirectionalLightComponent (AtmosphereSunLightIndex = 1, higher raw intensity to prove index 0 wins!)
        for (i, v) in q_sun.iter().enumerate() {
            write(
                &mut mem,
                C_MOON + scene_component::COMPONENT_TO_WORLD_NON_REFLECTED as u64 + (i * 8) as u64,
                &v.to_le_bytes(),
            );
        }
        write_f32(&mut mem, C_MOON + light_component_base::INTENSITY as u64, 99.0);
        write(
            &mut mem,
            C_MOON + light_component_base::B_AFFECTS_WORLD_OFFSET as u64,
            &[light_component_base::B_AFFECTS_WORLD_MASK],
        );
        write(
            &mut mem,
            C_MOON + directional_light::B_ATMOSPHERE_SUN_LIGHT_OFFSET as u64,
            &[directional_light::B_ATMOSPHERE_SUN_LIGHT_MASK],
        );
        write(
            &mut mem,
            C_MOON + directional_light::ATMOSPHERE_SUN_LIGHT_INDEX as u64,
            &1i32.to_le_bytes(),
        );

        // 2. USkyLightComponent
        write_f32(&mut mem, C_SKY + sky_light::INTENSITY as u64, 1.35);
        write(
            &mut mem,
            C_SKY + sky_light::LIGHT_COLOR as u64,
            &[255, 220, 180, 255],
        );
        write(
            &mut mem,
            C_SKY + light_component_base::B_AFFECTS_WORLD_OFFSET as u64,
            &[light_component_base::B_AFFECTS_WORLD_MASK],
        );
        write_linear(
            &mut mem,
            C_SKY + sky_light::LOWER_HEMISPHERE_COLOR as u64,
            [0.12, 0.14, 0.16, 1.0],
        );

        // 3. USkyAtmosphereComponent
        write_f32(&mut mem, C_ATMO + sky_atmosphere::BOTTOM_RADIUS as u64, 6360.0);
        write_f32(&mut mem, C_ATMO + sky_atmosphere::ATMOSPHERE_HEIGHT as u64, 60.0);
        write_f32(
            &mut mem,
            C_ATMO + sky_atmosphere::RAYLEIGH_SCATTERING_SCALE as u64,
            0.0331,
        );
        write_f32(
            &mut mem,
            C_ATMO + sky_atmosphere::MIE_SCATTERING_SCALE as u64,
            0.0042,
        );
        write_f32(&mut mem, C_ATMO + sky_atmosphere::MIE_ANISOTROPY as u64, 0.82);
        write_linear(
            &mut mem,
            C_ATMO + sky_atmosphere::SKY_LUMINANCE_FACTOR as u64,
            [1.0, 1.05, 1.12, 1.0],
        );
        write_f32(
            &mut mem,
            C_ATMO + sky_atmosphere::AERIAL_PERSPECTIVE_VIEW_DISTANCE_SCALE as u64,
            1.25,
        );

        // 4. UVolumetricCloudComponent
        write_f32(
            &mut mem,
            C_CLOUD + volumetric_cloud::LAYER_BOTTOM_ALTITUDE as u64,
            1.6,
        );
        write_f32(&mut mem, C_CLOUD + volumetric_cloud::LAYER_HEIGHT as u64, 4.5);
        write_f32(
            &mut mem,
            C_CLOUD + volumetric_cloud::TRACING_MAX_DISTANCE as u64,
            65.0,
        );
        write_f32(
            &mut mem,
            C_CLOUD + volumetric_cloud::PLANET_RADIUS as u64,
            6360.0,
        );

        // 5. UExponentialHeightFogComponent
        write_f32(
            &mut mem,
            C_FOG + exponential_height_fog::FOG_DENSITY as u64,
            0.018,
        );
        write_f32(
            &mut mem,
            C_FOG + exponential_height_fog::FOG_HEIGHT_FALLOFF as u64,
            0.22,
        );
        write_linear(
            &mut mem,
            C_FOG + exponential_height_fog::FOG_INSCATTERING_LUMINANCE as u64,
            [0.45, 0.65, 0.88, 1.0],
        );
        write_f32(
            &mut mem,
            C_FOG + exponential_height_fog::FOG_MAX_OPACITY as u64,
            0.85,
        );
        write_f32(
            &mut mem,
            C_FOG + exponential_height_fog::START_DISTANCE as u64,
            500.0,
        );
        write(
            &mut mem,
            C_FOG + exponential_height_fog::B_ENABLE_VOLUMETRIC_FOG as u64,
            &[1],
        );

        // 6. UWaterMeshComponent (translation Z = -14455.2 cm)
        write(
            &mut mem,
            C_WATER + scene_component::COMPONENT_TO_WORLD_NON_REFLECTED as u64 + 48,
            &(-14455.2f64).to_le_bytes(),
        );

        // 7. APostProcessVolume actors (mark A_PP_HIGH as bHidden=true to prove volumes survive bHidden!)
        write(&mut mem, A_PP_HIGH + CLASS_PRIVATE, &CLS_PP.to_le_bytes());
        write(
            &mut mem,
            A_PP_HIGH + l.actor_b_hidden.byte_offset as u64,
            &[l.actor_b_hidden.mask],
        );
        write(
            &mut mem,
            A_PP_HIGH + post_process_volume::B_ENABLED_OFFSET as u64,
            &[post_process_volume::B_ENABLED_MASK | post_process_volume::B_UNBOUND_MASK],
        );
        write_f32(&mut mem, A_PP_HIGH + post_process_volume::PRIORITY as u64, 10.0);
        write_f32(
            &mut mem,
            A_PP_HIGH + post_process_volume::BLEND_WEIGHT as u64,
            1.0,
        );
        write_f32(
            &mut mem,
            A_PP_HIGH
                + post_process_volume::SETTINGS as u64
                + post_process_settings::AUTO_EXPOSURE_BIAS as u64,
            0.30,
        );
        write_f32(
            &mut mem,
            A_PP_HIGH + post_process_volume::GLOBAL_EXPOSURE_COMPENSATION_OFFSET as u64,
            0.15,
        );
        write_f32(
            &mut mem,
            A_PP_HIGH
                + post_process_volume::SETTINGS as u64
                + post_process_settings::FILM_SLOPE as u64,
            0.88,
        );

        // Lower priority volume that must NOT win over A_PP_HIGH
        write(&mut mem, A_PP_LOW + CLASS_PRIVATE, &CLS_PP.to_le_bytes());
        write(
            &mut mem,
            A_PP_LOW + post_process_volume::B_ENABLED_OFFSET as u64,
            &[post_process_volume::B_ENABLED_MASK | post_process_volume::B_UNBOUND_MASK],
        );
        write_f32(&mut mem, A_PP_LOW + post_process_volume::PRIORITY as u64, 1.0);
        write_f32(
            &mut mem,
            A_PP_LOW + post_process_volume::BLEND_WEIGHT as u64,
            1.0,
        );
        write_f32(
            &mut mem,
            A_PP_LOW
                + post_process_volume::SETTINGS as u64
                + post_process_settings::AUTO_EXPOSURE_BIAS as u64,
            -3.0,
        );

        // Camera view family
        header(&mut mem, FAMILY + FAMILY_VIEWS, FAMILY + 0x60, 1);
        write(&mut mem, FAMILY + 0x60, &VIEW.to_le_bytes());
        write(&mut mem, FAMILY + FAMILY_SCENE, &SCENE.to_le_bytes());
        let matrices = VIEW + VIEW_MATRICES;
        for offset in [0, 40, VIEW_MATRIX + 120] {
            write(&mut mem, matrices + offset, &1.0f64.to_le_bytes());
        }

        let classes = ComponentClasses {
            exe_base: 0,
            scene: 0,
            statics: 0,
            ism: 0,
            skeletal: 0,
            light: 0,
            directional_light: CLS_DIR,
            sky_light: CLS_SKY,
            sky_atmosphere: CLS_ATMO,
            volumetric_cloud: CLS_CLOUD,
            exponential_height_fog: CLS_FOG,
            post_process_volume: CLS_PP,
            landscape: 0,
            landscape_collision: 0,
            water_mesh: CLS_WATER,
            water_body_ocean: 0,
            water_body: 0,
            water_body_actor: 0,
            shooter_character: 0,
        };

        let mut scratch = LiveSceneScratch::default();
        let submission = loop {
            match scratch.capture(&SliceMemory::new(BASE, &mem), &classes, BASE, FAMILY) {
                Ok(sub) => break sub,
                Err("discovering_scene") => continue,
                Err(e) => panic!("unexpected capture error: {e}"),
            }
        };

        let sl = submission.scene_lighting;
        assert!(sl.has_flag(SCENE_LIGHTING_HAS_SUN));
        assert!(sl.has_flag(SCENE_LIGHTING_HAS_SKY_LIGHT));
        assert!(sl.has_flag(SCENE_LIGHTING_HAS_SKY_ATMOSPHERE));
        assert!(sl.has_flag(SCENE_LIGHTING_HAS_VOLUMETRIC_CLOUD));
        assert!(sl.has_flag(SCENE_LIGHTING_HAS_HEIGHT_FOG));
        assert!(sl.has_flag(SCENE_LIGHTING_HAS_POST_PROCESS));
        assert!(sl.has_flag(SCENE_LIGHTING_HAS_WATER_LEVEL));

        assert_eq!(sl.sun_atmosphere_index, 0, "primary sun (index 0) must beat moon (index 1)");
        assert!((sl.sun_dir[2] - std::f32::consts::FRAC_1_SQRT_2).abs() < 1e-4);
        assert!((sl.sun_intensity - 11.4).abs() < 1e-3);
        assert!((sl.sun_source_angle_deg - 0.72).abs() < 1e-4);
        assert!((sl.sky_intensity - 1.35).abs() < 1e-4);
        assert!((sl.atmosphere_bottom_radius_km - 6360.0).abs() < 1e-3);
        assert!((sl.atmosphere_height_km - 60.0).abs() < 1e-3);
        assert!((sl.cloud_bottom_km - 1.6).abs() < 1e-4);
        assert!((sl.cloud_height_km - 4.5).abs() < 1e-4);
        assert!((sl.fog_density - 0.018).abs() < 1e-5);
        assert!((sl.fog_height_falloff - 0.22).abs() < 1e-4);
        assert_eq!(sl.volumetric_fog_enabled, 1);
        assert!((sl.exposure_ev100 - 0.45).abs() < 1e-4, "expected 0.30 + 0.15 = 0.45 EV100");
        assert!((sl.water_level_z - (-14455.2)).abs() < 0.1);

        // Live time-of-day update on next frame (no topology rebuild!) must immediately observe new fog & exposure.
        write_f32(&mut mem, C_FOG + exponential_height_fog::FOG_DENSITY as u64, 0.042);
        write_f32(
            &mut mem,
            A_PP_HIGH + post_process_volume::GLOBAL_EXPOSURE_COMPENSATION_OFFSET as u64,
            0.55,
        );
        let sub2 = scratch
            .capture(&SliceMemory::new(BASE, &mem), &classes, BASE, FAMILY)
            .expect("second capture");
        assert!(!scratch.topology_rebuilt);
        assert!((sub2.scene_lighting.fog_density - 0.042).abs() < 1e-5);
        assert!((sub2.scene_lighting.exposure_ev100 - 0.85).abs() < 1e-4);
    }

    #[test]
    fn prefers_ocean_water_mesh_outdoor_fog_and_positive_cloud_bottom() {
        const BASE: u64 = 0x10_0000;
        const LEVEL: u64 = BASE + 0x1000;
        const ACTORS: u64 = BASE + 0x2000;
        const LEVELS: u64 = BASE + 0x2100;
        const FAMILY: u64 = BASE + 0x2200;
        const VIEW: u64 = BASE + 0x3000;
        const SCENE: u64 = BASE + 0x4000;

        const CLS_CLOUD: u64 = BASE + 0x5000;
        const CLS_FOG: u64 = BASE + 0x5100;
        const CLS_WATER_MESH: u64 = BASE + 0x5200;
        const CLS_WATER_BODY: u64 = BASE + 0x5300;

        const A_CLOUD_ZERO: u64 = BASE + 0x6000;
        const A_CLOUD_REAL: u64 = BASE + 0x6400;
        const A_FOG_CAVE: u64 = BASE + 0x6800;
        const A_FOG_OUTDOOR: u64 = BASE + 0x6C00;
        const A_OCEAN: u64 = BASE + 0x7000;
        const A_RIVER: u64 = BASE + 0x7400;

        const C_CLOUD_ZERO: u64 = BASE + 0x8000;
        const C_CLOUD_REAL: u64 = BASE + 0x9000;
        const C_FOG_CAVE: u64 = BASE + 0xA000;
        const C_FOG_OUTDOOR: u64 = BASE + 0xB000;
        const C_OCEAN: u64 = BASE + 0xC000;
        const C_RIVER: u64 = BASE + 0xD000;

        let mut mem = vec![0u8; 0x1_0000];
        let l = CLIENT_98_15_LAYOUT;
        let write = |buf: &mut [u8], addr: u64, bytes: &[u8]| {
            let off = (addr - BASE) as usize;
            buf[off..off + bytes.len()].copy_from_slice(bytes);
        };
        let write_f32 = |buf: &mut [u8], addr: u64, v: f32| write(buf, addr, &v.to_le_bytes());
        let header = |buf: &mut [u8], addr: u64, data: u64, num: u32| {
            write(buf, addr, &data.to_le_bytes());
            write(buf, addr + 8, &num.to_le_bytes());
            write(buf, addr + 12, &num.to_le_bytes());
        };

        write(&mut mem, BASE + l.world_scene as u64, &SCENE.to_le_bytes());
        header(&mut mem, BASE + l.world_levels as u64, LEVELS, 1);
        write(&mut mem, LEVELS, &LEVEL.to_le_bytes());
        write(&mut mem, LEVEL + l.level_owning_world as u64, &BASE.to_le_bytes());

        // Order deliberately places zero-altitude cloud BEFORE real cloud, cave 1.0 fog BEFORE
        // outdoor 0.025 fog, and inland river (-5000 cm) AFTER ocean (-14455.2 cm).
        let actor_list = [
            A_CLOUD_ZERO,
            A_CLOUD_REAL,
            A_FOG_CAVE,
            A_FOG_OUTDOOR,
            A_OCEAN,
            A_RIVER,
        ];
        header(&mut mem, LEVEL + l.level_actors as u64, ACTORS, actor_list.len() as u32);
        for (i, &a) in actor_list.iter().enumerate() {
            write(&mut mem, ACTORS + (i * 8) as u64, &a.to_le_bytes());
        }
        for (actor, comp, cls) in [
            (A_CLOUD_ZERO, C_CLOUD_ZERO, CLS_CLOUD),
            (A_CLOUD_REAL, C_CLOUD_REAL, CLS_CLOUD),
            (A_FOG_CAVE, C_FOG_CAVE, CLS_FOG),
            (A_FOG_OUTDOOR, C_FOG_OUTDOOR, CLS_FOG),
            (A_OCEAN, C_OCEAN, CLS_WATER_MESH),
            (A_RIVER, C_RIVER, CLS_WATER_BODY),
        ] {
            write(&mut mem, actor + l.actor_root_component as u64, &comp.to_le_bytes());
            write(&mut mem, comp + CLASS_PRIVATE, &cls.to_le_bytes());
            write(
                &mut mem,
                comp + l.scene_b_visible.byte_offset as u64,
                &[l.scene_b_visible.mask],
            );
        }

        // Cloud 0 has unset LayerBottomAltitude=0.0; Cloud 1 has 1.5 km.
        write_f32(&mut mem, C_CLOUD_ZERO + volumetric_cloud::LAYER_BOTTOM_ALTITUDE as u64, 0.0);
        write_f32(&mut mem, C_CLOUD_ZERO + volumetric_cloud::LAYER_HEIGHT as u64, 2.7);
        write_f32(&mut mem, C_CLOUD_REAL + volumetric_cloud::LAYER_BOTTOM_ALTITUDE as u64, 1.5);
        write_f32(&mut mem, C_CLOUD_REAL + volumetric_cloud::LAYER_HEIGHT as u64, 3.0);

        // Fog 0 is cave/underwater density=1.0; Fog 1 is outdoor atmosphere density=0.025.
        write_f32(&mut mem, C_FOG_CAVE + exponential_height_fog::FOG_DENSITY as u64, 1.0);
        write_f32(&mut mem, C_FOG_CAVE + exponential_height_fog::FOG_HEIGHT_FALLOFF as u64, 1.0);
        write_f32(&mut mem, C_FOG_OUTDOOR + exponential_height_fog::FOG_DENSITY as u64, 0.025);
        write_f32(&mut mem, C_FOG_OUTDOOR + exponential_height_fog::FOG_HEIGHT_FALLOFF as u64, 0.2);

        // Ocean UWaterMeshComponent at -14455.2 cm; inland river UWaterBodyComponent at -5000.0 cm.
        write(
            &mut mem,
            C_OCEAN + scene_component::COMPONENT_TO_WORLD_NON_REFLECTED as u64 + 48,
            &(-14455.2f64).to_le_bytes(),
        );
        write(
            &mut mem,
            C_RIVER + scene_component::COMPONENT_TO_WORLD_NON_REFLECTED as u64 + 48,
            &(-5000.0f64).to_le_bytes(),
        );

        header(&mut mem, FAMILY + FAMILY_VIEWS, FAMILY + 0x60, 1);
        write(&mut mem, FAMILY + 0x60, &VIEW.to_le_bytes());
        write(&mut mem, FAMILY + FAMILY_SCENE, &SCENE.to_le_bytes());
        for offset in [0, 40, VIEW_MATRIX + 120] {
            write(&mut mem, VIEW + VIEW_MATRICES + offset, &1.0f64.to_le_bytes());
        }

        let classes = ComponentClasses {
            exe_base: 0,
            scene: 0,
            statics: 0,
            ism: 0,
            skeletal: 0,
            light: 0,
            directional_light: 0,
            sky_light: 0,
            sky_atmosphere: 0,
            volumetric_cloud: CLS_CLOUD,
            exponential_height_fog: CLS_FOG,
            post_process_volume: 0,
            landscape: 0,
            landscape_collision: 0,
            water_mesh: CLS_WATER_MESH,
            water_body_ocean: 0,
            water_body: CLS_WATER_BODY,
            water_body_actor: 0,
            shooter_character: 0,
        };

        let mut scratch = LiveSceneScratch::default();
        let sub = loop {
            match scratch.capture(&SliceMemory::new(BASE, &mem), &classes, BASE, FAMILY) {
                Ok(sub) => break sub,
                Err("discovering_scene") => continue,
                Err(e) => panic!("unexpected capture error: {e}"),
            }
        };

        let sl = sub.scene_lighting;
        assert!((sl.cloud_bottom_km - 1.5).abs() < 1e-4, "positive cloud_bottom_km must beat 0.0");
        assert!((sl.fog_density - 0.025).abs() < 1e-5, "outdoor fog 0.025 must beat cave fog 1.0");
        assert!((sl.water_level_z - (-14455.2)).abs() < 0.1, "ocean -14455.2 must beat river -5000.0");
    }

    #[test]
    fn water_body_ocean_and_lower_water_body_beat_water_zone_mesh_at_minus_5000_and_extracts_fog_origin_z() {
        // Pure resolver proof covering all combinations:
        // 1. AWaterZone's UWaterMeshComponent at -5000.0 + UWaterBodyOceanComponent at -14455.2 -> -14455.2.
        assert_eq!(
            resolve_ocean_water_level_z(Some(-14455.2), Some(-5000.0), Some(-5000.0), Some(-5000.0)),
            Some(-14455.2)
        );
        // 2. Even without explicit WaterBodyOcean class, UWaterMeshComponent at -5000.0 + UWaterBodyComponent at -14455.2 -> -14455.2.
        assert_eq!(
            resolve_ocean_water_level_z(None, Some(-14455.2), Some(-5000.0), None),
            Some(-14455.2)
        );
        // 3. UWaterMeshComponent at -14455.2 + inland river UWaterBodyComponent at -5000.0 -> -14455.2.
        assert_eq!(
            resolve_ocean_water_level_z(None, Some(-5000.0), Some(-14455.2), None),
            Some(-14455.2)
        );

        // Full synthetic UWorld proof: AWaterZone (WaterMesh at -5000.0 cm) + hidden AWaterBodyOcean
        // actor with hidden UWaterBodyOceanComponent at -14455.2 cm + UExponentialHeightFogComponent
        // at ComponentToWorld.Z = -14455.2 cm (plus a denser secondary fog at 0.1).
        const BASE: u64 = 0x20_0000;
        const LEVEL: u64 = BASE + 0x1000;
        const ACTORS: u64 = BASE + 0x2000;
        const LEVELS: u64 = BASE + 0x2100;
        const FAMILY: u64 = BASE + 0x2200;
        const VIEW: u64 = BASE + 0x3000;
        const SCENE: u64 = BASE + 0x4000;

        const CLS_WATER_MESH: u64 = BASE + 0x5000;
        const CLS_WATER_OCEAN: u64 = BASE + 0x5100;
        const CLS_WATER_BODY_ACTOR: u64 = BASE + 0x5200;
        const CLS_FOG: u64 = BASE + 0x5300;

        const A_ZONE: u64 = BASE + 0x6000;
        const A_OCEAN_HIDDEN: u64 = BASE + 0x6600;
        const A_FOG_DENSE: u64 = BASE + 0x6C00;
        const A_FOG_MAIN: u64 = BASE + 0x7200;

        const C_WATER_MESH: u64 = BASE + 0x8000;
        const C_WATER_OCEAN: u64 = BASE + 0x9000;
        const C_FOG_DENSE: u64 = BASE + 0xA000;
        const C_FOG_MAIN: u64 = BASE + 0xB000;

        let mut mem = vec![0u8; 0x1_0000];
        let l = CLIENT_98_15_LAYOUT;
        let write = |buf: &mut [u8], addr: u64, bytes: &[u8]| {
            let off = (addr - BASE) as usize;
            buf[off..off + bytes.len()].copy_from_slice(bytes);
        };
        let write_f32 = |buf: &mut [u8], addr: u64, v: f32| write(buf, addr, &v.to_le_bytes());
        let header = |buf: &mut [u8], addr: u64, data: u64, num: u32| {
            write(buf, addr, &data.to_le_bytes());
            write(buf, addr + 8, &num.to_le_bytes());
            write(buf, addr + 12, &num.to_le_bytes());
        };

        write(&mut mem, BASE + l.world_scene as u64, &SCENE.to_le_bytes());
        header(&mut mem, BASE + l.world_levels as u64, LEVELS, 1);
        write(&mut mem, LEVELS, &LEVEL.to_le_bytes());
        write(&mut mem, LEVEL + l.level_owning_world as u64, &BASE.to_le_bytes());

        let actors = [A_ZONE, A_OCEAN_HIDDEN, A_FOG_DENSE, A_FOG_MAIN];
        header(&mut mem, LEVEL + l.level_actors as u64, ACTORS, actors.len() as u32);
        for (i, &a) in actors.iter().enumerate() {
            write(&mut mem, ACTORS + (i * 8) as u64, &a.to_le_bytes());
        }

        // AWaterZone -> visible UWaterMeshComponent at -5000.0 cm (inland/zone reference Z!).
        write(&mut mem, A_ZONE + l.actor_root_component as u64, &C_WATER_MESH.to_le_bytes());
        write(&mut mem, C_WATER_MESH + CLASS_PRIVATE, &CLS_WATER_MESH.to_le_bytes());
        write(
            &mut mem,
            C_WATER_MESH + l.scene_b_visible.byte_offset as u64,
            &[l.scene_b_visible.mask],
        );
        write(
            &mut mem,
            C_WATER_MESH + scene_component::COMPONENT_TO_WORLD_NON_REFLECTED as u64 + 48,
            &(-5000.0f64).to_le_bytes(),
        );

        // Hidden AWaterBodyOcean actor -> WaterBodyComponent (+0x4B0) marked bHiddenInGame=true at -14455.2 cm!
        write(&mut mem, A_OCEAN_HIDDEN + CLASS_PRIVATE, &CLS_WATER_BODY_ACTOR.to_le_bytes());
        write(
            &mut mem,
            A_OCEAN_HIDDEN + l.actor_b_hidden.byte_offset as u64,
            &[l.actor_b_hidden.mask],
        );
        write(
            &mut mem,
            A_OCEAN_HIDDEN + water::WATER_BODY_COMPONENT as u64,
            &C_WATER_OCEAN.to_le_bytes(),
        );
        write(&mut mem, C_WATER_OCEAN + CLASS_PRIVATE, &CLS_WATER_OCEAN.to_le_bytes());
        write(
            &mut mem,
            C_WATER_OCEAN + l.scene_b_hidden_in_game.byte_offset as u64,
            &[l.scene_b_hidden_in_game.mask],
        );
        write(
            &mut mem,
            C_WATER_OCEAN + scene_component::COMPONENT_TO_WORLD_NON_REFLECTED as u64 + 48,
            &(-14455.2f64).to_le_bytes(),
        );

        // Dense local fog (0.1) vs main sky fog (0.02) at ComponentToWorld.Z = -14455.2 cm.
        for (actor, comp, density, origin_z) in [
            (A_FOG_DENSE, C_FOG_DENSE, 0.1f32, -5000.0f64),
            (A_FOG_MAIN, C_FOG_MAIN, 0.02f32, -14455.2f64),
        ] {
            write(&mut mem, actor + l.actor_root_component as u64, &comp.to_le_bytes());
            write(&mut mem, comp + CLASS_PRIVATE, &CLS_FOG.to_le_bytes());
            write(
                &mut mem,
                comp + l.scene_b_visible.byte_offset as u64,
                &[l.scene_b_visible.mask],
            );
            write_f32(&mut mem, comp + exponential_height_fog::FOG_DENSITY as u64, density);
            write_f32(&mut mem, comp + exponential_height_fog::FOG_HEIGHT_FALLOFF as u64, 0.118275);
            write(
                &mut mem,
                comp + scene_component::COMPONENT_TO_WORLD_NON_REFLECTED as u64 + 48,
                &origin_z.to_le_bytes(),
            );
        }

        header(&mut mem, FAMILY + FAMILY_VIEWS, FAMILY + 0x60, 1);
        write(&mut mem, FAMILY + 0x60, &VIEW.to_le_bytes());
        write(&mut mem, FAMILY + FAMILY_SCENE, &SCENE.to_le_bytes());
        for offset in [0, 40, VIEW_MATRIX + 120] {
            write(&mut mem, VIEW + VIEW_MATRICES + offset, &1.0f64.to_le_bytes());
        }

        let classes = ComponentClasses {
            exe_base: 0,
            scene: 0,
            statics: 0,
            ism: 0,
            skeletal: 0,
            light: 0,
            directional_light: 0,
            sky_light: 0,
            sky_atmosphere: 0,
            volumetric_cloud: 0,
            exponential_height_fog: CLS_FOG,
            post_process_volume: 0,
            landscape: 0,
            landscape_collision: 0,
            water_mesh: CLS_WATER_MESH,
            water_body_ocean: CLS_WATER_OCEAN,
            water_body: 0,
            water_body_actor: CLS_WATER_BODY_ACTOR,
            shooter_character: 0,
        };

        let mut scratch = LiveSceneScratch::default();
        let sub = loop {
            match scratch.capture(&SliceMemory::new(BASE, &mem), &classes, BASE, FAMILY) {
                Ok(sub) => break sub,
                Err("discovering_scene") => continue,
                Err(e) => panic!("unexpected capture error: {e}"),
            }
        };

        let sl = sub.scene_lighting;
        assert!(sl.has_flag(SCENE_LIGHTING_HAS_WATER_LEVEL));
        assert!(
            (sl.water_level_z - (-14455.2)).abs() < 0.1,
            "hidden UWaterBodyOceanComponent (-14455.2) must beat AWaterZone WaterMesh (-5000.0), got {}",
            sl.water_level_z
        );
        assert!(
            (sub.water_level_z - (-14455.2)).abs() < 0.1,
            "submission.water_level_z must be -14455.2, got {}",
            sub.water_level_z
        );
        assert!(sl.has_flag(SCENE_LIGHTING_HAS_FOG_ORIGIN_Z));
        assert!(
            (sl.fog_density - 0.02).abs() < 1e-5,
            "clearer outdoor fog (0.02) must beat dense localized fog (0.10), got {}",
            sl.fog_density
        );
        assert!(
            (sl.fog_origin_z_cm - (-14455.2)).abs() < 0.2,
            "fog_origin_z_cm must extract ComponentToWorld.Z (-14455.2), got {}",
            sl.fog_origin_z_cm
        );
    }

    #[cfg(windows)]
    #[test]
    fn live_reader_rejects_unmapped_addresses() {
        assert_eq!(crate::RawProcessMemory.read_u64(0x1_0000), None);
        let live = 0xbeef_u64;
        assert_eq!(
            crate::RawProcessMemory.read_u64(&live as *const u64 as u64),
            Some(live)
        );
    }
}

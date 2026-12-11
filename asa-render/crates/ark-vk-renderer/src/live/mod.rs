//! Persistent-cache 5/6-pass HDR Vulkan live renderer for captured ASA UE5 worlds:
//! - Persistent GPU mesh cache (positions + normals + UVs + indices, zero steady-state mesh upload)
//! - Persistent GPU texture cache (native BC1/BC2/BC3/BC7 + BGRA8/RGBA8 + G8, zero steady-state upload)
//! - Pass 1: 2048x2048 2-cascade directional sun shadow map (opaque + alpha-tested foliage cutout + landscape)
//! - Pass 2A: Vertex-only Early-Z opaque depth prepass (terrain + static/ISM, zero color targets) — kills fragment overdraw before shading
//! - Pass 2B: HDR Cook-Torrance GGX PBR (textured opaque/masked meshes + weightmap-blended ALandscape terrain + PCF + cloud shadows; opaque threads Early-Z test `GreaterEqual` with no depth write)
//! - Pass 3A: Depth-gated atmospheric Rayleigh/Mie sky dome (zero cost on occluded pixels)
//! - Pass 3B: Real 3D raymarched volumetric cumulus clouds (spherical planet shell + Reversed-Z depth wrap + Beer-Powder + dual-lobe HG)
//! - Pass 4: Depth-aware physically-based water surface (Beer-Lambert shoreline transparency, Fresnel sky/sun reflection, foam)
//! - Pass 5/6: ACES filmic tonemapping (+ native UE5 Slate HUD composite in Phase 2E interop)

pub mod clouds;
pub mod passes;
pub mod pipelines;
pub mod resources;

use std::{collections::HashMap, ops::Range, path::Path};

pub use ark_material_bridge::UniversalMaterialGpu;
use ark_swapchain_interop::AdapterLuid;
use bytemuck::{Pod, Zeroable};

use crate::{
    math::{mat4_mul, Mat4},
    snapshot::{SavedMaterialBinding, SavedMesh, SavedSkinnedMesh, SavedTexture, SceneSnapshot, SceneSnapshotV2},
};

use clouds::{CloudGpuResources, VolumetricCloudAssets};
use pipelines::{build_live_pipelines, create_bind_group_and_pipeline_layouts, LivePipelineLayouts};
pub use resources::SwapchainInteropConfig;
use resources::{
    create_device_and_targets, create_dynamic_buffers, create_fallback_landscape_weightmap,
    create_fallback_pbr_resources, create_water_resources, CachedGpuMesh, CachedGpuTexture, CachedLandscapeWeightmap,
    CachedMaterialBindGroup, FallbackLandscapeWeightmap, FallbackPbrTextures, SnapshotRecorder,
    SwapchainInteropTargets,
};

/// Vertex format for persistent cached static, skeletal, and landscape GPU meshes (48 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub struct LiveVertex {
    pub pos: [f32; 3],
    pub normal: [f32; 3],
    pub uv: [f32; 2],
    /// World/local tangent `TangentX` (`xyz`) + bitangent handedness sign `w` (`+1.0` or `-1.0`; `B = cross(N, T) * w`).
    pub tangent: [f32; 4],
}

/// Vertex format for GPU-skinned skeletal meshes (80 bytes, 4 bone influences + tangent basis).
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub struct LiveSkinnedVertex {
    pub pos: [f32; 3],
    pub normal: [f32; 3],
    pub uv: [f32; 2],
    /// Bind-pose tangent `TangentX` (`xyz`) + bitangent handedness sign `w` (`+1.0` or `-1.0`).
    pub tangent: [f32; 4],
    pub joints: [u32; 4],
    pub weights: [f32; 4],
}

/// 3x4 affine skinning matrix (`ComponentSpaceTransform * RefBasesInvMatrix`, 48 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub struct LiveBoneMatrix {
    pub row0: [f32; 4],
    pub row1: [f32; 4],
    pub row2: [f32; 4],
}

/// Per-instance transform + shading parameters (80 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub struct LiveInstance {
    pub rows: [[f32; 4]; 3],
    /// Linear RGB tint (multiplies sampled texture; for untextured fallback this is the surface albedo) + alpha cutoff in `.w`.
    pub tint: [f32; 4],
    /// `[roughness, metallic, foliage_subsurface, flags]` (bit 0 = alpha_masked, bit 1 = two_sided, bit 2 = emissive_boost).
    pub material_params: [f32; 4],
}

/// Per-instance transform + shading + bone palette slice for GPU-skinned draws (96 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub struct LiveSkinnedInstance {
    pub rows: [[f32; 4]; 3],
    pub tint: [f32; 4],
    pub material_params: [f32; 4],
    pub bone_base: u32,
    pub bone_count: u32,
    pub _pad: [u32; 2],
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub struct LiveLight {
    pub position_radius: [f32; 4],
    pub direction_intensity: [f32; 4],
    pub color: [f32; 4],
}

/// Per-tile GPU metadata uniform for `@group(1) @binding(2)` in `vs_terrain` / `fs_terrain` (32 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub(super) struct LandscapeWeightmapMeta {
    /// `[scale_x, scale_y, bias_x, bias_y]` mapping component-local `v.pos.xy` -> `[0, 1]` splat UV.
    pub(super) uv_scale_bias: [f32; 4],
    /// `[has_weightmap (0.0 or 1.0), tex_width, tex_height, 0.0]`.
    pub(super) flags: [f32; 4],
}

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

/// GPU frame uniform shared by shadow, PBR, terrain, sky, water, and post passes (416 bytes, 16B aligned).
/// Byte-for-byte matched to WGSL `struct FrameUniform` in `live.wgsl` (verified offline via `naga`).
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
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LiveTextureFormat {
    Bgra8Srgb,
    Rgba8Srgb,
    Rgba8Unorm,
    Bc1Srgb,
    Bc2Srgb,
    Bc3Srgb,
    Bc7Srgb,
    R8Unorm,
    /// Linear BC1 / DXT1 (8 B per 4x4 block; 8x VRAM savings vs RGBA8 for linear masks).
    Bc1Unorm,
    /// Linear BC3 / DXT5 (16 B per 4x4 block; 4x VRAM savings vs RGBA8 for ORM/masks).
    Bc3Unorm,
    /// Linear BC4 / ATI1 single-channel (8 B per 4x4 block; 8x VRAM savings for scalar masks).
    Bc4Unorm,
    /// Linear BC5 / ATI2 2-channel RG (16 B per 4x4 block; 4x VRAM savings for UE5 `TC_Normalmap`).
    Bc5Unorm,
    /// Linear BC7 (16 B per 4x4 block; 4x VRAM savings for high-precision linear ORM/masks).
    Bc7Unorm,
}

/// Per-material GPU texture & `UniversalMaterialGpu` storage-buffer binding descriptor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LiveMaterialBinding {
    /// Index into the uploaded `UniversalMaterialGpu` storage buffer (`0` = legacy/neutral fallback).
    pub material_slot: u32,
    /// Uniform mirror of `UniversalMaterialGpu::flags_and_swizzle[0]` for WGSL uniform branching.
    pub feature_flags: u32,
    /// Cached GPU albedo texture key (`0` = fallback 1x1 white).
    pub albedo_tex_key: u64,
    /// Cached GPU unpacked tangent-space normal key (`0` = fallback 1x1 flat `[128,128,255,255]`).
    pub normal_tex_key: u64,
    /// Cached GPU linear packed ORM/ORD/MRAO/RMO key (`0` = fallback 1x1 default ORM).
    pub orm_tex_key: u64,
    /// Cached GPU emissive texture key (`0` = fallback 1x1 black `[0,0,0,255]`).
    pub emissive_tex_key: u64,
}

pub struct LiveTextureUpload<'a> {
    pub width: u32,
    pub height: u32,
    pub format: LiveTextureFormat,
    pub bytes: &'a [u8],
}

/// One draw call referencing a persistently cached GPU mesh and persistently cached GPU texture.
#[derive(Clone, Debug)]
pub struct LiveMeshDraw {
    pub mesh_key: u64,
    pub texture_key: u64,
    pub indices: Range<u32>,
    pub instances: Range<u32>,
    pub alpha_masked: bool,
    pub two_sided: bool,
    pub cast_shadow: bool,
    /// When true, draw intersects the tight `+-22 m` near shadow cascade (Pass 1A).
    pub near_shadow: bool,
    /// When true, rendered ONLY into Pass 1 (sun shadow map) — e.g. behind-camera canopy shadow casters.
    pub shadow_only: bool,
}

/// One GPU-skinned skeletal draw call referencing a cached skinned mesh, texture, and bone palette range.
#[derive(Clone, Debug)]
pub struct LiveSkinnedDraw {
    pub mesh_key: u64,
    pub texture_key: u64,
    pub indices: Range<u32>,
    pub instances: Range<u32>,
    pub alpha_masked: bool,
    pub two_sided: bool,
    pub cast_shadow: bool,
    pub shadow_only: bool,
}

/// One landscape tile draw referencing a persistently cached landscape GPU mesh.
#[derive(Clone, Debug)]
pub struct LiveLandscapeDraw {
    pub mesh_key: u64,
    pub instances: Range<u32>,
}

/// Per-frame draw submission referencing persistent GPU mesh & texture caches.
pub struct LiveFramePacket {
    pub view_projection: Mat4,
    pub inv_view_projection: Mat4,
    pub camera_world_z: f32,
    pub water_level_rel_z: f32,
    pub water_enabled: bool,
    pub time_seconds: f32,
    pub sun_direction: [f32; 3],
    pub sun_color: [f32; 3],
    pub sun_intensity: f32,
    pub instances: Vec<LiveInstance>,
    pub skinned_instances: Vec<LiveSkinnedInstance>,
    pub bone_matrices: Vec<LiveBoneMatrix>,
    pub lights: Vec<LiveLight>,
    pub draws: Vec<LiveMeshDraw>,
    pub skinned_draws: Vec<LiveSkinnedDraw>,
    pub landscape_draws: Vec<LiveLandscapeDraw>,
}

/// Number of Vulkan timestamp queries written per frame: one begin/end pair per GPU pass
/// segment (shadow, Pass 2A Z-prepass, Pass 2B opaque shading, sky, clouds, water, post)
/// in the `ark-vk-renderer` graph (Stage 3F · Agent 3F.3: widened `12 -> 14` so Pass 2A
/// and Pass 2B are timed independently instead of sharing one slot).
pub const TIMESTAMP_QUERY_COUNT: u32 = 14;
/// Bytes of resolved `u64` timestamps read back per frame (`TIMESTAMP_QUERY_COUNT * 8`).
pub const TIMESTAMP_READBACK_BYTES: u64 = TIMESTAMP_QUERY_COUNT as u64 * 8;
/// Timestamp query slot indices (begin/end pairs) in the 14-slot layout.
pub const TS_SHADOW_BEGIN: u32 = 0;
pub const TS_SHADOW_END: u32 = 1;
pub const TS_Z_PREPASS_BEGIN: u32 = 2;
pub const TS_Z_PREPASS_END: u32 = 3;
pub const TS_OPAQUE_SHADE_BEGIN: u32 = 4;
pub const TS_OPAQUE_SHADE_END: u32 = 5;
pub const TS_SKY_BEGIN: u32 = 6;
pub const TS_SKY_END: u32 = 7;
pub const TS_CLOUDS_BEGIN: u32 = 8;
pub const TS_CLOUDS_END: u32 = 9;
pub const TS_WATER_BEGIN: u32 = 10;
pub const TS_WATER_END: u32 = 11;
pub const TS_POST_BEGIN: u32 = 12;
pub const TS_POST_END: u32 = 13;
/// Human-readable labels for [`LiveImage::pass_gpu_ms`] / [`LiveInteropFrameResult::pass_gpu_ms`]
/// slots `0..6`. Slot 1 (`Pass 2`) is backwards-compatible total opaque time
/// (`z_prepass_ms + opaque_shade_ms`); the previously always-`0.0` slot 4 (legacy
/// `Lighting/AO`, fused into Pass 2) now reports Pass 2A `z_prepass_ms` alone, so
/// `opaque_shade_ms = pass_gpu_ms[1] - pass_gpu_ms[4]`. Slot 2 (`Sky+Clouds`) sums
/// Pass 3A sky + Pass 3B volumetric clouds.
pub const PASS_GPU_LABELS: [&str; 6] = [
    "Pass 1 Shadow",
    "Pass 2 Opaque/Nanite (2A+2B)",
    "Pass 3 Sky+Clouds",
    "Pass 4 Water",
    "Pass 2A Z-Prepass",
    "Pass 6 Post+Slate",
];

/// Half-resolution extent for the Pass 3B volumetric cloud raymarch target (`1/2 x 1/2` of the
/// full frame = `4x` fewer raymarch pixels; clouds are low-frequency and bilinear-upsampled).
/// Odd dimensions round up so the half target always covers the full frame; `0` clamps to `1`.
#[inline]
#[must_use]
pub fn half_res_cloud_extent(width: u32, height: u32) -> (u32, u32) {
    ((width.max(1) + 1) / 2, (height.max(1) + 1) / 2)
}

fn timestamp_segment_ms(ts: &[u64], period_ns: f32, begin: usize, end: usize) -> f32 {
    let (Some(&t0), Some(&t1)) = (ts.get(begin), ts.get(end)) else {
        return 0.0;
    };
    if t1 <= t0 || !period_ns.is_finite() || period_ns <= 0.0 {
        return 0.0;
    }
    let ms = (t1 - t0) as f64 * f64::from(period_ns) / 1e6;
    if ms.is_finite() && ms > 0.0 && ms < 10_000.0 {
        ms as f32
    } else {
        0.0
    }
}

/// Splits Pass 2 into `(z_prepass_ms, opaque_shade_ms)` from resolved timestamps.
/// 14-slot layout: slots `2..3` = Pass 2A Z-prepass, `4..5` = Pass 2B shading.
/// Legacy 12-slot frames shared one Pass 2 segment (`2..3`), reported as
/// `(0.0, total)` so old readbacks stay interpretable. Pure / GPU-free.
#[must_use]
pub fn pass2_split_ms_from_timestamps(ts: &[u64], period_ns: f32) -> (f32, f32) {
    if ts.len() >= TIMESTAMP_QUERY_COUNT as usize {
        (
            timestamp_segment_ms(ts, period_ns, TS_Z_PREPASS_BEGIN as usize, TS_Z_PREPASS_END as usize),
            timestamp_segment_ms(
                ts,
                period_ns,
                TS_OPAQUE_SHADE_BEGIN as usize,
                TS_OPAQUE_SHADE_END as usize,
            ),
        )
    } else {
        (
            0.0,
            timestamp_segment_ms(ts, period_ns, TS_Z_PREPASS_BEGIN as usize, TS_Z_PREPASS_END as usize),
        )
    }
}

/// Aggregates resolved per-segment timestamps into the 6-slot `pass_gpu_ms` telemetry:
/// Sky+Clouds sums its two segments, slot 1 is total opaque (`z_prepass + shade`), and
/// slot 4 is `z_prepass_ms` alone. Any segment with `end <= begin`, non-finite conversion,
/// or an implausible duration (`>= 10 s`) reports `0.0` (e.g. water disabled). Legacy
/// 12-slot slices keep the historical layout with slot 4 = `0.0`. Pure and
/// allocation-free so it is unit-testable without a GPU.
#[must_use]
pub fn pass_gpu_ms_from_timestamps(ts: &[u64], period_ns: f32) -> [f32; 6] {
    let seg_ms = |begin: usize, end: usize| timestamp_segment_ms(ts, period_ns, begin, end);
    if ts.len() >= TIMESTAMP_QUERY_COUNT as usize {
        let (z_prepass_ms, opaque_shade_ms) = pass2_split_ms_from_timestamps(ts, period_ns);
        [
            seg_ms(TS_SHADOW_BEGIN as usize, TS_SHADOW_END as usize),
            z_prepass_ms + opaque_shade_ms, // Pass 2 total (backwards-compatible)
            seg_ms(TS_SKY_BEGIN as usize, TS_SKY_END as usize)
                + seg_ms(TS_CLOUDS_BEGIN as usize, TS_CLOUDS_END as usize),
            seg_ms(TS_WATER_BEGIN as usize, TS_WATER_END as usize),
            z_prepass_ms, // Pass 2A alone (legacy Lighting/AO slot, was always 0.0)
            seg_ms(TS_POST_BEGIN as usize, TS_POST_END as usize),
        ]
    } else {
        [
            seg_ms(0, 1),                // Pass 1: shadow cascades 1A+1B
            seg_ms(2, 3),                // Pass 2: main opaque/terrain/skinned PBR (2A+2B shared)
            seg_ms(4, 5) + seg_ms(6, 7), // Pass 3: sky dome 3A + volumetric clouds 3B
            seg_ms(8, 9),                // Pass 4: water
            0.0,                         // no split in legacy layout
            seg_ms(10, 11),              // Pass 6: ACES post / post+Slate composite
        ]
    }
}

/// Total frame GPU time (shadow begin -> post end) in ms from resolved timestamps, `0.0` when
/// unavailable or implausible. Matches the historical whole-frame `gpu_ms` semantics.
#[must_use]
pub fn total_gpu_ms_from_timestamps(ts: &[u64], period_ns: f32) -> f64 {
    let end_idx = if ts.len() >= TIMESTAMP_QUERY_COUNT as usize {
        TS_POST_END as usize
    } else {
        11
    };
    let (Some(&t0), Some(&t1)) = (ts.first(), ts.get(end_idx)) else {
        return 0.0;
    };
    if t1 <= t0 || !period_ns.is_finite() || period_ns <= 0.0 {
        return 0.0;
    }
    let ms = (t1 - t0) as f64 * f64::from(period_ns) / 1e6;
    if ms.is_finite() && ms < 10_000.0 {
        ms
    } else {
        0.0
    }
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

pub struct LiveImage {
    pub rgba: Vec<u8>,
    pub gpu_ms: f64,
    /// Per-pass GPU ms (`PASS_GPU_LABELS` order); previous-frame values on the interop path.
    /// Slot 1 = total opaque, slot 4 = Pass 2A `z_prepass_ms` alone.
    pub pass_gpu_ms: [f32; 6],
    /// Pass 2A Early-Z depth-prepass GPU ms (also `pass_gpu_ms[4]`).
    pub z_prepass_ms: f32,
    /// Pass 2B opaque-shading GPU ms (`pass_gpu_ms[1] - z_prepass_ms`).
    pub opaque_shade_ms: f32,
    /// Redundant `set_pipeline` / `set_bind_group` / `set_vertex_buffer` /
    /// `set_index_buffer` calls skipped by consecutive-draw state dedup this frame.
    pub draw_state_changes_saved: u64,
    pub upload_ms: f64,
    pub submit_and_readback_ms: f64,
}

/// Timings returned by [`LiveBackend::render_to_interop_swapchain`] (zero CPU staging readback!).
#[derive(Clone, Copy, Debug, Default)]
pub struct LiveInteropFrameResult {
    pub gpu_ms: f64,
    /// Per-pass GPU ms harvested non-blockingly from the previous completed frame's
    /// double-buffered timestamp ring (`PASS_GPU_LABELS` order; all-zero on the first frame).
    pub pass_gpu_ms: [f32; 6],
    /// Pass 2A Early-Z depth-prepass GPU ms from the previous completed frame
    /// (also `pass_gpu_ms[4]`).
    pub z_prepass_ms: f32,
    /// Pass 2B opaque-shading GPU ms (`pass_gpu_ms[1] - z_prepass_ms`).
    pub opaque_shade_ms: f32,
    /// Redundant draw-state calls skipped by consecutive-draw dedup in this frame's encodes.
    pub draw_state_changes_saved: u64,
    pub upload_ms: f64,
    pub submit_ms: f64,
}

pub struct LiveBackend {
    device: wgpu::Device,
    queue: wgpu::Queue,
    pub adapter: String,
    adapter_luid: AdapterLuid,
    supports_win32_interop: bool,
    supports_bc: bool,
    wgsl_source: String,
    /// Stage 3H.1: volumetric clouds WGSL source (`--clouds-wgsl` override, or the
    /// embedded `VOLUMETRIC_CLOUDS_WGSL`); preserved across `reload_wgsl` calls.
    clouds_wgsl_source: String,
    generation: u64,
    recorder: Option<SnapshotRecorder>,

    // Persistent GPU caches (evicted on reset/world teardown)
    meshes: HashMap<u64, CachedGpuMesh>,
    skinned_meshes: HashMap<u64, CachedGpuMesh>,
    textures: HashMap<u64, CachedGpuTexture>,
    material_bgs: HashMap<u64, CachedMaterialBindGroup>,
    landscape_weightmaps: HashMap<u64, CachedLandscapeWeightmap>,
    fallback_pbr: FallbackPbrTextures,
    fallback_texture_bg: wgpu::BindGroup,
    fallback_landscape_weightmap: FallbackLandscapeWeightmap,
    linear_sampler: wgpu::Sampler,
    clamp_sampler: wgpu::Sampler,
    shadow_sampler: wgpu::Sampler,
    texture_bgl: wgpu::BindGroupLayout,
    landscape_weightmap_bgl: wgpu::BindGroupLayout,
    frame_bgl: wgpu::BindGroupLayout,
    bone_bgl: wgpu::BindGroupLayout,
    water_depth_bgl: wgpu::BindGroupLayout,
    post_bgl: wgpu::BindGroupLayout,
    post_composite_bgl: wgpu::BindGroupLayout,
    cloud_depth_bgl: wgpu::BindGroupLayout,
    cloud_upsample_bgl: wgpu::BindGroupLayout,

    // Persistent 3D volumetric cloud LUTs & bind group (uploaded ONCE at backend creation!)
    cloud_gpu: CloudGpuResources,
    // Pass 3B half-resolution raymarch target + half-res depth + upsample/depth-downsample BGs.
    _cloud_half_tex: wgpu::Texture,
    cloud_half_view: wgpu::TextureView,
    _cloud_half_depth_tex: wgpu::Texture,
    cloud_half_depth_view: wgpu::TextureView,
    cloud_half_bg: wgpu::BindGroup,
    cloud_depth_downsample_bg: wgpu::BindGroup,
    cloud_upsample_bg: wgpu::BindGroup,
    /// Most recently harvested per-pass GPU ms (`PASS_GPU_LABELS` order, zeros until first readback).
    last_pass_gpu_ms: [f32; 6],
    /// Redundant draw-state calls skipped by [`DrawStateCache`](passes::DrawStateCache)
    /// dedup during the most recent frame's encodes.
    last_draw_state_changes_saved: u64,
    /// Stage 3I.2: half-rate far shadow cascade cache (see `passes::FarShadowCache`).
    far_shadow_cache: passes::FarShadowCache,
    /// Backend generation/extent the far cache was last validated against; a mismatch
    /// (cache clear bumps `generation`, resize changes extent) invalidates the cache.
    far_shadow_cache_generation: u64,
    far_shadow_cache_extent: (u32, u32),
    /// Monotonic per-backend render counter feeding [`passes::FarShadowCache`].
    frame_counter: u64,
    /// Whether the most recent frame skipped the far shadow cascade (Pass 1B).
    last_far_shadow_skipped: bool,

    // Live UE5 lighting/atmosphere/fog/cloud/exposure overrides (unset/0.0 -> physical TheIsland defaults)
    frame_params: LiveFrameParams,

    // Persistent growing dynamic per-frame buffers (zero steady-state buffer creation)
    frame_uniform: wgpu::Buffer,
    instance_buffer: wgpu::Buffer,
    instance_capacity: usize,
    skinned_instance_buffer: wgpu::Buffer,
    skinned_instance_capacity: usize,
    bone_buffer: wgpu::Buffer,
    bone_capacity: usize,
    bone_bind_group: wgpu::BindGroup,
    lights_buffer: wgpu::Buffer,
    lights_capacity: usize,
    material_buffer: wgpu::Buffer,
    material_capacity: usize,
    material_table_hash: u64,
    frame_bind_group: wgpu::BindGroup,
    shadow_frame_bind_group: wgpu::BindGroup,

    // Water plane mesh (camera-centered grid)
    water_vb: wgpu::Buffer,
    water_ib: wgpu::Buffer,
    water_index_count: u32,
    water_depth_bg: wgpu::BindGroup,

    // Pipelines (rebuilt in ~15 ms on live WGSL hot-reload without touching VRAM meshes/textures!)
    pipeline_layouts: LivePipelineLayouts,
    depth_prepass_mesh_pipeline: wgpu::RenderPipeline,
    depth_prepass_terrain_pipeline: wgpu::RenderPipeline,
    shadow_opaque_pipeline: wgpu::RenderPipeline,
    shadow_masked_pipeline: wgpu::RenderPipeline,
    shadow_skinned_pipeline: wgpu::RenderPipeline,
    shadow_opaque_near_pipeline: wgpu::RenderPipeline,
    shadow_masked_near_pipeline: wgpu::RenderPipeline,
    shadow_skinned_near_pipeline: wgpu::RenderPipeline,
    mesh_opaque_pipeline: wgpu::RenderPipeline,
    mesh_masked_pipeline: wgpu::RenderPipeline,
    mesh_skinned_pipeline: wgpu::RenderPipeline,
    terrain_pipeline: wgpu::RenderPipeline,
    sky_pipeline: wgpu::RenderPipeline,
    cloud_pipeline: wgpu::RenderPipeline,
    cloud_depth_downsample_pipeline: wgpu::RenderPipeline,
    cloud_upsample_pipeline: wgpu::RenderPipeline,
    water_pipeline: wgpu::RenderPipeline,
    post_pipeline: wgpu::RenderPipeline,
    post_bg: wgpu::BindGroup,

    // Phase 2E direct D3D12 <-> Vulkan swapchain & Slate HUD interop targets (opt-in)
    swapchain_interop: Option<SwapchainInteropTargets>,

    // Render targets & readback
    _hdr_color: wgpu::Texture,
    hdr_view: wgpu::TextureView,
    depth_tex: wgpu::Texture,
    depth_view: wgpu::TextureView,
    depth_copy_tex: wgpu::Texture,
    shadow_view: wgpu::TextureView,
    shadow_near_view: wgpu::TextureView,
    target: wgpu::Texture,
    readback: wgpu::Buffer,
    /// Per-pass timestamp query set; `None` gracefully disables all timestamp writes/readback
    /// when the adapter lacks `TIMESTAMP_QUERY` (rendering is unaffected, timings report `0.0`).
    query: Option<wgpu::QuerySet>,
    resolve: wgpu::Buffer,
    extent: wgpu::Extent3d,
    pitch: u32,
}

impl Drop for LiveBackend {
    fn drop(&mut self) {
        self.teardown_swapchain_interop();
    }
}

impl LiveBackend {
    pub fn new(width: u32, height: u32) -> Result<Self, String> {
        Self::new_with_wgsl_and_luid(width, height, include_str!("../live.wgsl"), None)
    }

    pub fn new_for_luid(width: u32, height: u32, expected_luid: AdapterLuid) -> Result<Self, String> {
        Self::new_with_wgsl_and_luid(width, height, include_str!("../live.wgsl"), Some(expected_luid))
    }

    pub fn new_with_wgsl(width: u32, height: u32, wgsl_source: &str) -> Result<Self, String> {
        Self::new_with_wgsl_and_luid(width, height, wgsl_source, None)
    }

    /// Stage 3H.1: like [`LiveBackend::new_with_wgsl`], plus an optional volumetric
    /// clouds WGSL override (`--clouds-wgsl`). `None` embeds `VOLUMETRIC_CLOUDS_WGSL`
    /// (100% backwards-compatible); `live.wgsl` handling is unchanged.
    pub fn new_with_wgsl_and_clouds(
        width: u32,
        height: u32,
        wgsl_source: &str,
        clouds_wgsl_source: Option<&str>,
    ) -> Result<Self, String> {
        Self::new_with_wgsl_and_clouds_and_luid(width, height, wgsl_source, clouds_wgsl_source, None)
    }

    pub fn new_with_wgsl_and_luid(
        width: u32,
        height: u32,
        wgsl_source: &str,
        expected_luid: Option<AdapterLuid>,
    ) -> Result<Self, String> {
        Self::new_with_wgsl_and_clouds_and_luid(width, height, wgsl_source, None, expected_luid)
    }

    pub fn new_with_wgsl_and_clouds_and_luid(
        width: u32,
        height: u32,
        wgsl_source: &str,
        clouds_wgsl_source: Option<&str>,
        expected_luid: Option<AdapterLuid>,
    ) -> Result<Self, String> {
        let dev_targets = create_device_and_targets(width, height, expected_luid)?;
        // Generate/reuse deterministic 3D volumetric cloud LUTs ONCE at startup (zero per-frame allocs).
        let cloud_assets = VolumetricCloudAssets::shared();
        let cloud_gpu = CloudGpuResources::upload(&dev_targets.device, &dev_targets.queue, cloud_assets);
        // Half-res Pass 3B: same cloud layout, but bound to the downsampled half-res depth so the
        // unmodified raymarch shader loads depth at half-res fragment coordinates.
        let cloud_half_bg = cloud_gpu.create_bind_group(&dev_targets.device, &dev_targets.cloud_half_depth_view);
        let (bgls, pipeline_layouts) =
            create_bind_group_and_pipeline_layouts(&dev_targets.device, &cloud_gpu.bind_group_layout);
        let cloud_depth_downsample_bg = dev_targets.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("cloud half-res depth downsample bg"),
            layout: &bgls.cloud_depth_bgl,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(&dev_targets.depth_copy_view),
            }],
        });
        let cloud_upsample_bg = dev_targets.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("cloud half-res upsample bg"),
            layout: &bgls.cloud_upsample_bgl,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&dev_targets.cloud_half_view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&dev_targets.clamp_sampler),
                },
            ],
        });
        let clouds_wgsl_source = clouds_wgsl_source.unwrap_or(clouds::VOLUMETRIC_CLOUDS_WGSL);
        let pipes = build_live_pipelines(&dev_targets.device, &pipeline_layouts, wgsl_source, clouds_wgsl_source)?;
        let (fallback_pbr, fallback_texture_bg) = create_fallback_pbr_resources(
            &dev_targets.device,
            &dev_targets.queue,
            &bgls.texture_bgl,
            &dev_targets.linear_sampler,
        );
        let fallback_landscape_weightmap = create_fallback_landscape_weightmap(
            &dev_targets.device,
            &dev_targets.queue,
            &bgls.landscape_weightmap_bgl,
            &dev_targets.clamp_sampler,
        );
        let water_res =
            create_water_resources(&dev_targets.device, &bgls.water_depth_bgl, &dev_targets.depth_copy_view);
        let dyn_bufs = create_dynamic_buffers(
            &dev_targets.device,
            &dev_targets.queue,
            &bgls,
            &dev_targets.hdr_view,
            &dev_targets.clamp_sampler,
            &dev_targets.shadow_view,
            &dev_targets.shadow_near_view,
            &dev_targets.shadow_sampler,
            &cloud_gpu.weather_view,
            &cloud_gpu.linear_repeat_sampler,
        );

        Ok(Self {
            device: dev_targets.device,
            queue: dev_targets.queue,
            adapter: dev_targets.adapter,
            adapter_luid: dev_targets.adapter_luid,
            supports_win32_interop: dev_targets.supports_win32_interop,
            supports_bc: dev_targets.supports_bc,
            wgsl_source: wgsl_source.to_owned(),
            clouds_wgsl_source: clouds_wgsl_source.to_owned(),
            generation: 1,
            recorder: None,
            meshes: HashMap::new(),
            skinned_meshes: HashMap::new(),
            textures: HashMap::new(),
            material_bgs: HashMap::new(),
            landscape_weightmaps: HashMap::new(),
            fallback_pbr,
            fallback_texture_bg,
            fallback_landscape_weightmap,
            linear_sampler: dev_targets.linear_sampler,
            clamp_sampler: dev_targets.clamp_sampler,
            shadow_sampler: dev_targets.shadow_sampler,
            texture_bgl: bgls.texture_bgl,
            landscape_weightmap_bgl: bgls.landscape_weightmap_bgl,
            frame_bgl: bgls.frame_bgl,
            bone_bgl: bgls.bone_bgl,
            water_depth_bgl: bgls.water_depth_bgl,
            post_bgl: bgls.post_bgl,
            post_composite_bgl: bgls.post_composite_bgl,
            cloud_depth_bgl: bgls.cloud_depth_bgl,
            cloud_upsample_bgl: bgls.cloud_upsample_bgl,
            cloud_gpu,
            _cloud_half_tex: dev_targets.cloud_half_tex,
            cloud_half_view: dev_targets.cloud_half_view.clone(),
            _cloud_half_depth_tex: dev_targets.cloud_half_depth_tex,
            cloud_half_depth_view: dev_targets.cloud_half_depth_view.clone(),
            cloud_half_bg,
            cloud_depth_downsample_bg,
            cloud_upsample_bg,
            last_pass_gpu_ms: [0.0; 6],
            last_draw_state_changes_saved: 0,
            far_shadow_cache: passes::FarShadowCache::new(),
            far_shadow_cache_generation: 1,
            far_shadow_cache_extent: (width, height),
            frame_counter: 0,
            last_far_shadow_skipped: false,
            frame_params: LiveFrameParams::default(),
            frame_uniform: dyn_bufs.frame_uniform,
            instance_buffer: dyn_bufs.instance_buffer,
            instance_capacity: dyn_bufs.instance_capacity,
            skinned_instance_buffer: dyn_bufs.skinned_instance_buffer,
            skinned_instance_capacity: dyn_bufs.skinned_instance_capacity,
            bone_buffer: dyn_bufs.bone_buffer,
            bone_capacity: dyn_bufs.bone_capacity,
            bone_bind_group: dyn_bufs.bone_bind_group,
            lights_buffer: dyn_bufs.lights_buffer,
            lights_capacity: dyn_bufs.lights_capacity,
            material_buffer: dyn_bufs.material_buffer,
            material_capacity: dyn_bufs.material_capacity,
            material_table_hash: 0,
            frame_bind_group: dyn_bufs.frame_bind_group,
            shadow_frame_bind_group: dyn_bufs.shadow_frame_bind_group,
            water_vb: water_res.water_vb,
            water_ib: water_res.water_ib,
            water_index_count: water_res.water_index_count,
            water_depth_bg: water_res.water_depth_bg,
            pipeline_layouts,
            depth_prepass_mesh_pipeline: pipes.depth_prepass_mesh_pipeline,
            depth_prepass_terrain_pipeline: pipes.depth_prepass_terrain_pipeline,
            shadow_opaque_pipeline: pipes.shadow_opaque_pipeline,
            shadow_masked_pipeline: pipes.shadow_masked_pipeline,
            shadow_skinned_pipeline: pipes.shadow_skinned_pipeline,
            shadow_opaque_near_pipeline: pipes.shadow_opaque_near_pipeline,
            shadow_masked_near_pipeline: pipes.shadow_masked_near_pipeline,
            shadow_skinned_near_pipeline: pipes.shadow_skinned_near_pipeline,
            mesh_opaque_pipeline: pipes.mesh_opaque_pipeline,
            mesh_masked_pipeline: pipes.mesh_masked_pipeline,
            mesh_skinned_pipeline: pipes.mesh_skinned_pipeline,
            terrain_pipeline: pipes.terrain_pipeline,
            sky_pipeline: pipes.sky_pipeline,
            cloud_pipeline: pipes.cloud_pipeline,
            cloud_depth_downsample_pipeline: pipes.cloud_depth_downsample_pipeline,
            cloud_upsample_pipeline: pipes.cloud_upsample_pipeline,
            water_pipeline: pipes.water_pipeline,
            post_pipeline: pipes.post_pipeline,
            post_bg: dyn_bufs.post_bg,
            swapchain_interop: None,
            _hdr_color: dev_targets.hdr_color,
            hdr_view: dev_targets.hdr_view,
            depth_tex: dev_targets.depth_tex,
            depth_view: dev_targets.depth_view,
            depth_copy_tex: dev_targets.depth_copy_tex,
            shadow_view: dev_targets.shadow_view,
            shadow_near_view: dev_targets.shadow_near_view,
            target: dev_targets.target,
            readback: dev_targets.readback,
            query: dev_targets.query,
            resolve: dev_targets.resolve,
            extent: dev_targets.extent,
            pitch: dev_targets.pitch,
        })
    }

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

    /// Most recently harvested per-pass GPU ms in `PASS_GPU_LABELS` order (zeros until the first
    /// timestamp readback completes, and always zero when `TIMESTAMP_QUERY` is unsupported).
    #[inline]
    #[must_use]
    pub fn last_pass_gpu_ms(&self) -> [f32; 6] {
        self.last_pass_gpu_ms
    }

    /// Pass 2A Early-Z prepass GPU ms from the most recently harvested timestamps
    /// (`pass_gpu_ms[4]`; `0.0` until the first readback completes).
    #[inline]
    #[must_use]
    pub fn last_z_prepass_ms(&self) -> f32 {
        self.last_pass_gpu_ms[4]
    }

    /// Pass 2B opaque-shading GPU ms (`pass_gpu_ms[1] - z_prepass_ms`, clamped at `0.0`).
    #[inline]
    #[must_use]
    pub fn last_opaque_shade_ms(&self) -> f32 {
        (self.last_pass_gpu_ms[1] - self.last_pass_gpu_ms[4]).max(0.0)
    }

    /// Redundant draw-state calls skipped by consecutive-draw dedup in the most recent
    /// frame's shadow / Pass 2A / Pass 2B encodes.
    #[inline]
    #[must_use]
    pub fn last_draw_state_changes_saved(&self) -> u64 {
        self.last_draw_state_changes_saved
    }

    /// Stage 3I.2: whether the most recent render skipped the far shadow cascade
    /// (Pass 1B) under the half-rate policy, reusing the cached far depth map and its
    /// exact cached `sun_view_proj`.
    #[inline]
    #[must_use]
    pub fn last_far_shadow_skipped(&self) -> bool {
        self.last_far_shadow_skipped
    }

    /// Stage 3I.2: cumulative number of frames that skipped the far shadow cascade.
    #[inline]
    #[must_use]
    pub fn far_shadow_skips(&self) -> u64 {
        self.far_shadow_cache.skips()
    }

    /// Stage 3I.2: drop the cached far shadow map so the next render always draws
    /// Pass 1B (e.g. at snapshot-replay frame 0 / scene reset; automatic invalidation
    /// also happens on cache clear and render-target resize — see `plan_far_shadow`).
    pub fn invalidate_far_shadow_cache(&mut self) {
        self.far_shadow_cache.invalidate();
        self.last_far_shadow_skipped = false;
    }

    /// Whether per-pass Vulkan timestamp queries are active on this adapter.
    #[inline]
    #[must_use]
    pub fn timestamp_query_supported(&self) -> bool {
        self.query.is_some()
    }

    pub fn enable_snapshot_capture(&mut self) {
        if self.recorder.is_none() {
            self.recorder = Some(SnapshotRecorder::default());
        }
    }

    pub fn save_snapshot(&self, packet: &LiveFramePacket, path: &Path) -> Result<(), String> {
        let Some(rec) = &self.recorder else {
            return Err("snapshot capture is not enabled".into());
        };
        let mut meshes: Vec<SavedMesh> = rec
            .meshes
            .values()
            .map(|m| SavedMesh {
                key: m.key,
                vertices: m.vertices.clone(),
                indices: m.indices.clone(),
            })
            .collect();
        meshes.sort_by_key(|m| m.key);

        let mut skinned_meshes: Vec<SavedSkinnedMesh> = rec
            .skinned_meshes
            .values()
            .map(|m| SavedSkinnedMesh {
                key: m.key,
                vertices: m.vertices.clone(),
                indices: m.indices.clone(),
            })
            .collect();
        skinned_meshes.sort_by_key(|m| m.key);

        let mut textures: Vec<SavedTexture> = rec
            .textures
            .values()
            .map(|t| SavedTexture {
                key: t.key,
                width: t.width,
                height: t.height,
                format: t.format,
                bytes: t.bytes.clone(),
            })
            .collect();
        textures.sort_by_key(|t| t.key);

        let mut landscape_weightmaps: Vec<_> = rec.landscape_weightmaps.values().cloned().collect();
        landscape_weightmaps.sort_by_key(|lw| lw.tile_mesh_key);

        let mut material_bindings: Vec<SavedMaterialBinding> = rec
            .material_bindings
            .iter()
            .map(|(&key, &binding)| SavedMaterialBinding { key, binding })
            .collect();
        material_bindings.sort_by_key(|mb| mb.key);

        let base = SceneSnapshot {
            width: self.extent.width,
            height: self.extent.height,
            meshes,
            skinned_meshes,
            textures,
            packet: LiveFramePacket {
                view_projection: packet.view_projection,
                inv_view_projection: packet.inv_view_projection,
                camera_world_z: packet.camera_world_z,
                water_level_rel_z: packet.water_level_rel_z,
                water_enabled: packet.water_enabled,
                time_seconds: packet.time_seconds,
                sun_direction: packet.sun_direction,
                sun_color: packet.sun_color,
                sun_intensity: packet.sun_intensity,
                instances: packet.instances.clone(),
                skinned_instances: packet.skinned_instances.clone(),
                bone_matrices: packet.bone_matrices.clone(),
                lights: packet.lights.clone(),
                draws: packet.draws.clone(),
                skinned_draws: packet.skinned_draws.clone(),
                landscape_draws: packet.landscape_draws.clone(),
            },
        };
        let mut snap_v2 = SceneSnapshotV2::from_v1(base);
        snap_v2.landscape_weightmaps = landscape_weightmaps;
        snap_v2.universal_materials = rec.universal_materials.clone();
        snap_v2.material_table_hash = rec.material_table_hash;
        snap_v2.material_bindings = material_bindings;
        snap_v2.frame_params = Some(self.frame_params);
        snap_v2.save_to_file(path)
    }
}

fn normalize3(v: [f32; 3]) -> [f32; 3] {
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

fn build_water_grid(divisions: usize, half_extent: f32) -> (Vec<[f32; 3]>, Vec<u32>) {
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

#[cfg(test)]
mod tests {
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
        assert_eq!(std::mem::size_of::<LiveFrameUniform>(), 416);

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
        assert_eq!(floats.len(), 104);
        assert!(
            floats.iter().all(|v| v.is_finite()),
            "E008 violation: non-finite float leaked into LiveFrameUniform"
        );
    }

    #[test]
    fn live_backend_5pass_renders_cached_mesh_terrain_sky_and_water() {
        let Ok(mut backend) = LiveBackend::new(128, 128) else {
            return; // Skip on headless CI without discrete Vulkan adapter.
        };
        let mesh_verts = [
            LiveVertex {
                pos: [-50.0, 200.0, -20.0],
                normal: [0.0, -1.0, 0.0],
                uv: [0.0, 0.0],
                tangent: [1.0, 0.0, 0.0, 1.0],
            },
            LiveVertex {
                pos: [50.0, 200.0, -20.0],
                normal: [0.0, -1.0, 0.0],
                uv: [1.0, 0.0],
                tangent: [1.0, 0.0, 0.0, 1.0],
            },
            LiveVertex {
                pos: [0.0, 200.0, 80.0],
                normal: [0.0, -1.0, 0.0],
                uv: [0.5, 1.0],
                tangent: [1.0, 0.0, 0.0, 1.0],
            },
        ];
        let mesh_indices = [0u32, 1, 2];
        backend.upload_mesh(1, &mesh_verts, &mesh_indices);
        assert!(backend.has_mesh(1));

        let land_verts = [
            LiveVertex {
                pos: [-500.0, 100.0, -40.0],
                normal: [0.0, 0.0, 1.0],
                uv: [0.0, 0.0],
                tangent: [1.0, 0.0, 0.0, 1.0],
            },
            LiveVertex {
                pos: [500.0, 100.0, -40.0],
                normal: [0.0, 0.0, 1.0],
                uv: [1.0, 0.0],
                tangent: [1.0, 0.0, 0.0, 1.0],
            },
            LiveVertex {
                pos: [500.0, 900.0, 40.0],
                normal: [0.0, 0.0, 1.0],
                uv: [1.0, 1.0],
                tangent: [1.0, 0.0, 0.0, 1.0],
            },
            LiveVertex {
                pos: [-500.0, 900.0, 40.0],
                normal: [0.0, 0.0, 1.0],
                uv: [0.0, 1.0],
                tangent: [1.0, 0.0, 0.0, 1.0],
            },
        ];
        backend.upload_mesh(2, &land_verts, &[0, 1, 2, 0, 2, 3]);

        let tex_bytes = [220u8, 180, 90, 255].repeat(16);
        assert!(backend.upload_texture(
            10,
            LiveTextureUpload {
                width: 4,
                height: 4,
                format: LiveTextureFormat::Rgba8Srgb,
                bytes: &tex_bytes,
            }
        ));
        assert!(backend.has_texture(10));

        // UE-style reversed-Z view-projection looking along +Y, +X right, +Z up
        let vp: Mat4 = [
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
            camera_world_z: 150.0,
            water_level_rel_z: -10.0,
            water_enabled: true,
            time_seconds: 1.0,
            sun_direction: [0.4, -0.3, 0.85],
            sun_color: [1.0, 0.94, 0.82],
            sun_intensity: 3.2,
            instances: vec![
                LiveInstance {
                    rows: ident,
                    tint: [1.0, 1.0, 1.0, 0.33],
                    material_params: [0.7, 0.0, 0.2, 1.0],
                },
                LiveInstance {
                    rows: ident,
                    tint: [1.0, 1.0, 1.0, 0.0],
                    material_params: [0.85, 0.0, 0.0, 0.0],
                },
            ],
            lights: Vec::new(),
            skinned_instances: Vec::new(),
            bone_matrices: Vec::new(),
            draws: vec![LiveMeshDraw {
                mesh_key: 1,
                texture_key: 10,
                indices: 0..3,
                instances: 0..1,
                alpha_masked: true,
                two_sided: true,
                cast_shadow: true,
                near_shadow: true,
                shadow_only: false,
            }],
            skinned_draws: Vec::new(),
            landscape_draws: vec![LiveLandscapeDraw {
                mesh_key: 2,
                instances: 1..2,
            }],
        };
        let img1 = backend.render(&packet).expect("first 5-pass render");
        let img2 = backend.render(&packet).expect("second 5-pass cached render");
        assert_eq!(img1.rgba.len(), 128 * 128 * 4);
        assert_eq!(img2.rgba.len(), 128 * 128 * 4);
        assert!(img1.rgba.chunks_exact(4).any(|p| p != &img1.rgba[..4]));
        // Verify GPU skeletal skinning actually displaces geometry via bone_matrices!
        let skel_verts = [
            LiveSkinnedVertex {
                pos: [-30.0, 150.0, -10.0],
                normal: [0.0, -1.0, 0.0],
                uv: [0.0, 0.0],
                tangent: [1.0, 0.0, 0.0, 1.0],
                joints: [0, 0, 0, 0],
                weights: [1.0, 0.0, 0.0, 0.0],
            },
            LiveSkinnedVertex {
                pos: [30.0, 150.0, -10.0],
                normal: [0.0, -1.0, 0.0],
                uv: [1.0, 0.0],
                tangent: [1.0, 0.0, 0.0, 1.0],
                joints: [0, 0, 0, 0],
                weights: [1.0, 0.0, 0.0, 0.0],
            },
            LiveSkinnedVertex {
                pos: [0.0, 150.0, 40.0],
                normal: [0.0, -1.0, 0.0],
                uv: [0.5, 1.0],
                tangent: [1.0, 0.0, 0.0, 1.0],
                joints: [0, 0, 0, 0],
                weights: [1.0, 0.0, 0.0, 0.0],
            },
        ];
        backend.upload_skinned_mesh(3, &skel_verts, &[0, 1, 2]);
        assert!(backend.has_skinned_mesh(3));
        let mut skinned_packet = packet;
        skinned_packet.skinned_instances.push(LiveSkinnedInstance {
            rows: ident,
            tint: [0.8, 0.2, 0.2, 0.0],
            material_params: [0.6, 0.0, 0.0, 0.0],
            bone_base: 0,
            bone_count: 1,
            _pad: [0; 2],
        });
        skinned_packet.bone_matrices.push(LiveBoneMatrix {
            row0: [1.0, 0.0, 0.0, 0.0],
            row1: [0.0, 1.0, 0.0, 0.0],
            row2: [0.0, 0.0, 1.0, 15.0], // shift +15 cm in Z via bone matrix
        });
        skinned_packet.skinned_draws.push(LiveSkinnedDraw {
            mesh_key: 3,
            texture_key: 0,
            indices: 0..3,
            instances: 0..1,
            alpha_masked: false,
            two_sided: false,
            cast_shadow: true,
            shadow_only: false,
        });
        let img3 = backend.render(&skinned_packet).expect("skinned render");
        assert_ne!(img3.rgba, img1.rgba, "skinned mesh must affect rendered pixels");
        // Verify sky rows (top 20 rows, unoccluded by test mesh/terrain) are C2-smooth with zero hard grid seams.
        let mut max_sky_jump = 0u8;
        for y in 2..24usize {
            for x in 1..127usize {
                let p0 = &img1.rgba[(y * 128 + x) * 4..][..3];
                let p1 = &img1.rgba[(y * 128 + x + 1) * 4..][..3];
                for c in 0..3 {
                    max_sky_jump = max_sky_jump.max(p0[c].abs_diff(p1[c]));
                }
            }
        }
        assert!(max_sky_jump < 24, "sky/clouds had hard grid seam jump={max_sky_jump}");
        assert_eq!(backend.cached_mesh_count(), 3);
        assert_eq!(backend.cached_texture_count(), 1);
        backend.clear_caches();
        assert_eq!(backend.cached_mesh_count(), 0);
        assert_eq!(backend.cached_texture_count(), 0);
    }

    #[cfg(windows)]
    #[test]
    fn live_backend_d3d12_interop_pass6_composites_3d_and_slate_zero_leaks() {
        use ark_swapchain_interop::d3d12_export::win32::{
            create_shared_slate_overlay, create_shared_timeline_fence, D3d12HeadlessContext,
        };
        use ark_swapchain_interop::d3d12_export::{generate_slate_test_pattern_rgba8, D3d12SlateSurfaceDesc};
        use ark_swapchain_interop::vk_import::{live_vk_image_count, live_vk_semaphore_count};
        use ark_swapchain_interop::{live_win32_handle_count, InteropFormat};

        let Ok(d3d) = D3d12HeadlessContext::new_hardware(None) else {
            return; // Skip if no hardware D3D12 adapter.
        };
        let handles_before = live_win32_handle_count();
        let vk_imgs_before = live_vk_image_count();
        let vk_sems_before = live_vk_semaphore_count();

        let width = 256u32;
        let height = 256u32;
        let mut backend = LiveBackend::new_for_luid(width, height, d3d.adapter_luid)
            .expect("LUID-matched LiveBackend must open on the same GPU as D3D12");
        assert!(backend.supports_win32_interop());
        assert_eq!(backend.adapter_luid(), d3d.adapter_luid);

        // Bogus LUID must fail closed!
        let bogus = AdapterLuid::from_parts(0xDEAD_BEEF, 0x1337);
        assert!(LiveBackend::new_for_luid(width, height, bogus).is_err());

        let slate_desc = D3d12SlateSurfaceDesc::alpha_cleared_rgba8(width, height).unwrap();
        let slate_tex = create_shared_slate_overlay(&d3d.device, &slate_desc, 1, 0, Some(d3d.adapter_luid))
            .expect("export shared Slate overlay");
        let target_tex0 = create_shared_slate_overlay(&d3d.device, &slate_desc, 1, 0, Some(d3d.adapter_luid))
            .expect("export shared composite target 0");
        let target_tex1 = create_shared_slate_overlay(&d3d.device, &slate_desc, 1, 1, Some(d3d.adapter_luid))
            .expect("export shared composite target 1");
        let fence = create_shared_timeline_fence(&d3d.device, 0, Some(d3d.adapter_luid))
            .expect("export shared D3D12 timeline fence");

        backend
            .configure_swapchain_interop(&SwapchainInteropConfig {
                expected_luid: d3d.adapter_luid,
                resize_epoch: 1,
                width,
                height,
                slate_handle: slate_tex.export.handle.as_raw_u64(),
                slate_format: InteropFormat::R8G8B8A8Unorm,
                backbuffer_handles: vec![
                    target_tex0.export.handle.as_raw_u64(),
                    target_tex1.export.handle.as_raw_u64(),
                ],
                backbuffer_format: InteropFormat::R8G8B8A8Unorm,
                timeline_fence_handle: fence.export.handle.as_raw_u64(),
                timeline_initial_value: 0,
            })
            .expect("configure_swapchain_interop");

        // Upload a deterministic Slate HUD pattern (transparent top-left, gold badge at (4..20,4..20),
        // crisp white center crosshair) via D3D12 and signal fence = 1.
        let slate_pixels = generate_slate_test_pattern_rgba8(width, height, 7);
        d3d.upload_rgba8_and_signal(&slate_tex, &slate_pixels, &fence, 1)
            .expect("upload Slate via D3D12");

        // Upload a bright 3D triangle visible in top-left/center.
        let mesh_verts = [
            LiveVertex {
                pos: [-180.0, 200.0, -80.0],
                normal: [0.0, -1.0, 0.0],
                uv: [0.0, 0.0],
                tangent: [1.0, 0.0, 0.0, 1.0],
            },
            LiveVertex {
                pos: [180.0, 200.0, -80.0],
                normal: [0.0, -1.0, 0.0],
                uv: [1.0, 0.0],
                tangent: [1.0, 0.0, 0.0, 1.0],
            },
            LiveVertex {
                pos: [0.0, 200.0, 140.0],
                normal: [0.0, -1.0, 0.0],
                uv: [0.5, 1.0],
                tangent: [1.0, 0.0, 0.0, 1.0],
            },
        ];
        backend.upload_mesh(1, &mesh_verts, &[0, 1, 2]);
        let vp: Mat4 = [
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
            camera_world_z: 150.0,
            water_level_rel_z: -200.0,
            water_enabled: false,
            time_seconds: 1.0,
            sun_direction: [0.4, -0.3, 0.85],
            sun_color: [1.0, 0.94, 0.82],
            sun_intensity: 3.2,
            instances: vec![LiveInstance {
                rows: ident,
                tint: [0.9, 0.4, 0.2, 0.0],
                material_params: [0.6, 0.0, 0.0, 0.0],
            }],
            skinned_instances: Vec::new(),
            bone_matrices: Vec::new(),
            lights: Vec::new(),
            draws: vec![LiveMeshDraw {
                mesh_key: 1,
                texture_key: 0,
                indices: 0..3,
                instances: 0..1,
                alpha_masked: false,
                two_sided: true,
                cast_shadow: true,
                near_shadow: true,
                shadow_only: false,
            }],
            skinned_draws: Vec::new(),
            landscape_draws: Vec::new(),
        };

        // Render Pass 1-4 + Pass 6 straight-alpha Slate composite into target_tex0 (wait=1, signal=2)!
        backend
            .render_to_interop_swapchain(&packet, 0, 1, 2, 0)
            .expect("render_to_interop_swapchain");

        // Read back target_tex0 on D3D12 AFTER GPU-waiting on shared fence >= 2!
        let composited = d3d
            .wait_and_readback_rgba8(&target_tex0, &fence, 2)
            .expect("D3D12 wait + readback");
        assert_eq!(composited.len(), (width * height * 4) as usize);

        // 1. Gold Slate badge at (10, 10) must be exact [245, 200, 72, 255] (±1 for filter/rounding)!
        let badge = &composited[((10 * width + 10) * 4) as usize..][..4];
        assert!(
            badge[0].abs_diff(245) <= 2 && badge[1].abs_diff(200) <= 2 && badge[2].abs_diff(72) <= 2 && badge[3] == 255,
            "expected gold Slate badge at (10,10), got {:?}",
            badge
        );

        // 2. White center crosshair at (128, 128) must be [255, 255, 255, 255]!
        let cross = &composited[((128 * width + 128) * 4) as usize..][..4];
        assert!(
            cross[0] >= 250 && cross[1] >= 250 && cross[2] >= 250 && cross[3] == 255,
            "expected crisp white Slate crosshair at center, got {:?}",
            cross
        );

        // 3. Top-left transparent Slate region (64, 32) must show our 3D sky (non-black blue sky, NOT [0,0,0,0])!
        let sky_px = &composited[((32 * width + 64) * 4) as usize..][..4];
        assert!(
            sky_px[2] > 60 && sky_px[3] == 255,
            "expected 3D sky visible through alpha=0 Slate region at (64,32), got {:?}",
            sky_px
        );

        // Teardown interop + drop D3D12 handles and prove ZERO handle/Vulkan leaks!
        backend.teardown_swapchain_interop();
        drop(backend);
        drop(slate_tex);
        drop(target_tex0);
        drop(target_tex1);
        drop(fence);
        assert_eq!(live_vk_image_count(), vk_imgs_before, "leaked VkImportedImage");
        assert_eq!(live_vk_semaphore_count(), vk_sems_before, "leaked VkImportedSemaphore");
        assert_eq!(live_win32_handle_count(), handles_before, "leaked Win32 NT handle");
    }

    #[test]
    fn live_backend_universal_material_normal_orm_emissive_triplanar_and_wind_wpo() {
        use ark_material_bridge::{
            translate_material, MaterialFeatureFlags, MaterialTableBuilder, OrmChannelSwizzle, RawUeMaterialSnapshot,
            TextureCompression, TexturePixelFormat, TextureSlot, UeBlendMode, UeShadingModel,
        };

        let Ok(mut backend) = LiveBackend::new(128, 128) else {
            return; // Skip on headless CI without discrete Vulkan adapter.
        };

        // Large front-facing quad covering center pixel (64, 64), UV in [0,1], Z in [0..400 cm] for WPO.
        let quad_verts = [
            LiveVertex {
                pos: [-120.0, 200.0, -40.0],
                normal: [0.0, -1.0, 0.0],
                uv: [0.0, 0.0],
                tangent: [1.0, 0.0, 0.0, 1.0],
            },
            LiveVertex {
                pos: [120.0, 200.0, -40.0],
                normal: [0.0, -1.0, 0.0],
                uv: [1.0, 0.0],
                tangent: [1.0, 0.0, 0.0, 1.0],
            },
            LiveVertex {
                pos: [120.0, 200.0, 220.0],
                normal: [0.0, -1.0, 0.0],
                uv: [1.0, 1.0],
                tangent: [1.0, 0.0, 0.0, 1.0],
            },
            LiveVertex {
                pos: [-120.0, 200.0, 220.0],
                normal: [0.0, -1.0, 0.0],
                uv: [0.0, 1.0],
                tangent: [1.0, 0.0, 0.0, 1.0],
            },
        ];
        backend.upload_mesh(100, &quad_verts, &[0, 1, 2, 0, 2, 3]);

        // Upload Albedo (mid-gray), Tilted Normal (linear Rgba8Unorm), Linear ORM, and Cyan Emissive.
        let albedo_px = [160u8, 160, 160, 255].repeat(16);
        let tilted_normal_px = [245u8, 128, 170, 255].repeat(16); // strongly tilted +X tangent normal
        let orm_px = [40u8, 235, 255, 255].repeat(16); // R=0.16, G=0.92, B=1.0 (dramatically different under ORM vs RMO!)
        let emissive_px = [40u8, 200, 255, 255].repeat(16); // glowing Tek cyan

        assert!(backend.upload_texture(
            200,
            LiveTextureUpload {
                width: 4,
                height: 4,
                format: LiveTextureFormat::Rgba8Srgb,
                bytes: &albedo_px,
            }
        ));
        assert!(backend.upload_texture(
            201,
            LiveTextureUpload {
                width: 4,
                height: 4,
                format: LiveTextureFormat::Rgba8Unorm,
                bytes: &tilted_normal_px,
            }
        ));
        assert!(backend.upload_texture(
            202,
            LiveTextureUpload {
                width: 4,
                height: 4,
                format: LiveTextureFormat::Rgba8Unorm,
                bytes: &orm_px,
            }
        ));
        assert!(backend.upload_texture(
            203,
            LiveTextureUpload {
                width: 4,
                height: 4,
                format: LiveTextureFormat::Rgba8Srgb,
                bytes: &emissive_px,
            }
        ));

        // Build MaterialTableBuilder with slot 0 reserved as neutral sentinel.
        let mut table = MaterialTableBuilder::new();
        let _sentinel = table.insert(0, UniversalMaterialGpu::default());

        // Material A: Flat neutral normal (no normal map)
        let snap_flat = RawUeMaterialSnapshot::new("MI_Test_Flat").with_texture(TextureSlot::new(
            "BaseColor",
            "T_Rock_D",
            200,
            TexturePixelFormat::Rgba8,
            Some(true),
            4,
            4,
        ));
        let tr_flat = translate_material(&snap_flat);
        let slot_flat = table.insert(1, tr_flat.gpu);

        // Material B: Same albedo + strongly tilted tangent-space normal map
        let snap_normal = RawUeMaterialSnapshot::new("MI_Test_Normal")
            .with_texture(TextureSlot::new(
                "BaseColor",
                "T_Rock_D",
                200,
                TexturePixelFormat::Rgba8,
                Some(true),
                4,
                4,
            ))
            .with_texture(
                TextureSlot::new("Normal", "T_Rock_N", 201, TexturePixelFormat::Bc5, Some(false), 4, 4)
                    .with_compression(TextureCompression::Normalmap),
            );
        let tr_normal = translate_material(&snap_normal);
        assert!(tr_normal.feature_flags.contains(MaterialFeatureFlags::HAS_NORMAL_TEX));
        let slot_normal = table.insert(2, tr_normal.gpu);

        // Material C: ORM swizzle (R=AO=0.16, G=Rough=0.92, B=Metal=1.0 -> dark AO metallic)
        let snap_orm = RawUeMaterialSnapshot::new("MI_Test_Orm")
            .with_texture(TextureSlot::new(
                "BaseColor",
                "T_Metal_D",
                200,
                TexturePixelFormat::Rgba8,
                Some(true),
                4,
                4,
            ))
            .with_texture(
                TextureSlot::new("ORM", "T_Metal_ORM", 202, TexturePixelFormat::Rgba8, Some(false), 4, 4)
                    .with_compression(TextureCompression::Masks),
            );
        let tr_orm = translate_material(&snap_orm);
        assert_eq!(tr_orm.orm_swizzle, OrmChannelSwizzle::Orm);
        let slot_orm = table.insert(3, tr_orm.gpu);

        // Material D: RMO swizzle on the EXACT same texture (R=Rough=0.16, G=Metal=0.92, B=AO=1.0 -> bright AO glossy!)
        let snap_rmo = RawUeMaterialSnapshot::new("MI_Test_Rmo")
            .with_texture(TextureSlot::new(
                "BaseColor",
                "T_Metal_D",
                200,
                TexturePixelFormat::Rgba8,
                Some(true),
                4,
                4,
            ))
            .with_texture(
                TextureSlot::new(
                    "RoughMetalAO_Map",
                    "T_Mod_RMO",
                    202,
                    TexturePixelFormat::Rgba8,
                    Some(false),
                    4,
                    4,
                )
                .with_compression(TextureCompression::Masks),
            );
        let tr_rmo = translate_material(&snap_rmo);
        assert_eq!(tr_rmo.orm_swizzle, OrmChannelSwizzle::Rmo);
        let slot_rmo = table.insert(4, tr_rmo.gpu);

        // Material E: Glowing Emissive Obelisk/Tek runes (HDR boost = 4.0)
        let snap_emissive = RawUeMaterialSnapshot::new("MI_Tek_Obelisk_Glow")
            .with_scalar("EmissiveIntensity", 4.0)
            .with_vector("EmissiveColor", [0.4, 0.9, 1.0, 1.0])
            .with_texture(TextureSlot::new(
                "BaseColor",
                "T_Tek_D",
                200,
                TexturePixelFormat::Rgba8,
                Some(true),
                4,
                4,
            ))
            .with_texture(TextureSlot::new(
                "Emissive",
                "T_Tek_E",
                203,
                TexturePixelFormat::Rgba8,
                Some(true),
                4,
                4,
            ));
        let tr_emissive = translate_material(&snap_emissive);
        assert!(tr_emissive
            .feature_flags
            .contains(MaterialFeatureFlags::HAS_EMISSIVE_TEX));
        let slot_emissive = table.insert(5, tr_emissive.gpu);

        // Material F: Two-sided foliage with backlit SSS + Wind WPO + Triplanar cliff rock
        let snap_foliage = RawUeMaterialSnapshot::new("MI_Island_PalmFrond_01")
            .with_blend_mode(UeBlendMode::Masked)
            .with_shading_model(UeShadingModel::TwoSidedFoliage)
            .with_two_sided(true)
            .with_scalar("WindStrength", 0.30)
            .with_texture(TextureSlot::new(
                "BaseColor",
                "T_Palm_D",
                200,
                TexturePixelFormat::Rgba8,
                Some(true),
                4,
                4,
            ));
        let tr_foliage = translate_material(&snap_foliage);
        assert!(tr_foliage.feature_flags.contains(MaterialFeatureFlags::WIND_WPO));
        assert!(tr_foliage
            .feature_flags
            .contains(MaterialFeatureFlags::TWO_SIDED_FOLIAGE));
        let slot_foliage = table.insert(6, tr_foliage.gpu);

        let snap_triplanar = RawUeMaterialSnapshot::new("MI_WorldAligned_Cliff")
            .with_scalar("WorldScale_CM", 250.0)
            .with_texture(TextureSlot::new(
                "BaseColor",
                "T_Cliff_D",
                200,
                TexturePixelFormat::Rgba8,
                Some(true),
                4,
                4,
            ))
            .with_texture(
                TextureSlot::new("Normal", "T_Cliff_N", 201, TexturePixelFormat::Bc5, Some(false), 4, 4)
                    .with_compression(TextureCompression::Normalmap),
            );
        let tr_triplanar = translate_material(&snap_triplanar);
        assert!(tr_triplanar
            .feature_flags
            .contains(MaterialFeatureFlags::TRIPLANAR_WORLD_ALIGNED));
        let slot_triplanar = table.insert(7, tr_triplanar.gpu);

        let table_bytes = table.to_gpu_bytes();
        let table_hash = table.table_hash();
        backend.upload_material_table(&table_bytes, table_hash);
        // Repeating with identical hash is a zero-upload steady-state no-op.
        backend.upload_material_table(&table_bytes, table_hash);

        const K_FLAT: u64 = 1001;
        const K_NORMAL: u64 = 1002;
        const K_ORM: u64 = 1003;
        const K_RMO: u64 = 1004;
        const K_EMISSIVE: u64 = 1005;
        const K_FOLIAGE: u64 = 1006;
        const K_TRIPLANAR: u64 = 1007;

        backend.register_material_binding(
            K_FLAT,
            LiveMaterialBinding {
                material_slot: slot_flat.0,
                feature_flags: tr_flat.feature_flags.bits(),
                albedo_tex_key: 200,
                normal_tex_key: 0,
                orm_tex_key: 0,
                emissive_tex_key: 0,
            },
        );
        backend.register_material_binding(
            K_NORMAL,
            LiveMaterialBinding {
                material_slot: slot_normal.0,
                feature_flags: tr_normal.feature_flags.bits(),
                albedo_tex_key: 200,
                normal_tex_key: 201,
                orm_tex_key: 0,
                emissive_tex_key: 0,
            },
        );
        backend.register_material_binding(
            K_ORM,
            LiveMaterialBinding {
                material_slot: slot_orm.0,
                feature_flags: tr_orm.feature_flags.bits(),
                albedo_tex_key: 200,
                normal_tex_key: 0,
                orm_tex_key: 202,
                emissive_tex_key: 0,
            },
        );
        backend.register_material_binding(
            K_RMO,
            LiveMaterialBinding {
                material_slot: slot_rmo.0,
                feature_flags: tr_rmo.feature_flags.bits(),
                albedo_tex_key: 200,
                normal_tex_key: 0,
                orm_tex_key: 202,
                emissive_tex_key: 0,
            },
        );
        backend.register_material_binding(
            K_EMISSIVE,
            LiveMaterialBinding {
                material_slot: slot_emissive.0,
                feature_flags: tr_emissive.feature_flags.bits(),
                albedo_tex_key: 200,
                normal_tex_key: 0,
                orm_tex_key: 0,
                emissive_tex_key: 203,
            },
        );
        backend.register_material_binding(
            K_FOLIAGE,
            LiveMaterialBinding {
                material_slot: slot_foliage.0,
                feature_flags: tr_foliage.feature_flags.bits(),
                albedo_tex_key: 200,
                normal_tex_key: 0,
                orm_tex_key: 0,
                emissive_tex_key: 0,
            },
        );
        backend.register_material_binding(
            K_TRIPLANAR,
            LiveMaterialBinding {
                material_slot: slot_triplanar.0,
                feature_flags: tr_triplanar.feature_flags.bits(),
                albedo_tex_key: 200,
                normal_tex_key: 201,
                orm_tex_key: 0,
                emissive_tex_key: 0,
            },
        );
        assert!(backend.has_material_binding(K_NORMAL));
        assert_eq!(backend.cached_material_binding_count(), 7);

        let vp: Mat4 = [
            [1.0, 0.0, 0.0, 0.0],
            [0.0, 0.0, 0.0, 1.0],
            [0.0, 1.0, 0.0, 0.0],
            [0.0, 0.0, 10.0, 0.0],
        ];
        let inv_vp = mat4_inverse(&vp).unwrap();
        let ident = [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0]];
        let render_mat =
            |backend: &mut LiveBackend, mat_key: u64, sun_dir: [f32; 3], sun_intensity: f32, time_seconds: f32| {
                let pkt = LiveFramePacket {
                    view_projection: vp,
                    inv_view_projection: inv_vp,
                    camera_world_z: 150.0,
                    water_level_rel_z: -500.0,
                    water_enabled: false,
                    time_seconds,
                    sun_direction: sun_dir,
                    sun_color: [1.0, 0.96, 0.90],
                    sun_intensity,
                    instances: vec![LiveInstance {
                        rows: ident,
                        tint: [1.0, 1.0, 1.0, 0.33],
                        material_params: [0.8, 0.0, 0.0, 0.0],
                    }],
                    skinned_instances: Vec::new(),
                    bone_matrices: Vec::new(),
                    lights: Vec::new(),
                    draws: vec![LiveMeshDraw {
                        mesh_key: 100,
                        texture_key: mat_key,
                        indices: 0..6,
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
                backend.render(&pkt).expect("render bridged material").rgba
            };

        let center_px = |rgba: &[u8]| -> [u8; 3] {
            let idx = (64 * 128 + 64) * 4;
            [rgba[idx], rgba[idx + 1], rgba[idx + 2]]
        };

        // 1. Tangent-space normal map with grazing +X sun visibly shifts lighting vs flat normal!
        let flat_rgba = render_mat(&mut backend, K_FLAT, [0.85, -0.30, 0.42], 3.8, 0.0);
        let normal_rgba = render_mat(&mut backend, K_NORMAL, [0.85, -0.30, 0.42], 3.8, 0.0);
        let flat_c = center_px(&flat_rgba);
        let norm_c = center_px(&normal_rgba);
        let norm_diff: i32 = (0..3)
            .map(|c| (i32::from(norm_c[c]) - i32::from(flat_c[c])).abs())
            .sum();
        assert!(
            norm_diff >= 20,
            "tilted normal map must perturb GPU lighting (flat={flat_c:?}, normal={norm_c:?})"
        );

        // 2. ORM vs RMO swizzle on identical packed texture produces distinct AO/roughness/metallic!
        let orm_rgba = render_mat(&mut backend, K_ORM, [0.0, -0.92, 0.38], 3.8, 0.0);
        let rmo_rgba = render_mat(&mut backend, K_RMO, [0.0, -0.92, 0.38], 3.8, 0.0);
        let orm_c = center_px(&orm_rgba);
        let rmo_c = center_px(&rmo_rgba);
        assert_ne!(
            orm_c, rmo_c,
            "ORM vs RMO swizzle must unpack distinct PBR channels on GPU (orm={orm_c:?}, rmo={rmo_c:?})"
        );

        // 3. Emissive HDR boost glows bright cyan even with sun_intensity = 0!
        let dark_flat = render_mat(&mut backend, K_FLAT, [0.0, -0.9, 0.4], 0.0, 0.0);
        let glow_emissive = render_mat(&mut backend, K_EMISSIVE, [0.0, -0.9, 0.4], 0.0, 0.0);
        let dark_c = center_px(&dark_flat);
        let glow_c = center_px(&glow_emissive);
        assert!(
            glow_c[2] > dark_c[2].saturating_add(80) && glow_c[2] >= 180,
            "emissive HDR glow must brighten blue/cyan channel in darkness (dark={dark_c:?}, glow={glow_c:?})"
        );

        // 4. Two-sided foliage Wind WPO displaces silhouette over time, and Triplanar renders cleanly!
        let fol_t0 = render_mat(&mut backend, K_FOLIAGE, [0.4, -0.3, 0.85], 3.5, 0.0);
        let fol_t1 = render_mat(&mut backend, K_FOLIAGE, [0.4, -0.3, 0.85], 3.5, 1.4);
        assert_ne!(
            fol_t0, fol_t1,
            "WIND_WPO must animate foliage vertices across frame time"
        );
        let tri_rgba = render_mat(&mut backend, K_TRIPLANAR, [0.4, -0.3, 0.85], 3.5, 0.0);
        let tri_c = center_px(&tri_rgba);
        assert!(
            tri_c[0] > 20 || tri_c[1] > 20 || tri_c[2] > 20,
            "triplanar rock must render lit surface: {tri_c:?}"
        );

        backend.clear_caches();
        assert_eq!(backend.cached_material_binding_count(), 0);
    }

    #[test]
    fn live_backend_3d_volumetric_clouds_render_and_depth_occlude() {
        let Ok(mut backend) = LiveBackend::new(256, 256) else {
            return; // Skip on headless CI without discrete Vulkan adapter.
        };

        // Tall dark-red foreground pillar (like a close Obelisk/cliff) centered horizontally
        // at Y = 220 cm, spanning X = [-45..45], Z = [-50..180] — strictly in front of clouds (1200..4200 m).
        let pillar_verts = [
            LiveVertex {
                pos: [-45.0, 220.0, -50.0],
                normal: [0.0, -1.0, 0.0],
                uv: [0.0, 0.0],
                tangent: [1.0, 0.0, 0.0, 1.0],
            },
            LiveVertex {
                pos: [45.0, 220.0, -50.0],
                normal: [0.0, -1.0, 0.0],
                uv: [1.0, 0.0],
                tangent: [1.0, 0.0, 0.0, 1.0],
            },
            LiveVertex {
                pos: [45.0, 220.0, 180.0],
                normal: [0.0, -1.0, 0.0],
                uv: [1.0, 1.0],
                tangent: [1.0, 0.0, 0.0, 1.0],
            },
            LiveVertex {
                pos: [-45.0, 220.0, 180.0],
                normal: [0.0, -1.0, 0.0],
                uv: [0.0, 1.0],
                tangent: [1.0, 0.0, 0.0, 1.0],
            },
        ];
        backend.upload_mesh(701, &pillar_verts, &[0, 1, 2, 0, 2, 3]);

        // Reversed-Z camera looking along +Y, +X right, +Z up (slightly pitched up so upper 65% is open sky).
        // Column-major: clip = (0.75*x, 0.75*(z - 0.18*y), 10.0, y)
        let vp: Mat4 = [
            [0.75, 0.0, 0.0, 0.0],
            [0.0, -0.18 * 0.75, 0.0, 1.0],
            [0.0, 0.75, 0.0, 0.0],
            [0.0, 0.0, 10.0, 0.0],
        ];
        let inv_vp = mat4_inverse(&vp).unwrap();
        let ident = [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0]];
        let packet = LiveFramePacket {
            view_projection: vp,
            inv_view_projection: inv_vp,
            camera_world_z: 150.0,
            water_level_rel_z: -500.0,
            water_enabled: false,
            time_seconds: 12.0,
            sun_direction: [0.45, 0.45, 0.77],
            sun_color: [1.0, 0.95, 0.86],
            sun_intensity: 3.4,
            instances: vec![LiveInstance {
                rows: ident,
                tint: [0.55, 0.08, 0.06, 0.0], // distinct crimson pillar
                material_params: [0.85, 0.0, 0.0, 0.0],
            }],
            skinned_instances: Vec::new(),
            bone_matrices: Vec::new(),
            lights: Vec::new(),
            draws: vec![LiveMeshDraw {
                mesh_key: 701,
                texture_key: 0,
                indices: 0..6,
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

        let img = backend.render(&packet).expect("3D volumetric cloud render");
        assert_eq!(img.rgba.len(), 256 * 256 * 4);

        // 1. Foreground pillar center (x=128, y=100) must remain warm crimson (R >> B), proving
        // Reversed-Z depth bounding prevents clouds from bleeding over foreground geometry!
        let p_idx = (100 * 256 + 128) * 4;
        let pillar_px = [img.rgba[p_idx], img.rgba[p_idx + 1], img.rgba[p_idx + 2]];
        assert!(
            pillar_px[0] > pillar_px[2].saturating_add(35),
            "foreground pillar must occlude 3D volumetric clouds (got {pillar_px:?})"
        );

        // 2. Open sky left & right of pillar (rows 12..100, cols 8..80 and 176..248) must show
        // genuine 3D raymarched cumulus cloud luminance modulation (not flat uniform sky!).
        let mut min_luma = 255.0f32;
        let mut max_luma = 0.0f32;
        let mut sum_luma = 0.0f64;
        let mut sum_luma2 = 0.0f64;
        let mut count = 0usize;
        for y in 12..100usize {
            for x in (8..80usize).chain(176..248usize) {
                let idx = (y * 256 + x) * 4;
                let luma = 0.299 * f32::from(img.rgba[idx])
                    + 0.587 * f32::from(img.rgba[idx + 1])
                    + 0.114 * f32::from(img.rgba[idx + 2]);
                min_luma = min_luma.min(luma);
                max_luma = max_luma.max(luma);
                sum_luma += f64::from(luma);
                sum_luma2 += f64::from(luma) * f64::from(luma);
                count += 1;
            }
        }
        let mean = sum_luma / count as f64;
        let std_dev = (sum_luma2 / count as f64 - mean * mean).max(0.0).sqrt();
        assert!(
            max_luma - min_luma >= 18.0 && std_dev >= 3.0,
            "3D volumetric cloud pass must produce non-flat cloud luminance (range={min_luma:.1}..{max_luma:.1}, std={std_dev:.2})"
        );
    }

    #[test]
    fn live_backend_landscape_weightmap_blends_all_four_semantic_layers() {
        let Ok(mut backend) = LiveBackend::new(128, 128) else {
            return; // Skip on headless CI without discrete Vulkan adapter.
        };

        // Flat horizontal landscape tile in local XY [0..1000] x [0..1000] at Z = 0.
        // We view it top-down/tilted so all 4 quadrants map directly onto the viewport!
        let tile_verts = [
            LiveVertex {
                pos: [0.0, 0.0, 0.0],
                normal: [0.0, 0.0, 1.0],
                uv: [0.0, 0.0],
                tangent: [1.0, 0.0, 0.0, 1.0],
            },
            LiveVertex {
                pos: [1000.0, 0.0, 0.0],
                normal: [0.0, 0.0, 1.0],
                uv: [25.0, 0.0],
                tangent: [1.0, 0.0, 0.0, 1.0],
            },
            LiveVertex {
                pos: [1000.0, 1000.0, 0.0],
                normal: [0.0, 0.0, 1.0],
                uv: [25.0, 25.0],
                tangent: [1.0, 0.0, 0.0, 1.0],
            },
            LiveVertex {
                pos: [0.0, 1000.0, 0.0],
                normal: [0.0, 0.0, 1.0],
                uv: [0.0, 25.0],
                tangent: [1.0, 0.0, 0.0, 1.0],
            },
        ];
        const TILE_KEY: u64 = (1u64 << 63) | 0x4200;
        backend.upload_mesh(TILE_KEY, &tile_verts, &[0, 1, 2, 0, 2, 3]);

        // 16x16 4-quadrant semantic splat texture:
        //   (u<0.5, v<0.5) -> R=255 (DrySand)
        //   (u>=0.5, v<0.5) -> G=255 (WetSand)
        //   (u<0.5, v>=0.5) -> B=255 (Grass/Dirt)
        //   (u>=0.5, v>=0.5) -> A=255 (Triplanar Cliff Rock)
        let mut splat = vec![0u8; 16 * 16 * 4];
        for y in 0..16usize {
            for x in 0..16usize {
                let off = (y * 16 + x) * 4;
                match (x >= 8, y >= 8) {
                    (false, false) => splat[off..off + 4].copy_from_slice(&[255, 0, 0, 0]),
                    (true, false) => splat[off..off + 4].copy_from_slice(&[0, 255, 0, 0]),
                    (false, true) => splat[off..off + 4].copy_from_slice(&[0, 0, 255, 0]),
                    (true, true) => splat[off..off + 4].copy_from_slice(&[0, 0, 0, 255]),
                }
            }
        }
        assert!(backend.upload_landscape_weightmap(TILE_KEY, 16, 16, &splat));
        assert!(backend.has_landscape_weightmap(TILE_KEY));
        assert_eq!(backend.cached_landscape_weightmap_count(), 1);

        // Orthographic-like top-down Reversed-Z view centered over the tile:
        // Tile shifted to world X in [-500..500], Y in [-500..500], Z = -600 (camera 600 cm above).
        // clip = (x / 500, -y / 500, 0.5, 1.0) so:
        //   top-left     (x=-250, y=-250 -> u=0.25, v=0.25 -> DrySand)
        //   top-right    (x=+250, y=-250 -> u=0.75, v=0.25 -> WetSand)
        //   bottom-left  (x=-250, y=+250 -> u=0.25, v=0.75 -> Grass)
        //   bottom-right (x=+250, y=+250 -> u=0.75, v=0.75 -> Rock)
        let vp: Mat4 = [
            [1.0 / 500.0, 0.0, 0.0, 0.0],
            [0.0, -1.0 / 500.0, 0.0, 0.0],
            [0.0, 0.0, -1.0 / 2000.0, 0.0],
            [0.0, 0.0, 0.2, 1.0],
        ];
        let inv_vp = mat4_inverse(&vp).unwrap();
        let tile_rows = [
            [1.0, 0.0, 0.0, -500.0],
            [0.0, 1.0, 0.0, -500.0],
            [0.0, 0.0, 1.0, -600.0],
        ];
        let packet = LiveFramePacket {
            view_projection: vp,
            inv_view_projection: inv_vp,
            camera_world_z: 620.0,
            water_level_rel_z: -620.0,
            water_enabled: true,
            time_seconds: 1.0,
            sun_direction: [0.55, 0.55, 0.62],
            sun_color: [1.0, 0.95, 0.85],
            sun_intensity: 3.4,
            instances: vec![LiveInstance {
                rows: tile_rows,
                tint: [1.0, 1.0, 1.0, 0.0],
                material_params: [0.85, 0.0, 0.0, 0.0],
            }],
            skinned_instances: Vec::new(),
            bone_matrices: Vec::new(),
            lights: Vec::new(),
            draws: Vec::new(),
            skinned_draws: Vec::new(),
            landscape_draws: vec![LiveLandscapeDraw {
                mesh_key: TILE_KEY,
                instances: 0..1,
            }],
        };

        let img = backend.render(&packet).expect("weightmap-blended landscape render");

        let avg_quad = |x0: usize, y0: usize| -> [f32; 3] {
            let mut acc = [0.0f32; 3];
            let mut n = 0.0f32;
            for y in y0..(y0 + 24) {
                for x in x0..(x0 + 24) {
                    let idx = (y * 128 + x) * 4;
                    acc[0] += f32::from(img.rgba[idx]);
                    acc[1] += f32::from(img.rgba[idx + 1]);
                    acc[2] += f32::from(img.rgba[idx + 2]);
                    n += 1.0;
                }
            }
            [acc[0] / n, acc[1] / n, acc[2] / n]
        };

        let dry = avg_quad(20, 20);
        let wet = avg_quad(84, 20);
        let grass = avg_quad(20, 84);
        let rock = avg_quad(84, 84);

        let luma = |c: [f32; 3]| 0.299 * c[0] + 0.587 * c[1] + 0.114 * c[2];
        // 1. Dry sand must be warm golden tan (R > G > B) and brighter than wet sand!
        assert!(
            dry[0] > dry[1] && dry[1] > dry[2],
            "dry sand must be warm tan (got {dry:?})"
        );
        assert!(
            luma(dry) > luma(wet) + 25.0,
            "wet sand must be darker than dry sand (dry={dry:?}, wet={wet:?})"
        );
        // 2. Tropical grass must have clearly stronger green dominance (G >= R) than sand or rock!
        assert!(
            grass[1] > grass[0] && (grass[1] / grass[0].max(1.0)) > (dry[1] / dry[0].max(1.0)) + 0.18,
            "grass layer must exhibit tropical green dominance (grass={grass:?}, dry={dry:?})"
        );
        // 3. Cliff rock must be warm ochre/stone (R > B) and clearly distinct from grass!
        assert!(
            rock[0] > rock[2] + 15.0 && (rock[0] - grass[0]).abs() + (rock[1] - grass[1]).abs() > 18.0,
            "cliff rock layer must be distinct warm sandstone (rock={rock:?}, grass={grass:?})"
        );

        // Verify clear_caches evicts uploaded landscape weightmaps and fallback still renders cleanly!
        backend.clear_caches();
        assert_eq!(backend.cached_landscape_weightmap_count(), 0);
        assert!(!backend.has_landscape_weightmap(TILE_KEY));
        backend.upload_mesh(TILE_KEY, &tile_verts, &[0, 1, 2, 0, 2, 3]);
        let fallback_img = backend
            .render(&packet)
            .expect("v1 fallback landscape render without weightmap");
        assert_eq!(fallback_img.rgba.len(), 128 * 128 * 4);
    }

    #[test]
    fn live_backend_arkvksp2_record_save_and_replay_preserves_bytes_and_pixels() {
        use ark_material_bridge::{
            translate_material, MaterialTableBuilder, RawUeMaterialSnapshot, TextureCompression, TexturePixelFormat,
            TextureSlot,
        };

        let Ok(mut src) = LiveBackend::new(128, 128) else {
            return; // Skip if no Vulkan adapter available.
        };
        let vp: Mat4 = [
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
            camera_world_z: 180.0,
            water_level_rel_z: -60.0,
            water_enabled: true,
            time_seconds: 9.25,
            sun_direction: [0.5, -0.35, 0.79],
            sun_color: [1.0, 0.93, 0.82],
            sun_intensity: 4.5,
            instances: vec![
                LiveInstance {
                    rows: ident,
                    tint: [1.0, 1.0, 1.0, 0.33],
                    material_params: [0.65, 0.0, 0.0, 0.0],
                },
                LiveInstance {
                    rows: [[1.0, 0.0, 0.0, -500.0], [0.0, 1.0, 0.0, 150.0], [0.0, 0.0, 1.0, -120.0]],
                    tint: [1.0, 1.0, 1.0, 0.0],
                    material_params: [0.85, 0.0, 0.0, 0.0],
                },
            ],
            skinned_instances: Vec::new(),
            bone_matrices: Vec::new(),
            lights: Vec::new(),
            draws: vec![LiveMeshDraw {
                mesh_key: 100,
                texture_key: 5001,
                indices: 0..6,
                instances: 0..1,
                alpha_masked: false,
                two_sided: true,
                cast_shadow: true,
                near_shadow: true,
                shadow_only: false,
            }],
            skinned_draws: Vec::new(),
            landscape_draws: vec![LiveLandscapeDraw {
                mesh_key: (1u64 << 63) | 0x77,
                instances: 1..2,
            }],
        };

        let dir = std::env::temp_dir().join(format!("ark_vksp2_live_rt_{}", std::process::id()));
        let path = dir.join("scene_v2_live.bin");

        // Capture disabled by default -> save_snapshot fails with zero recording overhead.
        assert!(src.save_snapshot(&packet, &path).is_err());

        src.enable_snapshot_capture();
        let quad_verts = [
            LiveVertex {
                pos: [-90.0, 220.0, -30.0],
                normal: [0.0, -1.0, 0.0],
                uv: [0.0, 0.0],
                tangent: [1.0, 0.0, 0.0, 1.0],
            },
            LiveVertex {
                pos: [90.0, 220.0, -30.0],
                normal: [0.0, -1.0, 0.0],
                uv: [1.0, 0.0],
                tangent: [1.0, 0.0, 0.0, 1.0],
            },
            LiveVertex {
                pos: [90.0, 220.0, 140.0],
                normal: [0.0, -1.0, 0.0],
                uv: [1.0, 1.0],
                tangent: [1.0, 0.0, 0.0, 1.0],
            },
            LiveVertex {
                pos: [-90.0, 220.0, 140.0],
                normal: [0.0, -1.0, 0.0],
                uv: [0.0, 1.0],
                tangent: [1.0, 0.0, 0.0, 1.0],
            },
        ];
        src.upload_mesh(100, &quad_verts, &[0, 1, 2, 0, 2, 3]);
        const TILE_KEY: u64 = (1u64 << 63) | 0x77;
        let land_verts = [
            LiveVertex {
                pos: [0.0, 0.0, 0.0],
                normal: [0.0, 0.0, 1.0],
                uv: [0.0, 0.0],
                tangent: [1.0, 0.0, 0.0, 1.0],
            },
            LiveVertex {
                pos: [1000.0, 0.0, 0.0],
                normal: [0.0, 0.0, 1.0],
                uv: [10.0, 0.0],
                tangent: [1.0, 0.0, 0.0, 1.0],
            },
            LiveVertex {
                pos: [1000.0, 1000.0, 0.0],
                normal: [0.0, 0.0, 1.0],
                uv: [10.0, 10.0],
                tangent: [1.0, 0.0, 0.0, 1.0],
            },
            LiveVertex {
                pos: [0.0, 1000.0, 0.0],
                normal: [0.0, 0.0, 1.0],
                uv: [0.0, 10.0],
                tangent: [1.0, 0.0, 0.0, 1.0],
            },
        ];
        src.upload_mesh(TILE_KEY, &land_verts, &[0, 1, 2, 0, 2, 3]);

        let albedo_px = [175u8, 150, 120, 255].repeat(16);
        let normal_px = [235u8, 128, 180, 255].repeat(16);
        let orm_px = [180u8, 90, 200, 255].repeat(16);
        let emissive_px = [30u8, 180, 240, 255].repeat(16);
        assert!(src.upload_texture(
            200,
            LiveTextureUpload {
                width: 4,
                height: 4,
                format: LiveTextureFormat::Rgba8Srgb,
                bytes: &albedo_px
            }
        ));
        assert!(src.upload_texture(
            201,
            LiveTextureUpload {
                width: 4,
                height: 4,
                format: LiveTextureFormat::Rgba8Unorm,
                bytes: &normal_px
            }
        ));
        assert!(src.upload_texture(
            202,
            LiveTextureUpload {
                width: 4,
                height: 4,
                format: LiveTextureFormat::Rgba8Unorm,
                bytes: &orm_px
            }
        ));
        assert!(src.upload_texture(
            203,
            LiveTextureUpload {
                width: 4,
                height: 4,
                format: LiveTextureFormat::Rgba8Srgb,
                bytes: &emissive_px
            }
        ));

        let mut table = MaterialTableBuilder::new();
        let _ = table.insert(0, UniversalMaterialGpu::default());
        let mat_snap = RawUeMaterialSnapshot::new("MI_RoundTrip_Rock")
            .with_scalar("EmissiveIntensity", 1.75)
            .with_vector("EmissiveColor", [0.3, 0.85, 1.0, 1.0])
            .with_texture(TextureSlot::new(
                "BaseColor",
                "T_D",
                200,
                TexturePixelFormat::Rgba8,
                Some(true),
                4,
                4,
            ))
            .with_texture(
                TextureSlot::new("Normal", "T_N", 201, TexturePixelFormat::Bc5, Some(false), 4, 4)
                    .with_compression(TextureCompression::Normalmap),
            )
            .with_texture(
                TextureSlot::new("ORM", "T_ORM", 202, TexturePixelFormat::Rgba8, Some(false), 4, 4)
                    .with_compression(TextureCompression::Masks),
            )
            .with_texture(TextureSlot::new(
                "Emissive",
                "T_E",
                203,
                TexturePixelFormat::Rgba8,
                Some(true),
                4,
                4,
            ));
        let tr = translate_material(&mat_snap);
        let slot = table.insert(5001, tr.gpu);
        let table_hash = table.table_hash();
        src.upload_universal_materials(table.as_slice(), table_hash);
        let binding = LiveMaterialBinding {
            material_slot: slot.0,
            feature_flags: tr.feature_flags.bits(),
            albedo_tex_key: 200,
            normal_tex_key: 201,
            orm_tex_key: 202,
            emissive_tex_key: 203,
        };
        src.register_material_binding(5001, binding);

        let splat = [180u8, 40, 25, 10].repeat(16);
        assert!(src.upload_landscape_weightmap(TILE_KEY, 4, 4, &splat));

        let custom_params = LiveFrameParams {
            sun_intensity: 7.25,
            sun_color_rgb: [1.0, 0.91, 0.78],
            sky_intensity: 1.45,
            sky_zenith_rgb: [0.11, 0.39, 0.66],
            sky_horizon_rgb: [0.82, 0.87, 0.77],
            lower_hemisphere_rgb: [0.42, 0.31, 0.19],
            fog_density: 0.025,
            fog_height_falloff: 0.22,
            fog_inscattering_rgb: [0.64, 0.76, 0.81],
            fog_start_distance: 4100.0,
            cloud_bottom_km: 1.35,
            cloud_height_km: 3.40,
            exposure_ev100: 0.25,
            bloom_intensity: 0.19,
            ao_intensity: 0.92,
        };
        src.set_frame_params(custom_params);

        let live_img = src.render(&packet).expect("live render before save");
        src.save_snapshot(&packet, &path).expect("save ARKVKSP2");

        // Verify file magic is ARKVKSP2 and backward-compatible with v1 loader.
        let raw_bytes = std::fs::read(&path).expect("read saved snapshot bytes");
        assert_eq!(&raw_bytes[..8], b"ARKVKSP2");
        let base_only = SceneSnapshot::load_from_file(&path).expect("v1 loader reads v2");
        assert_eq!(base_only.width, 128);

        // Verify full v2 load preserves all sections byte-exact.
        let loaded = SceneSnapshotV2::load_from_file(&path).expect("load ARKVKSP2");
        assert_eq!(loaded.version, 2);
        assert_eq!(loaded.material_table_hash, table_hash);
        assert_eq!(loaded.universal_materials, table.as_slice());
        assert_eq!(loaded.material_bindings.len(), 1);
        assert_eq!(loaded.material_bindings[0].key, 5001);
        assert_eq!(loaded.material_bindings[0].binding, binding);
        assert_eq!(loaded.landscape_weightmaps.len(), 1);
        assert_eq!(loaded.landscape_weightmaps[0].tile_mesh_key, TILE_KEY);
        assert_eq!(loaded.landscape_weightmaps[0].splat_weights, splat);
        assert_eq!(loaded.frame_params, Some(custom_params));

        // Replay into a fresh LiveBackend and prove pixel-exact reproduction!
        let mut dst = LiveBackend::new(loaded.base.width, loaded.base.height).expect("dst backend");
        for m in &loaded.base.meshes {
            dst.upload_mesh(m.key, &m.vertices, &m.indices);
        }
        for t in &loaded.base.textures {
            assert!(dst.upload_texture(
                t.key,
                LiveTextureUpload {
                    width: t.width,
                    height: t.height,
                    format: t.format,
                    bytes: &t.bytes,
                }
            ));
        }
        dst.upload_universal_materials(&loaded.universal_materials, loaded.material_table_hash);
        for mb in &loaded.material_bindings {
            dst.register_material_binding(mb.key, mb.binding);
        }
        for lw in &loaded.landscape_weightmaps {
            assert!(dst.upload_landscape_weightmap(lw.tile_mesh_key, lw.width, lw.height, &lw.splat_weights));
        }
        if let Some(fp) = loaded.frame_params {
            dst.set_frame_params(fp);
        }
        assert_eq!(dst.material_table_hash(), table_hash);
        assert_eq!(dst.frame_params(), custom_params);
        let replay_img = dst.render(&loaded.base.packet).expect("replay render");
        assert_eq!(
            replay_img.rgba, live_img.rgba,
            "ARKVKSP2 replay must reproduce live render pixels identically"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn live_backend_vertex_tangents_drive_directx_normal_tbn_on_static_and_skinned_meshes() {
        use ark_material_bridge::{
            translate_material, MaterialTableBuilder, RawUeMaterialSnapshot, TextureCompression, TexturePixelFormat,
            TextureSlot,
        };

        let Ok(mut backend) = LiveBackend::new(128, 128) else {
            return; // Skip if no Vulkan adapter available.
        };

        // Top-left-origin UE5 UV quad facing -Y:
        //   +U goes +X (T = [1, 0, 0]), +V goes -Z (B = [0, 0, -1]).
        //   cross(N, T) = cross((0, -1, 0), (1, 0, 0)) = (0, 0, +1) => w = -1.0 gives B = (0, 0, -1).
        let make_quad = |tangent: [f32; 4]| -> [LiveVertex; 4] {
            [
                LiveVertex {
                    pos: [-120.0, 200.0, 120.0],
                    normal: [0.0, -1.0, 0.0],
                    uv: [0.0, 0.0],
                    tangent,
                },
                LiveVertex {
                    pos: [120.0, 200.0, 120.0],
                    normal: [0.0, -1.0, 0.0],
                    uv: [1.0, 0.0],
                    tangent,
                },
                LiveVertex {
                    pos: [120.0, 200.0, -120.0],
                    normal: [0.0, -1.0, 0.0],
                    uv: [1.0, 1.0],
                    tangent,
                },
                LiveVertex {
                    pos: [-120.0, 200.0, -120.0],
                    normal: [0.0, -1.0, 0.0],
                    uv: [0.0, 1.0],
                    tangent,
                },
            ]
        };
        let make_skinned_quad = |tangent: [f32; 4]| -> [LiveSkinnedVertex; 4] {
            make_quad(tangent).map(|v| LiveSkinnedVertex {
                pos: v.pos,
                normal: v.normal,
                uv: v.uv,
                tangent: v.tangent,
                joints: [0, 0, 0, 0],
                weights: [1.0, 0.0, 0.0, 0.0],
            })
        };

        const MESH_POS_UP: u64 = 901;
        const MESH_FLIPPED: u64 = 902;
        const MESH_FALLBACK: u64 = 903;
        const SKEL_POS_UP: u64 = 904;
        const SKEL_FLIPPED: u64 = 905;
        let idx = [0u32, 1, 2, 0, 2, 3];
        backend.upload_mesh(MESH_POS_UP, &make_quad([1.0, 0.0, 0.0, -1.0]), &idx);
        backend.upload_mesh(MESH_FLIPPED, &make_quad([1.0, 0.0, 0.0, 1.0]), &idx);
        backend.upload_mesh(MESH_FALLBACK, &make_quad([0.0, 0.0, 0.0, 0.0]), &idx);
        backend.upload_skinned_mesh(SKEL_POS_UP, &make_skinned_quad([1.0, 0.0, 0.0, -1.0]), &idx);
        backend.upload_skinned_mesh(SKEL_FLIPPED, &make_skinned_quad([1.0, 0.0, 0.0, 1.0]), &idx);

        // Mid-gray albedo + DirectX -Y normal map with strong dark green (G = 20 -> ny_dx < 0 -> tilts -B = +Z UP!).
        let albedo_px = [170u8, 170, 170, 255].repeat(16);
        let dx_up_normal_px = [128u8, 20, 160, 255].repeat(16);
        assert!(backend.upload_texture(
            910,
            LiveTextureUpload {
                width: 4,
                height: 4,
                format: LiveTextureFormat::Rgba8Srgb,
                bytes: &albedo_px
            }
        ));
        assert!(backend.upload_texture(
            911,
            LiveTextureUpload {
                width: 4,
                height: 4,
                format: LiveTextureFormat::Rgba8Unorm,
                bytes: &dx_up_normal_px
            }
        ));

        let mut table = MaterialTableBuilder::new();
        let _ = table.insert(0, UniversalMaterialGpu::default());
        let mat_snap = RawUeMaterialSnapshot::new("MI_Tangent_TBN_Test")
            .with_texture(TextureSlot::new(
                "BaseColor",
                "T_D",
                910,
                TexturePixelFormat::Rgba8,
                Some(true),
                4,
                4,
            ))
            .with_texture(
                TextureSlot::new("Normal", "T_N", 911, TexturePixelFormat::Bc5, Some(false), 4, 4)
                    .with_compression(TextureCompression::Normalmap),
            );
        let tr = translate_material(&mat_snap);
        let slot = table.insert(920, tr.gpu);
        backend.upload_universal_materials(table.as_slice(), table.table_hash());
        backend.register_material_binding(
            920,
            LiveMaterialBinding {
                material_slot: slot.0,
                feature_flags: tr.feature_flags.bits(),
                albedo_tex_key: 910,
                normal_tex_key: 911,
                orm_tex_key: 0,
                emissive_tex_key: 0,
            },
        );

        let vp: Mat4 = [
            [1.0, 0.0, 0.0, 0.0],
            [0.0, 0.0, 0.0, 1.0],
            [0.0, 1.0, 0.0, 0.0],
            [0.0, 0.0, 10.0, 0.0],
        ];
        let inv_vp = mat4_inverse(&vp).unwrap();
        let ident = [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0]];
        // Steep overhead sun (+Z) slightly in front (-Y): normal tilted UP (+Z) is brightly lit,
        // normal tilted DOWN (-Z) is in deep shadow!
        let overhead_sun = [0.0, -0.25, 0.968];

        let render_static = |backend: &mut LiveBackend, mesh_key: u64| -> f32 {
            let pkt = LiveFramePacket {
                view_projection: vp,
                inv_view_projection: inv_vp,
                camera_world_z: 150.0,
                water_level_rel_z: -500.0,
                water_enabled: false,
                time_seconds: 0.0,
                sun_direction: overhead_sun,
                sun_color: [1.0, 0.98, 0.94],
                sun_intensity: 4.5,
                instances: vec![LiveInstance {
                    rows: ident,
                    tint: [1.0, 1.0, 1.0, 0.0],
                    material_params: [0.8, 0.0, 0.0, 0.0],
                }],
                skinned_instances: Vec::new(),
                bone_matrices: Vec::new(),
                lights: Vec::new(),
                draws: vec![LiveMeshDraw {
                    mesh_key,
                    texture_key: 920,
                    indices: 0..6,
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
            let rgba = backend.render(&pkt).expect("render static tangent test").rgba;
            let px = (64 * 128 + 64) * 4;
            0.299 * f32::from(rgba[px]) + 0.587 * f32::from(rgba[px + 1]) + 0.114 * f32::from(rgba[px + 2])
        };

        let render_skinned = |backend: &mut LiveBackend, mesh_key: u64| -> f32 {
            let pkt = LiveFramePacket {
                view_projection: vp,
                inv_view_projection: inv_vp,
                camera_world_z: 150.0,
                water_level_rel_z: -500.0,
                water_enabled: false,
                time_seconds: 0.0,
                sun_direction: overhead_sun,
                sun_color: [1.0, 0.98, 0.94],
                sun_intensity: 4.5,
                instances: Vec::new(),
                skinned_instances: vec![LiveSkinnedInstance {
                    rows: ident,
                    tint: [1.0, 1.0, 1.0, 0.0],
                    material_params: [0.8, 0.0, 0.0, 0.0],
                    bone_base: 0,
                    bone_count: 1,
                    _pad: [0; 2],
                }],
                bone_matrices: vec![LiveBoneMatrix {
                    row0: [1.0, 0.0, 0.0, 0.0],
                    row1: [0.0, 1.0, 0.0, 0.0],
                    row2: [0.0, 0.0, 1.0, 0.0],
                }],
                lights: Vec::new(),
                draws: Vec::new(),
                skinned_draws: vec![LiveSkinnedDraw {
                    mesh_key,
                    texture_key: 920,
                    indices: 0..6,
                    instances: 0..1,
                    alpha_masked: false,
                    two_sided: true,
                    cast_shadow: false,
                    shadow_only: false,
                }],
                landscape_draws: Vec::new(),
            };
            let rgba = backend.render(&pkt).expect("render skinned tangent test").rgba;
            let px = (64 * 128 + 64) * 4;
            0.299 * f32::from(rgba[px]) + 0.587 * f32::from(rgba[px + 1]) + 0.114 * f32::from(rgba[px + 2])
        };

        let luma_up = render_static(&mut backend, MESH_POS_UP);
        let luma_flipped = render_static(&mut backend, MESH_FLIPPED);
        let luma_fallback = render_static(&mut backend, MESH_FALLBACK);
        assert!(
            luma_up > luma_flipped + 25.0,
            "real vertex tangent w=-1 (DirectX -Y bump UP toward +Z sun) must light far brighter than flipped w=+1 (up={luma_up:.1}, flipped={luma_flipped:.1})"
        );
        assert!(
            (luma_up - luma_fallback).abs() < 6.0,
            "explicit UV-aligned vertex tangent TBN must match screen-space cotangent fallback (explicit={luma_up:.1}, fallback={luma_fallback:.1})"
        );

        let skel_up = render_skinned(&mut backend, SKEL_POS_UP);
        let skel_flipped = render_skinned(&mut backend, SKEL_FLIPPED);
        assert!(
            skel_up > skel_flipped + 25.0,
            "skinned vertex tangent TBN in vs_skinned_main must light DirectX -Y bump UP brighter than flipped w=+1 (up={skel_up:.1}, flipped={skel_flipped:.1})"
        );
    }

    #[test]
    fn live_backend_ue5_height_fog_and_daylight_exposure_at_beach_z_minus_14400() {
        let Ok(mut backend) = LiveBackend::new(128, 128) else {
            return; // Skip if no Vulkan adapter available.
        };

        // Reversed-Z camera looking along +Y at z = -14400 cm (exact TheIsland_WP beach altitude).
        let vp: Mat4 = [
            [1.0, 0.0, 0.0, 0.0],
            [0.0, 0.0, 0.0, 1.0],
            [0.0, 1.0, 0.0, 0.0],
            [0.0, 0.0, 10.0, 0.0],
        ];
        let inv_vp = mat4_inverse(&vp).unwrap();
        let ident = [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0]];

        // 1. Distant lush-green jungle canopy quad at 150 m (y = 15_000 cm) to prove height fog
        //    at z = -14400 cm with live UE5 fog_density=0.1, fog_height_falloff=0.118275 does NOT
        //    explode into a solid white fog wall!
        const FAR_FOLIAGE_MESH: u64 = 950;
        const NEAR_SAND_MESH: u64 = 951;
        let idx = [0u32, 1, 2, 0, 2, 3];
        let far_quad = [
            LiveVertex {
                pos: [-8000.0, 15000.0, -4000.0],
                normal: [0.0, -1.0, 0.0],
                uv: [0.0, 0.0],
                tangent: [1.0, 0.0, 0.0, 1.0],
            },
            LiveVertex {
                pos: [8000.0, 15000.0, -4000.0],
                normal: [0.0, -1.0, 0.0],
                uv: [1.0, 0.0],
                tangent: [1.0, 0.0, 0.0, 1.0],
            },
            LiveVertex {
                pos: [8000.0, 15000.0, 8000.0],
                normal: [0.0, -1.0, 0.0],
                uv: [1.0, 1.0],
                tangent: [1.0, 0.0, 0.0, 1.0],
            },
            LiveVertex {
                pos: [-8000.0, 15000.0, 8000.0],
                normal: [0.0, -1.0, 0.0],
                uv: [0.0, 1.0],
                tangent: [1.0, 0.0, 0.0, 1.0],
            },
        ];
        let near_sand = [
            LiveVertex {
                pos: [-800.0, 1500.0, -800.0],
                normal: [0.0, -0.35, 0.937],
                uv: [0.0, 0.0],
                tangent: [1.0, 0.0, 0.0, 1.0],
            },
            LiveVertex {
                pos: [800.0, 1500.0, -800.0],
                normal: [0.0, -0.35, 0.937],
                uv: [1.0, 0.0],
                tangent: [1.0, 0.0, 0.0, 1.0],
            },
            LiveVertex {
                pos: [800.0, 1500.0, 800.0],
                normal: [0.0, -0.35, 0.937],
                uv: [1.0, 1.0],
                tangent: [1.0, 0.0, 0.0, 1.0],
            },
            LiveVertex {
                pos: [-800.0, 1500.0, 800.0],
                normal: [0.0, -0.35, 0.937],
                uv: [0.0, 1.0],
                tangent: [1.0, 0.0, 0.0, 1.0],
            },
        ];
        backend.upload_mesh(FAR_FOLIAGE_MESH, &far_quad, &idx);
        backend.upload_mesh(NEAR_SAND_MESH, &near_sand, &idx);

        // Exact island-bQY4z7 live UE5 lighting/fog/exposure parameters:
        let live_island_params = LiveFrameParams {
            sun_intensity: 8.0,
            sun_color_rgb: [1.0, 1.0, 1.0],
            sky_intensity: 0.626,
            sky_zenith_rgb: LiveFrameParams::DEFAULT_SKY_ZENITH_RGB,
            sky_horizon_rgb: LiveFrameParams::DEFAULT_SKY_HORIZON_RGB,
            lower_hemisphere_rgb: LiveFrameParams::DEFAULT_LOWER_HEMISPHERE_RGB,
            fog_density: 0.1,
            fog_height_falloff: 0.118275,
            fog_inscattering_rgb: [0.66, 0.78, 0.82],
            fog_start_distance: 0.0,
            cloud_bottom_km: 1.2,
            cloud_height_km: 2.7,
            exposure_ev100: 0.7794,
            bloom_intensity: 0.675,
            ao_intensity: 1.0,
        };
        let baseline_params = LiveFrameParams::island_daylight();

        let render_center_rgb = |backend: &mut LiveBackend,
                                 params: LiveFrameParams,
                                 mesh_key: u64,
                                 tint: [f32; 4],
                                 mat_params: [f32; 4]|
         -> [f32; 3] {
            backend.set_frame_params(params);
            let pkt = LiveFramePacket {
                view_projection: vp,
                inv_view_projection: inv_vp,
                camera_world_z: -14400.0,
                water_level_rel_z: -55.2,
                water_enabled: true,
                time_seconds: 1.0,
                sun_direction: [0.40, -0.52, 0.75],
                sun_color: [1.0, 1.0, 1.0],
                sun_intensity: params.sun_intensity,
                instances: vec![LiveInstance {
                    rows: ident,
                    tint,
                    material_params: mat_params,
                }],
                skinned_instances: Vec::new(),
                bone_matrices: Vec::new(),
                lights: Vec::new(),
                draws: vec![LiveMeshDraw {
                    mesh_key,
                    texture_key: 0,
                    indices: 0..6,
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
            let rgba = backend.render(&pkt).expect("render fog/exposure test").rgba;
            let px = (64 * 128 + 64) * 4;
            [f32::from(rgba[px]), f32::from(rgba[px + 1]), f32::from(rgba[px + 2])]
        };

        // Check 1: Distant lush green canopy at 150 m under live fog_density=0.1 at z=-14400 cm
        // must keep green dominance and NOT wash out into a white fog wall!
        let far_green = render_center_rgb(
            &mut backend,
            live_island_params,
            FAR_FOLIAGE_MESH,
            [0.08, 0.24, 0.05, 0.0],
            [0.65, 0.0, 0.4, 0.0],
        );
        let far_luma = 0.299 * far_green[0] + 0.587 * far_green[1] + 0.114 * far_green[2];
        assert!(
            far_green[1] > far_green[0] + 15.0 && far_green[1] > far_green[2] + 10.0,
            "150 m foliage at z=-14400 cm must retain green color (no white fog wall), got {far_green:?}"
        );
        assert!(
            far_luma < 185.0,
            "150 m foliage under fog_density=0.1 at z=-14400 cm must not blow out white (luma={far_luma:.1}, rgb={far_green:?})"
        );

        // Check 2: Sunlit foreground sand under live UE5 sun=8.0 + AutoExposureBias=+0.7794 + bloom=0.675
        // must match calibrated daylight contrast (sun=4.0, ev=0.0) instead of 3x overexposure!
        let sand_live = render_center_rgb(
            &mut backend,
            live_island_params,
            NEAR_SAND_MESH,
            [0.45, 0.30, 0.16, 0.0],
            [0.85, 0.0, 0.0, 0.0],
        );
        let sand_base = render_center_rgb(
            &mut backend,
            baseline_params,
            NEAR_SAND_MESH,
            [0.45, 0.30, 0.16, 0.0],
            [0.85, 0.0, 0.0, 0.0],
        );
        let luma_live = 0.299 * sand_live[0] + 0.587 * sand_live[1] + 0.114 * sand_live[2];
        let luma_base = 0.299 * sand_base[0] + 0.587 * sand_base[1] + 0.114 * sand_base[2];
        assert!(
            (luma_live - luma_base).abs() < 32.0 && luma_live < 225.0,
            "live sun=8.0 + ev=0.7794 daylight exposure must match calibrated baseline without 3x blowout (live={sand_live:?} luma={luma_live:.1}, base={sand_base:?} luma={luma_base:.1})"
        );
    }

    #[test]
    fn live_backend_blend_mode_3_dark_translucent_hotbar_boxes_darken_beach() {
        let Ok(mut backend) = LiveBackend::new(96, 64) else {
            return; // Skip if no Vulkan adapter available.
        };

        // 1. Render a bright sunlit beach quad into `backend.hdr_view` first.
        let vp: Mat4 = [
            [1.0, 0.0, 0.0, 0.0],
            [0.0, 0.0, 0.0, 1.0],
            [0.0, 1.0, 0.0, 0.0],
            [0.0, 0.0, 10.0, 0.0],
        ];
        let inv_vp = mat4_inverse(&vp).unwrap();
        let ident = [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0]];
        let beach = [
            LiveVertex {
                pos: [-500.0, 500.0, -500.0],
                normal: [0.0, -0.3, 0.95],
                uv: [0.0, 0.0],
                tangent: [1.0, 0.0, 0.0, 1.0],
            },
            LiveVertex {
                pos: [500.0, 500.0, -500.0],
                normal: [0.0, -0.3, 0.95],
                uv: [1.0, 0.0],
                tangent: [1.0, 0.0, 0.0, 1.0],
            },
            LiveVertex {
                pos: [500.0, 500.0, 500.0],
                normal: [0.0, -0.3, 0.95],
                uv: [1.0, 1.0],
                tangent: [1.0, 0.0, 0.0, 1.0],
            },
            LiveVertex {
                pos: [-500.0, 500.0, 500.0],
                normal: [0.0, -0.3, 0.95],
                uv: [0.0, 1.0],
                tangent: [1.0, 0.0, 0.0, 1.0],
            },
        ];
        backend.upload_mesh(960, &beach, &[0, 1, 2, 0, 2, 3]);
        let pkt = LiveFramePacket {
            view_projection: vp,
            inv_view_projection: inv_vp,
            camera_world_z: -14400.0,
            water_level_rel_z: -160.0,
            water_enabled: false,
            time_seconds: 1.0,
            sun_direction: [0.4, -0.5, 0.76],
            sun_color: [1.0, 0.95, 0.88],
            sun_intensity: 4.0,
            instances: vec![LiveInstance {
                rows: ident,
                tint: [0.58, 0.42, 0.24, 0.0],
                material_params: [0.85, 0.0, 0.0, 0.0],
            }],
            skinned_instances: Vec::new(),
            bone_matrices: Vec::new(),
            lights: Vec::new(),
            draws: vec![LiveMeshDraw {
                mesh_key: 960,
                texture_key: 0,
                indices: 0..6,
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
        let _ = backend.render(&pkt).expect("populate HDR beach target");

        // 2. Build a 96x64 Rgba8Unorm Slate RT cleared to [0,0,0,255] (blend_mode = 3 transmittance):
        //    - x in [0..32):   untouched background [0, 0, 0, 255]  (transmittance = 1.0)
        //    - x in [32..64):  dark translucent hotbar slot box [0, 0, 0, 115] (rgb = 0, transmittance = 0.451)
        //    - x in [64..96):  opaque white hotbar digit [255, 255, 255, 0]    (transmittance = 0.0)
        let (w, h) = (96u32, 64u32);
        let mut slate_px = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let off = ((y * w + x) * 4) as usize;
                if x < 32 {
                    slate_px[off..off + 4].copy_from_slice(&[0, 0, 0, 255]);
                } else if x < 64 {
                    slate_px[off..off + 4].copy_from_slice(&[0, 0, 0, 115]);
                } else {
                    slate_px[off..off + 4].copy_from_slice(&[255, 255, 255, 0]);
                }
            }
        }
        let slate_tex = backend.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("test_slate_mode3"),
            size: wgpu::Extent3d {
                width: w,
                height: h,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        backend.queue.write_texture(
            slate_tex.as_image_copy(),
            &slate_px,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(w * 4),
                rows_per_image: Some(h),
            },
            wgpu::Extent3d {
                width: w,
                height: h,
                depth_or_array_layers: 1,
            },
        );
        let slate_view = slate_tex.create_view(&Default::default());

        // 3. Run real `fs_post_composite` pipeline with `blend_mode = 3` and `encode_srgb = true`!
        let comp_pipe = pipelines::build_post_composite_pipeline(
            &backend.device,
            &backend.pipeline_layouts.post_composite,
            &backend.wgsl_source,
            wgpu::TextureFormat::Rgba8Unorm,
        )
        .expect("build fs_post_composite pipeline");
        let comp_bg = backend.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("test_post_composite_bg"),
            layout: &backend.post_composite_bgl,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&backend.hdr_view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&backend.clamp_sampler),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: backend.frame_uniform.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: wgpu::BindingResource::TextureView(&slate_view),
                },
            ],
        });
        let resolved = LiveFrameParams::island_daylight().resolve(pkt.sun_color, pkt.sun_intensity);
        let sun_vp = build_sun_ortho_zup(pkt.sun_direction, 10_000.0, 26_000.0);
        let uniform = build_live_frame_uniform(&pkt, &resolved, pkt.sun_direction, sun_vp, sun_vp, w, h, 3, true);
        backend
            .queue
            .write_buffer(&backend.frame_uniform, 0, bytemuck::bytes_of(&uniform));

        let out_tex = backend.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("test_mode3_out"),
            size: wgpu::Extent3d {
                width: w,
                height: h,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let out_view = out_tex.create_view(&Default::default());
        let mut encoder = backend.device.create_command_encoder(&Default::default());
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("test_mode3_composite"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &out_view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(&comp_pipe);
            pass.set_bind_group(0, &comp_bg, &[]);
            pass.set_bind_group(1, &backend.water_depth_bg, &[]);
            pass.set_bind_group(2, &backend.frame_bind_group, &[]);
            pass.draw(0..3, 0..1);
        }
        let pitch = (w * 4).div_ceil(256) * 256;
        let rb = backend.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("test_mode3_rb"),
            size: u64::from(pitch * h),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        encoder.copy_texture_to_buffer(
            out_tex.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &rb,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(pitch),
                    rows_per_image: Some(h),
                },
            },
            wgpu::Extent3d {
                width: w,
                height: h,
                depth_or_array_layers: 1,
            },
        );
        backend.queue.submit([encoder.finish()]);
        let slice = rb.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |r| {
            let _ = tx.send(r);
        });
        let _ = backend.device.poll(wgpu::PollType::Wait {
            submission_index: None,
            timeout: None,
        });
        rx.recv().unwrap().expect("map mode3 readback");
        let mapped = slice.get_mapped_range().expect("mapped mode3 range");
        let sample_luma = |x: u32, y: u32| -> f32 {
            let off = (y * pitch + x * 4) as usize;
            0.299 * f32::from(mapped[off]) + 0.587 * f32::from(mapped[off + 1]) + 0.114 * f32::from(mapped[off + 2])
        };
        let untouched = sample_luma(16, 32);
        let dark_hotbar = sample_luma(48, 32);
        let white_digit = sample_luma(80, 32);
        drop(mapped);
        rb.unmap();

        assert!(
            untouched > 100.0,
            "untouched beach under [0,0,0,1] clear must remain bright (got {untouched:.1})"
        );
        let ratio = dark_hotbar / untouched;
        assert!(
            (0.38..=0.52).contains(&ratio),
            "blend_mode=3 dark translucent hotbar box [0,0,0,0.45] must darken beach to ~45% (ratio={ratio:.3}, untouched={untouched:.1}, dark_hotbar={dark_hotbar:.1})"
        );
        assert!(
            white_digit > 245.0,
            "blend_mode=3 opaque white hotbar digit [1,1,1,0] must remain crisp white (got {white_digit:.1})"
        );
    }
}

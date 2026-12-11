//! Real 3D raymarched volumetric cloud LUT generators, GPU uniform contract, and WGSL validation.
//!
//! Generates four deterministic, strictly tileable procedural lookup tables in pure Rust:
//! 1. `64x64x64` RGBA8 tileable 3D Perlin-Worley base shape volume (`R` = Perlin-Worley FBM,
//!    `G/B/A` = multi-octave inverted Worley at frequencies `4`, `8`, `16`).
//! 2. `32x32x32` RGB8 (and `RGBA8`-expanded GPU helper) tileable 3D high-frequency Worley detail
//!    erosion volume (`R/G/B` = inverted Worley at frequencies `4`, `8`, `16`).
//! 3. `256x256` RGBA8 tileable 2D weather map (`R` = coverage, `G` = cloud type/anvil height,
//!    `B` = rain absorption density, `A` = macro height modulation).
//! 4. `64x64` R8 (and `RGBA8` helper) tileable void-and-cluster blue-noise jitter LUT for
//!    spatio-temporal raymarch dithering.
//!
//! Pairs directly with [`VOLUMETRIC_CLOUDS_WGSL`] (`volumetric_clouds.wgsl`).

use std::sync::OnceLock;

use bytemuck::{Pod, Zeroable};
use rayon::prelude::*;

use super::ResolvedFrameParams;

/// Embedded WGSL source for the 3D raymarched volumetric clouds pass and cloud shadow helper.
pub const VOLUMETRIC_CLOUDS_WGSL: &str = include_str!("../volumetric_clouds.wgsl");

/// Direct-sun radiance scale applied to the soft-capped effective intensity in
/// `volumetric_clouds.wgsl` (`eff_sun * 2.35`).
///
/// Stage 3H: calibrated on the live Island snapshot (`79.1%` / `SSIM 0.793` / `conX 1.02x`,
/// replacing the old raw `sun_intensity * 4.35` = `34.8` HDR +91pp blowout).
pub const CLOUD_SUN_DIRECT_SCALE: f32 = 2.35;

/// Mirrors `effective_cloud_sun_intensity` in `volumetric_clouds.wgsl` (which in turn
/// mirrors `live.wgsl`'s `effective_sun_intensity`): raw intensity passes through up
/// to `4.0`, then soft-knees toward an asymptote of `4.0 + 1.0 / 1.10 ~= 4.909`.
/// Physical daylight `8.0 -> ~4.74`, `11.4 -> ~4.81`.
#[must_use]
pub fn effective_cloud_sun_intensity(raw_intensity: f32) -> f32 {
    let r = raw_intensity.max(0.0);
    let excess = (r - 4.0).max(0.0);
    r.min(4.0) + excess / (1.0 + excess * 1.10)
}

/// Edge dimension of the `64x64x64` RGBA8 tileable Perlin-Worley base shape 3D volume.
pub const BASE_SHAPE_DIM: u32 = 64;
/// Edge dimension of the `32x32x32` RGB8 tileable Worley detail erosion 3D volume.
pub const DETAIL_EROSION_DIM: u32 = 32;
/// Edge dimension of the `256x256` RGBA8 tileable 2D weather map.
pub const WEATHER_MAP_DIM: u32 = 256;
/// Edge dimension of the `64x64` tileable blue-noise jitter LUT.
pub const BLUE_NOISE_DIM: u32 = 64;

/// Default planetary radius in meters (`6,371 km` Earth/ARK spherical horizon curvature).
pub const DEFAULT_PLANET_RADIUS_M: f32 = 6_371_000.0;
/// Default cumulus cloud deck base altitude in meters (`1.2 km`, clears TheIsland Obelisks/peaks cleanly).
pub const DEFAULT_CLOUD_BOTTOM_M: f32 = 1_200.0;
/// Default cumulus cloud deck top altitude in meters (`4.2 km`, 3 km vertical billow depth).
pub const DEFAULT_CLOUD_TOP_M: f32 = 4_200.0;

/// GPU uniform buffer matching `struct VolumetricCloudUniforms` in `volumetric_clouds.wgsl` (192 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Pod, Zeroable)]
pub struct VolumetricCloudUniforms {
    /// Inverse view-projection matrix (camera-relative Z-up cm world space -> clip inverse).
    pub inv_view_proj: [[f32; 4]; 4],
    /// `[cam_world_x_m, cam_world_y_m, cam_world_z_m, planet_radius_m (6_371_000.0)]`.
    pub camera_pos_planet_radius: [f32; 4],
    /// `[sun_dir.x, sun_dir.y, sun_dir.z (unit, toward sun), sun_intensity]`.
    pub sun_dir_intensity: [f32; 4],
    /// `[sun_color.r, sun_color.g, sun_color.b, global_coverage (0..1)]`.
    pub sun_color_coverage: [f32; 4],
    /// `[sky_zenith.r, sky_zenith.g, sky_zenith.b, cloud_bottom_m]`.
    pub sky_zenith_bottom_m: [f32; 4],
    /// `[sky_horizon.r, sky_horizon.g, sky_horizon.b, cloud_top_m]`.
    pub sky_horizon_top_m: [f32; 4],
    /// `[wind_offset_x_m, wind_offset_y_m, wind_offset_z_m, time_seconds]`.
    pub wind_offset_time: [f32; 4],
    /// `[screen_width, screen_height, temporal_frame_index, aerial_perspective_density]`.
    pub screen_res_frame_aerial: [f32; 4],
    /// `[density_scale, detail_erosion_strength, silver_lining_intensity, ambient_bounce_strength]`.
    pub cloud_params: [f32; 4],
}

impl VolumetricCloudUniforms {
    /// Constructs tropical daylight defaults tuned to ASA `TheIsland_WP` (Z-up, 6,371 km planet radius).
    #[allow(clippy::too_many_arguments)]
    pub fn island_daylight(
        inv_view_proj: [[f32; 4]; 4],
        camera_pos_m: [f32; 3],
        sun_dir: [f32; 3],
        sun_color: [f32; 3],
        sun_intensity: f32,
        time_seconds: f32,
        frame_index: u32,
        screen_width: u32,
        screen_height: u32,
    ) -> Self {
        let len = (sun_dir[0] * sun_dir[0] + sun_dir[1] * sun_dir[1] + sun_dir[2] * sun_dir[2])
            .sqrt()
            .max(1e-5);
        let sdir = [sun_dir[0] / len, sun_dir[1] / len, sun_dir[2] / len];
        // Gentle tropical trade-wind drift (~11 m/s NE).
        let wind_x = time_seconds * 9.5;
        let wind_y = time_seconds * 5.2;
        Self {
            inv_view_proj,
            camera_pos_planet_radius: [
                camera_pos_m[0],
                camera_pos_m[1],
                camera_pos_m[2],
                DEFAULT_PLANET_RADIUS_M,
            ],
            sun_dir_intensity: [sdir[0], sdir[1], sdir[2], sun_intensity],
            sun_color_coverage: [sun_color[0], sun_color[1], sun_color[2], 0.50],
            // Stage 3.2: brighter warm-pale zenith (was dark saturated cyan) + warmer horizon.
            sky_zenith_bottom_m: [0.27, 0.48, 0.62, DEFAULT_CLOUD_BOTTOM_M],
            sky_horizon_top_m: [0.88, 0.90, 0.80, DEFAULT_CLOUD_TOP_M],
            wind_offset_time: [wind_x, wind_y, 0.0, time_seconds],
            screen_res_frame_aerial: [
                screen_width as f32,
                screen_height as f32,
                (frame_index & 63) as f32,
                0.000_070,
            ],
            // Stage 3H.1: slightly lighter base + firmer erosion separates fluffy
            // cumulus billows from flat sheets; bounce 1.30 -> 0.72 keeps cool
            // blue-gray bellies (was over-brightened warm undersides).
            cloud_params: [0.74, 0.58, 1.15, 0.72],
        }
    }

    /// Constructs volumetric cloud uniforms driven directly by live sanitized [`ResolvedFrameParams`]
    /// (`UVolumetricCloudComponent` altitudes, `USkyAtmosphereComponent` zenith/horizon,
    /// `UExponentialHeightFogComponent` aerial density, and `UDirectionalLightComponent` sun).
    #[allow(clippy::too_many_arguments)]
    #[must_use]
    pub fn from_resolved_params(
        inv_view_proj: [[f32; 4]; 4],
        camera_pos_m: [f32; 3],
        sun_dir: [f32; 3],
        params: &ResolvedFrameParams,
        time_seconds: f32,
        frame_index: u32,
        screen_width: u32,
        screen_height: u32,
    ) -> Self {
        let mut clean_inv = inv_view_proj;
        for col in &mut clean_inv {
            for v in col {
                if !v.is_finite() {
                    *v = 0.0;
                }
            }
        }
        let sdir = if sun_dir.iter().all(|v| v.is_finite()) {
            let len = (sun_dir[0] * sun_dir[0] + sun_dir[1] * sun_dir[1] + sun_dir[2] * sun_dir[2]).sqrt();
            if len > 1e-5 && len.is_finite() {
                [sun_dir[0] / len, sun_dir[1] / len, sun_dir[2] / len]
            } else {
                [0.45, -0.35, 0.82]
            }
        } else {
            [0.45, -0.35, 0.82]
        };
        let safe_time = if time_seconds.is_finite() { time_seconds } else { 0.0 };
        let safe_cam = [
            if camera_pos_m[0].is_finite() {
                camera_pos_m[0]
            } else {
                0.0
            },
            if camera_pos_m[1].is_finite() {
                camera_pos_m[1]
            } else {
                0.0
            },
            if camera_pos_m[2].is_finite() {
                camera_pos_m[2].clamp(-50.0, 10_000.0)
            } else {
                0.0
            },
        ];
        let bot_m = params.cloud_bottom_km * 1000.0;
        let top_m = (params.cloud_bottom_km + params.cloud_height_km) * 1000.0;
        // Stage 3.2: stronger aerial haze (0.0025->0.0038) so distant clouds/Obelisk veil into bright sky.
        let aerial_density = (params.fog_density * 0.0038).clamp(0.000_012, 0.000_35);
        // Stage 3H.1: bounded ambient bounce (was `sky * 0.95` clamped to 3.0, which
        // with the old warm-bottom tint washed out shadowed cumulus bellies).
        let ambient_bounce = (params.sky_intensity * 0.62).clamp(0.30, 0.85);
        let wind_x = safe_time * 9.5;
        let wind_y = safe_time * 5.2;
        Self {
            inv_view_proj: clean_inv,
            camera_pos_planet_radius: [safe_cam[0], safe_cam[1], safe_cam[2], DEFAULT_PLANET_RADIUS_M],
            sun_dir_intensity: [sdir[0], sdir[1], sdir[2], params.sun_intensity],
            sun_color_coverage: [
                params.sun_color_rgb[0],
                params.sun_color_rgb[1],
                params.sun_color_rgb[2],
                0.50,
            ],
            sky_zenith_bottom_m: [
                params.sky_zenith_rgb[0],
                params.sky_zenith_rgb[1],
                params.sky_zenith_rgb[2],
                bot_m,
            ],
            sky_horizon_top_m: [
                params.sky_horizon_rgb[0],
                params.sky_horizon_rgb[1],
                params.sky_horizon_rgb[2],
                top_m,
            ],
            wind_offset_time: [wind_x, wind_y, 0.0, safe_time],
            screen_res_frame_aerial: [
                screen_width.max(1) as f32,
                screen_height.max(1) as f32,
                (frame_index & 63) as f32,
                aerial_density,
            ],
            // Stage 3H.1: [density 0.74, erosion 0.58, silver 1.15, bounded bounce].
            cloud_params: [0.74, 0.58, 1.15, ambient_bounce],
        }
    }
}

/// Canonical GPU formats of all 4 volumetric cloud lookup tables (all strictly linear UNORM, NEVER sRGB!).
#[must_use]
pub const fn cloud_lut_texture_formats() -> [(&'static str, wgpu::TextureFormat); 4] {
    [
        ("volumetric cloud 64^3 base shape", wgpu::TextureFormat::Rgba8Unorm),
        ("volumetric cloud 32^3 detail erosion", wgpu::TextureFormat::Rgba8Unorm),
        ("volumetric cloud 256^2 weather map", wgpu::TextureFormat::Rgba8Unorm),
        ("volumetric cloud 64^2 blue noise LUT", wgpu::TextureFormat::R8Unorm),
    ]
}

/// Complete CPU-side set of generated volumetric cloud LUTs ready for GPU upload.
#[derive(Clone, Debug)]
pub struct VolumetricCloudAssets {
    /// `64*64*64*4` bytes (`RGBA8`, `R`=Perlin-Worley FBM, `G/B/A`=inverted Worley octaves).
    pub base_shape_rgba8: Vec<u8>,
    /// `32*32*32*3` bytes (`RGB8`, `R/G/B`=high-frequency inverted Worley octaves).
    pub detail_erosion_rgb8: Vec<u8>,
    /// `256*256*4` bytes (`RGBA8`, `R`=coverage, `G`=type/anvil, `B`=rain absorption, `A`=height shift).
    pub weather_map_rgba8: Vec<u8>,
    /// `64*64` bytes (`R8`, void-and-cluster tileable blue-noise jitter LUT).
    pub blue_noise_r8: Vec<u8>,
}

impl VolumetricCloudAssets {
    /// Generates all four deterministic volumetric cloud lookup tables on CPU in parallel.
    pub fn generate() -> Self {
        let ((base_shape_rgba8, detail_erosion_rgb8), (weather_map_rgba8, blue_noise_r8)) = rayon::join(
            || {
                rayon::join(
                    || generate_base_shape_volume_rgba8(BASE_SHAPE_DIM),
                    || generate_detail_erosion_volume_rgb8(DETAIL_EROSION_DIM),
                )
            },
            || {
                rayon::join(
                    || generate_weather_map_rgba8(WEATHER_MAP_DIM),
                    || generate_blue_noise_lut_r8(BLUE_NOISE_DIM),
                )
            },
        );
        Self {
            base_shape_rgba8,
            detail_erosion_rgb8,
            weather_map_rgba8,
            blue_noise_r8,
        }
    }

    /// Returns a process-wide cached reference to the deterministic LUTs (generated once on CPU).
    pub fn shared() -> &'static Self {
        static ASSETS: OnceLock<VolumetricCloudAssets> = OnceLock::new();
        ASSETS.get_or_init(Self::generate)
    }

    /// Expands the packed `32x32x32` RGB8 detail volume to `RGBA8` (`A = 255`) for `wgpu::TextureFormat::Rgba8Unorm`.
    pub fn detail_erosion_rgba8(&self) -> Vec<u8> {
        expand_rgb8_to_rgba8(&self.detail_erosion_rgb8)
    }

    /// Expands the `64x64` R8 blue-noise LUT to `RGBA8` (`R=G=B=v, A=255`) when sampling via `Rgba8Unorm`.
    pub fn blue_noise_rgba8(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.blue_noise_r8.len() * 4);
        for &v in &self.blue_noise_r8 {
            out.extend_from_slice(&[v, v, v, 255]);
        }
        out
    }
}

/// Expands tightly-packed `RGB8` bytes (`3 * N`) into `RGBA8` (`4 * N`, alpha `255`).
pub fn expand_rgb8_to_rgba8(rgb: &[u8]) -> Vec<u8> {
    let n = rgb.len() / 3;
    let mut out = Vec::with_capacity(n * 4);
    for px in rgb.chunks_exact(3) {
        out.extend_from_slice(&[px[0], px[1], px[2], 255]);
    }
    out
}

/// GPU textures, views, and repeat-linear sampler owning the uploaded volumetric cloud LUTs.
pub struct CloudGpuResources {
    pub shape_tex: wgpu::Texture,
    pub shape_view: wgpu::TextureView,
    pub detail_tex: wgpu::Texture,
    pub detail_view: wgpu::TextureView,
    pub weather_tex: wgpu::Texture,
    pub weather_view: wgpu::TextureView,
    pub blue_noise_tex: wgpu::Texture,
    pub blue_noise_view: wgpu::TextureView,
    pub linear_repeat_sampler: wgpu::Sampler,
    pub uniform_buffer: wgpu::Buffer,
    pub bind_group_layout: wgpu::BindGroupLayout,
}

impl CloudGpuResources {
    /// Uploads all generated cloud volumes & LUTs to the GPU and builds the `@group(0)` layout
    /// expected by `volumetric_clouds.wgsl`.
    pub fn upload(device: &wgpu::Device, queue: &wgpu::Queue, assets: &VolumetricCloudAssets) -> Self {
        let shape_size = wgpu::Extent3d {
            width: BASE_SHAPE_DIM,
            height: BASE_SHAPE_DIM,
            depth_or_array_layers: BASE_SHAPE_DIM,
        };
        let lut_formats = cloud_lut_texture_formats();
        let shape_tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some(lut_formats[0].0),
            size: shape_size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D3,
            format: lut_formats[0].1,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &shape_tex,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            &assets.base_shape_rgba8,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(BASE_SHAPE_DIM * 4),
                rows_per_image: Some(BASE_SHAPE_DIM),
            },
            shape_size,
        );

        let detail_rgba = assets.detail_erosion_rgba8();
        let detail_size = wgpu::Extent3d {
            width: DETAIL_EROSION_DIM,
            height: DETAIL_EROSION_DIM,
            depth_or_array_layers: DETAIL_EROSION_DIM,
        };
        let detail_tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some(lut_formats[1].0),
            size: detail_size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D3,
            format: lut_formats[1].1,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &detail_tex,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            &detail_rgba,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(DETAIL_EROSION_DIM * 4),
                rows_per_image: Some(DETAIL_EROSION_DIM),
            },
            detail_size,
        );

        let weather_size = wgpu::Extent3d {
            width: WEATHER_MAP_DIM,
            height: WEATHER_MAP_DIM,
            depth_or_array_layers: 1,
        };
        let weather_tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some(lut_formats[2].0),
            size: weather_size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: lut_formats[2].1,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &weather_tex,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            &assets.weather_map_rgba8,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(WEATHER_MAP_DIM * 4),
                rows_per_image: Some(WEATHER_MAP_DIM),
            },
            weather_size,
        );

        let bn_size = wgpu::Extent3d {
            width: BLUE_NOISE_DIM,
            height: BLUE_NOISE_DIM,
            depth_or_array_layers: 1,
        };
        let blue_noise_tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some(lut_formats[3].0),
            size: bn_size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: lut_formats[3].1,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &blue_noise_tex,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            &assets.blue_noise_r8,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(BLUE_NOISE_DIM),
                rows_per_image: Some(BLUE_NOISE_DIM),
            },
            bn_size,
        );

        let linear_repeat_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("volumetric cloud linear repeat sampler"),
            address_mode_u: wgpu::AddressMode::Repeat,
            address_mode_v: wgpu::AddressMode::Repeat,
            address_mode_w: wgpu::AddressMode::Repeat,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::MipmapFilterMode::Linear,
            ..Default::default()
        });

        let uniform_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("volumetric cloud uniforms"),
            size: std::mem::size_of::<VolumetricCloudUniforms>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let bind_group_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("volumetric cloud @group(0) bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: std::num::NonZeroU64::new(
                            std::mem::size_of::<VolumetricCloudUniforms>() as u64
                        ),
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D3,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D3,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 3,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 4,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: false },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 5,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 6,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Depth,
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
            ],
        });

        let shape_view = shape_tex.create_view(&wgpu::TextureViewDescriptor::default());
        let detail_view = detail_tex.create_view(&wgpu::TextureViewDescriptor::default());
        let weather_view = weather_tex.create_view(&wgpu::TextureViewDescriptor::default());
        let blue_noise_view = blue_noise_tex.create_view(&wgpu::TextureViewDescriptor::default());

        Self {
            shape_tex,
            shape_view,
            detail_tex,
            detail_view,
            weather_tex,
            weather_view,
            blue_noise_tex,
            blue_noise_view,
            linear_repeat_sampler,
            uniform_buffer,
            bind_group_layout,
        }
    }

    /// Creates a `@group(0)` bind group bound to the current epoch's reversed-Z `scene_depth_view`.
    pub fn create_bind_group(&self, device: &wgpu::Device, scene_depth_view: &wgpu::TextureView) -> wgpu::BindGroup {
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("volumetric cloud @group(0) bg"),
            layout: &self.bind_group_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: self.uniform_buffer.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&self.shape_view),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::TextureView(&self.detail_view),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: wgpu::BindingResource::TextureView(&self.weather_view),
                },
                wgpu::BindGroupEntry {
                    binding: 4,
                    resource: wgpu::BindingResource::TextureView(&self.blue_noise_view),
                },
                wgpu::BindGroupEntry {
                    binding: 5,
                    resource: wgpu::BindingResource::Sampler(&self.linear_repeat_sampler),
                },
                wgpu::BindGroupEntry {
                    binding: 6,
                    resource: wgpu::BindingResource::TextureView(scene_depth_view),
                },
            ],
        })
    }
}

mod noise;

#[cfg(test)]
mod tests;

pub use noise::{
    fnv1a_64, generate_base_shape_volume_rgba8, generate_blue_noise_lut_r8, generate_detail_erosion_volume_rgb8,
    generate_weather_map_rgba8,
};

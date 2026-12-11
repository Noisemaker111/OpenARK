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
pub const VOLUMETRIC_CLOUDS_WGSL: &str = include_str!("volumetric_clouds.wgsl");

/// Direct-sun radiance scale applied to the soft-capped effective intensity in
/// `volumetric_clouds.wgsl` (`eff_sun * 0.62`).
///
/// Stage 3H.1: replaces the old raw `sun_intensity * 4.35` (raw `8.0` -> `34.8` HDR,
/// +91pp clipped-white blowout in the cloud tiles). With the soft cap below, the
/// product stays `~2.94–2.98` across the physical UE5 daylight range (`8.0–11.4`),
/// keeping sunlit cumulus tops at HDR `~0.95–1.55` after phase/powder scattering.
pub const CLOUD_SUN_DIRECT_SCALE: f32 = 0.62;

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

// ============================================================================
// Deterministic Periodic 3D/2D Noise Math (Perlin, Worley, Weather, Blue Noise)
// ============================================================================

#[inline]
fn pcg32_mix(mut x: u32) -> u32 {
    x = x.wrapping_mul(747_796_405).wrapping_add(2_891_336_453);
    let word = ((x >> ((x >> 28).wrapping_add(4))) ^ x).wrapping_mul(277_803_737);
    (word >> 22) ^ word
}

#[inline]
fn hash3(x: u32, y: u32, z: u32, seed: u32) -> u32 {
    let mut h = seed ^ x.wrapping_mul(374_761_393);
    h = pcg32_mix(h ^ y.wrapping_mul(668_265_263));
    pcg32_mix(h ^ z.wrapping_mul(2_246_822_519))
}

#[inline]
fn hash2(x: u32, y: u32, seed: u32) -> u32 {
    let h = seed ^ x.wrapping_mul(374_761_393);
    pcg32_mix(h ^ y.wrapping_mul(668_265_263))
}

#[inline]
fn wrap_i32(v: i32, period: i32) -> u32 {
    if period > 0 && (period & (period - 1)) == 0 {
        (v & (period - 1)) as u32
    } else {
        let r = v % period;
        if r < 0 {
            (r + period) as u32
        } else {
            r as u32
        }
    }
}

#[inline]
fn fade(t: f32) -> f32 {
    t * t * t * (t * (t * 6.0 - 15.0) + 10.0)
}

#[inline]
fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

#[inline]
fn remap_clamped(v: f32, old_min: f32, old_max: f32, new_min: f32, new_max: f32) -> f32 {
    let t = ((v - old_min) / (old_max - old_min).max(1e-6)).clamp(0.0, 1.0);
    new_min + t * (new_max - new_min)
}

#[inline]
fn to_u8(v: f32) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8
}

/// 12 standard Ken Perlin unit-edge 3D gradient vectors (exact zero-mean isotropic distribution).
const GRAD3: [[f32; 3]; 12] = [
    [1.0, 1.0, 0.0],
    [-1.0, 1.0, 0.0],
    [1.0, -1.0, 0.0],
    [-1.0, -1.0, 0.0],
    [1.0, 0.0, 1.0],
    [-1.0, 0.0, 1.0],
    [1.0, 0.0, -1.0],
    [-1.0, 0.0, -1.0],
    [0.0, 1.0, 1.0],
    [0.0, -1.0, 1.0],
    [0.0, 1.0, -1.0],
    [0.0, -1.0, -1.0],
];

/// Strictly periodic 3D gradient Perlin noise over `[0, 1)^3` with integer tile `period`, returning `[0, 1]`.
fn periodic_perlin3(u: f32, v: f32, w: f32, period: u32, seed: u32) -> f32 {
    let p = period as i32;
    let pf = period as f32;
    let x = u * pf;
    let y = v * pf;
    let z = w * pf;

    let ix = x.floor() as i32;
    let iy = y.floor() as i32;
    let iz = z.floor() as i32;

    let fx = x - ix as f32;
    let fy = y - iy as f32;
    let fz = z - iz as f32;

    let tx = fade(fx);
    let ty = fade(fy);
    let tz = fade(fz);

    let x0 = wrap_i32(ix, p);
    let x1 = wrap_i32(ix + 1, p);
    let y0 = wrap_i32(iy, p);
    let y1 = wrap_i32(iy + 1, p);
    let z0 = wrap_i32(iz, p);
    let z1 = wrap_i32(iz + 1, p);

    let gdot = |cx: u32, cy: u32, cz: u32, dx: f32, dy: f32, dz: f32| -> f32 {
        let g = GRAD3[(hash3(cx, cy, cz, seed) % 12) as usize];
        g[0] * dx + g[1] * dy + g[2] * dz
    };

    let c000 = gdot(x0, y0, z0, fx, fy, fz);
    let c100 = gdot(x1, y0, z0, fx - 1.0, fy, fz);
    let c010 = gdot(x0, y1, z0, fx, fy - 1.0, fz);
    let c110 = gdot(x1, y1, z0, fx - 1.0, fy - 1.0, fz);
    let c001 = gdot(x0, y0, z1, fx, fy, fz - 1.0);
    let c101 = gdot(x1, y0, z1, fx - 1.0, fy, fz - 1.0);
    let c011 = gdot(x0, y1, z1, fx, fy - 1.0, fz - 1.0);
    let c111 = gdot(x1, y1, z1, fx - 1.0, fy - 1.0, fz - 1.0);

    let x00 = lerp(c000, c100, tx);
    let x10 = lerp(c010, c110, tx);
    let x01 = lerp(c001, c101, tx);
    let x11 = lerp(c011, c111, tx);
    let y0v = lerp(x00, x10, ty);
    let y1v = lerp(x01, x11, ty);
    let val = lerp(y0v, y1v, tz);

    // 3D Perlin range is approximately [-0.87, 0.87]; map smoothly into [0, 1].
    (val * 0.58 + 0.5).clamp(0.0, 1.0)
}

/// 4-octave periodic 3D Perlin FBM with base frequency `base_freq`.
fn periodic_perlin3_fbm(u: f32, v: f32, w: f32, base_freq: u32, seed: u32) -> f32 {
    let mut sum = 0.0;
    let mut amp = 0.5;
    let mut norm = 0.0;
    let mut freq = base_freq;
    for oct in 0..4u32 {
        sum += amp * periodic_perlin3(u, v, w, freq, seed.wrapping_add(oct.wrapping_mul(1_013_904_223)));
        norm += amp;
        amp *= 0.5;
        freq *= 2;
    }
    sum / norm
}

/// Precomputed periodic 3D Worley cell-point table for fast O(27) voxel evaluation.
struct PeriodicWorleyGrid3 {
    period: usize,
    points: Vec<[f32; 3]>,
}

impl PeriodicWorleyGrid3 {
    fn new(period: u32, seed: u32) -> Self {
        let p = period as usize;
        let mut points = Vec::with_capacity(p * p * p);
        for z in 0..period {
            for y in 0..period {
                for x in 0..period {
                    let h1 = hash3(x, y, z, seed);
                    let h2 = pcg32_mix(h1 ^ 0x9E37_79B9);
                    let h3 = pcg32_mix(h2 ^ 0x85EB_CA6B);
                    points.push([
                        (h1 & 0xFFFF) as f32 / 65_535.0,
                        (h2 & 0xFFFF) as f32 / 65_535.0,
                        (h3 & 0xFFFF) as f32 / 65_535.0,
                    ]);
                }
            }
        }
        Self { period: p, points }
    }

    /// Evaluates inverted cellular Worley distance (`1.0` at puff center, `0.0` at ridge) at `(u, v, w) in [0, 1)^3`.
    #[inline]
    fn sample_inverted(&self, u: f32, v: f32, w: f32) -> f32 {
        let p = self.period as i32;
        let pf = self.period as f32;
        let x = u * pf;
        let y = v * pf;
        let z = w * pf;

        let ix = x.floor() as i32;
        let iy = y.floor() as i32;
        let iz = z.floor() as i32;
        let fx = x - ix as f32;
        let fy = y - iy as f32;
        let fz = z - iz as f32;

        let mut min_d2 = 4.0f32;
        let p_u = self.period;
        for dz in -1..=1 {
            let cz = wrap_i32(iz + dz, p) as usize;
            let z_off = cz * p_u * p_u;
            for dy in -1..=1 {
                let cy = wrap_i32(iy + dy, p) as usize;
                let yz_off = z_off + cy * p_u;
                for dx in -1..=1 {
                    let cx = wrap_i32(ix + dx, p) as usize;
                    let pt = self.points[yz_off + cx];
                    let rx = dx as f32 + pt[0] - fx;
                    let ry = dy as f32 + pt[1] - fy;
                    let rz = dz as f32 + pt[2] - fz;
                    let d2 = rx * rx + ry * ry + rz * rz;
                    if d2 < min_d2 {
                        min_d2 = d2;
                    }
                }
            }
        }
        (1.0 - min_d2.sqrt().min(1.0)).clamp(0.0, 1.0)
    }
}

/// Generates the `dim^3` RGBA8 strictly tileable 3D Perlin-Worley base shape volume.
///
/// Channel layout (Schneider / Hillaire / UE5 Nubis convention):
/// - `R`: Perlin-Worley FBM (base billow envelope)
/// - `G`: Multi-octave inverted Worley (`freq = 4, 8, 16`)
/// - `B`: Multi-octave inverted Worley (`freq = 8, 16, 32`)
/// - `A`: High-frequency inverted Worley (`freq = 16, 32`)
pub fn generate_base_shape_volume_rgba8(dim: u32) -> Vec<u8> {
    let w4 = PeriodicWorleyGrid3::new(4, 0x1A2B_3C4D);
    let w8 = PeriodicWorleyGrid3::new(8, 0x5E6F_7081);
    let w16 = PeriodicWorleyGrid3::new(16, 0x92A3_B4C5);
    let w32 = PeriodicWorleyGrid3::new(32, 0xD6E7_F809);

    let n = dim as usize;
    let slice_bytes = n * n * 4;
    let mut out = vec![0u8; n * slice_bytes];
    let inv_dim = 1.0 / dim as f32;

    out.par_chunks_exact_mut(slice_bytes)
        .enumerate()
        .for_each(|(z, slice)| {
            let fw = (z as f32 + 0.5) * inv_dim;
            for y in 0..n {
                let fv = (y as f32 + 0.5) * inv_dim;
                for x in 0..n {
                    let fu = (x as f32 + 0.5) * inv_dim;

                    let p_fbm = periodic_perlin3_fbm(fu, fv, fw, 4, 0x3141_5926);
                    let g4 = w4.sample_inverted(fu, fv, fw);
                    let g8 = w8.sample_inverted(fu, fv, fw);
                    let g16 = w16.sample_inverted(fu, fv, fw);
                    let g32 = w32.sample_inverted(fu, fv, fw);

                    let worley_g = g4 * 0.625 + g8 * 0.25 + g16 * 0.125;
                    let worley_b = g8 * 0.625 + g16 * 0.25 + g32 * 0.125;
                    let worley_a = g16 * 0.65 + g32 * 0.35;

                    // Perlin-Worley remap produces rounded cauliflower cumulus silhouettes.
                    let perlin_worley = remap_clamped(p_fbm, 0.0, 1.0, worley_g * 0.55, 1.0);

                    let idx = (y * n + x) * 4;
                    slice[idx] = to_u8(perlin_worley);
                    slice[idx + 1] = to_u8(worley_g);
                    slice[idx + 2] = to_u8(worley_b);
                    slice[idx + 3] = to_u8(worley_a);
                }
            }
        });
    out
}

/// Generates the `dim^3` RGB8 strictly tileable 3D high-frequency Worley detail erosion volume.
///
/// Channel layout:
/// - `R`: Inverted Worley FBM (`freq = 4, 8`)
/// - `G`: Inverted Worley FBM (`freq = 8, 16`)
/// - `B`: Inverted Worley (`freq = 16`)
pub fn generate_detail_erosion_volume_rgb8(dim: u32) -> Vec<u8> {
    let w4 = PeriodicWorleyGrid3::new(4, 0x4242_1337);
    let w8 = PeriodicWorleyGrid3::new(8, 0x7331_2424);
    let w16 = PeriodicWorleyGrid3::new(16, 0xCAFE_BABE);

    let n = dim as usize;
    let slice_bytes = n * n * 3;
    let mut out = vec![0u8; n * slice_bytes];
    let inv_dim = 1.0 / dim as f32;

    out.par_chunks_exact_mut(slice_bytes)
        .enumerate()
        .for_each(|(z, slice)| {
            let fw = (z as f32 + 0.5) * inv_dim;
            for y in 0..n {
                let fv = (y as f32 + 0.5) * inv_dim;
                for x in 0..n {
                    let fu = (x as f32 + 0.5) * inv_dim;
                    let a = w4.sample_inverted(fu, fv, fw);
                    let b = w8.sample_inverted(fu, fv, fw);
                    let c = w16.sample_inverted(fu, fv, fw);

                    let r = a * 0.72 + b * 0.28;
                    let g = b * 0.72 + c * 0.28;

                    let idx = (y * n + x) * 3;
                    slice[idx] = to_u8(r);
                    slice[idx + 1] = to_u8(g);
                    slice[idx + 2] = to_u8(c);
                }
            }
        });
    out
}

/// 8 isotropic 2D gradient vectors for periodic 2D Perlin weather fields.
const GRAD2: [[f32; 2]; 8] = [
    [1.0, 0.0],
    [-1.0, 0.0],
    [0.0, 1.0],
    [0.0, -1.0],
    [0.707_106_77, 0.707_106_77],
    [-0.707_106_77, 0.707_106_77],
    [0.707_106_77, -0.707_106_77],
    [-0.707_106_77, -0.707_106_77],
];

fn periodic_perlin2(u: f32, v: f32, period: u32, seed: u32) -> f32 {
    let p = period as i32;
    let pf = period as f32;
    let x = u * pf;
    let y = v * pf;
    let ix = x.floor() as i32;
    let iy = y.floor() as i32;
    let fx = x - ix as f32;
    let fy = y - iy as f32;
    let tx = fade(fx);
    let ty = fade(fy);

    let x0 = wrap_i32(ix, p);
    let x1 = wrap_i32(ix + 1, p);
    let y0 = wrap_i32(iy, p);
    let y1 = wrap_i32(iy + 1, p);

    let gdot = |cx: u32, cy: u32, dx: f32, dy: f32| -> f32 {
        let g = GRAD2[(hash2(cx, cy, seed) & 7) as usize];
        g[0] * dx + g[1] * dy
    };

    let d00 = gdot(x0, y0, fx, fy);
    let d10 = gdot(x1, y0, fx - 1.0, fy);
    let d01 = gdot(x0, y1, fx, fy - 1.0);
    let d11 = gdot(x1, y1, fx - 1.0, fy - 1.0);
    let nx0 = lerp(d00, d10, tx);
    let nx1 = lerp(d01, d11, tx);
    (lerp(nx0, nx1, ty) * 0.70 + 0.5).clamp(0.0, 1.0)
}

fn periodic_perlin2_fbm(u: f32, v: f32, base_freq: u32, seed: u32) -> f32 {
    let mut sum = 0.0;
    let mut amp = 0.5;
    let mut norm = 0.0;
    let mut freq = base_freq;
    for oct in 0..4u32 {
        sum += amp * periodic_perlin2(u, v, freq, seed.wrapping_add(oct.wrapping_mul(2_654_435_761)));
        norm += amp;
        amp *= 0.5;
        freq *= 2;
    }
    sum / norm
}

/// Generates the `dim x dim` RGBA8 strictly tileable 2D weather map.
///
/// Channel layout:
/// - `R`: Macro cloud coverage (patchy tropical cumulus banks with open blue sky gaps)
/// - `G`: Cloud height / type (`0` = stratus, `0.5` = cumulus, `1` = tall cumulonimbus anvil)
/// - `B`: Precipitation / rain absorption density (strongest inside thick high-coverage cores)
/// - `A`: Macro altitude offset / shear modulation
pub fn generate_weather_map_rgba8(dim: u32) -> Vec<u8> {
    let n = dim as usize;
    let row_bytes = n * 4;
    let mut out = vec![0u8; n * row_bytes];
    let inv_dim = 1.0 / dim as f32;

    out.par_chunks_exact_mut(row_bytes).enumerate().for_each(|(y, row)| {
        let fv = (y as f32 + 0.5) * inv_dim;
        for x in 0..n {
            let fu = (x as f32 + 0.5) * inv_dim;

            // Gentle periodic domain warp breaks grid alignment while remaining 100% seamless.
            let wx = (periodic_perlin2(fu, fv, 3, 0x1111_2222) - 0.5) * 0.08;
            let wy = (periodic_perlin2(fu, fv, 3, 0x3333_4444) - 0.5) * 0.08;
            let u = (fu + wx).rem_euclid(1.0);
            let v = (fv + wy).rem_euclid(1.0);

            let macro_cov = periodic_perlin2_fbm(u, v, 4, 0xA1B2_C3D4);
            let patch_cov = periodic_perlin2_fbm(u, v, 8, 0x5566_7788);
            // Stretch contrast so coverage spans clean blue sky (0.0) to dense cumulus banks (1.0).
            let coverage = remap_clamped(macro_cov * 0.72 + patch_cov * 0.28, 0.26, 0.78, 0.0, 1.0);

            let raw_type = periodic_perlin2_fbm(u, v, 3, 0x99AA_BBCC);
            let cloud_type = remap_clamped(raw_type, 0.24, 0.76, 0.15, 0.98);

            let raw_rain = periodic_perlin2_fbm(u, v, 5, 0xDDEE_FF00);
            let rain_density = (remap_clamped(raw_rain, 0.35, 0.80, 0.0, 1.0) * coverage.powf(0.75)).clamp(0.0, 1.0);

            let height_mod = periodic_perlin2_fbm(fu, fv, 4, 0x0F1E_2D3C);

            let idx = x * 4;
            row[idx] = to_u8(coverage);
            row[idx + 1] = to_u8(cloud_type);
            row[idx + 2] = to_u8(rain_density);
            row[idx + 3] = to_u8(height_mod);
        }
    });
    out
}

/// Generates a deterministic, strictly tileable `dim x dim` R8 blue-noise LUT via Robert Ulichney's
/// periodic void-and-cluster algorithm (`sigma = 1.5`, uniform `[0..=255]` distribution, strongly
/// suppressed low-frequency energy for artifact-free raymarch jitter).
pub fn generate_blue_noise_lut_r8(dim: u32) -> Vec<u8> {
    let n = dim as usize;
    let total = n * n;
    let radius: i32 = 4;
    let sigma2 = 2.0 * 1.5_f32 * 1.5_f32;

    // Precompute 9x9 toroidal Gaussian kernel.
    let ksize = (radius * 2 + 1) as usize;
    let mut kernel = vec![0.0f32; ksize * ksize];
    for dy in -radius..=radius {
        for dx in -radius..=radius {
            let d2 = (dx * dx + dy * dy) as f32;
            let ki = ((dy + radius) as usize) * ksize + ((dx + radius) as usize);
            kernel[ki] = (-d2 / sigma2).exp();
        }
    }

    let add_splat = |energy: &mut [f32], px: usize, py: usize, sign: f32| {
        let p = n as i32;
        for dy in -radius..=radius {
            let y = wrap_i32(py as i32 + dy, p) as usize;
            let row = y * n;
            let krow = ((dy + radius) as usize) * ksize;
            for dx in -radius..=radius {
                let x = wrap_i32(px as i32 + dx, p) as usize;
                energy[row + x] += sign * kernel[krow + ((dx + radius) as usize)];
            }
        }
    };

    // Phase 0: Seed initial ~10% binary prototype via deterministic stratified hash.
    let init_ones = (total / 10).max(1);
    let mut pattern = vec![false; total];
    let mut energy = vec![0.0f32; total];
    let mut placed = 0usize;
    let mut rng = 0x1234_5678u32;
    while placed < init_ones {
        rng = pcg32_mix(rng.wrapping_add(0x9E37_79B9));
        let idx = (rng as usize) % total;
        if !pattern[idx] {
            pattern[idx] = true;
            add_splat(&mut energy, idx % n, idx / n, 1.0);
            placed += 1;
        }
    }

    // Phase 1: Relax initial prototype by moving the tightest cluster pixel to the largest void.
    for _ in 0..(init_ones * 2) {
        let mut max_cluster_idx = 0usize;
        let mut max_cluster_e = f32::NEG_INFINITY;
        for (i, &is_one) in pattern.iter().enumerate() {
            if is_one && energy[i] > max_cluster_e {
                max_cluster_e = energy[i];
                max_cluster_idx = i;
            }
        }
        pattern[max_cluster_idx] = false;
        add_splat(&mut energy, max_cluster_idx % n, max_cluster_idx / n, -1.0);

        let mut min_void_idx = 0usize;
        let mut min_void_e = f32::INFINITY;
        for (i, &is_one) in pattern.iter().enumerate() {
            if !is_one && energy[i] < min_void_e {
                min_void_e = energy[i];
                min_void_idx = i;
            }
        }
        pattern[min_void_idx] = true;
        add_splat(&mut energy, min_void_idx % n, min_void_idx / n, 1.0);
        if min_void_idx == max_cluster_idx {
            break;
        }
    }

    // Phase 2A: Rank initial ones downwards (init_ones - 1 .. 0).
    let mut rank = vec![0u32; total];
    let mut pat_down = pattern.clone();
    let mut eng_down = energy.clone();
    for r in (0..init_ones).rev() {
        let mut best_idx = 0usize;
        let mut best_e = f32::NEG_INFINITY;
        for (i, &is_one) in pat_down.iter().enumerate() {
            if is_one && eng_down[i] > best_e {
                best_e = eng_down[i];
                best_idx = i;
            }
        }
        pat_down[best_idx] = false;
        add_splat(&mut eng_down, best_idx % n, best_idx / n, -1.0);
        rank[best_idx] = r as u32;
    }

    // Phase 2B: Rank remaining pixels upwards (init_ones .. total / 2) by inserting into largest void.
    let half = total / 2;
    let mut pat_up = pattern;
    let mut eng_up = energy;
    for r in init_ones..half {
        let mut best_idx = 0usize;
        let mut best_e = f32::INFINITY;
        for (i, &is_one) in pat_up.iter().enumerate() {
            if !is_one && eng_up[i] < best_e {
                best_e = eng_up[i];
                best_idx = i;
            }
        }
        pat_up[best_idx] = true;
        add_splat(&mut eng_up, best_idx % n, best_idx / n, 1.0);
        rank[best_idx] = r as u32;
    }

    // Phase 2C: Invert remaining zeros (half .. total) by finding tightest cluster among zeros.
    let mut eng_inv = vec![0.0f32; total];
    for (i, &is_one) in pat_up.iter().enumerate() {
        if !is_one {
            add_splat(&mut eng_inv, i % n, i / n, 1.0);
        }
    }
    for r in half..total {
        let mut best_idx = 0usize;
        let mut best_e = f32::NEG_INFINITY;
        for (i, &is_one) in pat_up.iter().enumerate() {
            if !is_one && eng_inv[i] > best_e {
                best_e = eng_inv[i];
                best_idx = i;
            }
        }
        pat_up[best_idx] = true;
        add_splat(&mut eng_inv, best_idx % n, best_idx / n, -1.0);
        rank[best_idx] = r as u32;
    }

    let denom = (total - 1).max(1) as f32;
    rank.into_iter().map(|r| to_u8(r as f32 / denom)).collect()
}

/// Deterministic 64-bit FNV-1a checksum for offline LUT reproducibility checks.
pub fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xCBF2_9CE4_8422_2325;
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01B3);
    }
    h
}

#[cfg(test)]
mod tests {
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
        let at =
            |x: usize, y: usize, z: usize| -> f64 { f64::from(data[((z * dim + y) * dim + x) * stride + ch]) / 255.0 };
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
            VOLUMETRIC_CLOUDS_WGSL.contains("eff_sun * 0.62"),
            "volumetric_clouds.wgsl direct sun must use the bounded 0.62 scale"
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

        // Direct radiance scale stays ~3 HDR (was 34.8 raw-multiplied, ~40-50 at 11.4).
        for raw in [8.0_f32, 11.4] {
            let sun_col = effective_cloud_sun_intensity(raw) * CLOUD_SUN_DIRECT_SCALE;
            assert!(
                sun_col > 2.8 && sun_col < 3.1,
                "bounded sun_col for raw {raw} = {sun_col}, expected ~2.9 (never raw*4.35)"
            );
            // Even the forward-scatter peak (phase sum ~0.42, powder ~1.22) stays
            // near HDR 1.5 pre-knee, far below the old clipped-white regime.
            let peak_direct = sun_col * 0.42 * 1.22;
            assert!(peak_direct < 1.6, "peak direct for raw {raw} = {peak_direct}");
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
}

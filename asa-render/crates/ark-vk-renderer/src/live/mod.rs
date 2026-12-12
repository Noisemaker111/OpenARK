//! Persistent-cache 5/6-pass HDR Vulkan live renderer for captured ASA UE5 worlds:
//! - Persistent GPU mesh cache (positions + normals + UVs + indices, zero steady-state mesh upload)
//! - Persistent GPU texture cache (native BC1/BC2/BC3/BC7 + BGRA8/RGBA8 + G8, zero steady-state upload)
//! - Pass 1: 2048x2048 2-cascade directional sun shadow map (opaque + alpha-tested foliage cutout + landscape)
//! - Pass 2A: Early-Z depth prepass (vertex-only opaque terrain + static/ISM, zero color targets; plus depth-only `fs_zprepass_masked` alpha cutout for masked foliage) — kills fragment overdraw before shading
//! - Pass 2B: HDR Cook-Torrance GGX PBR (textured opaque/masked meshes + weightmap-blended ALandscape terrain + PCF + cloud shadows; static threads use zero-discard `fs_main_opaque` and Early-Z test `Equal` with no depth write)
//! - Pass 3A: Depth-gated atmospheric Rayleigh/Mie sky dome (zero cost on occluded pixels)
//! - Pass 3B: Real 3D raymarched volumetric cumulus clouds (spherical planet shell + Reversed-Z depth wrap + Beer-Powder + dual-lobe HG)
//! - Pass 4: Depth-aware physically-based water surface (Beer-Lambert shoreline transparency, Fresnel sky/sun reflection, foam)
//! - Pass 5/6: ACES filmic tonemapping (+ native UE5 Slate HUD composite in Phase 2E interop)

pub mod clouds;
pub mod passes;
pub mod pipelines;
pub mod resources;

mod interop;
mod snapshot_io;
mod uniforms;

#[cfg(test)]
mod tests_interop;
#[cfg(test)]
mod tests_live;
#[cfg(test)]
mod tests_scene;
#[cfg(test)]
mod tests_uniforms;

use std::{collections::HashMap, ops::Range};

pub use ark_material_bridge::UniversalMaterialGpu;
use ark_swapchain_interop::AdapterLuid;
use bytemuck::{Pod, Zeroable};

use crate::math::Mat4;

use clouds::{CloudGpuResources, VolumetricCloudAssets};
use pipelines::{build_live_pipelines, create_bind_group_and_pipeline_layouts, LivePipelineLayouts};

pub use interop::{
    half_res_cloud_extent, pass2_split_ms_from_timestamps, pass_gpu_ms_from_timestamps, total_gpu_ms_from_timestamps,
    LiveImage, LiveInteropFrameResult, PASS_GPU_LABELS, TIMESTAMP_QUERY_COUNT, TIMESTAMP_READBACK_BYTES,
    TS_CLOUDS_BEGIN, TS_CLOUDS_END, TS_OPAQUE_SHADE_BEGIN, TS_OPAQUE_SHADE_END, TS_POST_BEGIN, TS_POST_END,
    TS_SHADOW_BEGIN, TS_SHADOW_END, TS_SKY_BEGIN, TS_SKY_END, TS_WATER_BEGIN, TS_WATER_END, TS_Z_PREPASS_BEGIN,
    TS_Z_PREPASS_END,
};
pub use resources::SwapchainInteropConfig;
pub use uniforms::{
    build_live_frame_uniform, build_sun_ortho_zup, fill_sky_atmosphere, mat4_inverse, shadow_instance_culled,
    sky_atmo_factors, LiveFrameParams, LiveFrameUniform, ResolvedFrameParams,
};
pub(crate) use uniforms::{build_water_grid, normalize3};

use resources::{
    create_device_and_targets, create_dynamic_buffers, create_fallback_landscape_weightmap,
    create_fallback_pbr_resources, create_water_resources, CachedGpuMesh, CachedGpuTexture, CachedLandscapeWeightmap,
    CachedMaterialBindGroup, FallbackLandscapeWeightmap, FallbackPbrTextures, SkyAtmosphereGpuResources,
    SnapshotRecorder, SwapchainInteropTargets,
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

    // Stage V2.3: persistent physical SkyAtmosphere LUTs + cached bake (rebaked only
    // on sun-elevation/parameter changes; see `ensure_sky_atmosphere` in resources).
    sky_atmo: SkyAtmosphereGpuResources,
    sky_atmo_cache: Option<crate::sky_atmosphere::SkyAtmosphereParams>,
    sky_sh_cache: crate::sky_atmosphere::SkySh,
    /// Same LUT textures bound into the volumetric-cloud pipeline at `@group(1)`.
    sky_lut_cloud_bg: wgpu::BindGroup,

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
    depth_prepass_masked_pipeline: wgpu::RenderPipeline,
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
        // Stage V2.3: allocate + pre-bake the physical SkyAtmosphere LUTs ONCE at
        // startup (default sun); the first render rebakes only if its sun differs.
        let (sky_atmo, sky_sh_cache) = SkyAtmosphereGpuResources::create_and_upload(
            &dev_targets.device,
            &dev_targets.queue,
            &crate::sky_atmosphere::SkyAtmosphereParams::default(),
        )?;
        // Half-res Pass 3B: same cloud layout, but bound to the downsampled half-res depth so the
        // unmodified raymarch shader loads depth at half-res fragment coordinates.
        let cloud_half_bg = cloud_gpu.create_bind_group(&dev_targets.device, &dev_targets.cloud_half_depth_view);
        let (bgls, pipeline_layouts) =
            create_bind_group_and_pipeline_layouts(&dev_targets.device, &cloud_gpu.bind_group_layout);
        let sky_lut_cloud_bg = dev_targets.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("sky atmosphere LUT bg (cloud @group(1))"),
            layout: &bgls.sky_lut_bgl,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&sky_atmo.sky_view_view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&sky_atmo.transmittance_view),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::Sampler(&sky_atmo.sampler),
                },
            ],
        });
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
            &sky_atmo.sky_view_view,
            &sky_atmo.transmittance_view,
            &sky_atmo.sampler,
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
            sky_atmo,
            sky_atmo_cache: Some(crate::sky_atmosphere::SkyAtmosphereParams::default()),
            sky_sh_cache,
            sky_lut_cloud_bg,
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
            depth_prepass_masked_pipeline: pipes.depth_prepass_masked_pipeline,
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
}

//! Persistent-cache 5/6-pass HDR Vulkan live renderer for captured ASA UE5 worlds:
//! - Persistent GPU mesh cache (positions + normals + UVs + indices, zero steady-state mesh upload)
//! - Persistent GPU texture cache (native BC1/BC2/BC3/BC7 + BGRA8/RGBA8 + G8, zero steady-state upload)
//! - Pass 1: 2048x2048 2-cascade directional sun shadow map (opaque + alpha-tested foliage cutout + landscape)
//! - Pass 2: HDR Cook-Torrance GGX PBR (textured opaque/masked meshes + weightmap-blended ALandscape terrain + PCF + cloud shadows)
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
    snapshot::{SavedMesh, SavedSkinnedMesh, SavedTexture, SceneSnapshot},
};

use clouds::{CloudGpuResources, VolumetricCloudAssets};
use pipelines::{
    build_live_pipelines, create_bind_group_and_pipeline_layouts, LivePipelineLayouts,
};
pub use resources::SwapchainInteropConfig;
use resources::{
    create_device_and_targets, create_dynamic_buffers, create_fallback_landscape_weightmap,
    create_fallback_pbr_resources, create_water_resources, CachedGpuMesh, CachedGpuTexture,
    CachedLandscapeWeightmap, CachedMaterialBindGroup, FallbackLandscapeWeightmap,
    FallbackPbrTextures, SnapshotRecorder, SwapchainInteropTargets,
};

/// Vertex format for persistent cached static, skeletal, and landscape GPU meshes (32 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub struct LiveVertex {
    pub pos: [f32; 3],
    pub normal: [f32; 3],
    pub uv: [f32; 2],
}

/// Vertex format for GPU-skinned skeletal meshes (64 bytes, 4 bone influences).
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub struct LiveSkinnedVertex {
    pub pos: [f32; 3],
    pub normal: [f32; 3],
    pub uv: [f32; 2],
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

/// GPU frame uniform shared by shadow, PBR, terrain, sky, and water passes.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
struct LiveFrameUniform {
    view_proj: Mat4,
    inv_view_proj: Mat4,
    sun_view_proj: Mat4,
    sun_view_proj_near: Mat4,
    /// Unit vector pointing TOWARD the sun (Z-up world space) + sun intensity in `.w`.
    sun_dir_intensity: [f32; 4],
    /// Linear sun RGB + exposure in `.w`.
    sun_color_exposure: [f32; 4],
    /// Zenith linear RGB + time_seconds in `.w`.
    sky_zenith_time: [f32; 4],
    /// Horizon linear RGB + fog density in `.w`.
    sky_horizon_fog: [f32; 4],
    /// `[water_level_rel_z, water_enabled (0 or 1), camera_world_z, viewport_width]`.
    water_and_cam: [f32; 4],
    /// `[viewport_height, light_count_f32, 0.0, 0.0]`.
    viewport_and_lights: [f32; 4],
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

pub struct LiveImage {
    pub rgba: Vec<u8>,
    pub gpu_ms: f64,
    pub upload_ms: f64,
    pub submit_and_readback_ms: f64,
}

/// Timings returned by [`LiveBackend::render_to_interop_swapchain`] (zero CPU staging readback!).
#[derive(Clone, Copy, Debug, Default)]
pub struct LiveInteropFrameResult {
    pub gpu_ms: f64,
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

    // Persistent 3D volumetric cloud LUTs & bind group (uploaded ONCE at backend creation!)
    cloud_gpu: CloudGpuResources,
    cloud_bg: wgpu::BindGroup,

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
    query: wgpu::QuerySet,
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

    pub fn new_for_luid(
        width: u32,
        height: u32,
        expected_luid: AdapterLuid,
    ) -> Result<Self, String> {
        Self::new_with_wgsl_and_luid(
            width,
            height,
            include_str!("../live.wgsl"),
            Some(expected_luid),
        )
    }

    pub fn new_with_wgsl(width: u32, height: u32, wgsl_source: &str) -> Result<Self, String> {
        Self::new_with_wgsl_and_luid(width, height, wgsl_source, None)
    }

    pub fn new_with_wgsl_and_luid(
        width: u32,
        height: u32,
        wgsl_source: &str,
        expected_luid: Option<AdapterLuid>,
    ) -> Result<Self, String> {
        let dev_targets = create_device_and_targets(width, height, expected_luid)?;
        // Generate/reuse deterministic 3D volumetric cloud LUTs ONCE at startup (zero per-frame allocs).
        let cloud_assets = VolumetricCloudAssets::shared();
        let cloud_gpu =
            CloudGpuResources::upload(&dev_targets.device, &dev_targets.queue, cloud_assets);
        let cloud_bg =
            cloud_gpu.create_bind_group(&dev_targets.device, &dev_targets.depth_copy_view);
        let (bgls, pipeline_layouts) = create_bind_group_and_pipeline_layouts(
            &dev_targets.device,
            &cloud_gpu.bind_group_layout,
        );
        let pipes = build_live_pipelines(&dev_targets.device, &pipeline_layouts, wgsl_source)?;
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
        let water_res = create_water_resources(
            &dev_targets.device,
            &bgls.water_depth_bgl,
            &dev_targets.depth_copy_view,
        );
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
            cloud_gpu,
            cloud_bg,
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

    pub fn enable_snapshot_capture(&mut self) {
        if self.recorder.is_none() {
            self.recorder = Some(SnapshotRecorder::default());
        }
    }

    pub fn save_snapshot(&self, packet: &LiveFramePacket, path: &Path) -> Result<(), String> {
        let Some(rec) = &self.recorder else {
            return Err("snapshot capture is not enabled".into());
        };
        let snap = SceneSnapshot {
            width: self.extent.width,
            height: self.extent.height,
            meshes: rec
                .meshes
                .values()
                .map(|m| SavedMesh {
                    key: m.key,
                    vertices: m.vertices.clone(),
                    indices: m.indices.clone(),
                })
                .collect(),
            skinned_meshes: rec
                .skinned_meshes
                .values()
                .map(|m| SavedSkinnedMesh {
                    key: m.key,
                    vertices: m.vertices.clone(),
                    indices: m.indices.clone(),
                })
                .collect(),
            textures: rec
                .textures
                .values()
                .map(|t| SavedTexture {
                    key: t.key,
                    width: t.width,
                    height: t.height,
                    format: t.format,
                    bytes: t.bytes.clone(),
                })
                .collect(),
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
        snap.save_to_file(path)
    }
}

fn normalize3(v: [f32; 3]) -> [f32; 3] {
    let len = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
    if len > 1e-5 {
        [v[0] / len, v[1] / len, v[2] / len]
    } else {
        [0.45, -0.35, 0.82]
    }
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
            assert!(
                (back[i] - p[i]).abs() < 1e-4,
                "axis {i}: {:?} vs {:?}",
                back,
                p
            );
        }
    }

    #[test]
    fn water_grid_has_valid_indices() {
        let (v, idx) = build_water_grid(16, 100_000.0);
        assert_eq!(v.len(), 17 * 17);
        assert_eq!(idx.len(), 16 * 16 * 6);
        assert!(idx.iter().all(|&i| (i as usize) < v.len()));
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
            },
            LiveVertex {
                pos: [50.0, 200.0, -20.0],
                normal: [0.0, -1.0, 0.0],
                uv: [1.0, 0.0],
            },
            LiveVertex {
                pos: [0.0, 200.0, 80.0],
                normal: [0.0, -1.0, 0.0],
                uv: [0.5, 1.0],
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
            },
            LiveVertex {
                pos: [500.0, 100.0, -40.0],
                normal: [0.0, 0.0, 1.0],
                uv: [1.0, 0.0],
            },
            LiveVertex {
                pos: [500.0, 900.0, 40.0],
                normal: [0.0, 0.0, 1.0],
                uv: [1.0, 1.0],
            },
            LiveVertex {
                pos: [-500.0, 900.0, 40.0],
                normal: [0.0, 0.0, 1.0],
                uv: [0.0, 1.0],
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
        let ident = [
            [1.0, 0.0, 0.0, 0.0],
            [0.0, 1.0, 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
        ];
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
                joints: [0, 0, 0, 0],
                weights: [1.0, 0.0, 0.0, 0.0],
            },
            LiveSkinnedVertex {
                pos: [30.0, 150.0, -10.0],
                normal: [0.0, -1.0, 0.0],
                uv: [1.0, 0.0],
                joints: [0, 0, 0, 0],
                weights: [1.0, 0.0, 0.0, 0.0],
            },
            LiveSkinnedVertex {
                pos: [0.0, 150.0, 40.0],
                normal: [0.0, -1.0, 0.0],
                uv: [0.5, 1.0],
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
        assert_ne!(
            img3.rgba, img1.rgba,
            "skinned mesh must affect rendered pixels"
        );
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
        assert!(
            max_sky_jump < 24,
            "sky/clouds had hard grid seam jump={max_sky_jump}"
        );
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
        use ark_swapchain_interop::d3d12_export::{
            generate_slate_test_pattern_rgba8, D3d12SlateSurfaceDesc,
        };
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
        let slate_tex =
            create_shared_slate_overlay(&d3d.device, &slate_desc, 1, 0, Some(d3d.adapter_luid))
                .expect("export shared Slate overlay");
        let target_tex0 =
            create_shared_slate_overlay(&d3d.device, &slate_desc, 1, 0, Some(d3d.adapter_luid))
                .expect("export shared composite target 0");
        let target_tex1 =
            create_shared_slate_overlay(&d3d.device, &slate_desc, 1, 1, Some(d3d.adapter_luid))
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
            },
            LiveVertex {
                pos: [180.0, 200.0, -80.0],
                normal: [0.0, -1.0, 0.0],
                uv: [1.0, 0.0],
            },
            LiveVertex {
                pos: [0.0, 200.0, 140.0],
                normal: [0.0, -1.0, 0.0],
                uv: [0.5, 1.0],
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
        let ident = [
            [1.0, 0.0, 0.0, 0.0],
            [0.0, 1.0, 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
        ];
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
            badge[0].abs_diff(245) <= 2
                && badge[1].abs_diff(200) <= 2
                && badge[2].abs_diff(72) <= 2
                && badge[3] == 255,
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
        assert_eq!(
            live_vk_semaphore_count(),
            vk_sems_before,
            "leaked VkImportedSemaphore"
        );
        assert_eq!(
            live_win32_handle_count(),
            handles_before,
            "leaked Win32 NT handle"
        );
    }

    #[test]
    fn live_backend_universal_material_normal_orm_emissive_triplanar_and_wind_wpo() {
        use ark_material_bridge::{
            translate_material, MaterialFeatureFlags, MaterialTableBuilder, OrmChannelSwizzle,
            RawUeMaterialSnapshot, TextureCompression, TexturePixelFormat, TextureSlot,
            UeBlendMode, UeShadingModel,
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
            },
            LiveVertex {
                pos: [120.0, 200.0, -40.0],
                normal: [0.0, -1.0, 0.0],
                uv: [1.0, 0.0],
            },
            LiveVertex {
                pos: [120.0, 200.0, 220.0],
                normal: [0.0, -1.0, 0.0],
                uv: [1.0, 1.0],
            },
            LiveVertex {
                pos: [-120.0, 200.0, 220.0],
                normal: [0.0, -1.0, 0.0],
                uv: [0.0, 1.0],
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
        let snap_flat = RawUeMaterialSnapshot::new("MI_Test_Flat")
            .with_texture(TextureSlot::new(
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
                TextureSlot::new(
                    "Normal",
                    "T_Rock_N",
                    201,
                    TexturePixelFormat::Bc5,
                    Some(false),
                    4,
                    4,
                )
                .with_compression(TextureCompression::Normalmap),
            );
        let tr_normal = translate_material(&snap_normal);
        assert!(tr_normal
            .feature_flags
            .contains(MaterialFeatureFlags::HAS_NORMAL_TEX));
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
                TextureSlot::new(
                    "ORM",
                    "T_Metal_ORM",
                    202,
                    TexturePixelFormat::Rgba8,
                    Some(false),
                    4,
                    4,
                )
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
        assert!(tr_foliage
            .feature_flags
            .contains(MaterialFeatureFlags::WIND_WPO));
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
                TextureSlot::new(
                    "Normal",
                    "T_Cliff_N",
                    201,
                    TexturePixelFormat::Bc5,
                    Some(false),
                    4,
                    4,
                )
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
        let ident = [
            [1.0, 0.0, 0.0, 0.0],
            [0.0, 1.0, 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
        ];
        let render_mat = |backend: &mut LiveBackend,
                          mat_key: u64,
                          sun_dir: [f32; 3],
                          sun_intensity: f32,
                          time_seconds: f32| {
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
            },
            LiveVertex {
                pos: [45.0, 220.0, -50.0],
                normal: [0.0, -1.0, 0.0],
                uv: [1.0, 0.0],
            },
            LiveVertex {
                pos: [45.0, 220.0, 180.0],
                normal: [0.0, -1.0, 0.0],
                uv: [1.0, 1.0],
            },
            LiveVertex {
                pos: [-45.0, 220.0, 180.0],
                normal: [0.0, -1.0, 0.0],
                uv: [0.0, 1.0],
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
        let ident = [
            [1.0, 0.0, 0.0, 0.0],
            [0.0, 1.0, 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
        ];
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
            },
            LiveVertex {
                pos: [1000.0, 0.0, 0.0],
                normal: [0.0, 0.0, 1.0],
                uv: [25.0, 0.0],
            },
            LiveVertex {
                pos: [1000.0, 1000.0, 0.0],
                normal: [0.0, 0.0, 1.0],
                uv: [25.0, 25.0],
            },
            LiveVertex {
                pos: [0.0, 1000.0, 0.0],
                normal: [0.0, 0.0, 1.0],
                uv: [0.0, 25.0],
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

        let img = backend
            .render(&packet)
            .expect("weightmap-blended landscape render");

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
}

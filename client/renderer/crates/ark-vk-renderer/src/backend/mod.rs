//! Real headless `wgpu` (DX12 / Vulkan) 6-pass GPU render backend proof.
//!
//! Compiles real WGSL shaders (shadow depth, depth prepass + compute Hi-Z, compute DDGI probes,
//! GPU-driven indirect instanced PBR, 3x4 affine skeletal skinning PBR, terrain PBR, HZB-gated
//! volumetric atmosphere/clouds, and ACES post + native UE Slate UI alpha composite), renders
//! an offscreen `1920×1080` RGBA frame with **zero visible windows**, and supports clean zero-leak
//! teardown.

use std::sync::mpsc;
use std::time::Instant;

use bytemuck::{Pod, Zeroable};

use crate::culler::{CullWorkspace, DrawIndexedIndirectCommand};
use crate::math::{
    mat3x4_pitch_translate, mat3x4_trs, mat4_look_at_rh, mat4_mul, mat4_ortho_rh_zo, mat4_perspective_rh_zo,
    vec3_normalize,
};
use crate::render_graph::FrameGraphBuilder;
use crate::scene_abi::{
    vis_mask, BoneMatrix3x4, EngineFlavor, LandscapeChunkDesc, MaterialDesc, MeshAssetDesc, MeshInstance,
    PipelineBucket, PointSpotLight, SceneFrameHeader, SkeletalInstance, SlateCompositeDesc,
};
use crate::shaders::{
    wgsl_atmosphere_clouds, wgsl_ddgi_probe_update, wgsl_instanced_pbr, wgsl_skeletal_pbr, wgsl_terrain_pbr,
    WGSL_HIZ_DOWNSAMPLE, WGSL_POST_SLATE_COMPOSITE,
};

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub struct StaticVertex {
    pub pos: [f32; 3],
    pub normal: [f32; 3],
    pub uv: [f32; 2],
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub struct SkinnedVertex {
    pub pos: [f32; 3],
    pub normal: [f32; 3],
    pub uv: [f32; 2],
    pub bone_indices: [u32; 4],
    pub bone_weights: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
struct SlateCompositeUniform {
    viewport_width: u32,
    viewport_height: u32,
    blend_mode: u32,
    slate_enabled: u32,
    exposure: f32,
    ui_opacity: f32,
    pad0: f32,
    pad1: f32,
}

/// Geometry + scene payload consumed by `ArkRendererBackend::render_offscreen`.
pub struct RenderSceneInput {
    pub header: SceneFrameHeader,
    pub meshes: Vec<MeshAssetDesc>,
    pub materials: Vec<MaterialDesc>,
    pub static_vertices: Vec<StaticVertex>,
    pub static_indices: Vec<u32>,
    pub instances: Vec<MeshInstance>,
    pub terrain_vertices: Vec<StaticVertex>,
    pub terrain_indices: Vec<u32>,
    pub landscape_chunks: Vec<LandscapeChunkDesc>,
    pub skinned_vertices: Vec<SkinnedVertex>,
    pub skinned_indices: Vec<u32>,
    pub skeletal_instances: Vec<SkeletalInstance>,
    pub bone_matrices: Vec<BoneMatrix3x4>,
    pub lights: Vec<PointSpotLight>,
    pub slate_desc: SlateCompositeDesc,
    pub slate_rgba: Vec<u8>,
}

/// Rendered offscreen RGBA8 frame plus real measured timings & selected hardware adapter info.
pub struct RenderedFrame {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    pub adapter_name: String,
    pub backend_name: String,
    pub device_type: String,
    pub cpu_cull_us: f64,
    pub gpu_submit_and_readback_ms: f64,
    pub visible_static: u32,
    pub visible_skeletal: u32,
    pub indirect_draws: u32,
}

impl RenderedFrame {
    /// Deterministic FNV-1a 64-bit hash over all RGBA bytes for bit-exact frame reproducibility checks.
    pub fn pixel_hash_fnv1a(&self) -> u64 {
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        for &b in &self.rgba {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
        h
    }
}

/// Headless Vulkan/DX12 `wgpu` backend owning compiled 6-pass pipelines and offscreen render targets.
pub struct ArkRendererBackend {
    pub adapter_name: String,
    pub backend_name: String,
    pub device_type: String,
    width: u32,
    height: u32,

    device: wgpu::Device,
    queue: wgpu::Queue,

    // Persistent offscreen targets
    shadow_view: wgpu::TextureView,
    depth_view: wgpu::TextureView,
    hiz_view: wgpu::TextureView,
    ddgi_view: wgpu::TextureView,
    hdr_view: wgpu::TextureView,
    output_tex: wgpu::Texture,
    output_view: wgpu::TextureView,
    readback_buf: wgpu::Buffer,
    padded_bytes_per_row: u32,

    // Samplers
    shadow_sampler: wgpu::Sampler,
    linear_sampler: wgpu::Sampler,

    // Bind group layouts
    bgl_hiz: wgpu::BindGroupLayout,
    bgl_ddgi: wgpu::BindGroupLayout,
    bgl_instanced_depth: wgpu::BindGroupLayout,
    bgl_instanced: wgpu::BindGroupLayout,
    bgl_skeletal_depth: wgpu::BindGroupLayout,
    bgl_skeletal: wgpu::BindGroupLayout,
    bgl_terrain: wgpu::BindGroupLayout,
    bgl_sky: wgpu::BindGroupLayout,
    bgl_post: wgpu::BindGroupLayout,

    // Compiled pipelines across all 6 passes
    pipe_hiz: wgpu::ComputePipeline,
    pipe_ddgi: wgpu::ComputePipeline,
    pipe_instanced_shadow: wgpu::RenderPipeline,
    pipe_instanced_depth: wgpu::RenderPipeline,
    pipe_instanced_pbr: wgpu::RenderPipeline,
    pipe_skel_shadow: wgpu::RenderPipeline,
    pipe_skel_depth: wgpu::RenderPipeline,
    pipe_skel_pbr: wgpu::RenderPipeline,
    pipe_terrain_depth: wgpu::RenderPipeline,
    pipe_terrain_pbr: wgpu::RenderPipeline,
    pipe_sky: wgpu::RenderPipeline,
    pipe_post: wgpu::RenderPipeline,

    cull_ws: CullWorkspace,
}

mod helpers;
mod offscreen;
mod render;
mod scene;

#[cfg(test)]
mod tests;

use helpers::*;
pub use scene::build_ark_test_scene;

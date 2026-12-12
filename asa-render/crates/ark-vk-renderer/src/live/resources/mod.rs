//! GPU device/queue initialization, offscreen/swapchain render target management,
//! dynamic per-frame buffers, and persistent GPU mesh & texture upload/eviction caches.

mod buffers;
mod device;
mod interop;
mod textures;

#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use ark_swapchain_interop::vk_import::{VkImportedImage, VkImportedSemaphore};
use ark_swapchain_interop::{AdapterLuid, InteropFormat};

use crate::snapshot::{SavedLandscapeWeightmap, SavedMesh, SavedSkinnedMesh, SavedTexture};

use super::{LiveMaterialBinding, UniversalMaterialGpu};

pub(super) use buffers::{
    create_dynamic_buffers, create_water_resources, make_frame_bg, try_create_buffer, try_create_buffer_init,
    try_create_texture,
};
pub(super) use device::create_device_and_targets;
pub(super) use interop::interop_format_needs_srgb_encode;
pub(super) use textures::{
    create_fallback_landscape_weightmap, create_fallback_pbr_resources, SkyAtmosphereGpuResources,
};
pub use textures::{
    fallback_pbr_texture_formats, is_wgpu_format_valid_for_role, wgpu_format_for_live_texture, TextureChannelRole,
};

/// Configuration handed from `asa-client-prof` / `ark-renderer-host` to import a D3D12
/// Slate overlay, swapchain backbuffers (or shared proxy targets), and shared timeline fence
/// directly into `LiveBackend`'s LUID-matched Vulkan device.
#[derive(Clone, Debug)]
pub struct SwapchainInteropConfig {
    pub expected_luid: AdapterLuid,
    pub resize_epoch: u64,
    pub width: u32,
    pub height: u32,
    pub slate_handle: u64,
    pub slate_format: InteropFormat,
    pub backbuffer_handles: Vec<u64>,
    pub backbuffer_format: InteropFormat,
    pub timeline_fence_handle: u64,
    pub timeline_initial_value: u64,
}

pub(super) struct ImportedSwapchainTarget {
    pub(super) imported: VkImportedImage,
    pub(super) _wgpu_texture: wgpu::Texture,
    pub(super) view: wgpu::TextureView,
}

/// Active epoch's imported D3D12 <-> Vulkan shared Slate overlay, backbuffer targets,
/// timeline semaphore, and Pass 6 composite pipeline/bind-group.
pub(super) struct SwapchainInteropTargets {
    pub(super) resize_epoch: u64,
    pub(super) target_format: InteropFormat,
    pub(super) target_wgpu_format: wgpu::TextureFormat,
    pub(super) slate_imported: VkImportedImage,
    pub(super) _slate_wgpu: wgpu::Texture,
    pub(super) _slate_view: wgpu::TextureView,
    pub(super) backbuffers: Vec<ImportedSwapchainTarget>,
    pub(super) timeline_sem: VkImportedSemaphore,
    pub(super) post_composite_pipeline: wgpu::RenderPipeline,
    pub(super) post_composite_bg: wgpu::BindGroup,
    pub(super) ts_readback: [wgpu::Buffer; 2],
    pub(super) ts_mapped: [bool; 2],
    pub(super) ts_ready: [Arc<AtomicBool>; 2],
    pub(super) last_gpu_ms: f64,
    pub(super) last_pass_gpu_ms: [f32; 6],
}

pub(super) const SHADOW_MAP_SIZE: u32 = 2048;
/// Matches `ark-renderer-host`'s `FAR_LOD_KEY_BIT` so far-LOD landscape tiles automatically
/// reuse their owning tile's persistent GPU weightmap bind group without duplicate uploads.
const LANDSCAPE_FAR_LOD_KEY_BIT: u64 = 1u64 << 61;

pub(super) struct CachedGpuMesh {
    pub(super) vertices: wgpu::Buffer,
    pub(super) indices: wgpu::Buffer,
    pub(super) index_count: u32,
    /// `[min_x, min_y, max_x, max_y]` in mesh local space (used to map landscape `v.pos.xy -> [0, 1]` splat UV).
    pub(super) local_xy_bounds: [f32; 4],
    /// `[min_x, min_y, min_z, max_x, max_y, max_z]` in mesh local space (cm), for conservative
    /// distance-based shadow culling (`shadow_instance_culled`).
    pub(super) local_bounds: [f32; 6],
}

pub(super) struct CachedGpuTexture {
    pub(super) _texture: wgpu::Texture,
    pub(super) view: wgpu::TextureView,
    pub(super) bind_group: wgpu::BindGroup,
    pub(super) wgpu_format: wgpu::TextureFormat,
}

pub(super) struct CachedMaterialBindGroup {
    pub(super) _draw_mat_buf: wgpu::Buffer,
    pub(super) bind_group: wgpu::BindGroup,
}

pub(super) struct CachedLandscapeWeightmap {
    pub(super) _texture: wgpu::Texture,
    pub(super) _view: wgpu::TextureView,
    pub(super) meta_buf: wgpu::Buffer,
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) bind_group: wgpu::BindGroup,
}

/// Persistent 1x1 neutral fallback landscape weightmap (`flags.x = 0.0`) used whenever a tile
/// has no uploaded weightmap (e.g., v1 `island-scene.bin` snapshots — zero crash, zero alloc!).
pub(super) struct FallbackLandscapeWeightmap {
    pub(super) _tex: wgpu::Texture,
    pub(super) _view: wgpu::TextureView,
    pub(super) _meta_buf: wgpu::Buffer,
    pub(super) bind_group: wgpu::BindGroup,
}

/// Persistent 1x1 neutral fallback PBR textures & default uniform buffer used whenever a
/// material omits Albedo, Normal, ORM, or Emissive channels (zero per-frame uploads).
pub(super) struct FallbackPbrTextures {
    pub(super) _white_tex: wgpu::Texture,
    pub(super) white_view: wgpu::TextureView,
    pub(super) _flat_normal_tex: wgpu::Texture,
    pub(super) flat_normal_view: wgpu::TextureView,
    pub(super) _default_orm_tex: wgpu::Texture,
    pub(super) default_orm_view: wgpu::TextureView,
    pub(super) _black_emissive_tex: wgpu::Texture,
    pub(super) black_emissive_view: wgpu::TextureView,
    pub(super) default_draw_mat_buf: wgpu::Buffer,
}

#[derive(Default)]
pub(super) struct SnapshotRecorder {
    pub(super) meshes: HashMap<u64, SavedMesh>,
    pub(super) skinned_meshes: HashMap<u64, SavedSkinnedMesh>,
    pub(super) textures: HashMap<u64, SavedTexture>,
    pub(super) universal_materials: Vec<UniversalMaterialGpu>,
    pub(super) material_table_hash: u64,
    pub(super) material_bindings: HashMap<u64, LiveMaterialBinding>,
    pub(super) landscape_weightmaps: HashMap<u64, SavedLandscapeWeightmap>,
}

pub(super) struct DeviceAndTargets {
    pub(super) device: wgpu::Device,
    pub(super) queue: wgpu::Queue,
    pub(super) adapter: String,
    pub(super) adapter_luid: AdapterLuid,
    pub(super) supports_win32_interop: bool,
    pub(super) supports_bc: bool,
    pub(super) linear_sampler: wgpu::Sampler,
    pub(super) clamp_sampler: wgpu::Sampler,
    pub(super) shadow_sampler: wgpu::Sampler,
    pub(super) hdr_color: wgpu::Texture,
    pub(super) hdr_view: wgpu::TextureView,
    pub(super) depth_tex: wgpu::Texture,
    pub(super) depth_view: wgpu::TextureView,
    pub(super) depth_copy_tex: wgpu::Texture,
    pub(super) depth_copy_view: wgpu::TextureView,
    pub(super) shadow_view: wgpu::TextureView,
    pub(super) shadow_near_view: wgpu::TextureView,
    pub(super) cloud_half_tex: wgpu::Texture,
    pub(super) cloud_half_view: wgpu::TextureView,
    pub(super) cloud_half_depth_tex: wgpu::Texture,
    pub(super) cloud_half_depth_view: wgpu::TextureView,
    pub(super) target: wgpu::Texture,
    pub(super) readback: wgpu::Buffer,
    pub(super) query: Option<wgpu::QuerySet>,
    pub(super) resolve: wgpu::Buffer,
    pub(super) extent: wgpu::Extent3d,
    pub(super) pitch: u32,
}

pub(super) struct WaterResources {
    pub(super) water_vb: wgpu::Buffer,
    pub(super) water_ib: wgpu::Buffer,
    pub(super) water_index_count: u32,
    pub(super) water_depth_bg: wgpu::BindGroup,
}

pub(super) struct DynamicFrameBuffers {
    pub(super) frame_uniform: wgpu::Buffer,
    pub(super) instance_buffer: wgpu::Buffer,
    pub(super) instance_capacity: usize,
    pub(super) skinned_instance_buffer: wgpu::Buffer,
    pub(super) skinned_instance_capacity: usize,
    pub(super) bone_buffer: wgpu::Buffer,
    pub(super) bone_capacity: usize,
    pub(super) bone_bind_group: wgpu::BindGroup,
    pub(super) lights_buffer: wgpu::Buffer,
    pub(super) lights_capacity: usize,
    pub(super) material_buffer: wgpu::Buffer,
    pub(super) material_capacity: usize,
    pub(super) frame_bind_group: wgpu::BindGroup,
    pub(super) shadow_frame_bind_group: wgpu::BindGroup,
    pub(super) post_bg: wgpu::BindGroup,
}

#[inline]
pub(super) fn xy_bounds_to_uv_scale_bias(bounds: [f32; 4]) -> [f32; 4] {
    let dx = bounds[2] - bounds[0];
    let dy = bounds[3] - bounds[1];
    if dx.is_finite() && dy.is_finite() && dx.abs() > 1e-4 && dy.abs() > 1e-4 {
        let sx = 1.0 / dx;
        let sy = 1.0 / dy;
        [sx, sy, -bounds[0] * sx, -bounds[1] * sy]
    } else {
        [1.0, 1.0, 0.0, 0.0]
    }
}

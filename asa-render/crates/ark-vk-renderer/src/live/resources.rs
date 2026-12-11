//! GPU device/queue initialization, offscreen/swapchain render target management,
//! dynamic per-frame buffers, and persistent GPU mesh & texture upload/eviction caches.

use std::collections::HashMap;
use std::ffi::CStr;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use ark_swapchain_interop::vk_import::{
    destroy_imported_image_on_device, destroy_imported_semaphore_on_device,
    import_d3d12_fence_on_device, import_win32_image_on_device, query_physical_device_luid,
    VkImportedImage, VkImportedImageMeta, VkImportedSemaphore,
};
use ark_swapchain_interop::{AdapterLuid, InteropFormat, SharedHandleKind};
use ash::vk;
use bytemuck::Zeroable;
use wgpu::util::DeviceExt;

use crate::snapshot::{
    universal_material_from_le_bytes, universal_material_to_exact_le_bytes,
    SavedLandscapeWeightmap, SavedMesh, SavedSkinnedMesh, SavedTexture,
};

use super::pipelines::{build_post_composite_pipeline, LiveBindGroupLayouts};
use super::{
    build_water_grid, half_res_cloud_extent, LandscapeWeightmapMeta, LiveBackend, LiveBoneMatrix,
    LiveFramePacket, LiveFrameUniform, LiveInstance, LiveLight, LiveMaterialBinding,
    LiveSkinnedInstance, LiveSkinnedVertex, LiveTextureFormat, LiveTextureUpload, LiveVertex,
    UniversalMaterialGpu, TIMESTAMP_QUERY_COUNT, TIMESTAMP_READBACK_BYTES,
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

#[inline]
pub(super) fn interop_format_to_wgpu(fmt: InteropFormat) -> wgpu::TextureFormat {
    match fmt {
        InteropFormat::R8G8B8A8Unorm => wgpu::TextureFormat::Rgba8Unorm,
        InteropFormat::R8G8B8A8UnormSrgb => wgpu::TextureFormat::Rgba8UnormSrgb,
        InteropFormat::B8G8R8A8Unorm => wgpu::TextureFormat::Bgra8Unorm,
        InteropFormat::B8G8R8A8UnormSrgb => wgpu::TextureFormat::Bgra8UnormSrgb,
        InteropFormat::R10G10B10A2Unorm => wgpu::TextureFormat::Rgb10a2Unorm,
        InteropFormat::R16G16B16A16Float => wgpu::TextureFormat::Rgba16Float,
    }
}

#[inline]
pub(super) fn interop_format_needs_srgb_encode(fmt: InteropFormat) -> bool {
    matches!(
        fmt,
        InteropFormat::R8G8B8A8Unorm
            | InteropFormat::B8G8R8A8Unorm
            | InteropFormat::R10G10B10A2Unorm
    )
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

/// Semantic PBR / environment role of a GPU texture, governing its mandatory linear vs sRGB
/// `wgpu::TextureFormat` color-space contract (`E008`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextureChannelRole {
    /// Base color / albedo texture: MUST decode sRGB -> linear on GPU (`*.is_srgb() == true`).
    Albedo,
    /// Emissive color texture: MUST decode sRGB -> linear on GPU (`*.is_srgb() == true`).
    Emissive,
    /// Tangent-space normal map (`BC5` unpacked to `RGBA8` or `RGBA8`): MUST be linear (`Rgba8Unorm`).
    Normal,
    /// Packed ORM / ORD / MRAO / RMO / SRM roughness-metallic-AO mask: MUST be linear (`Rgba8Unorm` / `R8Unorm`).
    Orm,
    /// 4-channel semantic landscape weightmap splat: MUST be linear (`Rgba8Unorm`).
    LandscapeWeightmap,
    /// 3D volumetric cloud Perlin-Worley / detail LUT: MUST be linear (`Rgba8Unorm`).
    CloudVolume3D,
    /// 2D volumetric cloud weather map: MUST be linear (`Rgba8Unorm`).
    CloudWeather2D,
    /// 2D blue-noise raymarch jitter LUT: MUST be linear (`R8Unorm`).
    CloudBlueNoise2D,
}

/// Maps a [`LiveTextureFormat`] to its exact GPU [`wgpu::TextureFormat`].
#[inline]
#[must_use]
pub const fn wgpu_format_for_live_texture(fmt: LiveTextureFormat) -> wgpu::TextureFormat {
    match fmt {
        LiveTextureFormat::Bgra8Srgb => wgpu::TextureFormat::Bgra8UnormSrgb,
        LiveTextureFormat::Rgba8Srgb => wgpu::TextureFormat::Rgba8UnormSrgb,
        LiveTextureFormat::Rgba8Unorm => wgpu::TextureFormat::Rgba8Unorm,
        LiveTextureFormat::R8Unorm => wgpu::TextureFormat::R8Unorm,
        LiveTextureFormat::Bc1Srgb => wgpu::TextureFormat::Bc1RgbaUnormSrgb,
        LiveTextureFormat::Bc2Srgb => wgpu::TextureFormat::Bc2RgbaUnormSrgb,
        LiveTextureFormat::Bc3Srgb => wgpu::TextureFormat::Bc3RgbaUnormSrgb,
        LiveTextureFormat::Bc7Srgb => wgpu::TextureFormat::Bc7RgbaUnormSrgb,
        LiveTextureFormat::Bc1Unorm => wgpu::TextureFormat::Bc1RgbaUnorm,
        LiveTextureFormat::Bc3Unorm => wgpu::TextureFormat::Bc3RgbaUnorm,
        LiveTextureFormat::Bc4Unorm => wgpu::TextureFormat::Bc4RUnorm,
        LiveTextureFormat::Bc5Unorm => wgpu::TextureFormat::Bc5RgUnorm,
        LiveTextureFormat::Bc7Unorm => wgpu::TextureFormat::Bc7RgbaUnorm,
    }
}

/// Allocates a GPU buffer inside `OutOfMemory` + `Validation` error scopes so VRAM exhaustion
/// returns `Err(msg)` cleanly instead of triggering wgpu's default panic and poisoning host locks.
fn try_create_buffer(
    device: &wgpu::Device,
    desc: &wgpu::BufferDescriptor<'_>,
) -> Result<wgpu::Buffer, String> {
    let oom_scope = device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
    let val_scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
    let buf = device.create_buffer(desc);
    let val_err = pollster::block_on(val_scope.pop());
    let oom_err = pollster::block_on(oom_scope.pop());
    if let Some(e) = oom_err {
        return Err(format!(
            "GPU OutOfMemory creating buffer {:?} ({} B): {e}",
            desc.label, desc.size
        ));
    }
    if let Some(e) = val_err {
        return Err(format!(
            "GPU validation error creating buffer {:?} ({} B): {e}",
            desc.label, desc.size
        ));
    }
    Ok(buf)
}

/// Allocates and initializes a GPU buffer inside `OutOfMemory` + `Validation` error scopes so
/// VRAM exhaustion returns `Err(msg)` cleanly instead of panicking.
fn try_create_buffer_init(
    device: &wgpu::Device,
    desc: &wgpu::util::BufferInitDescriptor<'_>,
) -> Result<wgpu::Buffer, String> {
    let oom_scope = device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
    let val_scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
    let buf = device.create_buffer_init(desc);
    let val_err = pollster::block_on(val_scope.pop());
    let oom_err = pollster::block_on(oom_scope.pop());
    if let Some(e) = oom_err {
        return Err(format!(
            "GPU OutOfMemory creating buffer {:?} ({} B): {e}",
            desc.label,
            desc.contents.len()
        ));
    }
    if let Some(e) = val_err {
        return Err(format!(
            "GPU validation error creating buffer {:?} ({} B): {e}",
            desc.label,
            desc.contents.len()
        ));
    }
    Ok(buf)
}

/// Allocates a GPU texture inside `OutOfMemory` + `Validation` error scopes so VRAM exhaustion
/// or out-of-range dimensions return `Err(msg)` cleanly instead of panicking.
fn try_create_texture(
    device: &wgpu::Device,
    desc: &wgpu::TextureDescriptor<'_>,
) -> Result<wgpu::Texture, String> {
    let oom_scope = device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
    let val_scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
    let tex = device.create_texture(desc);
    let val_err = pollster::block_on(val_scope.pop());
    let oom_err = pollster::block_on(oom_scope.pop());
    if let Some(e) = oom_err {
        return Err(format!(
            "GPU OutOfMemory creating texture {:?} ({}x{} {:?}): {e}",
            desc.label, desc.size.width, desc.size.height, desc.format
        ));
    }
    if let Some(e) = val_err {
        return Err(format!(
            "GPU validation error creating texture {:?} ({}x{} {:?}): {e}",
            desc.label, desc.size.width, desc.size.height, desc.format
        ));
    }
    Ok(tex)
}

/// Enforces the `E008` linear-vs-sRGB color-space invariant for a given [`TextureChannelRole`]:
/// - Albedo & Emissive MUST use hardware sRGB formats (`is_srgb() == true`).
/// - Normal, ORM, LandscapeWeightmap, and all Cloud LUTs MUST use linear UNORM formats (`is_srgb() == false`).
#[inline]
#[must_use]
pub fn is_wgpu_format_valid_for_role(
    role: TextureChannelRole,
    fmt: wgpu::TextureFormat,
) -> bool {
    match role {
        TextureChannelRole::Albedo | TextureChannelRole::Emissive => fmt.is_srgb(),
        TextureChannelRole::Normal
        | TextureChannelRole::Orm
        | TextureChannelRole::LandscapeWeightmap
        | TextureChannelRole::CloudVolume3D
        | TextureChannelRole::CloudWeather2D
        | TextureChannelRole::CloudBlueNoise2D => !fmt.is_srgb(),
    }
}

/// Canonical GPU formats of all persistent 1x1 fallback textures created by `resources.rs`.
#[must_use]
pub const fn fallback_pbr_texture_formats() -> [(TextureChannelRole, wgpu::TextureFormat); 5] {
    [
        (TextureChannelRole::Albedo, wgpu::TextureFormat::Rgba8UnormSrgb),
        (TextureChannelRole::Normal, wgpu::TextureFormat::Rgba8Unorm),
        (TextureChannelRole::Orm, wgpu::TextureFormat::Rgba8Unorm),
        (TextureChannelRole::Emissive, wgpu::TextureFormat::Rgba8UnormSrgb),
        (
            TextureChannelRole::LandscapeWeightmap,
            wgpu::TextureFormat::Rgba8Unorm,
        ),
    ]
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

pub(super) fn create_device_and_targets(
    width: u32,
    height: u32,
    expected_luid: Option<AdapterLuid>,
) -> Result<DeviceAndTargets, String> {
    let mut descriptor = wgpu::InstanceDescriptor::new_without_display_handle();
    descriptor.backends = wgpu::Backends::VULKAN;
    let instance = wgpu::Instance::new(descriptor);

    let adapters = pollster::block_on(instance.enumerate_adapters(wgpu::Backends::VULKAN));
    // Always prefer DiscreteGpu. When no specific D3D12 LUID is required, allow Integrated/Virtual/Cpu
    // (e.g. Mesa Lavapipe Vulkan 1.4 on headless Linux cloud hosts) when off-Windows or explicitly
    // opted in via `ARK_VK_ALLOW_SOFTWARE=1`.
    let allow_non_discrete = expected_luid.is_none()
        && (cfg!(not(windows))
            || std::env::var_os("ARK_VK_ALLOW_SOFTWARE")
                .is_some_and(|v| v != "0" && !v.is_empty()));
    let mut best_rank: u8 = u8::MAX;
    let mut chosen: Option<(wgpu::Adapter, AdapterLuid, bool)> = None;

    for cand in adapters {
        let info = cand.get_info();
        let rank = match info.device_type {
            wgpu::DeviceType::DiscreteGpu => 0,
            wgpu::DeviceType::IntegratedGpu if allow_non_discrete => 1,
            wgpu::DeviceType::VirtualGpu if allow_non_discrete => 2,
            wgpu::DeviceType::Cpu if allow_non_discrete => 3,
            _ => continue,
        };
        let (cand_luid, has_win32_ext) = unsafe {
            cand.as_hal::<wgpu::hal::api::Vulkan>()
                .map(|hal_ad| {
                    let raw_inst = hal_ad.shared_instance().raw_instance();
                    let pd = hal_ad.raw_physical_device();
                    let luid = query_physical_device_luid(raw_inst, pd).unwrap_or(AdapterLuid::ZERO);
                    let exts = raw_inst
                        .enumerate_device_extension_properties(pd)
                        .unwrap_or_default();
                    let has_ext = |needle: &CStr| {
                        exts.iter()
                            .any(|e| CStr::from_ptr(e.extension_name.as_ptr()) == needle)
                    };
                    let ok = has_ext(ash::khr::external_memory_win32::NAME)
                        && has_ext(ash::khr::external_semaphore_win32::NAME);
                    (luid, ok)
                })
                .unwrap_or((AdapterLuid::ZERO, false))
        };
        if let Some(req) = expected_luid {
            if !req.matches_strict(cand_luid) {
                continue;
            }
            if !has_win32_ext {
                return Err(format!(
                    "Vulkan adapter {} matches {} but lacks VK_KHR_external_{{memory,semaphore}}_win32",
                    info.name, req
                ));
            }
            chosen = Some((cand, cand_luid, true));
            break;
        }
        if rank < best_rank {
            best_rank = rank;
            chosen = Some((cand, cand_luid, has_win32_ext));
            if rank == 0 {
                break;
            }
        }
    }

    let (adapter, adapter_luid, supports_win32_interop) = match chosen {
        Some(c) => c,
        None => {
            if let Some(req) = expected_luid {
                return Err(format!(
                    "no discrete Vulkan adapter matches D3D12 adapter {req}"
                ));
            }
            return Err("live Vulkan requires a discrete adapter".into());
        }
    };
    let info = adapter.get_info();
    let adapter_features = adapter.features();
    let supports_bc = adapter_features.contains(wgpu::Features::TEXTURE_COMPRESSION_BC);
    // Timestamps are telemetry only: require the feature solely when the adapter exposes it so
    // adapters without `TIMESTAMP_QUERY` still render (all timings gracefully report 0.0).
    let timestamp_supported = adapter_features.contains(wgpu::Features::TIMESTAMP_QUERY);
    let mut required_features = if timestamp_supported {
        wgpu::Features::TIMESTAMP_QUERY
    } else {
        wgpu::Features::empty()
    };
    if supports_bc {
        required_features |= wgpu::Features::TEXTURE_COMPRESSION_BC;
    }
    let device_desc = wgpu::DeviceDescriptor {
        label: Some("ASA live Vulkan 2E"),
        required_features,
        ..Default::default()
    };

    // Always enable Win32 external memory + semaphore extensions when the discrete Vulkan GPU
    // supports them so Phase 2E cutover can import D3D12 Slate/backbuffer/fence handles on the
    // exact same wgpu::Device without recreating caches!
    let (device, queue) = if supports_win32_interop {
        let open = unsafe {
            let hal_ad = adapter
                .as_hal::<wgpu::hal::api::Vulkan>()
                .ok_or_else(|| "Vulkan HAL adapter unavailable".to_owned())?;
            hal_ad
                .open_with_callback(
                    required_features,
                    &device_desc.required_limits,
                    &device_desc.memory_hints,
                    Some(Box::new(|args| {
                        let ext_mem = ash::khr::external_memory_win32::NAME;
                        let ext_sem = ash::khr::external_semaphore_win32::NAME;
                        if !args.extensions.contains(&ext_mem) {
                            args.extensions.push(ext_mem);
                        }
                        if !args.extensions.contains(&ext_sem) {
                            args.extensions.push(ext_sem);
                        }
                    })),
                )
                .map_err(|e| format!("Vulkan HAL open_with_callback failed: {e}"))?
        };
        unsafe { adapter.create_device_from_hal(open, &device_desc) }
            .map_err(|e| format!("create_device_from_hal failed: {e}"))?
    } else {
        pollster::block_on(adapter.request_device(&device_desc)).map_err(|e| e.to_string())?
    };

    let extent = wgpu::Extent3d {
        width,
        height,
        depth_or_array_layers: 1,
    };
    let make_tex = |label, size, format, usage| {
        device.create_texture(&wgpu::TextureDescriptor {
            label: Some(label),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage,
            view_formats: &[],
        })
    };

    let hdr_format = wgpu::TextureFormat::Rgba16Float;
    let ldr_format = wgpu::TextureFormat::Rgba8UnormSrgb;
    let depth_format = wgpu::TextureFormat::Depth32Float;

    let hdr_color = make_tex(
        "live HDR color",
        extent,
        hdr_format,
        wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
    );
    let hdr_view = hdr_color.create_view(&Default::default());
    let target = make_tex(
        "live sRGB target",
        extent,
        ldr_format,
        wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
    );
    let depth_tex = make_tex(
        "live reversed Z",
        extent,
        depth_format,
        wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
    );
    let depth_view = depth_tex.create_view(&Default::default());
    let depth_copy_tex = make_tex(
        "live depth copy for water",
        extent,
        depth_format,
        wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::TEXTURE_BINDING,
    );
    let depth_copy_view = depth_copy_tex.create_view(&Default::default());
    // Pass 3B half-res raymarch target + matching half-res depth (filled by the 2x2 max depth
    // downsample pass each frame so the unmodified cloud shader occludes correctly at 1/2 res).
    let (cloud_half_w, cloud_half_h) = half_res_cloud_extent(width, height);
    let cloud_half_extent = wgpu::Extent3d {
        width: cloud_half_w,
        height: cloud_half_h,
        depth_or_array_layers: 1,
    };
    let cloud_half_tex = make_tex(
        "live volumetric clouds half-res",
        cloud_half_extent,
        hdr_format,
        wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
    );
    let cloud_half_view = cloud_half_tex.create_view(&Default::default());
    let cloud_half_depth_tex = make_tex(
        "live volumetric clouds half-res depth",
        cloud_half_extent,
        depth_format,
        wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
    );
    let cloud_half_depth_view = cloud_half_depth_tex.create_view(&Default::default());
    let shadow_tex = make_tex(
        "live sun shadow map far",
        wgpu::Extent3d {
            width: SHADOW_MAP_SIZE,
            height: SHADOW_MAP_SIZE,
            depth_or_array_layers: 1,
        },
        depth_format,
        wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
    );
    let shadow_view = shadow_tex.create_view(&Default::default());
    let shadow_near_tex = make_tex(
        "live sun shadow map near",
        wgpu::Extent3d {
            width: SHADOW_MAP_SIZE,
            height: SHADOW_MAP_SIZE,
            depth_or_array_layers: 1,
        },
        depth_format,
        wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
    );
    let shadow_near_view = shadow_near_tex.create_view(&Default::default());

    let linear_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
        label: Some("live linear repeat"),
        address_mode_u: wgpu::AddressMode::Repeat,
        address_mode_v: wgpu::AddressMode::Repeat,
        address_mode_w: wgpu::AddressMode::Repeat,
        mag_filter: wgpu::FilterMode::Linear,
        min_filter: wgpu::FilterMode::Linear,
        mipmap_filter: wgpu::MipmapFilterMode::Linear,
        anisotropy_clamp: 4,
        ..Default::default()
    });
    let clamp_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
        label: Some("live clamp linear"),
        mag_filter: wgpu::FilterMode::Linear,
        min_filter: wgpu::FilterMode::Linear,
        ..Default::default()
    });
    let shadow_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
        label: Some("live shadow pcf"),
        compare: Some(wgpu::CompareFunction::LessEqual),
        mag_filter: wgpu::FilterMode::Linear,
        min_filter: wgpu::FilterMode::Linear,
        ..Default::default()
    });

    let pitch = (width * 4).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
    let readback = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("live color and timestamps"),
        size: u64::from(pitch) * u64::from(height) + TIMESTAMP_READBACK_BYTES,
        usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let resolve = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("live timestamps"),
        size: TIMESTAMP_READBACK_BYTES,
        usage: wgpu::BufferUsages::QUERY_RESOLVE | wgpu::BufferUsages::COPY_SRC,
        mapped_at_creation: false,
    });
    let query = timestamp_supported.then(|| {
        device.create_query_set(&wgpu::QuerySetDescriptor {
            label: Some("live per-pass render durations"),
            ty: wgpu::QueryType::Timestamp,
            count: TIMESTAMP_QUERY_COUNT,
        })
    });

    Ok(DeviceAndTargets {
        device,
        queue,
        adapter: info.name,
        adapter_luid,
        supports_win32_interop,
        supports_bc,
        linear_sampler,
        clamp_sampler,
        shadow_sampler,
        hdr_color,
        hdr_view,
        depth_tex,
        depth_view,
        depth_copy_tex,
        depth_copy_view,
        cloud_half_tex,
        cloud_half_view,
        cloud_half_depth_tex,
        cloud_half_depth_view,
        shadow_view,
        shadow_near_view,
        target,
        readback,
        query,
        resolve,
        extent,
        pitch,
    })
}

fn create_1x1_texture(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    label: &str,
    format: wgpu::TextureFormat,
    rgba: [u8; 4],
) -> (wgpu::Texture, wgpu::TextureView) {
    let size = wgpu::Extent3d {
        width: 1,
        height: 1,
        depth_or_array_layers: 1,
    };
    let tex = device.create_texture(&wgpu::TextureDescriptor {
        label: Some(label),
        size,
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    queue.write_texture(
        tex.as_image_copy(),
        &rgba,
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(4),
            rows_per_image: Some(1),
        },
        size,
    );
    let view = tex.create_view(&Default::default());
    (tex, view)
}

pub(super) fn create_fallback_pbr_resources(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    texture_bgl: &wgpu::BindGroupLayout,
    linear_sampler: &wgpu::Sampler,
) -> (FallbackPbrTextures, wgpu::BindGroup) {
    // Persistent 1x1 neutral fallback PBR textures (E008 color-space verified):
    // - White albedo (1,1,1,1) -> Rgba8UnormSrgb
    // - Flat tangent-space normal (128,128,255,255 -> [0,0,1]) -> linear Rgba8Unorm
    // - Default linear ORM (255,209,0,255 -> AO=1.0, Roughness=0.82, Metallic=0.0) -> linear Rgba8Unorm
    // - Black emissive (0,0,0,255) -> Rgba8UnormSrgb (matches live Emissive sRGB contract!)
    let formats = fallback_pbr_texture_formats();
    let (white_tex, white_view) = create_1x1_texture(
        device,
        queue,
        "fallback white albedo",
        formats[0].1,
        [255, 255, 255, 255],
    );
    let (flat_normal_tex, flat_normal_view) = create_1x1_texture(
        device,
        queue,
        "fallback flat normal",
        formats[1].1,
        [128, 128, 255, 255],
    );
    let (default_orm_tex, default_orm_view) = create_1x1_texture(
        device,
        queue,
        "fallback default orm",
        formats[2].1,
        [255, 209, 0, 255],
    );
    let (black_emissive_tex, black_emissive_view) = create_1x1_texture(
        device,
        queue,
        "fallback black emissive",
        formats[3].1,
        [0, 0, 0, 255],
    );
    let default_draw_mat_buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: Some("fallback draw material ref"),
        contents: bytemuck::cast_slice(&[0u32; 4]),
        usage: wgpu::BufferUsages::UNIFORM,
    });
    let fallback_bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("fallback pbr texture bg"),
        layout: texture_bgl,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(&white_view),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::Sampler(linear_sampler),
            },
            wgpu::BindGroupEntry {
                binding: 2,
                resource: wgpu::BindingResource::TextureView(&flat_normal_view),
            },
            wgpu::BindGroupEntry {
                binding: 3,
                resource: wgpu::BindingResource::TextureView(&default_orm_view),
            },
            wgpu::BindGroupEntry {
                binding: 4,
                resource: wgpu::BindingResource::TextureView(&black_emissive_view),
            },
            wgpu::BindGroupEntry {
                binding: 5,
                resource: default_draw_mat_buf.as_entire_binding(),
            },
        ],
    });
    let fb = FallbackPbrTextures {
        _white_tex: white_tex,
        white_view,
        _flat_normal_tex: flat_normal_tex,
        flat_normal_view,
        _default_orm_tex: default_orm_tex,
        default_orm_view,
        _black_emissive_tex: black_emissive_tex,
        black_emissive_view,
        default_draw_mat_buf,
    };
    (fb, fallback_bg)
}

pub(super) fn create_fallback_landscape_weightmap(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    landscape_weightmap_bgl: &wgpu::BindGroupLayout,
    clamp_sampler: &wgpu::Sampler,
) -> FallbackLandscapeWeightmap {
    let (tex, view) = create_1x1_texture(
        device,
        queue,
        "fallback neutral landscape weightmap",
        wgpu::TextureFormat::Rgba8Unorm,
        [255, 0, 0, 0],
    );
    let meta = LandscapeWeightmapMeta {
        uv_scale_bias: [1.0, 1.0, 0.0, 0.0],
        flags: [0.0, 1.0, 1.0, 0.0],
    };
    let meta_buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: Some("fallback landscape weightmap meta"),
        contents: bytemuck::bytes_of(&meta),
        usage: wgpu::BufferUsages::UNIFORM,
    });
    let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("fallback landscape weightmap bg"),
        layout: landscape_weightmap_bgl,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(&view),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::Sampler(clamp_sampler),
            },
            wgpu::BindGroupEntry {
                binding: 2,
                resource: meta_buf.as_entire_binding(),
            },
        ],
    });
    FallbackLandscapeWeightmap {
        _tex: tex,
        _view: view,
        _meta_buf: meta_buf,
        bind_group,
    }
}

#[inline]
fn xy_bounds_to_uv_scale_bias(bounds: [f32; 4]) -> [f32; 4] {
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

pub(super) fn create_water_resources(
    device: &wgpu::Device,
    water_depth_bgl: &wgpu::BindGroupLayout,
    depth_copy_view: &wgpu::TextureView,
) -> WaterResources {
    // Persistent camera-centered water plane grid (±4 km, 48x48 subdivisions)
    let (water_verts, water_indices) = build_water_grid(48, 400_000.0);
    let water_vb = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: Some("live water vb"),
        contents: bytemuck::cast_slice(&water_verts),
        usage: wgpu::BufferUsages::VERTEX,
    });
    let water_ib = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: Some("live water ib"),
        contents: bytemuck::cast_slice(&water_indices),
        usage: wgpu::BufferUsages::INDEX,
    });
    let water_depth_bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("water depth bg"),
        layout: water_depth_bgl,
        entries: &[wgpu::BindGroupEntry {
            binding: 0,
            resource: wgpu::BindingResource::TextureView(depth_copy_view),
        }],
    });
    WaterResources {
        water_vb,
        water_ib,
        water_index_count: water_indices.len() as u32,
        water_depth_bg,
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn create_dynamic_buffers(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    bgls: &LiveBindGroupLayouts,
    hdr_view: &wgpu::TextureView,
    clamp_sampler: &wgpu::Sampler,
    shadow_view: &wgpu::TextureView,
    shadow_near_view: &wgpu::TextureView,
    shadow_sampler: &wgpu::Sampler,
    cloud_weather_view: &wgpu::TextureView,
    cloud_linear_sampler: &wgpu::Sampler,
) -> DynamicFrameBuffers {
    // Pre-allocate persistent dynamic buffers (16k static instances, 256 skinned, 4096 bones, 64 lights, 256 materials)
    let instance_capacity = 16_384;
    let skinned_instance_capacity = 256;
    let bone_capacity = 4_096;
    let lights_capacity = 64;
    let material_capacity = 256;
    let frame_uniform = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("live frame uniform"),
        size: std::mem::size_of::<LiveFrameUniform>() as u64,
        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let instance_buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("live instances"),
        size: (instance_capacity * std::mem::size_of::<LiveInstance>()) as u64,
        usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let skinned_instance_buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("live skinned instances"),
        size: (skinned_instance_capacity * std::mem::size_of::<LiveSkinnedInstance>()) as u64,
        usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let bone_buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("live bone matrices"),
        size: (bone_capacity * std::mem::size_of::<LiveBoneMatrix>()) as u64,
        usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let bone_bind_group = make_bone_bg(device, &bgls.bone_bgl, &bone_buffer);
    let lights_buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("live lights"),
        size: (lights_capacity * std::mem::size_of::<LiveLight>()) as u64,
        usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let material_buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("live universal materials"),
        size: (material_capacity * UniversalMaterialGpu::SIZE_BYTES) as u64,
        usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    queue.write_buffer(&material_buffer, 0, &UniversalMaterialGpu::default().to_le_bytes());
    let frame_bind_group = make_frame_bg(
        device,
        &bgls.frame_bgl,
        &frame_uniform,
        &lights_buffer,
        shadow_view,
        shadow_near_view,
        shadow_sampler,
        &material_buffer,
        cloud_weather_view,
        cloud_linear_sampler,
    );
    let shadow_frame_bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("live shadow frame bg"),
        layout: &bgls.shadow_frame_bgl,
        entries: &[wgpu::BindGroupEntry {
            binding: 0,
            resource: frame_uniform.as_entire_binding(),
        }],
    });
    let post_bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("live post bg"),
        layout: &bgls.post_bgl,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(hdr_view),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::Sampler(clamp_sampler),
            },
            wgpu::BindGroupEntry {
                binding: 2,
                resource: frame_uniform.as_entire_binding(),
            },
        ],
    });

    DynamicFrameBuffers {
        frame_uniform,
        instance_buffer,
        instance_capacity,
        skinned_instance_buffer,
        skinned_instance_capacity,
        bone_buffer,
        bone_capacity,
        bone_bind_group,
        lights_buffer,
        lights_capacity,
        material_buffer,
        material_capacity,
        frame_bind_group,
        shadow_frame_bind_group,
        post_bg,
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn make_frame_bg(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    frame_uniform: &wgpu::Buffer,
    lights_buffer: &wgpu::Buffer,
    shadow_view: &wgpu::TextureView,
    shadow_near_view: &wgpu::TextureView,
    shadow_sampler: &wgpu::Sampler,
    material_buffer: &wgpu::Buffer,
    cloud_weather_view: &wgpu::TextureView,
    cloud_linear_sampler: &wgpu::Sampler,
) -> wgpu::BindGroup {
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("live frame bg"),
        layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: frame_uniform.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: lights_buffer.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 2,
                resource: wgpu::BindingResource::TextureView(shadow_view),
            },
            wgpu::BindGroupEntry {
                binding: 3,
                resource: wgpu::BindingResource::Sampler(shadow_sampler),
            },
            wgpu::BindGroupEntry {
                binding: 4,
                resource: wgpu::BindingResource::TextureView(shadow_near_view),
            },
            wgpu::BindGroupEntry {
                binding: 5,
                resource: material_buffer.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 6,
                resource: wgpu::BindingResource::TextureView(cloud_weather_view),
            },
            wgpu::BindGroupEntry {
                binding: 7,
                resource: wgpu::BindingResource::Sampler(cloud_linear_sampler),
            },
        ],
    })
}

pub(super) fn make_bone_bg(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    bone_buffer: &wgpu::Buffer,
) -> wgpu::BindGroup {
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("live bone palette bg"),
        layout,
        entries: &[wgpu::BindGroupEntry {
            binding: 0,
            resource: bone_buffer.as_entire_binding(),
        }],
    })
}

impl LiveBackend {
    /// Grow & upload per-frame dynamic buffers (instances, skinned instances, bone matrices, lights).
    pub(super) fn upload_frame_dynamic_buffers(&mut self, packet: &LiveFramePacket) {
        // Grow persistent instance buffer only if needed (zero alloc in steady state)
        let needed_instances = packet.instances.len().max(1);
        if needed_instances > self.instance_capacity {
            let next_cap = needed_instances.next_power_of_two();
            if let Ok(buf) = try_create_buffer(
                &self.device,
                &wgpu::BufferDescriptor {
                    label: Some("live instances"),
                    size: (next_cap * std::mem::size_of::<LiveInstance>()) as u64,
                    usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                },
            ) {
                self.instance_capacity = next_cap;
                self.instance_buffer = buf;
            }
        }
        let upload_instances = packet.instances.len().min(self.instance_capacity);
        if upload_instances > 0 {
            self.queue.write_buffer(
                &self.instance_buffer,
                0,
                bytemuck::cast_slice(&packet.instances[..upload_instances]),
            );
        }

        // Grow persistent skinned instance & bone palette buffers only if needed
        let needed_skinned = packet.skinned_instances.len().max(1);
        if needed_skinned > self.skinned_instance_capacity {
            let next_cap = needed_skinned.next_power_of_two();
            if let Ok(buf) = try_create_buffer(
                &self.device,
                &wgpu::BufferDescriptor {
                    label: Some("live skinned instances"),
                    size: (next_cap * std::mem::size_of::<LiveSkinnedInstance>()) as u64,
                    usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                },
            ) {
                self.skinned_instance_capacity = next_cap;
                self.skinned_instance_buffer = buf;
            }
        }
        let upload_skinned = packet.skinned_instances.len().min(self.skinned_instance_capacity);
        if upload_skinned > 0 {
            self.queue.write_buffer(
                &self.skinned_instance_buffer,
                0,
                bytemuck::cast_slice(&packet.skinned_instances[..upload_skinned]),
            );
        }
        let dummy_bone = [LiveBoneMatrix {
            row0: [1.0, 0.0, 0.0, 0.0],
            row1: [0.0, 1.0, 0.0, 0.0],
            row2: [0.0, 0.0, 1.0, 0.0],
        }];
        let bone_slice = if packet.bone_matrices.is_empty() {
            &dummy_bone[..]
        } else {
            &packet.bone_matrices[..]
        };
        if bone_slice.len() > self.bone_capacity {
            let next_cap = bone_slice.len().next_power_of_two();
            if let Ok(buf) = try_create_buffer(
                &self.device,
                &wgpu::BufferDescriptor {
                    label: Some("live bone matrices"),
                    size: (next_cap * std::mem::size_of::<LiveBoneMatrix>()) as u64,
                    usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                },
            ) {
                self.bone_capacity = next_cap;
                self.bone_buffer = buf;
                self.bone_bind_group =
                    make_bone_bg(&self.device, &self.bone_bgl, &self.bone_buffer);
            }
        }
        let upload_bones = bone_slice.len().min(self.bone_capacity);
        if upload_bones > 0 {
            self.queue.write_buffer(
                &self.bone_buffer,
                0,
                bytemuck::cast_slice(&bone_slice[..upload_bones]),
            );
        }

        // Grow persistent lights buffer only if needed
        let dummy_light = [LiveLight::zeroed()];
        let lights_slice = if packet.lights.is_empty() {
            &dummy_light[..]
        } else {
            &packet.lights[..]
        };
        if lights_slice.len() > self.lights_capacity {
            let next_cap = lights_slice.len().next_power_of_two();
            if let Ok(buf) = try_create_buffer(
                &self.device,
                &wgpu::BufferDescriptor {
                    label: Some("live lights"),
                    size: (next_cap * std::mem::size_of::<LiveLight>()) as u64,
                    usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                },
            ) {
                self.lights_capacity = next_cap;
                self.lights_buffer = buf;
                self.frame_bind_group = make_frame_bg(
                    &self.device,
                    &self.frame_bgl,
                    &self.frame_uniform,
                    &self.lights_buffer,
                    &self.shadow_view,
                    &self.shadow_near_view,
                    &self.shadow_sampler,
                    &self.material_buffer,
                    &self.cloud_gpu.weather_view,
                    &self.cloud_gpu.linear_repeat_sampler,
                );
            }
        }
        let upload_lights = lights_slice.len().min(self.lights_capacity);
        if upload_lights > 0 {
            self.queue.write_buffer(
                &self.lights_buffer,
                0,
                bytemuck::cast_slice(&lights_slice[..upload_lights]),
            );
        }
    }

    /// Uploads a serialized `UniversalMaterialGpu` storage buffer (`144 B` per slot) when
    /// `table_hash` changes (zero GPU upload in steady state, zero overhead when snapshot capture is off).
    pub fn upload_material_table(&mut self, gpu_bytes: &[u8], table_hash: u64) {
        if table_hash != 0 && table_hash == self.material_table_hash && self.recorder.is_none() {
            return;
        }
        let default_bytes = UniversalMaterialGpu::default().to_le_bytes();
        let bytes = if gpu_bytes.len() < UniversalMaterialGpu::SIZE_BYTES
            || !gpu_bytes.len().is_multiple_of(UniversalMaterialGpu::SIZE_BYTES)
        {
            &default_bytes[..]
        } else {
            gpu_bytes
        };
        if let Some(rec) = self.recorder.as_mut() {
            if table_hash == 0
                || rec.material_table_hash != table_hash
                || rec.universal_materials.is_empty()
            {
                rec.universal_materials = bytes
                    .chunks_exact(UniversalMaterialGpu::SIZE_BYTES)
                    .map(|c| {
                        let arr: &[u8; UniversalMaterialGpu::SIZE_BYTES] = c.try_into().unwrap();
                        universal_material_from_le_bytes(arr)
                    })
                    .collect();
                rec.material_table_hash = table_hash;
            }
        }
        if table_hash != 0 && table_hash == self.material_table_hash {
            return;
        }
        let needed_slots = (bytes.len() / UniversalMaterialGpu::SIZE_BYTES).max(1);
        if needed_slots > self.material_capacity {
            let next_cap = needed_slots.next_power_of_two();
            if let Ok(buf) = try_create_buffer(
                &self.device,
                &wgpu::BufferDescriptor {
                    label: Some("live universal materials"),
                    size: (next_cap * UniversalMaterialGpu::SIZE_BYTES) as u64,
                    usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                },
            ) {
                self.material_capacity = next_cap;
                self.material_buffer = buf;
                self.frame_bind_group = make_frame_bg(
                    &self.device,
                    &self.frame_bgl,
                    &self.frame_uniform,
                    &self.lights_buffer,
                    &self.shadow_view,
                    &self.shadow_near_view,
                    &self.shadow_sampler,
                    &self.material_buffer,
                    &self.cloud_gpu.weather_view,
                    &self.cloud_gpu.linear_repeat_sampler,
                );
            }
        }
        let max_bytes = self.material_capacity * UniversalMaterialGpu::SIZE_BYTES;
        let write_len = bytes.len().min(max_bytes);
        self.queue
            .write_buffer(&self.material_buffer, 0, &bytes[..write_len]);
        self.material_table_hash = table_hash;
    }

    /// Uploads a slice of `UniversalMaterialGpu` descriptors when `table_hash` changes.
    pub fn upload_materials(&mut self, descriptors: &[UniversalMaterialGpu], table_hash: u64) {
        if table_hash != 0 && table_hash == self.material_table_hash && self.recorder.is_none() {
            return;
        }
        let mut bytes = Vec::with_capacity(descriptors.len() * UniversalMaterialGpu::SIZE_BYTES);
        for d in descriptors {
            bytes.extend_from_slice(&universal_material_to_exact_le_bytes(d));
        }
        self.upload_material_table(&bytes, table_hash);
    }

    /// Uploads a slice of `UniversalMaterialGpu` descriptors (used by `ARKVKSP2` replay & live bridge).
    #[inline]
    pub fn upload_universal_materials(
        &mut self,
        descriptors: &[UniversalMaterialGpu],
        table_hash: u64,
    ) {
        self.upload_materials(descriptors, table_hash);
    }

    /// Returns the currently uploaded `UniversalMaterialGpu` table hash (`0` if default/cleared).
    #[inline]
    #[must_use]
    pub fn material_table_hash(&self) -> u64 {
        self.material_table_hash
    }

    /// Registers a persistent per-material bind group combining Albedo + Normal + ORM + Emissive
    /// texture views (automatically falling back to neutral 1x1 textures when a channel is absent)
    /// and a uniform `draw_material` descriptor (`[material_slot, feature_flags, 0, 0]`).
    /// Returns `false` cleanly on GPU OutOfMemory instead of panicking.
    pub fn register_material_binding(&mut self, key: u64, binding: LiveMaterialBinding) -> bool {
        let albedo_view = self
            .textures
            .get(&binding.albedo_tex_key)
            .map(|t| &t.view)
            .unwrap_or(&self.fallback_pbr.white_view);
        // E008 guard: NEVER bind an sRGB texture into Normal or ORM slots (gamma decoding corrupts
        // tangent-space normal vectors and linear roughness/metallic/AO channels!).
        let normal_view = self
            .textures
            .get(&binding.normal_tex_key)
            .filter(|t| is_wgpu_format_valid_for_role(TextureChannelRole::Normal, t.wgpu_format))
            .map(|t| &t.view)
            .unwrap_or(&self.fallback_pbr.flat_normal_view);
        let orm_view = self
            .textures
            .get(&binding.orm_tex_key)
            .filter(|t| is_wgpu_format_valid_for_role(TextureChannelRole::Orm, t.wgpu_format))
            .map(|t| &t.view)
            .unwrap_or(&self.fallback_pbr.default_orm_view);
        let emissive_view = self
            .textures
            .get(&binding.emissive_tex_key)
            .map(|t| &t.view)
            .unwrap_or(&self.fallback_pbr.black_emissive_view);

        let draw_mat_words = [binding.material_slot, binding.feature_flags, 0u32, 0u32];
        let Ok(draw_mat_buf) = try_create_buffer_init(
            &self.device,
            &wgpu::util::BufferInitDescriptor {
                label: Some("live draw material ref"),
                contents: bytemuck::cast_slice(&draw_mat_words),
                usage: wgpu::BufferUsages::UNIFORM,
            },
        ) else {
            return false;
        };
        let bind_group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("cached UE pbr material bg"),
            layout: &self.texture_bgl,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(albedo_view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&self.linear_sampler),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::TextureView(normal_view),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: wgpu::BindingResource::TextureView(orm_view),
                },
                wgpu::BindGroupEntry {
                    binding: 4,
                    resource: wgpu::BindingResource::TextureView(emissive_view),
                },
                wgpu::BindGroupEntry {
                    binding: 5,
                    resource: draw_mat_buf.as_entire_binding(),
                },
            ],
        });
        if let Some(rec) = self.recorder.as_mut() {
            rec.material_bindings.insert(key, binding);
        }
        self.material_bgs.insert(
            key,
            CachedMaterialBindGroup {
                _draw_mat_buf: draw_mat_buf,
                bind_group,
            },
        );
        true
    }

    pub fn has_material_binding(&self, key: u64) -> bool {
        self.material_bgs.contains_key(&key)
    }

    pub fn cached_material_binding_count(&self) -> usize {
        self.material_bgs.len()
    }

    #[inline]
    pub(super) fn resolve_texture_bg(&self, key: u64) -> &wgpu::BindGroup {
        if let Some(mbg) = self.material_bgs.get(&key) {
            return &mbg.bind_group;
        }
        self.textures
            .get(&key)
            .map(|t| &t.bind_group)
            .unwrap_or(&self.fallback_texture_bg)
    }

    /// Uploads a per-tile 4-channel semantic landscape weightmap splat texture
    /// (`R = DrySand/Pebbles, G = WetSand, B = Grass/Dirt, A = Rock/Cliff`) once into the
    /// persistent GPU cache for Pass 2 `fs_terrain` `@group(1)` binding.
    pub fn upload_landscape_weightmap(
        &mut self,
        tile_key: u64,
        width: u32,
        height: u32,
        rgba8: &[u8],
    ) -> bool {
        let expected = (width as usize)
            .saturating_mul(height as usize)
            .saturating_mul(4);
        if width == 0 || height == 0 || rgba8.len() < expected {
            return false;
        }
        let size = wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        };
        let Ok(texture) = try_create_texture(
            &self.device,
            &wgpu::TextureDescriptor {
                label: Some("cached landscape weightmap splat"),
                size,
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            },
        ) else {
            return false;
        };
        self.queue.write_texture(
            texture.as_image_copy(),
            &rgba8[..expected],
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(width * 4),
                rows_per_image: Some(height),
            },
            size,
        );
        let view = texture.create_view(&Default::default());
        let uv_scale_bias = self
            .meshes
            .get(&tile_key)
            .or_else(|| self.meshes.get(&(tile_key & !LANDSCAPE_FAR_LOD_KEY_BIT)))
            .map(|m| xy_bounds_to_uv_scale_bias(m.local_xy_bounds))
            .unwrap_or([1.0, 1.0, 0.0, 0.0]);
        let meta = LandscapeWeightmapMeta {
            uv_scale_bias,
            flags: [1.0, width as f32, height as f32, 0.0],
        };
        let Ok(meta_buf) = try_create_buffer_init(
            &self.device,
            &wgpu::util::BufferInitDescriptor {
                label: Some("cached landscape weightmap meta"),
                contents: bytemuck::bytes_of(&meta),
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            },
        ) else {
            return false;
        };
        let bind_group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("cached landscape weightmap bg"),
            layout: &self.landscape_weightmap_bgl,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&self.clamp_sampler),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: meta_buf.as_entire_binding(),
                },
            ],
        });
        if let Some(rec) = self.recorder.as_mut() {
            rec.landscape_weightmaps.insert(
                tile_key,
                SavedLandscapeWeightmap {
                    tile_mesh_key: tile_key,
                    width,
                    height,
                    layer_count: 4,
                    layer_names: vec![
                        "DrySand".into(),
                        "WetSand".into(),
                        "Grass".into(),
                        "CliffRock".into(),
                    ],
                    layer_albedo_keys: Vec::new(),
                    layer_normal_keys: Vec::new(),
                    splat_weights: rgba8[..expected].to_vec(),
                },
            );
        }
        self.landscape_weightmaps.insert(
            tile_key,
            CachedLandscapeWeightmap {
                _texture: texture,
                _view: view,
                meta_buf,
                width,
                height,
                bind_group,
            },
        );
        true
    }

    pub fn has_landscape_weightmap(&self, tile_key: u64) -> bool {
        self.landscape_weightmaps.contains_key(&tile_key)
            || self
                .landscape_weightmaps
                .contains_key(&(tile_key & !LANDSCAPE_FAR_LOD_KEY_BIT))
    }

    pub fn cached_landscape_weightmap_count(&self) -> usize {
        self.landscape_weightmaps.len()
    }

    #[inline]
    pub(super) fn resolve_landscape_weightmap_bg(&self, mesh_key: u64) -> &wgpu::BindGroup {
        self.landscape_weightmaps
            .get(&mesh_key)
            .or_else(|| {
                self.landscape_weightmaps
                    .get(&(mesh_key & !LANDSCAPE_FAR_LOD_KEY_BIT))
            })
            .map(|w| &w.bind_group)
            .unwrap_or(&self.fallback_landscape_weightmap.bind_group)
    }

    /// Evict all cached GPU meshes and textures on world teardown.
    pub fn clear_caches(&mut self) {
        self.generation += 1;
        self.meshes.clear();
        self.skinned_meshes.clear();
        self.textures.clear();
        self.material_bgs.clear();
        self.landscape_weightmaps.clear();
        self.material_table_hash = 0;
        self.queue.write_buffer(
            &self.material_buffer,
            0,
            &UniversalMaterialGpu::default().to_le_bytes(),
        );
        if let Some(rec) = self.recorder.as_mut() {
            rec.meshes.clear();
            rec.skinned_meshes.clear();
            rec.textures.clear();
            rec.universal_materials.clear();
            rec.material_table_hash = 0;
            rec.material_bindings.clear();
            rec.landscape_weightmaps.clear();
        }
    }

    pub fn has_mesh(&self, key: u64) -> bool {
        self.meshes.contains_key(&key)
    }

    pub fn has_skinned_mesh(&self, key: u64) -> bool {
        self.skinned_meshes.contains_key(&key)
    }

    pub fn has_texture(&self, key: u64) -> bool {
        self.textures.contains_key(&key)
    }

    pub fn cached_mesh_count(&self) -> usize {
        self.meshes.len() + self.skinned_meshes.len()
    }

    pub fn cached_texture_count(&self) -> usize {
        self.textures.len()
    }

    /// Upload a static or landscape mesh once into the persistent GPU mesh cache.
    /// Returns `false` cleanly on GPU OutOfMemory or empty/invalid input instead of panicking.
    pub fn upload_mesh(&mut self, key: u64, vertices: &[LiveVertex], indices: &[u32]) -> bool {
        if vertices.is_empty() || indices.is_empty() {
            return false;
        }
        let Ok(vb) = try_create_buffer_init(
            &self.device,
            &wgpu::util::BufferInitDescriptor {
                label: Some("cached UE mesh vb"),
                contents: bytemuck::cast_slice(vertices),
                usage: wgpu::BufferUsages::VERTEX,
            },
        ) else {
            return false;
        };
        let Ok(ib) = try_create_buffer_init(
            &self.device,
            &wgpu::util::BufferInitDescriptor {
                label: Some("cached UE mesh ib"),
                contents: bytemuck::cast_slice(indices),
                usage: wgpu::BufferUsages::INDEX,
            },
        ) else {
            return false;
        };
        if let Some(rec) = self.recorder.as_mut() {
            rec.meshes.insert(
                key,
                SavedMesh {
                    key,
                    vertices: vertices.to_vec(),
                    indices: indices.to_vec(),
                },
            );
        }
        let mut min_x = f32::INFINITY;
        let mut min_y = f32::INFINITY;
        let mut min_z = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        let mut max_y = f32::NEG_INFINITY;
        let mut max_z = f32::NEG_INFINITY;
        for v in vertices {
            min_x = min_x.min(v.pos[0]);
            min_y = min_y.min(v.pos[1]);
            min_z = min_z.min(v.pos[2]);
            max_x = max_x.max(v.pos[0]);
            max_y = max_y.max(v.pos[1]);
            max_z = max_z.max(v.pos[2]);
        }
        let local_xy_bounds = [min_x, min_y, max_x, max_y];
        let local_bounds = [min_x, min_y, min_z, max_x, max_y, max_z];
        if let Some(wm) = self
            .landscape_weightmaps
            .get(&key)
            .or_else(|| self.landscape_weightmaps.get(&(key & !LANDSCAPE_FAR_LOD_KEY_BIT)))
        {
            let meta = LandscapeWeightmapMeta {
                uv_scale_bias: xy_bounds_to_uv_scale_bias(local_xy_bounds),
                flags: [1.0, wm.width as f32, wm.height as f32, 0.0],
            };
            self.queue
                .write_buffer(&wm.meta_buf, 0, bytemuck::bytes_of(&meta));
        }
        self.meshes.insert(
            key,
            CachedGpuMesh {
                vertices: vb,
                indices: ib,
                index_count: indices.len() as u32,
                local_xy_bounds,
                local_bounds,
            },
        );
        true
    }

    /// Upload a GPU-skinned skeletal mesh once into the persistent GPU mesh cache.
    /// Returns `false` cleanly on GPU OutOfMemory or empty/invalid input instead of panicking.
    pub fn upload_skinned_mesh(
        &mut self,
        key: u64,
        vertices: &[LiveSkinnedVertex],
        indices: &[u32],
    ) -> bool {
        if vertices.is_empty() || indices.is_empty() {
            return false;
        }
        let Ok(vb) = try_create_buffer_init(
            &self.device,
            &wgpu::util::BufferInitDescriptor {
                label: Some("cached UE skinned mesh vb"),
                contents: bytemuck::cast_slice(vertices),
                usage: wgpu::BufferUsages::VERTEX,
            },
        ) else {
            return false;
        };
        let Ok(ib) = try_create_buffer_init(
            &self.device,
            &wgpu::util::BufferInitDescriptor {
                label: Some("cached UE skinned mesh ib"),
                contents: bytemuck::cast_slice(indices),
                usage: wgpu::BufferUsages::INDEX,
            },
        ) else {
            return false;
        };
        if let Some(rec) = self.recorder.as_mut() {
            rec.skinned_meshes.insert(
                key,
                SavedSkinnedMesh {
                    key,
                    vertices: vertices.to_vec(),
                    indices: indices.to_vec(),
                },
            );
        }
        let mut sb = [f32::INFINITY, f32::INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY];
        for v in vertices {
            for a in 0..3 {
                sb[a] = sb[a].min(v.pos[a]);
                sb[a + 3] = sb[a + 3].max(v.pos[a]);
            }
        }
        self.skinned_meshes.insert(
            key,
            CachedGpuMesh {
                vertices: vb,
                indices: ib,
                index_count: indices.len() as u32,
                local_xy_bounds: [0.0, 0.0, 1.0, 1.0],
                local_bounds: sb,
            },
        );
        true
    }

    /// Upload a resident UE `UTexture2D` mip once into the persistent GPU texture cache.
    /// Supports hardware sRGB (`Bc1/2/3/7Srgb`) and linear (`Bc1/3/4/5/7Unorm`) block compression
    /// (4-8x VRAM savings for Normal/ORM textures) and returns `false` cleanly on GPU OutOfMemory.
    pub fn upload_texture(&mut self, key: u64, upload: LiveTextureUpload<'_>) -> bool {
        if upload.width == 0 || upload.height == 0 || upload.bytes.is_empty() {
            return false;
        }
        let wgpu_fmt = wgpu_format_for_live_texture(upload.format);
        let (bytes_per_row, rows_per_image) = match upload.format {
            LiveTextureFormat::Bgra8Srgb
            | LiveTextureFormat::Rgba8Srgb
            | LiveTextureFormat::Rgba8Unorm => (upload.width * 4, upload.height),
            LiveTextureFormat::R8Unorm => (upload.width, upload.height),
            LiveTextureFormat::Bc1Srgb
            | LiveTextureFormat::Bc1Unorm
            | LiveTextureFormat::Bc4Unorm => {
                if !self.supports_bc || upload.width % 4 != 0 || upload.height % 4 != 0 {
                    return false;
                }
                ((upload.width / 4) * 8, upload.height / 4)
            }
            LiveTextureFormat::Bc2Srgb
            | LiveTextureFormat::Bc3Srgb
            | LiveTextureFormat::Bc7Srgb
            | LiveTextureFormat::Bc3Unorm
            | LiveTextureFormat::Bc5Unorm
            | LiveTextureFormat::Bc7Unorm => {
                if !self.supports_bc || upload.width % 4 != 0 || upload.height % 4 != 0 {
                    return false;
                }
                ((upload.width / 4) * 16, upload.height / 4)
            }
        };
        let expected = (bytes_per_row as usize).saturating_mul(rows_per_image as usize);
        if upload.bytes.len() < expected {
            return false;
        }
        let size = wgpu::Extent3d {
            width: upload.width,
            height: upload.height,
            depth_or_array_layers: 1,
        };
        let Ok(texture) = try_create_texture(
            &self.device,
            &wgpu::TextureDescriptor {
                label: Some("cached UE texture"),
                size,
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu_fmt,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            },
        ) else {
            return false;
        };
        self.queue.write_texture(
            texture.as_image_copy(),
            &upload.bytes[..expected],
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(bytes_per_row),
                rows_per_image: Some(rows_per_image),
            },
            size,
        );
        let view = texture.create_view(&Default::default());
        let bind_group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("cached UE texture bg"),
            layout: &self.texture_bgl,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&self.linear_sampler),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::TextureView(&self.fallback_pbr.flat_normal_view),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: wgpu::BindingResource::TextureView(&self.fallback_pbr.default_orm_view),
                },
                wgpu::BindGroupEntry {
                    binding: 4,
                    resource: wgpu::BindingResource::TextureView(
                        &self.fallback_pbr.black_emissive_view,
                    ),
                },
                wgpu::BindGroupEntry {
                    binding: 5,
                    resource: self.fallback_pbr.default_draw_mat_buf.as_entire_binding(),
                },
            ],
        });
        if let Some(rec) = self.recorder.as_mut() {
            rec.textures.insert(
                key,
                SavedTexture {
                    key,
                    width: upload.width,
                    height: upload.height,
                    format: upload.format,
                    bytes: upload.bytes[..expected].to_vec(),
                },
            );
        }
        self.textures.insert(
            key,
            CachedGpuTexture {
                _texture: texture,
                view,
                bind_group,
                wgpu_format: wgpu_fmt,
            },
        );
        true
    }

    /// Returns the Vulkan physical device's canonical 64-bit Windows `AdapterLuid`.
    #[inline]
    pub fn adapter_luid(&self) -> AdapterLuid {
        self.adapter_luid
    }

    /// Returns `true` when Win32 external memory + semaphore extensions are enabled on this device.
    #[inline]
    pub fn supports_win32_interop(&self) -> bool {
        self.supports_win32_interop
    }

    /// Returns the active swapchain interop resize epoch (`0` when interop is not configured).
    #[inline]
    pub fn interop_resize_epoch(&self) -> u64 {
        self.swapchain_interop
            .as_ref()
            .map(|s| s.resize_epoch)
            .unwrap_or(0)
    }

    /// Rebuilds resolution-dependent HDR/depth/post render targets without evicting any cached
    /// GPU meshes or textures (used during `IDXGISwapChain3::ResizeBuffers` cutover transitions).
    pub fn resize_render_targets(&mut self, width: u32, height: u32) {
        if width == 0 || height == 0 || (self.extent.width == width && self.extent.height == height)
        {
            return;
        }
        let extent = wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        };
        let make_tex = |label, format, usage| {
            try_create_texture(
                &self.device,
                &wgpu::TextureDescriptor {
                    label: Some(label),
                    size: extent,
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format,
                    usage,
                    view_formats: &[],
                },
            )
        };
        let Ok(hdr_color) = make_tex(
            "live HDR color",
            wgpu::TextureFormat::Rgba16Float,
            wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
        ) else {
            return;
        };
        let hdr_view = hdr_color.create_view(&Default::default());
        let Ok(target) = make_tex(
            "live sRGB target",
            wgpu::TextureFormat::Rgba8UnormSrgb,
            wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        ) else {
            return;
        };
        let Ok(depth_tex) = make_tex(
            "live reversed Z",
            wgpu::TextureFormat::Depth32Float,
            wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        ) else {
            return;
        };
        let depth_view = depth_tex.create_view(&Default::default());
        let Ok(depth_copy_tex) = make_tex(
            "live depth copy for water",
            wgpu::TextureFormat::Depth32Float,
            wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::TEXTURE_BINDING,
        ) else {
            return;
        };
        let depth_copy_view = depth_copy_tex.create_view(&Default::default());
        // Half-res cloud targets at the new size (same 1/2 x 1/2 sizing as backend creation).
        let (half_w, half_h) = half_res_cloud_extent(width, height);
        let half_extent = wgpu::Extent3d {
            width: half_w,
            height: half_h,
            depth_or_array_layers: 1,
        };
        let make_half_tex = |label, format, usage| {
            try_create_texture(
                &self.device,
                &wgpu::TextureDescriptor {
                    label: Some(label),
                    size: half_extent,
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format,
                    usage,
                    view_formats: &[],
                },
            )
        };
        let Ok(cloud_half_tex) = make_half_tex(
            "live volumetric clouds half-res",
            wgpu::TextureFormat::Rgba16Float,
            wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
        ) else {
            return;
        };
        let cloud_half_view = cloud_half_tex.create_view(&Default::default());
        let Ok(cloud_half_depth_tex) = make_half_tex(
            "live volumetric clouds half-res depth",
            wgpu::TextureFormat::Depth32Float,
            wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
        ) else {
            return;
        };
        let cloud_half_depth_view = cloud_half_depth_tex.create_view(&Default::default());
        let pitch = (width * 4).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
        let Ok(readback) = try_create_buffer(
            &self.device,
            &wgpu::BufferDescriptor {
                label: Some("live color and timestamps"),
                size: u64::from(pitch) * u64::from(height) + TIMESTAMP_READBACK_BYTES,
                usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            },
        ) else {
            return;
        };
        self.water_depth_bg = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("water depth bg"),
            layout: &self.water_depth_bgl,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(&depth_copy_view),
            }],
        });
        self.cloud_half_bg = self
            .cloud_gpu
            .create_bind_group(&self.device, &cloud_half_depth_view);
        self.cloud_depth_downsample_bg =
            self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("cloud half-res depth downsample bg"),
                layout: &self.cloud_depth_bgl,
                entries: &[wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&depth_copy_view),
                }],
            });
        self.cloud_upsample_bg = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("cloud half-res upsample bg"),
            layout: &self.cloud_upsample_bgl,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&cloud_half_view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&self.clamp_sampler),
                },
            ],
        });
        self.post_bg = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("live post bg"),
            layout: &self.post_bgl,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&hdr_view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&self.clamp_sampler),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: self.frame_uniform.as_entire_binding(),
                },
            ],
        });
        self._hdr_color = hdr_color;
        self.hdr_view = hdr_view;
        self.depth_tex = depth_tex;
        self.depth_view = depth_view;
        self.depth_copy_tex = depth_copy_tex;
        self._cloud_half_tex = cloud_half_tex;
        self.cloud_half_view = cloud_half_view;
        self._cloud_half_depth_tex = cloud_half_depth_tex;
        self.cloud_half_depth_view = cloud_half_depth_view;
        self.target = target;
        self.readback = readback;
        self.extent = extent;
        self.pitch = pitch;
    }

    /// Imports a D3D12 shared Slate overlay texture, shared backbuffer target(s), and shared
    /// `ID3D12Fence` timeline semaphore directly onto this `LiveBackend`'s Vulkan device.
    ///
    /// Fails closed on LUID mismatch, missing extensions, invalid handles, or import errors.
    /// Tears down any previous epoch's imported Vulkan objects cleanly (`0` leaks).
    pub fn configure_swapchain_interop(
        &mut self,
        cfg: &SwapchainInteropConfig,
    ) -> Result<(), String> {
        self.teardown_swapchain_interop();

        if !self.supports_win32_interop {
            return Err("Vulkan device lacks VK_KHR_external_{memory,semaphore}_win32".into());
        }
        if !cfg.expected_luid.matches_strict(self.adapter_luid) {
            return Err(format!(
                "adapter LUID mismatch: D3D12 {} vs Vulkan {}",
                cfg.expected_luid, self.adapter_luid
            ));
        }
        if cfg.width == 0 || cfg.height == 0 || cfg.backbuffer_handles.is_empty() {
            return Err("invalid swapchain interop dimensions or empty backbuffers".into());
        }

        self.resize_render_targets(cfg.width, cfg.height);

        let target_wgpu_format = interop_format_to_wgpu(cfg.backbuffer_format);
        let slate_wgpu_format = interop_format_to_wgpu(cfg.slate_format);

        let hal_wrap_tex = |raw_image: vk::Image,
                            label: &'static str,
                            wgpu_fmt: wgpu::TextureFormat,
                            hal_usage: wgpu::TextureUses,
                            wgpu_usage: wgpu::TextureUsages,
                            initial_state: wgpu::TextureUses|
         -> Result<wgpu::Texture, String> {
            let size = wgpu::Extent3d {
                width: cfg.width,
                height: cfg.height,
                depth_or_array_layers: 1,
            };
            let hal_desc = wgpu::hal::TextureDescriptor {
                label: Some(label),
                size,
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu_fmt,
                usage: hal_usage,
                memory_flags: wgpu::hal::MemoryFlags::empty(),
                view_formats: Vec::new(),
            };
            let hal_tex = unsafe {
                let hal_dev = self
                    .device
                    .as_hal::<wgpu::hal::api::Vulkan>()
                    .ok_or_else(|| "Vulkan HAL device unavailable".to_owned())?;
                // Drop callback is a no-op because `SwapchainInteropTargets` owns & destroys
                // the `VkImportedImage` explicitly AFTER `vkDeviceWaitIdle` in `teardown_swapchain_interop`.
                hal_dev.texture_from_raw(
                    raw_image,
                    &hal_desc,
                    Some(Box::new(|| {})),
                    wgpu::hal::vulkan::TextureMemory::External,
                )
            };
            let wgpu_desc = wgpu::TextureDescriptor {
                label: Some(label),
                size,
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu_fmt,
                usage: wgpu_usage,
                view_formats: &[],
            };
            Ok(unsafe {
                self.device
                    .create_texture_from_hal::<wgpu::hal::api::Vulkan>(
                        hal_tex,
                        &wgpu_desc,
                        initial_state,
                    )
            })
        };

        let (mut slate_imported, raw_bbs, mut timeline_sem) = unsafe {
            let hal_dev = self
                .device
                .as_hal::<wgpu::hal::api::Vulkan>()
                .ok_or_else(|| "Vulkan HAL device unavailable".to_owned())?;
            let raw_inst = hal_dev.shared_instance().raw_instance();
            let raw_pd = hal_dev.raw_physical_device();
            let raw_dev = hal_dev.raw_device();

            let slate_meta = VkImportedImageMeta {
                width: cfg.width,
                height: cfg.height,
                format: cfg.slate_format,
                handle_kind: SharedHandleKind::D3d12Resource,
                resize_epoch: cfg.resize_epoch,
                slot_index: 0,
            };
            let slate_img = import_win32_image_on_device(
                raw_inst,
                raw_pd,
                raw_dev,
                cfg.slate_handle as vk::HANDLE,
                slate_meta,
            )
            .map_err(|e| format!("import Slate shared handle failed: {e}"))?;

            let mut bbs = Vec::with_capacity(cfg.backbuffer_handles.len());
            for (slot, &h) in cfg.backbuffer_handles.iter().enumerate() {
                let bb_meta = VkImportedImageMeta {
                    width: cfg.width,
                    height: cfg.height,
                    format: cfg.backbuffer_format,
                    handle_kind: SharedHandleKind::D3d12Resource,
                    resize_epoch: cfg.resize_epoch,
                    slot_index: slot as u32,
                };
                match import_win32_image_on_device(
                    raw_inst,
                    raw_pd,
                    raw_dev,
                    h as vk::HANDLE,
                    bb_meta,
                ) {
                    Ok(img) => bbs.push(img),
                    Err(e) => {
                        let mut s = slate_img;
                        destroy_imported_image_on_device(raw_dev, &mut s);
                        for mut b in bbs {
                            destroy_imported_image_on_device(raw_dev, &mut b);
                        }
                        return Err(format!("import backbuffer[{slot}] shared handle failed: {e}"));
                    }
                }
            }

            let sem = match import_d3d12_fence_on_device(
                raw_inst,
                raw_dev,
                cfg.timeline_fence_handle as vk::HANDLE,
                true,
                cfg.timeline_initial_value,
            ) {
                Ok(sem) => sem,
                Err(e) => {
                    let mut s = slate_img;
                    destroy_imported_image_on_device(raw_dev, &mut s);
                    for mut b in bbs {
                        destroy_imported_image_on_device(raw_dev, &mut b);
                    }
                    return Err(format!("import D3D12 timeline fence failed: {e}"));
                }
            };
            (slate_img, bbs, sem)
        };

        let wrap_res: Result<
            (
                wgpu::Texture,
                wgpu::TextureView,
                Vec<(wgpu::Texture, wgpu::TextureView)>,
                wgpu::RenderPipeline,
                wgpu::BindGroup,
                [wgpu::Buffer; 2],
            ),
            String,
        > = (|| {
            let slate_wgpu = hal_wrap_tex(
                slate_imported.image,
                "interop D3D12 Slate overlay",
                slate_wgpu_format,
                wgpu::TextureUses::RESOURCE | wgpu::TextureUses::COPY_SRC,
                wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_SRC,
                wgpu::TextureUses::RESOURCE,
            )?;
            let slate_view = slate_wgpu.create_view(&Default::default());

            let mut bb_views = Vec::with_capacity(raw_bbs.len());
            for bb_img in &raw_bbs {
                let bb_wgpu = hal_wrap_tex(
                    bb_img.image,
                    "interop D3D12 swapchain target",
                    target_wgpu_format,
                    wgpu::TextureUses::COLOR_TARGET
                        | wgpu::TextureUses::COPY_SRC
                        | wgpu::TextureUses::COPY_DST,
                    wgpu::TextureUsages::RENDER_ATTACHMENT
                        | wgpu::TextureUsages::COPY_SRC
                        | wgpu::TextureUsages::COPY_DST,
                    wgpu::TextureUses::UNINITIALIZED,
                )?;
                let view = bb_wgpu.create_view(&Default::default());
                bb_views.push((bb_wgpu, view));
            }

            let post_composite_pipeline = build_post_composite_pipeline(
                &self.device,
                &self.pipeline_layouts.post_composite,
                &self.wgsl_source,
                target_wgpu_format,
            )?;
            let post_composite_bg = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("live post+slate composite bg"),
                layout: &self.post_composite_bgl,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(&self.hdr_view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::Sampler(&self.clamp_sampler),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: self.frame_uniform.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 3,
                        resource: wgpu::BindingResource::TextureView(&slate_view),
                    },
                ],
            });
            let make_ts_buf = || {
                self.device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("interop gpu timestamp readback"),
                    size: TIMESTAMP_READBACK_BYTES,
                    usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                })
            };
            Ok((
                slate_wgpu,
                slate_view,
                bb_views,
                post_composite_pipeline,
                post_composite_bg,
                [make_ts_buf(), make_ts_buf()],
            ))
        })();

        match wrap_res {
            Ok((
                slate_wgpu,
                slate_view,
                bb_views,
                post_composite_pipeline,
                post_composite_bg,
                ts_readback,
            )) => {
                let backbuffers = raw_bbs
                    .into_iter()
                    .zip(bb_views)
                    .map(|(imported, (wgpu_texture, view))| ImportedSwapchainTarget {
                        imported,
                        _wgpu_texture: wgpu_texture,
                        view,
                    })
                    .collect();
                self.swapchain_interop = Some(SwapchainInteropTargets {
                    resize_epoch: cfg.resize_epoch,
                    target_format: cfg.backbuffer_format,
                    target_wgpu_format,
                    slate_imported,
                    _slate_wgpu: slate_wgpu,
                    _slate_view: slate_view,
                    backbuffers,
                    timeline_sem,
                    post_composite_pipeline,
                    post_composite_bg,
                    ts_readback,
                    ts_mapped: [false, false],
                    ts_ready: [
                        Arc::new(AtomicBool::new(false)),
                        Arc::new(AtomicBool::new(false)),
                    ],
                    last_gpu_ms: 0.0,
                    last_pass_gpu_ms: [0.0; 6],
                });
                Ok(())
            }
            Err(e) => {
                // Clean up raw Vulkan handles if wrapping failed partway.
                unsafe {
                    if let Some(hal_dev) = self.device.as_hal::<wgpu::hal::api::Vulkan>() {
                        let raw_dev = hal_dev.raw_device();
                        let _ = raw_dev.device_wait_idle();
                        destroy_imported_image_on_device(raw_dev, &mut slate_imported);
                        for mut b in raw_bbs {
                            destroy_imported_image_on_device(raw_dev, &mut b);
                        }
                        destroy_imported_semaphore_on_device(raw_dev, &mut timeline_sem);
                    }
                }
                Err(e)
            }
        }
    }

    /// Drains the Vulkan device and destroys every imported Win32 image/semaphore cleanly (`0` leaks).
    pub fn teardown_swapchain_interop(&mut self) {
        let Some(mut interop) = self.swapchain_interop.take() else {
            return;
        };
        let _ = self.device.poll(wgpu::PollType::Wait {
            submission_index: None,
            timeout: None,
        });
        // Extract raw Vulkan handles, drop all wgpu wrappers first, then wait idle & free Vk objects.
        let mut slate_imported = interop.slate_imported;
        let mut timeline_sem = interop.timeline_sem;
        let mut bb_imgs: Vec<VkImportedImage> = interop
            .backbuffers
            .drain(..)
            .map(|b| b.imported)
            .collect();
        drop(interop.post_composite_bg);
        drop(interop.post_composite_pipeline);
        drop(interop._slate_view);
        drop(interop._slate_wgpu);
        drop(interop.ts_readback);

        unsafe {
            if let Some(hal_dev) = self.device.as_hal::<wgpu::hal::api::Vulkan>() {
                let raw_dev = hal_dev.raw_device();
                let _ = raw_dev.device_wait_idle();
                destroy_imported_image_on_device(raw_dev, &mut slate_imported);
                for img in &mut bb_imgs {
                    destroy_imported_image_on_device(raw_dev, img);
                }
                destroy_imported_semaphore_on_device(raw_dev, &mut timeline_sem);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn e008_fallback_and_channel_texture_formats_enforce_srgb_vs_linear_contract() {
        // 1. Every persistent 1x1 fallback texture must satisfy its role's color-space contract.
        for (role, fmt) in fallback_pbr_texture_formats() {
            assert!(
                is_wgpu_format_valid_for_role(role, fmt),
                "E008 violation: fallback texture role {role:?} has mismatched format {fmt:?}"
            );
        }

        // 2. Albedo & Emissive accept ONLY sRGB formats and reject linear formats.
        for srgb_fmt in [
            LiveTextureFormat::Rgba8Srgb,
            LiveTextureFormat::Bgra8Srgb,
            LiveTextureFormat::Bc1Srgb,
            LiveTextureFormat::Bc2Srgb,
            LiveTextureFormat::Bc3Srgb,
            LiveTextureFormat::Bc7Srgb,
        ] {
            let wf = wgpu_format_for_live_texture(srgb_fmt);
            assert!(is_wgpu_format_valid_for_role(TextureChannelRole::Albedo, wf));
            assert!(is_wgpu_format_valid_for_role(TextureChannelRole::Emissive, wf));
            assert!(
                !is_wgpu_format_valid_for_role(TextureChannelRole::Normal, wf),
                "Normal map must NEVER accept sRGB format {wf:?}"
            );
            assert!(
                !is_wgpu_format_valid_for_role(TextureChannelRole::Orm, wf),
                "ORM map must NEVER accept sRGB format {wf:?}"
            );
            assert!(
                !is_wgpu_format_valid_for_role(TextureChannelRole::LandscapeWeightmap, wf),
                "Landscape weightmap must NEVER accept sRGB format {wf:?}"
            );
        }

        // 3. Normal, ORM, LandscapeWeightmap, and Cloud LUTs accept ONLY linear formats
        // (including hardware linear BC1/BC3/BC4/BC5/BC7 for 4-8x VRAM savings!).
        for lin_fmt in [
            LiveTextureFormat::Rgba8Unorm,
            LiveTextureFormat::R8Unorm,
            LiveTextureFormat::Bc1Unorm,
            LiveTextureFormat::Bc3Unorm,
            LiveTextureFormat::Bc4Unorm,
            LiveTextureFormat::Bc5Unorm,
            LiveTextureFormat::Bc7Unorm,
        ] {
            let wf = wgpu_format_for_live_texture(lin_fmt);
            assert!(is_wgpu_format_valid_for_role(TextureChannelRole::Normal, wf));
            assert!(is_wgpu_format_valid_for_role(TextureChannelRole::Orm, wf));
            assert!(is_wgpu_format_valid_for_role(
                TextureChannelRole::LandscapeWeightmap,
                wf
            ));
            assert!(is_wgpu_format_valid_for_role(
                TextureChannelRole::CloudVolume3D,
                wf
            ));
            assert!(is_wgpu_format_valid_for_role(
                TextureChannelRole::CloudWeather2D,
                wf
            ));
            assert!(is_wgpu_format_valid_for_role(
                TextureChannelRole::CloudBlueNoise2D,
                wf
            ));
            assert!(!is_wgpu_format_valid_for_role(
                TextureChannelRole::Albedo,
                wf
            ));
            assert!(!is_wgpu_format_valid_for_role(
                TextureChannelRole::Emissive,
                wf
            ));
        }
    }

    #[test]
    fn linear_bc_textures_upload_and_oom_error_scopes_fail_closed_without_panicking() {
        let Ok(mut backend) = LiveBackend::new(64, 64) else {
            return; // Skip if no Vulkan adapter available.
        };

        // 1. Hardware linear BC1/BC3/BC4/BC5/BC7 upload cleanly with 4-8x smaller payloads than RGBA8.
        let bc8_bytes = [0u8; 8 * 4]; // 8x8 -> 2x2 blocks * 8 B = 32 B (vs 256 B RGBA8 = 8x smaller)
        let bc16_bytes = [0u8; 16 * 4]; // 8x8 -> 2x2 blocks * 16 B = 64 B (vs 256 B RGBA8 = 4x smaller)
        if backend.supports_bc {
            for (key, fmt, bytes) in [
                (501u64, LiveTextureFormat::Bc1Unorm, &bc8_bytes[..]),
                (502, LiveTextureFormat::Bc3Unorm, &bc16_bytes[..]),
                (503, LiveTextureFormat::Bc4Unorm, &bc8_bytes[..]),
                (504, LiveTextureFormat::Bc5Unorm, &bc16_bytes[..]),
                (505, LiveTextureFormat::Bc7Unorm, &bc16_bytes[..]),
            ] {
                assert!(
                    backend.upload_texture(
                        key,
                        LiveTextureUpload {
                            width: 8,
                            height: 8,
                            format: fmt,
                            bytes,
                        },
                    ),
                    "linear hardware BC format {fmt:?} must upload cleanly on Vulkan"
                );
                assert!(backend.has_texture(key));
            }
            // Bind BC5 normal + BC7 ORM into a material bind group without panicking.
            assert!(backend.register_material_binding(
                777,
                LiveMaterialBinding {
                    material_slot: 0,
                    feature_flags: 0,
                    albedo_tex_key: 0,
                    normal_tex_key: 504,
                    orm_tex_key: 505,
                    emissive_tex_key: 0,
                },
            ));
            assert!(backend.has_material_binding(777));
        }

        // 2. Error-scoped allocation rejects impossible GPU texture dimensions cleanly without panicking!
        let bad_tex = try_create_texture(
            &backend.device,
            &wgpu::TextureDescriptor {
                label: Some("impossible oversized texture"),
                size: wgpu::Extent3d {
                    width: 65_536,
                    height: 65_536,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            },
        );
        assert!(
            bad_tex.is_err(),
            "oversized GPU texture allocation must return Err via error scope instead of panicking"
        );
        assert!(
            !backend.upload_mesh(999, &[], &[]),
            "empty mesh upload must return false"
        );
    }
}

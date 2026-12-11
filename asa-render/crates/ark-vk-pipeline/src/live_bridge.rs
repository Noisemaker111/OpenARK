//! Versioned `'ARKV'` C-ABI live execution bridge (`live_bridge`).
//!
//! Exposes `#[no_mangle] pub extern "C"` entry points so `asa-client-prof` can load
//! `ark_vk_pipeline.dll` (`LoadLibrary` / `GetProcAddress`) and drive pass-by-pass real-shader
//! Vulkan 1.3 execution through [`PassCutoverRouter`] and [`PassExecutor`] safely:
//! - FourCC magic (`'ARKV'`) + `PIPELINE_ABI_VERSION` handshake on every descriptor
//! - Compile-time `size_of` and `offset_of!` ABI layout assertions
//! - `std::panic::catch_unwind` FFI panic boundary on every entry point
//! - Poisoned-mutex recovery (`lock_recover`) so a transient panic never wedges subsequent frames
//! - Fail-closed routing to native D3D12 whenever a PSO is unknown, unsupported, invalid, or
//!   missing a verified `E010` pixel-exact receipt

use std::collections::{HashMap, HashSet};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};

use ark_dxil_vk::dxil_container::sha256_hex;
use ark_dxil_vk::translator::{
    translate_dxil, ResourceKind, TranslateOptions, TranslatedShader, VulkanDescriptorKind,
};
use ash::vk;
use ash::vk::Handle as _;

use crate::device::{
    DeviceError, GpuBuffer, GpuImage, SamplerSpec, TextureUploadSpec, VkDeviceContext,
};
use crate::executor::{
    ComputePassDesc, DrawCommand, GraphicsPassDesc, IndexBufferBinding, PassExecutor,
    ResourceBinding,
};
use crate::manifest::{parse_rts0_blob, ManifestPsoKind, SampleDescManifest};
use crate::pass_router::{
    combine_stage_hashes, E010ReceiptRecord, NativeFallbackReason, PassCutoverRouter,
    PassEligibility, PassExecutionReceipt, PassRouteDecision, RegisteredPsoEntry,
};
use crate::pso_map::{
    default_compute_pso, default_graphics_pso, TranslatedComputePso, TranslatedGraphicsPso,
};

pub use crate::abi::{
    ArkVkBoundResourceC, ArkVkPassReceiptC, ArkVkPassSubmitC, ArkVkPipelineConfigC,
    ArkVkPsoRegistrationC, ARK_VK_ERR_ABI_MISMATCH, ARK_VK_ERR_BUFFER_TOO_SMALL,
    ARK_VK_ERR_EXECUTION, ARK_VK_ERR_GPU_INIT, ARK_VK_ERR_INVALID_ARG, ARK_VK_ERR_NO_RECEIPT,
    ARK_VK_ERR_NULL_PTR, ARK_VK_ERR_PANIC, ARK_VK_ERR_PSO_MAP, ARK_VK_ERR_SHADER_TRANSLATE,
    ARK_VK_ERR_SPIRV_INVALID, ARK_VK_ERR_UNBOUND_RESOURCE, ARK_VK_MAX_PUSH_CONST_LEN, ARK_VK_OK,
    ARK_VK_PSO_KIND_COMPUTE, ARK_VK_PSO_KIND_GRAPHICS, ARK_VK_PSO_KIND_MESH,
    ARK_VK_RESOURCE_KIND_DEPTH_TARGET, ARK_VK_RESOURCE_KIND_INDEX_BUFFER,
    ARK_VK_RESOURCE_KIND_RENDER_TARGET, ARK_VK_RESOURCE_KIND_SAMPLED_IMAGE,
    ARK_VK_RESOURCE_KIND_SAMPLER, ARK_VK_RESOURCE_KIND_STORAGE_BUFFER,
    ARK_VK_RESOURCE_KIND_STORAGE_IMAGE, ARK_VK_RESOURCE_KIND_UNIFORM_BUFFER,
    ARK_VK_RESOURCE_KIND_VERTEX_BUFFER, PIPELINE_ABI_MAGIC, PIPELINE_ABI_VERSION,
};

const MAX_STR_LEN: usize = 4096;
const MAX_DXIL_LEN: usize = 32 * 1024 * 1024;
const MAX_PUSH_CONST_LEN: usize = ARK_VK_MAX_PUSH_CONST_LEN;
const MAX_BOUND_RESOURCES: usize = 1024;
const SCRATCH_CBV_BYTES: usize = 65_536;
const SCRATCH_SSBO_BYTES: usize = 65_536;
const SCRATCH_VERTEX_BYTES: usize = 65_536;
const MAX_DIRECT_DESCRIPTOR_ARRAY: u32 = 64;
const MAX_SHADOW_EXTENT: u32 = 256;
const MAX_SHADOW_DISPATCH_XY: u32 = 8;
const MAX_SHADOW_DISPATCH_Z: u32 = 4;
const MAX_SHADOW_INSTANCES: u32 = 4;

enum CompiledBridgePso {
    Graphics {
        pso: TranslatedGraphicsPso,
        vs: TranslatedShader,
        ps: Option<TranslatedShader>,
    },
    Compute {
        pso: TranslatedComputePso,
        cs: TranslatedShader,
    },
}

/// Raw captured D3D12 PSO payload retained for O(1) `NativeOnly` registration and compiled lazily
/// only if promoted to `ShadowVerify` or `PixelExactCutover`.
#[derive(Clone)]
struct LazyBridgePso {
    pso_hash: String,
    kind: ManifestPsoKind,
    rt_dxgi_formats: Vec<u32>,
    dsv_dxgi_format: Option<u32>,
    sample_count: u32,
    dxil_sha256: String,
    vs_or_cs_dxil: Vec<u8>,
    ps_dxil: Vec<u8>,
    root_sig_rts0: Vec<u8>,
}

fn compute_raw_dxil_sha256(kind: ManifestPsoKind, vs_or_cs: &[u8], ps_bytes: &[u8]) -> String {
    let primary = if vs_or_cs.is_empty() {
        String::new()
    } else {
        sha256_hex(vs_or_cs)
    };
    if kind == ManifestPsoKind::Graphics && !primary.is_empty() && !ps_bytes.is_empty() {
        let ps_sha = sha256_hex(ps_bytes);
        combine_stage_hashes(&[("VS", &primary), ("PS", &ps_sha)])
    } else {
        primary
    }
}

struct BridgeScratchResources {
    cbv_buf: GpuBuffer,
    ssbo_buf: GpuBuffer,
    vertex_buf: GpuBuffer,
    index_buf: GpuBuffer,
    tex_2d: GpuImage,
    tex_2d_array: GpuImage,
    tex_3d: GpuImage,
    storage_img_2d: GpuImage,
    storage_img_2d_array: GpuImage,
    storage_img_3d: GpuImage,
    sampler: vk::Sampler,
}

impl BridgeScratchResources {
    fn upload_rgba32f(
        ctx: &VkDeviceContext,
        image_type: vk::ImageType,
        view_type: vk::ImageViewType,
        extent: vk::Extent3D,
        array_layers: u32,
        usage: vk::ImageUsageFlags,
        final_layout: vk::ImageLayout,
        pixels: &[[f32; 4]],
    ) -> Result<GpuImage, DeviceError> {
        ctx.create_texture_with_mips(&TextureUploadSpec {
            image_type,
            view_type,
            format: vk::Format::R32G32B32A32_SFLOAT,
            extent,
            array_layers,
            usage,
            final_layout,
            mips: vec![bytemuck::cast_slice(pixels)],
        })
    }

    fn new(ctx: &VkDeviceContext) -> Result<Self, DeviceError> {
        // Zero-initialize CBV & SSBO scratch buffers so integer indices and loop counts in real
        // UE 5.8.3 shaders read as 0 (strictly in-bounds, zero runaway TDR loops).
        let cbv_buf = ctx.create_host_buffer(
            SCRATCH_CBV_BYTES as u64,
            vk::BufferUsageFlags::UNIFORM_BUFFER | vk::BufferUsageFlags::STORAGE_BUFFER,
        )?;
        ctx.write_buffer_bytes(&cbv_buf, &vec![0u8; SCRATCH_CBV_BYTES])?;
        let ssbo_buf = ctx.create_host_buffer(
            SCRATCH_SSBO_BYTES as u64,
            vk::BufferUsageFlags::STORAGE_BUFFER,
        )?;
        ctx.write_buffer_bytes(&ssbo_buf, &vec![0u8; SCRATCH_SSBO_BYTES])?;

        #[repr(C)]
        #[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
        struct DefaultVert {
            pos: [f32; 4],
            uv: [f32; 2],
            color: [f32; 4],
        }
        let verts = [
            DefaultVert { pos: [-1.0, -1.0, 0.25, 1.0], uv: [0.0, 0.0], color: [1.0; 4] },
            DefaultVert { pos: [ 1.0, -1.0, 0.25, 1.0], uv: [1.0, 0.0], color: [1.0; 4] },
            DefaultVert { pos: [ 1.0,  1.0, 0.25, 1.0], uv: [1.0, 1.0], color: [1.0; 4] },
            DefaultVert { pos: [-1.0,  1.0, 0.25, 1.0], uv: [0.0, 1.0], color: [1.0; 4] },
        ];
        let mut vb_bytes = vec![0u8; SCRATCH_VERTEX_BYTES];
        let vert_raw = bytemuck::cast_slice(&verts);
        vb_bytes[..vert_raw.len()].copy_from_slice(vert_raw);
        let vertex_buf = ctx.create_host_buffer(
            SCRATCH_VERTEX_BYTES as u64,
            vk::BufferUsageFlags::VERTEX_BUFFER,
        )?;
        ctx.write_buffer_bytes(&vertex_buf, &vb_bytes)?;
        let indices: [u16; 6] = [0, 1, 2, 0, 2, 3];
        let index_buf = ctx.create_host_buffer(
            std::mem::size_of_val(&indices) as u64,
            vk::BufferUsageFlags::INDEX_BUFFER,
        )?;
        ctx.write_buffer(&index_buf, &indices)?;

        let px4 = [[0.5f32, 0.5, 0.5, 1.0]; 4];
        let px8 = [[0.5f32, 0.5, 0.5, 1.0]; 8];
        let ext2 = vk::Extent3D { width: 2, height: 2, depth: 1 };
        let ext3d = vk::Extent3D { width: 2, height: 2, depth: 2 };
        let tex_2d = Self::upload_rgba32f(
            ctx, vk::ImageType::TYPE_2D, vk::ImageViewType::TYPE_2D, ext2, 1,
            vk::ImageUsageFlags::SAMPLED, vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL, &px4,
        )?;
        let tex_2d_array = Self::upload_rgba32f(
            ctx, vk::ImageType::TYPE_2D, vk::ImageViewType::TYPE_2D_ARRAY, ext2, 2,
            vk::ImageUsageFlags::SAMPLED, vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL, &px8,
        )?;
        let tex_3d = Self::upload_rgba32f(
            ctx, vk::ImageType::TYPE_3D, vk::ImageViewType::TYPE_3D, ext3d, 1,
            vk::ImageUsageFlags::SAMPLED, vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL, &px8,
        )?;
        let storage_img_2d = Self::upload_rgba32f(
            ctx, vk::ImageType::TYPE_2D, vk::ImageViewType::TYPE_2D, ext2, 1,
            vk::ImageUsageFlags::STORAGE | vk::ImageUsageFlags::SAMPLED,
            vk::ImageLayout::GENERAL, &px4,
        )?;
        let storage_img_2d_array = Self::upload_rgba32f(
            ctx, vk::ImageType::TYPE_2D, vk::ImageViewType::TYPE_2D_ARRAY, ext2, 2,
            vk::ImageUsageFlags::STORAGE | vk::ImageUsageFlags::SAMPLED,
            vk::ImageLayout::GENERAL, &px8,
        )?;
        let storage_img_3d = Self::upload_rgba32f(
            ctx, vk::ImageType::TYPE_3D, vk::ImageViewType::TYPE_3D, ext3d, 1,
            vk::ImageUsageFlags::STORAGE | vk::ImageUsageFlags::SAMPLED,
            vk::ImageLayout::GENERAL, &px8,
        )?;
        let sampler = ctx.create_sampler(&SamplerSpec::nearest_clamp())?;
        Ok(Self {
            cbv_buf, ssbo_buf, vertex_buf, index_buf,
            tex_2d, tex_2d_array, tex_3d,
            storage_img_2d, storage_img_2d_array, storage_img_3d,
            sampler,
        })
    }

    fn bindings_for_shaders(&self, shaders: &[&TranslatedShader]) -> Result<Vec<ResourceBinding>, String> {
        let mut out = Vec::new();
        let mut seen: HashSet<(u32, u32, u32)> = HashSet::new();
        for shader in shaders {
            for b in &shader.bindings {
                if b.vk_descriptor == VulkanDescriptorKind::PushConstants {
                    continue;
                }
                if b.is_bindless_heap || b.range_size == u32::MAX {
                    if !seen.insert((b.vk_set, 0, 0)) {
                        continue;
                    }
                    match b.vk_descriptor {
                        VulkanDescriptorKind::SampledImage => {
                            out.push(ResourceBinding::bindless_sampled_image(b.vk_set, 0, &self.tex_2d));
                        }
                        VulkanDescriptorKind::StorageBuffer => {
                            out.push(ResourceBinding::bindless_storage_buffer(b.vk_set, 0, &self.ssbo_buf));
                        }
                        VulkanDescriptorKind::StorageImage => {
                            out.push(ResourceBinding::StorageImage {
                                set: b.vk_set, binding: 0, array_element: 0,
                                view: self.storage_img_2d.view, layout: vk::ImageLayout::GENERAL,
                            });
                        }
                        VulkanDescriptorKind::UniformBuffer => {
                            out.push(ResourceBinding::UniformBuffer {
                                set: b.vk_set, binding: 0, array_element: 0,
                                buffer: self.cbv_buf.buffer, offset: 0, range: self.cbv_buf.size,
                            });
                        }
                        VulkanDescriptorKind::Sampler => {
                            out.push(ResourceBinding::bindless_sampler(b.vk_set, 0, self.sampler));
                        }
                        other => {
                            return Err(format!("unsupported bindless descriptor kind {other:?}"));
                        }
                    }
                    continue;
                }
                let array_len = b.range_size.max(1);
                if array_len > MAX_DIRECT_DESCRIPTOR_ARRAY {
                    return Err(format!(
                        "oversized direct descriptor array len={array_len} at set={} binding={}",
                        b.vk_set, b.vk_binding
                    ));
                }
                for elem in 0..array_len {
                    if !seen.insert((b.vk_set, b.vk_binding, elem)) {
                        continue;
                    }
                    match b.vk_descriptor {
                        VulkanDescriptorKind::UniformBuffer => out.push(ResourceBinding::UniformBuffer {
                            set: b.vk_set, binding: b.vk_binding, array_element: elem,
                            buffer: self.cbv_buf.buffer, offset: 0, range: self.cbv_buf.size,
                        }),
                        VulkanDescriptorKind::StorageBuffer => out.push(ResourceBinding::StorageBuffer {
                            set: b.vk_set, binding: b.vk_binding, array_element: elem,
                            buffer: self.ssbo_buf.buffer, offset: 0, range: self.ssbo_buf.size,
                        }),
                        VulkanDescriptorKind::SampledImage => {
                            let img = match b.kind {
                                ResourceKind::Texture2D => &self.tex_2d,
                                ResourceKind::Texture2DArray => &self.tex_2d_array,
                                ResourceKind::Texture3D => &self.tex_3d,
                                other => {
                                    return Err(format!(
                                        "unsupported sampled image resource kind {other:?} at set={} binding={}",
                                        b.vk_set, b.vk_binding
                                    ));
                                }
                            };
                            out.push(ResourceBinding::SampledImage {
                                set: b.vk_set, binding: b.vk_binding, array_element: elem,
                                view: img.view, layout: vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                            });
                        }
                        VulkanDescriptorKind::StorageImage => {
                            let img = match b.kind {
                                ResourceKind::Texture2D => &self.storage_img_2d,
                                ResourceKind::Texture2DArray => &self.storage_img_2d_array,
                                ResourceKind::Texture3D => &self.storage_img_3d,
                                other => {
                                    return Err(format!(
                                        "unsupported storage image resource kind {other:?} at set={} binding={}",
                                        b.vk_set, b.vk_binding
                                    ));
                                }
                            };
                            out.push(ResourceBinding::StorageImage {
                                set: b.vk_set, binding: b.vk_binding, array_element: elem,
                                view: img.view, layout: vk::ImageLayout::GENERAL,
                            });
                        }
                        VulkanDescriptorKind::Sampler => out.push(ResourceBinding::Sampler {
                            set: b.vk_set, binding: b.vk_binding, array_element: elem,
                            sampler: self.sampler,
                        }),
                        other => {
                            return Err(format!(
                                "unsupported descriptor kind {other:?} at set={} binding={}",
                                b.vk_set, b.vk_binding
                            ));
                        }
                    }
                }
            }
        }
        Ok(out)
    }

    fn destroy(self, ctx: &VkDeviceContext) {
        unsafe { ctx.device.destroy_sampler(self.sampler, None) };
        ctx.destroy_image(self.tex_2d);
        ctx.destroy_image(self.tex_2d_array);
        ctx.destroy_image(self.tex_3d);
        ctx.destroy_image(self.storage_img_2d);
        ctx.destroy_image(self.storage_img_2d_array);
        ctx.destroy_image(self.storage_img_3d);
        ctx.destroy_buffer(self.cbv_buf);
        ctx.destroy_buffer(self.ssbo_buf);
        ctx.destroy_buffer(self.vertex_buf);
        ctx.destroy_buffer(self.index_buf);
    }
}

struct LivePipelineState {
    validate_spirv: bool,
    /// `true` strictly when the active `VkDeviceContext` is a CPU software device (Lavapipe).
    is_cpu_device: bool,
    /// Explicit CPU-only scratch opt-in; ALWAYS `false` on hardware GPUs.
    allow_cpu_scratch: bool,
    /// Exact count of Vulkan pass submissions dispatched to `PassExecutor` (`vkQueueSubmit`).
    vk_submit_count: u64,
    router: PassCutoverRouter,
    lazy_psos: HashMap<String, LazyBridgePso>,
    compiled_psos: HashMap<String, CompiledBridgePso>,
    scratch: Option<BridgeScratchResources>,
    executor: Option<PassExecutor>,
    ctx: Option<Arc<VkDeviceContext>>,
}

fn expected_resource_kind(vk_desc: VulkanDescriptorKind) -> Option<u32> {
    match vk_desc {
        VulkanDescriptorKind::UniformBuffer => Some(ARK_VK_RESOURCE_KIND_UNIFORM_BUFFER),
        VulkanDescriptorKind::StorageBuffer => Some(ARK_VK_RESOURCE_KIND_STORAGE_BUFFER),
        VulkanDescriptorKind::SampledImage => Some(ARK_VK_RESOURCE_KIND_SAMPLED_IMAGE),
        VulkanDescriptorKind::StorageImage => Some(ARK_VK_RESOURCE_KIND_STORAGE_IMAGE),
        VulkanDescriptorKind::Sampler => Some(ARK_VK_RESOURCE_KIND_SAMPLER),
        _ => None,
    }
}

fn convert_bound_resource(r: &ArkVkBoundResourceC) -> Result<ResourceBinding, String> {
    if r.vk_handle == 0 {
        return Err(format!(
            "unbound zero VkHandle at set={} binding={} elem={} kind={}",
            r.set, r.binding, r.array_element, r.kind
        ));
    }
    match r.kind {
        ARK_VK_RESOURCE_KIND_UNIFORM_BUFFER => {
            if r.range_bytes == 0 {
                return Err(format!(
                    "zero-range uniform buffer at set={} binding={} elem={}",
                    r.set, r.binding, r.array_element
                ));
            }
            Ok(ResourceBinding::UniformBuffer {
                set: r.set,
                binding: r.binding,
                array_element: r.array_element,
                buffer: vk::Buffer::from_raw(r.vk_handle),
                offset: r.offset_or_layout,
                range: r.range_bytes,
            })
        }
        ARK_VK_RESOURCE_KIND_STORAGE_BUFFER => {
            if r.range_bytes == 0 {
                return Err(format!(
                    "zero-range storage buffer at set={} binding={} elem={}",
                    r.set, r.binding, r.array_element
                ));
            }
            Ok(ResourceBinding::StorageBuffer {
                set: r.set,
                binding: r.binding,
                array_element: r.array_element,
                buffer: vk::Buffer::from_raw(r.vk_handle),
                offset: r.offset_or_layout,
                range: r.range_bytes,
            })
        }
        ARK_VK_RESOURCE_KIND_SAMPLED_IMAGE => Ok(ResourceBinding::SampledImage {
            set: r.set,
            binding: r.binding,
            array_element: r.array_element,
            view: vk::ImageView::from_raw(r.vk_handle),
            layout: if r.offset_or_layout == 0 {
                vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL
            } else {
                vk::ImageLayout::from_raw(r.offset_or_layout as i32)
            },
        }),
        ARK_VK_RESOURCE_KIND_STORAGE_IMAGE => Ok(ResourceBinding::StorageImage {
            set: r.set,
            binding: r.binding,
            array_element: r.array_element,
            view: vk::ImageView::from_raw(r.vk_handle),
            layout: if r.offset_or_layout == 0 {
                vk::ImageLayout::GENERAL
            } else {
                vk::ImageLayout::from_raw(r.offset_or_layout as i32)
            },
        }),
        ARK_VK_RESOURCE_KIND_SAMPLER => Ok(ResourceBinding::Sampler {
            set: r.set,
            binding: r.binding,
            array_element: r.array_element,
            sampler: vk::Sampler::from_raw(r.vk_handle),
        }),
        other => Err(format!("non-descriptor resource kind {other}")),
    }
}

/// Validates that EVERY shader-declared binding (and for graphics passes, every color RT, DSV,
/// and vertex buffer slot) is backed by a verified non-zero real imported Vulkan handle in
/// `bound_resources`. Fails closed with a descriptive reason if anything is missing or invalid.
fn validate_real_pass_bindings(
    compiled: &CompiledBridgePso,
    bound_resources: &[ArkVkBoundResourceC],
) -> Result<Vec<ResourceBinding>, String> {
    if bound_resources.is_empty() {
        return Err("ArkVkPassSubmitC supplied 0 real imported GPU resources".to_owned());
    }
    for (idx, r) in bound_resources.iter().enumerate() {
        if r.vk_handle == 0 {
            return Err(format!(
                "bound_resources[{idx}] has null VkHandle (kind={}, set={}, binding={})",
                r.kind, r.set, r.binding
            ));
        }
    }

    let shaders: Vec<&TranslatedShader> = match compiled {
        CompiledBridgePso::Compute { cs, .. } => vec![cs],
        CompiledBridgePso::Graphics { vs, ps, .. } => {
            let mut v = vec![vs];
            if let Some(p) = ps {
                v.push(p);
            }
            v
        }
    };

    let mut out = Vec::new();
    let mut seen: HashSet<(u32, u32, u32)> = HashSet::new();
    for shader in shaders {
        for b in &shader.bindings {
            if b.vk_descriptor == VulkanDescriptorKind::PushConstants {
                continue;
            }
            let Some(exp_kind) = expected_resource_kind(b.vk_descriptor) else {
                return Err(format!(
                    "unsupported shader descriptor kind {:?} at set={} binding={}",
                    b.vk_descriptor, b.vk_set, b.vk_binding
                ));
            };
            if b.is_bindless_heap || b.range_size == u32::MAX {
                if !seen.insert((b.vk_set, 0, u32::MAX)) {
                    continue;
                }
                let mut matched = 0usize;
                for r in bound_resources
                    .iter()
                    .filter(|r| r.kind == exp_kind && r.set == b.vk_set)
                {
                    out.push(convert_bound_resource(r)?);
                    matched += 1;
                }
                if matched == 0 {
                    return Err(format!(
                        "missing real imported bindless {:?} resource for set={}",
                        b.vk_descriptor, b.vk_set
                    ));
                }
                continue;
            }
            let array_len = b.range_size.max(1);
            if array_len > MAX_DIRECT_DESCRIPTOR_ARRAY {
                return Err(format!(
                    "oversized direct descriptor array len={array_len} at set={} binding={}",
                    b.vk_set, b.vk_binding
                ));
            }
            for elem in 0..array_len {
                if !seen.insert((b.vk_set, b.vk_binding, elem)) {
                    continue;
                }
                let Some(found) = bound_resources.iter().find(|r| {
                    r.kind == exp_kind
                        && r.set == b.vk_set
                        && r.binding == b.vk_binding
                        && r.array_element == elem
                }) else {
                    return Err(format!(
                        "missing real imported {:?} at set={} binding={} elem={}",
                        b.vk_descriptor, b.vk_set, b.vk_binding, elem
                    ));
                };
                out.push(convert_bound_resource(found)?);
            }
        }
    }

    if let CompiledBridgePso::Graphics { pso, .. } = compiled {
        for rt_idx in 0..pso.color_attachment_formats.len() {
            let has_rt = bound_resources.iter().any(|r| {
                r.kind == ARK_VK_RESOURCE_KIND_RENDER_TARGET
                    && r.set == rt_idx as u32
                    && r.vk_handle != 0
            });
            if !has_rt {
                return Err(format!(
                    "missing real imported render target attachment for RT[{rt_idx}]"
                ));
            }
        }
        if pso.depth_attachment_format != vk::Format::UNDEFINED {
            let has_dsv = bound_resources
                .iter()
                .any(|r| r.kind == ARK_VK_RESOURCE_KIND_DEPTH_TARGET && r.vk_handle != 0);
            if !has_dsv {
                return Err("missing real imported depth-stencil target attachment".to_owned());
            }
        }
        for vb in &pso.vertex_bindings {
            let has_vb = bound_resources.iter().any(|r| {
                r.kind == ARK_VK_RESOURCE_KIND_VERTEX_BUFFER
                    && r.set == vb.binding
                    && r.vk_handle != 0
                    && r.range_bytes > 0
            });
            if !has_vb {
                return Err(format!(
                    "missing real imported vertex buffer for VB slot {}",
                    vb.binding
                ));
            }
        }
    }

    Ok(out)
}

impl LivePipelineState {
    fn record_failed_pso(
        &mut self,
        pso_hash: &str,
        kind: ManifestPsoKind,
        dxil: &[u8],
        unsupported: Vec<String>,
        detail: impl Into<String>,
    ) {
        let sha = if dxil.is_empty() { String::new() } else { sha256_hex(dxil) };
        self.router.register_pso(RegisteredPsoEntry::failed(
            pso_hash, kind, sha, unsupported, false, false, detail,
        ));
    }

    fn compile_and_register_pso(
        &mut self,
        raw: &LazyBridgePso,
    ) -> Result<(String, String, bool), i32> {
        let decoded_rs = if raw.root_sig_rts0.is_empty() {
            None
        } else {
            match parse_rts0_blob(&raw.root_sig_rts0) {
                Ok(rs) => Some(rs),
                Err(e) => {
                    self.record_failed_pso(
                        &raw.pso_hash,
                        raw.kind,
                        &raw.vs_or_cs_dxil,
                        Vec::new(),
                        format!("RTS0 decode failed: {e}"),
                    );
                    return Err(ARK_VK_ERR_PSO_MAP);
                }
            }
        };

        let validate = self.validate_spirv;
        let (entry, compiled) = match raw.kind {
            ManifestPsoKind::Graphics => {
                let vs = match translate_stage_dxil(self.executor.as_ref(), &raw.vs_or_cs_dxil, 0) {
                    Ok(s) => s,
                    Err(err) => {
                        self.record_failed_pso(
                            &raw.pso_hash,
                            ManifestPsoKind::Graphics,
                            &raw.vs_or_cs_dxil,
                            Vec::new(),
                            format!("VS translation failed: {err}"),
                        );
                        return Err(ARK_VK_ERR_SHADER_TRANSLATE);
                    }
                };
                let ps = if raw.ps_dxil.is_empty() {
                    None
                } else {
                    match translate_stage_dxil(self.executor.as_ref(), &raw.ps_dxil, 1) {
                        Ok(s) => Some(s),
                        Err(err) => {
                            self.record_failed_pso(
                                &raw.pso_hash,
                                ManifestPsoKind::Graphics,
                                &raw.ps_dxil,
                                Vec::new(),
                                format!("PS translation failed: {err}"),
                            );
                            return Err(ARK_VK_ERR_SHADER_TRANSLATE);
                        }
                    }
                };
                let mut stages: Vec<(&str, &TranslatedShader)> = vec![("VS", &vs)];
                if let Some(ref p) = ps {
                    stages.push(("PS", p));
                }
                let mut entry = RegisteredPsoEntry::from_translated_shaders(
                    &raw.pso_hash,
                    ManifestPsoKind::Graphics,
                    &stages,
                    validate,
                );
                if !entry.spirv_valid {
                    self.router.register_pso(entry);
                    return Err(ARK_VK_ERR_SPIRV_INVALID);
                }
                if !entry.unsupported_features.is_empty() {
                    self.router.register_pso(entry);
                    return Err(ARK_VK_ERR_PSO_MAP);
                }
                let mut pso_rec = default_graphics_pso(
                    &raw.pso_hash,
                    &vs.reflection.sha256,
                    ps.as_ref().map(|p| p.reflection.sha256.as_str()).unwrap_or(""),
                    &raw.rt_dxgi_formats,
                    raw.dsv_dxgi_format,
                );
                pso_rec.sample_desc = Some(SampleDescManifest {
                    count: raw.sample_count.max(1),
                    quality: 0,
                });
                if ps.is_none() {
                    pso_rec.shaders.remove("PS");
                }
                let translated = match TranslatedGraphicsPso::from_manifest(
                    &pso_rec,
                    &vs,
                    ps.as_ref(),
                    decoded_rs.as_ref(),
                    None,
                ) {
                    Ok(t) => t,
                    Err(e) => {
                        entry.pso_translated = false;
                        entry.pipeline_ready = false;
                        entry.validation_detail = Some(format!("graphics PSO map failed: {e}"));
                        self.router.register_pso(entry);
                        return Err(ARK_VK_ERR_PSO_MAP);
                    }
                };
                if let Some(scr) = self.scratch.as_ref() {
                    let mut shader_refs: Vec<&TranslatedShader> = vec![&vs];
                    if let Some(ref p) = ps {
                        shader_refs.push(p);
                    }
                    if let Err(msg) = scr.bindings_for_shaders(&shader_refs) {
                        entry.pipeline_ready = false;
                        entry.validation_detail = Some(format!("scratch bindings unsupported: {msg}"));
                        self.router.register_pso(entry);
                        self.lazy_psos.remove(&raw.pso_hash);
                        return Err(ARK_VK_ERR_PSO_MAP);
                    }
                    if translated
                        .vertex_bindings
                        .iter()
                        .any(|vb| u64::from(vb.stride).saturating_mul(6) > scr.vertex_buf.size)
                    {
                        entry.pipeline_ready = false;
                        entry.validation_detail = Some("vertex stride exceeds scratch vertex buffer".to_owned());
                        self.router.register_pso(entry);
                        self.lazy_psos.remove(&raw.pso_hash);
                        return Err(ARK_VK_ERR_PSO_MAP);
                    }
                }
                if let Some(exec) = self.executor.as_mut() {
                    if let Err(e) = exec
                        .cache_mut()
                        .get_or_create_graphics_pipeline(&translated, &vs, ps.as_ref())
                    {
                        entry.pipeline_ready = false;
                        entry.validation_detail = Some(format!("VkPipeline compile failed: {e}"));
                        self.router.register_pso(entry);
                        self.lazy_psos.remove(&raw.pso_hash);
                        return Err(ARK_VK_ERR_PSO_MAP);
                    }
                }
                (entry, CompiledBridgePso::Graphics { pso: translated, vs, ps })
            }
            ManifestPsoKind::Compute => {
                let cs = match translate_stage_dxil(self.executor.as_ref(), &raw.vs_or_cs_dxil, 0) {
                    Ok(s) => s,
                    Err(err) => {
                        self.record_failed_pso(
                            &raw.pso_hash,
                            ManifestPsoKind::Compute,
                            &raw.vs_or_cs_dxil,
                            Vec::new(),
                            format!("CS translation failed: {err}"),
                        );
                        return Err(ARK_VK_ERR_SHADER_TRANSLATE);
                    }
                };
                let mut entry = RegisteredPsoEntry::from_translated_shaders(
                    &raw.pso_hash,
                    ManifestPsoKind::Compute,
                    &[("CS", &cs)],
                    validate,
                );
                if !entry.spirv_valid {
                    self.router.register_pso(entry);
                    return Err(ARK_VK_ERR_SPIRV_INVALID);
                }
                if !entry.unsupported_features.is_empty() {
                    self.router.register_pso(entry);
                    return Err(ARK_VK_ERR_PSO_MAP);
                }
                let pso_rec = default_compute_pso(&raw.pso_hash, &cs.reflection.sha256);
                let translated =
                    match TranslatedComputePso::from_manifest(&pso_rec, &cs, decoded_rs.as_ref()) {
                        Ok(t) => t,
                        Err(e) => {
                            entry.pso_translated = false;
                            entry.pipeline_ready = false;
                            entry.validation_detail = Some(format!("compute PSO map failed: {e}"));
                            self.router.register_pso(entry);
                            return Err(ARK_VK_ERR_PSO_MAP);
                        }
                    };
                if let Some(scr) = self.scratch.as_ref() {
                    if let Err(msg) = scr.bindings_for_shaders(&[&cs]) {
                        entry.pipeline_ready = false;
                        entry.validation_detail = Some(format!("scratch bindings unsupported: {msg}"));
                        self.router.register_pso(entry);
                        self.lazy_psos.remove(&raw.pso_hash);
                        return Err(ARK_VK_ERR_PSO_MAP);
                    }
                }
                if let Some(exec) = self.executor.as_mut() {
                    if let Err(e) = exec.cache_mut().get_or_create_compute_pipeline(&translated, &cs)
                    {
                        entry.pipeline_ready = false;
                        entry.validation_detail = Some(format!("VkPipeline compile failed: {e}"));
                        self.router.register_pso(entry);
                        self.lazy_psos.remove(&raw.pso_hash);
                        return Err(ARK_VK_ERR_PSO_MAP);
                    }
                }
                (entry, CompiledBridgePso::Compute { pso: translated, cs })
            }
            ManifestPsoKind::Mesh => {
                self.record_failed_pso(
                    &raw.pso_hash,
                    ManifestPsoKind::Mesh,
                    &raw.vs_or_cs_dxil,
                    vec!["mesh_shader_pipeline".to_owned()],
                    "mesh shader pipeline unsupported for direct Vulkan cutover",
                );
                return Err(ARK_VK_ERR_PSO_MAP);
            }
        };

        let dxil_sha = entry.dxil_sha256.clone();
        let spv_sha = entry.spirv_sha256.clone();
        let has_unsupported = !entry.unsupported_features.is_empty();
        self.router.register_pso(entry);
        self.lazy_psos.remove(&raw.pso_hash);
        self.compiled_psos.insert(raw.pso_hash.clone(), compiled);
        Ok((dxil_sha, spv_sha, has_unsupported))
    }
}

impl Drop for LivePipelineState {
    fn drop(&mut self) {
        if let (Some(scratch), Some(ctx)) = (self.scratch.take(), self.ctx.as_ref()) {
            scratch.destroy(ctx);
        }
        self.executor = None;
        self.ctx = None;
    }
}

/// Opaque C-ABI handle owning the pass cutover router and optional live Vulkan 1.3 executor.
pub struct ArkVkPipelineHandle {
    state: Mutex<LivePipelineState>,
}

/// Recovers a potentially poisoned `Mutex` guard so a transient panic never permanently bricks
/// subsequent `'ARKV'` C-ABI calls with `ARK_VK_ERR_PANIC`.
#[inline]
fn lock_recover<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

#[inline]
fn ffi_guard(f: impl FnOnce() -> Result<i32, i32>) -> i32 {
    catch_unwind(AssertUnwindSafe(|| match f() {
        Ok(code) | Err(code) => code,
    }))
    .unwrap_or(ARK_VK_ERR_PANIC)
}

unsafe fn read_bytes<'a>(ptr: *const u8, len: u64, max_len: usize) -> Result<&'a [u8], i32> {
    if len == 0 {
        return Ok(&[]);
    }
    if ptr.is_null() {
        return Err(ARK_VK_ERR_NULL_PTR);
    }
    let len_usize = usize::try_from(len).map_err(|_| ARK_VK_ERR_INVALID_ARG)?;
    if len_usize > max_len {
        return Err(ARK_VK_ERR_INVALID_ARG);
    }
    Ok(unsafe { core::slice::from_raw_parts(ptr, len_usize) })
}

unsafe fn read_utf8<'a>(ptr: *const u8, len: u64) -> Result<&'a str, i32> {
    core::str::from_utf8(unsafe { read_bytes(ptr, len, MAX_STR_LEN)? })
        .map_err(|_| ARK_VK_ERR_INVALID_ARG)
}

unsafe fn read_bound_resources<'a>(
    ptr: *const ArkVkBoundResourceC,
    count: u32,
) -> Result<&'a [ArkVkBoundResourceC], i32> {
    if count == 0 {
        return Ok(&[]);
    }
    if ptr.is_null() {
        return Err(ARK_VK_ERR_NULL_PTR);
    }
    let len = count as usize;
    if len > MAX_BOUND_RESOURCES {
        return Err(ARK_VK_ERR_INVALID_ARG);
    }
    Ok(unsafe { core::slice::from_raw_parts(ptr, len) })
}

fn write_c_str_trunc<const N: usize>(dst: &mut [u8; N], src: &str) {
    dst.fill(0);
    if N == 0 {
        return;
    }
    let bytes = src.as_bytes();
    let mut take = bytes.len().min(N - 1);
    while take > 0 && !src.is_char_boundary(take) {
        take -= 1;
    }
    dst[..take].copy_from_slice(&bytes[..take]);
    dst[take] = 0;
}

fn receipt_to_c(r: &PassExecutionReceipt) -> ArkVkPassReceiptC {
    let mut out = ArkVkPassReceiptC {
        magic: PIPELINE_ABI_MAGIC,
        abi_version: PIPELINE_ABI_VERSION,
        frame_index: r.frame_index,
        decision: r.decision as u32,
        fallback_reason: r.fallback_reason as u32,
        executed_on_vulkan: u32::from(r.executed_on_vulkan),
        replaced_native: u32::from(r.replaced_native),
        vulkan_gpu_ms: r.vulkan_gpu_ms,
        timeline_fence_value: r.timeline_fence_value,
        ..ArkVkPassReceiptC::default()
    };
    write_c_str_trunc(&mut out.pass_name, &r.pass_name);
    write_c_str_trunc(&mut out.pso_hash, &r.pso_hash);
    write_c_str_trunc(&mut out.spirv_hash, &r.spirv_hash);
    if let Some(ref h) = r.e010_receipt_hash {
        write_c_str_trunc(&mut out.e010_receipt_hash, h);
    }
    out
}

fn translate_stage_dxil(
    exec: Option<&PassExecutor>,
    bytes: &[u8],
    set_offset: u32,
) -> Result<TranslatedShader, String> {
    let opts = TranslateOptions {
        descriptor_set_offset: set_offset,
        ..TranslateOptions::default()
    };
    if let Some(ex) = exec {
        ex.cache().get_or_translate_dxil(bytes, &opts).map(|(s, _)| s).map_err(|e| e.to_string())
    } else {
        translate_dxil(bytes, &opts).map_err(|e| e.to_string())
    }
}

/// Returns [`PIPELINE_ABI_VERSION`] for fail-closed loader compatibility checks.
#[no_mangle]
pub extern "C" fn ark_vk_pipeline_abi_version() -> u32 {
    PIPELINE_ABI_VERSION
}

/// Creates a new `'ARKV'` real-shader Vulkan 1.3 pipeline & cutover-router handle.
///
/// # Safety
/// `config` and `out_handle` must be valid, properly aligned non-null pointers.
#[no_mangle]
pub unsafe extern "C" fn ark_vk_pipeline_create(
    config: *const ArkVkPipelineConfigC,
    out_handle: *mut *mut ArkVkPipelineHandle,
) -> i32 {
    ffi_guard(|| {
        if config.is_null() || out_handle.is_null() {
            return Err(ARK_VK_ERR_NULL_PTR);
        }
        unsafe { *out_handle = core::ptr::null_mut() };
        let cfg = unsafe { &*config };
        if cfg.magic != PIPELINE_ABI_MAGIC || cfg.abi_version != PIPELINE_ABI_VERSION {
            return Err(ARK_VK_ERR_ABI_MISMATCH);
        }
        let cache_dir_str = unsafe { read_utf8(cfg.cache_dir_utf8, cfg.cache_dir_len)? };
        let icd_str = unsafe { read_utf8(cfg.icd_path_utf8, cfg.icd_path_len)? };

        let (ctx, executor, scratch, is_cpu_device, allow_cpu_scratch) = if cfg.enable_gpu != 0 {
            let icd_path = (!icd_str.is_empty()).then(|| PathBuf::from(icd_str));
            let cache_dir = if cache_dir_str.is_empty() {
                std::env::temp_dir().join(format!("ark-vk-bridge-cache-{}", std::process::id()))
            } else {
                PathBuf::from(cache_dir_str)
            };
            let vk_ctx = Arc::new(VkDeviceContext::new(icd_path.as_deref()).map_err(|_| ARK_VK_ERR_GPU_INIT)?);
            let cpu_dev = vk_ctx.is_cpu_device;
            // Structural anti-TDR rule: dummy `BridgeScratchResources` is STRICTLY banned on any
            // hardware GPU (`!is_cpu_device`) and requires explicit `allow_cpu_scratch != 0` opt-in
            // even on software CPU Vulkan (Lavapipe offline testing only).
            let cpu_scratch_allowed = cpu_dev && cfg.allow_cpu_scratch != 0;
            let exec = PassExecutor::new(Arc::clone(&vk_ctx), &cache_dir).map_err(|_| ARK_VK_ERR_GPU_INIT)?;
            let scr = if cpu_scratch_allowed {
                Some(BridgeScratchResources::new(&vk_ctx).map_err(|_| ARK_VK_ERR_GPU_INIT)?)
            } else {
                None
            };
            (Some(vk_ctx), Some(exec), scr, cpu_dev, cpu_scratch_allowed)
        } else {
            (None, None, None, false, false)
        };

        unsafe {
            *out_handle = Box::into_raw(Box::new(ArkVkPipelineHandle {
                state: Mutex::new(LivePipelineState {
                    validate_spirv: cfg.validate_spirv != 0,
                    is_cpu_device,
                    allow_cpu_scratch,
                    vk_submit_count: 0,
                    router: PassCutoverRouter::new(),
                    lazy_psos: HashMap::new(),
                    compiled_psos: HashMap::new(),
                    scratch,
                    executor,
                    ctx,
                }),
            }));
        }
        Ok(ARK_VK_OK)
    })
}

/// Registers a captured D3D12 PSO + real DXIL bytecode with the pipeline bridge and router.
///
/// # Safety
/// `handle` and `desc` must be valid non-null pointers; all non-empty slice pointers inside `desc`
/// must remain valid for the duration of the call.
#[no_mangle]
pub unsafe extern "C" fn ark_vk_pipeline_register_pso(
    handle: *mut ArkVkPipelineHandle,
    desc: *const ArkVkPsoRegistrationC,
) -> i32 {
    ffi_guard(|| {
        if handle.is_null() || desc.is_null() {
            return Err(ARK_VK_ERR_NULL_PTR);
        }
        let d = unsafe { &*desc };
        if d.magic != PIPELINE_ABI_MAGIC || d.abi_version != PIPELINE_ABI_VERSION {
            return Err(ARK_VK_ERR_ABI_MISMATCH);
        }
        if d.rt_count > 8 {
            return Err(ARK_VK_ERR_INVALID_ARG);
        }
        let pso_hash = unsafe { read_utf8(d.pso_hash_utf8, d.pso_hash_len)? }.to_owned();
        if pso_hash.is_empty() {
            return Err(ARK_VK_ERR_INVALID_ARG);
        }
        let pass_sig = unsafe { read_utf8(d.pass_signature_utf8, d.pass_signature_len)? }.to_owned();
        let e010_hash = unsafe { read_utf8(d.e010_receipt_hash_utf8, d.e010_receipt_hash_len)? }.to_owned();
        let vs_or_cs = unsafe { read_bytes(d.vs_or_cs_dxil, d.vs_or_cs_dxil_len, MAX_DXIL_LEN)? };
        let ps_bytes = unsafe { read_bytes(d.ps_dxil, d.ps_dxil_len, MAX_DXIL_LEN)? };
        let rts0_bytes = unsafe { read_bytes(d.root_sig_rts0, d.root_sig_rts0_len, MAX_DXIL_LEN)? };
        let desired_elig = PassEligibility::from_u32(d.desired_eligibility).ok_or(ARK_VK_ERR_INVALID_ARG)?;

        let mut state = lock_recover(&unsafe { &*handle }.state);
        let kind = match d.pso_kind {
            ARK_VK_PSO_KIND_GRAPHICS => ManifestPsoKind::Graphics,
            ARK_VK_PSO_KIND_COMPUTE => ManifestPsoKind::Compute,
            ARK_VK_PSO_KIND_MESH => {
                state.record_failed_pso(
                    &pso_hash,
                    ManifestPsoKind::Mesh,
                    vs_or_cs,
                    vec!["mesh_shader_pipeline".to_owned()],
                    "mesh shader pipeline unsupported for direct Vulkan cutover",
                );
                return Err(ARK_VK_ERR_PSO_MAP);
            }
            _ => return Err(ARK_VK_ERR_INVALID_ARG),
        };

        // O(1) lazy path for NativeOnly PSOs (the 6,400+ boot-time UE 5.8.3 PSOs): record
        // lightweight metadata + retain raw DXIL/RTS0 descriptors without translating DXIL or
        // invoking Vulkan pipeline creation until explicitly promoted to ShadowVerify/Cutover.
        if desired_elig == PassEligibility::NativeOnly {
            if vs_or_cs.is_empty() {
                return Err(ARK_VK_ERR_INVALID_ARG);
            }
            let dxil_sha = compute_raw_dxil_sha256(kind, vs_or_cs, ps_bytes);
            if !state.compiled_psos.contains_key(&pso_hash) {
                let raw = LazyBridgePso {
                    pso_hash: pso_hash.clone(),
                    kind,
                    rt_dxgi_formats: d.rt_dxgi_formats[..(d.rt_count as usize)].to_vec(),
                    dsv_dxgi_format: (d.dsv_dxgi_format != 0).then_some(d.dsv_dxgi_format),
                    sample_count: d.sample_count.max(1),
                    dxil_sha256: dxil_sha.clone(),
                    vs_or_cs_dxil: vs_or_cs.to_vec(),
                    ps_dxil: ps_bytes.to_vec(),
                    root_sig_rts0: rts0_bytes.to_vec(),
                };
                state.lazy_psos.insert(pso_hash.clone(), raw);
                state.router.register_pso(RegisteredPsoEntry::deferred_native(
                    &pso_hash, kind, &dxil_sha,
                ));
            }
            if !pass_sig.is_empty() {
                let _ = state.router.set_pass_policy(
                    pass_sig,
                    pso_hash,
                    dxil_sha,
                    PassEligibility::NativeOnly,
                    None,
                );
            }
            return Ok(ARK_VK_OK);
        }

        let raw = if !vs_or_cs.is_empty() {
            let dxil_sha = compute_raw_dxil_sha256(kind, vs_or_cs, ps_bytes);
            LazyBridgePso {
                pso_hash: pso_hash.clone(),
                kind,
                rt_dxgi_formats: d.rt_dxgi_formats[..(d.rt_count as usize)].to_vec(),
                dsv_dxgi_format: (d.dsv_dxgi_format != 0).then_some(d.dsv_dxgi_format),
                sample_count: d.sample_count.max(1),
                dxil_sha256: dxil_sha,
                vs_or_cs_dxil: vs_or_cs.to_vec(),
                ps_dxil: ps_bytes.to_vec(),
                root_sig_rts0: rts0_bytes.to_vec(),
            }
        } else if let Some(cached_raw) = state.lazy_psos.get(&pso_hash).cloned() {
            cached_raw
        } else {
            return Err(ARK_VK_ERR_INVALID_ARG);
        };

        let already_compiled = state.compiled_psos.contains_key(&pso_hash)
            && state
                .router
                .get_pso(&pso_hash)
                .is_some_and(|e| e.pipeline_ready && e.dxil_sha256 == raw.dxil_sha256);

        let (dxil_sha, spv_sha, has_unsupported) = if already_compiled {
            let e = state.router.get_pso(&pso_hash).expect("verified compiled");
            (
                e.dxil_sha256.clone(),
                e.spirv_sha256.clone(),
                !e.unsupported_features.is_empty(),
            )
        } else {
            state.compile_and_register_pso(&raw)?
        };

        if !pass_sig.is_empty() {
            let receipt = (!e010_hash.is_empty()).then(|| E010ReceiptRecord {
                receipt_hash: e010_hash,
                pass_signature: pass_sig.clone(),
                pso_hash: pso_hash.clone(),
                spirv_sha256: spv_sha,
                pixel_exact: d.e010_pixel_exact != 0,
                delta_e_mean: d.e010_delta_e_mean,
                delta_e_max: d.e010_delta_e_max,
                ssim: d.e010_ssim,
                failing_tile_count: d.e010_failing_tiles as usize,
                reference_png: None,
                vulkan_png: None,
            });
            let _ = state.router.set_pass_policy(pass_sig, pso_hash, dxil_sha, desired_elig, receipt);
        }
        Ok(if has_unsupported { ARK_VK_ERR_PSO_MAP } else { ARK_VK_OK })
    })
}

/// Routes and (when eligible) executes one RDG pass on Vulkan 1.3, writing [`ArkVkPassReceiptC`].
///
/// # Safety
/// `handle` and `submit` must be valid non-null pointers; `out_receipt` may be null.
#[no_mangle]
pub unsafe extern "C" fn ark_vk_pipeline_submit_pass(
    handle: *mut ArkVkPipelineHandle,
    submit: *const ArkVkPassSubmitC,
    out_receipt: *mut ArkVkPassReceiptC,
) -> i32 {
    ffi_guard(|| {
        if handle.is_null() || submit.is_null() {
            return Err(ARK_VK_ERR_NULL_PTR);
        }
        let s = unsafe { &*submit };
        if s.magic != PIPELINE_ABI_MAGIC || s.abi_version != PIPELINE_ABI_VERSION {
            return Err(ARK_VK_ERR_ABI_MISMATCH);
        }
        let pass_name = unsafe { read_utf8(s.pass_name_utf8, s.pass_name_len)? }.to_owned();
        if pass_name.is_empty() {
            return Err(ARK_VK_ERR_INVALID_ARG);
        }
        let pass_sig_raw = unsafe { read_utf8(s.pass_signature_utf8, s.pass_signature_len)? };
        let pass_sig = if pass_sig_raw.is_empty() { pass_name.clone() } else { pass_sig_raw.to_owned() };
        let pso_hash = unsafe { read_utf8(s.pso_hash_utf8, s.pso_hash_len)? }.to_owned();
        if pso_hash.is_empty() {
            return Err(ARK_VK_ERR_INVALID_ARG);
        }
        let shader_sha = {
            let v = unsafe { read_utf8(s.shader_sha256_utf8, s.shader_sha256_len)? };
            (!v.is_empty()).then(|| v.to_owned())
        };
        let push_bytes = unsafe { read_bytes(s.push_constants, s.push_constants_len, MAX_PUSH_CONST_LEN)? };
        let bound_resources =
            unsafe { read_bound_resources(s.bound_resources, s.bound_resource_count)? };

        let mut state = lock_recover(&unsafe { &*handle }.state);
        // Lazily compile a deferred PSO only if its policy explicitly requests Vulkan execution.
        if !state.compiled_psos.contains_key(&pso_hash)
            && matches!(
                state.router.policy_desired(&pass_sig, &pso_hash),
                Some(PassEligibility::ShadowVerify | PassEligibility::PixelExactCutover)
            )
        {
            if let Some(raw) = state.lazy_psos.get(&pso_hash).cloned() {
                let _ = state.compile_and_register_pso(&raw);
            }
        }
        let decision = state.router.route_pass(&pass_sig, &pso_hash, shader_sha.as_deref());
        let explicit_fence = (s.signal_timeline_value != 0).then_some(s.signal_timeline_value);

        if !decision.execute_on_vulkan {
            let receipt = state.router.record_receipt(
                s.frame_index, &pass_name, &pass_sig, &pso_hash, &decision, 0.0, None,
            );
            if !out_receipt.is_null() {
                unsafe { *out_receipt = receipt_to_c(&receipt) };
            }
            return Ok(ARK_VK_OK);
        }

        let mut gpu_ms = 0.0f64;
        if state.executor.is_some() {
            let is_shadow = decision.eligibility == PassEligibility::ShadowVerify;
            // Structural anti-TDR gate: `BridgeScratchResources` is STRICTLY banned on any
            // non-CPU Vulkan device (`!is_cpu_device`) and requires explicit opt-in even on CPU.
            let can_use_cpu_scratch =
                state.is_cpu_device && state.allow_cpu_scratch && state.scratch.is_some();

            enum ExecutionOutcome {
                Executed(f64),
                Unbound(String),
                Failed(String),
            }

            let outcome = {
                let LivePipelineState {
                    ref mut executor,
                    ref scratch,
                    ref compiled_psos,
                    ref mut vk_submit_count,
                    ..
                } = *state;
                let exec = executor.as_mut().expect("executor present");

                if !bound_resources.is_empty() {
                    // Explicit real imported GPU resources supplied: validate 100% completeness
                    // BEFORE any vkQueueSubmit (zero dummy scratch buffers permitted).
                    match compiled_psos.get(&pso_hash) {
                        Some(compiled) => match validate_real_pass_bindings(compiled, bound_resources) {
                            Ok(real_bindings) => match compiled {
                                CompiledBridgePso::Compute { pso, cs } => {
                                    let needed_pc = pso
                                        .layout_spec
                                        .push_constant_ranges
                                        .first()
                                        .map(|r| r.size as usize)
                                        .unwrap_or(0);
                                    let mut pc_buf = vec![0u8; needed_pc.max(push_bytes.len())];
                                    pc_buf[..push_bytes.len()].copy_from_slice(push_bytes);
                                    let (max_xy, max_z) = if is_shadow {
                                        (MAX_SHADOW_DISPATCH_XY, MAX_SHADOW_DISPATCH_Z)
                                    } else {
                                        (64, 64)
                                    };
                                    *vk_submit_count = vk_submit_count.saturating_add(1);
                                    match exec.execute_compute_pass(
                                        pso,
                                        cs,
                                        &ComputePassDesc {
                                            name: &pass_name,
                                            dispatch: [
                                                s.dispatch_x.clamp(1, max_xy),
                                                s.dispatch_y.clamp(1, max_xy),
                                                s.dispatch_z.clamp(1, max_z),
                                            ],
                                            bindings: &real_bindings,
                                            push_constants: &pc_buf[..needed_pc],
                                        },
                                    ) {
                                        Ok(r) => ExecutionOutcome::Executed(r.timing.gpu_time_ms),
                                        Err(e) => ExecutionOutcome::Failed(e.to_string()),
                                    }
                                }
                                CompiledBridgePso::Graphics { .. } => ExecutionOutcome::Unbound(
                                    "graphics pass requires external imported RT/VB attachment execution in PassExecutor"
                                        .to_owned(),
                                ),
                            },
                            Err(detail) => ExecutionOutcome::Unbound(detail),
                        },
                        None => ExecutionOutcome::Failed(format!(
                            "compiled PSO `{pso_hash}` missing from bridge table"
                        )),
                    }
                } else if !can_use_cpu_scratch {
                    // Hard fail-closed BEFORE `vkQueueSubmit`: hardware GPU (or CPU device without
                    // explicit `allow_cpu_scratch`) with 0 real imported resources MUST NEVER submit!
                    let detail = match compiled_psos.get(&pso_hash) {
                        Some(compiled) => match validate_real_pass_bindings(compiled, bound_resources)
                        {
                            Err(msg) => msg,
                            Ok(_) => "ArkVkPassSubmitC supplied 0 real imported GPU resources".to_owned(),
                        },
                        None => format!(
                            "no real imported resources supplied for PSO `{pso_hash}` on non-scratch device"
                        ),
                    };
                    ExecutionOutcome::Unbound(detail)
                } else {
                    // Software CPU device (Lavapipe) with explicit `allow_cpu_scratch=1` offline test path.
                    let scr = scratch.as_ref().expect("cpu scratch verified present");
                    match compiled_psos.get(&pso_hash) {
                        Some(CompiledBridgePso::Compute { pso, cs }) => {
                            match scr.bindings_for_shaders(&[cs]) {
                                Ok(bindings) => {
                                    let needed_pc = pso
                                        .layout_spec
                                        .push_constant_ranges
                                        .first()
                                        .map(|r| r.size as usize)
                                        .unwrap_or(0);
                                    let mut pc_buf = vec![0u8; needed_pc.max(push_bytes.len())];
                                    pc_buf[..push_bytes.len()].copy_from_slice(push_bytes);
                                    let (max_xy, max_z) = if is_shadow {
                                        (MAX_SHADOW_DISPATCH_XY, MAX_SHADOW_DISPATCH_Z)
                                    } else {
                                        (64, 64)
                                    };
                                    *vk_submit_count = vk_submit_count.saturating_add(1);
                                    match exec.execute_compute_pass(
                                        pso,
                                        cs,
                                        &ComputePassDesc {
                                            name: &pass_name,
                                            dispatch: [
                                                s.dispatch_x.clamp(1, max_xy),
                                                s.dispatch_y.clamp(1, max_xy),
                                                s.dispatch_z.clamp(1, max_z),
                                            ],
                                            bindings: &bindings,
                                            push_constants: &pc_buf[..needed_pc],
                                        },
                                    ) {
                                        Ok(r) => ExecutionOutcome::Executed(r.timing.gpu_time_ms),
                                        Err(e) => ExecutionOutcome::Failed(e.to_string()),
                                    }
                                }
                                Err(e) => ExecutionOutcome::Failed(e),
                            }
                        }
                        Some(CompiledBridgePso::Graphics { pso, vs, ps }) => {
                            let mut shaders: Vec<&TranslatedShader> = vec![vs];
                            if let Some(p) = ps {
                                shaders.push(p);
                            }
                            match scr.bindings_for_shaders(&shaders) {
                                Ok(bindings) => {
                                    let needed_pc = pso
                                        .layout_spec
                                        .push_constant_ranges
                                        .first()
                                        .map(|r| r.size as usize)
                                        .unwrap_or(0);
                                    let mut pc_buf = vec![0u8; needed_pc.max(push_bytes.len())];
                                    pc_buf[..push_bytes.len()].copy_from_slice(push_bytes);
                                    let vbs: Vec<&GpuBuffer> =
                                        vec![&scr.vertex_buf; pso.vertex_bindings.len()];
                                    let max_ext = if is_shadow { MAX_SHADOW_EXTENT } else { 4096 };
                                    let max_inst = if is_shadow { MAX_SHADOW_INSTANCES } else { 64 };
                                    *vk_submit_count = vk_submit_count.saturating_add(1);
                                    match exec.execute_graphics_pass_timed(
                                        pso,
                                        vs,
                                        ps.as_ref(),
                                        &GraphicsPassDesc {
                                            name: &pass_name,
                                            width: s.width.clamp(1, max_ext),
                                            height: s.height.clamp(1, max_ext),
                                            clear_color: [0.0, 0.0, 0.0, 1.0],
                                            clear_depth: 1.0,
                                            clear_stencil: 0,
                                            vertex_buffers: &vbs,
                                            index_buffer: Some(IndexBufferBinding {
                                                buffer: &scr.index_buf,
                                                index_type: vk::IndexType::UINT16,
                                                offset: 0,
                                            }),
                                            draw: DrawCommand::DrawIndexed {
                                                index_count: s.vertex_or_index_count.clamp(3, 6),
                                                instance_count: s.instance_count.clamp(1, max_inst),
                                                first_index: 0,
                                                vertex_offset: 0,
                                                first_instance: 0,
                                            },
                                            bindings: &bindings,
                                            push_constants: &pc_buf[..needed_pc],
                                        },
                                    ) {
                                        Ok(t) => ExecutionOutcome::Executed(t.gpu_time_ms),
                                        Err(e) => ExecutionOutcome::Failed(e.to_string()),
                                    }
                                }
                                Err(e) => ExecutionOutcome::Failed(e),
                            }
                        }
                        None => ExecutionOutcome::Failed(format!(
                            "compiled PSO `{pso_hash}` missing from bridge table"
                        )),
                    }
                }
            };

            match outcome {
                ExecutionOutcome::Executed(ms) => gpu_ms = ms,
                ExecutionOutcome::Unbound(detail) => {
                    let unbound_dec = PassRouteDecision::native(
                        NativeFallbackReason::UnboundRealResource,
                        decision.shader_sha256.clone(),
                        decision.spirv_hash.clone(),
                        format!("blocked GPU submit without real imported resources: {detail}"),
                    );
                    let receipt = state.router.record_receipt(
                        s.frame_index,
                        &pass_name,
                        &pass_sig,
                        &pso_hash,
                        &unbound_dec,
                        0.0,
                        None,
                    );
                    if !out_receipt.is_null() {
                        unsafe { *out_receipt = receipt_to_c(&receipt) };
                    }
                    return Err(ARK_VK_ERR_UNBOUND_RESOURCE);
                }
                ExecutionOutcome::Failed(err_msg) => {
                    let receipt = state.router.record_runtime_fallback(
                        s.frame_index, &pass_name, &pass_sig, &pso_hash,
                        NativeFallbackReason::ExecutionFailed, err_msg,
                    );
                    if !out_receipt.is_null() {
                        unsafe { *out_receipt = receipt_to_c(&receipt) };
                    }
                    return Err(ARK_VK_ERR_EXECUTION);
                }
            }
        }

        let receipt = state.router.record_receipt(
            s.frame_index, &pass_name, &pass_sig, &pso_hash, &decision, gpu_ms, explicit_fence,
        );
        if !out_receipt.is_null() {
            unsafe { *out_receipt = receipt_to_c(&receipt) };
        }
        Ok(ARK_VK_OK)
    })
}

/// Copies the most recent [`ArkVkPassReceiptC`] into `out_receipt`.
///
/// # Safety
/// `handle` and `out_receipt` must be valid non-null pointers.
#[no_mangle]
pub unsafe extern "C" fn ark_vk_pipeline_last_receipt(
    handle: *const ArkVkPipelineHandle,
    out_receipt: *mut ArkVkPassReceiptC,
) -> i32 {
    ffi_guard(|| {
        if handle.is_null() || out_receipt.is_null() {
            return Err(ARK_VK_ERR_NULL_PTR);
        }
        let state = lock_recover(&unsafe { &*handle }.state);
        let last = state.router.last_receipt().ok_or(ARK_VK_ERR_NO_RECEIPT)?;
        unsafe { *out_receipt = receipt_to_c(last) };
        Ok(ARK_VK_OK)
    })
}

/// Serializes the most recent [`PassExecutionReceipt`] to UTF-8 JSON for `ark-render-lint`.
///
/// # Safety
/// `handle`, `out_buf`, and `out_written` must be valid non-null pointers.
#[no_mangle]
pub unsafe extern "C" fn ark_vk_pipeline_last_receipt_json(
    handle: *const ArkVkPipelineHandle,
    out_buf: *mut u8,
    out_cap: usize,
    out_written: *mut usize,
) -> i32 {
    ffi_guard(|| {
        if handle.is_null() || out_written.is_null() {
            return Err(ARK_VK_ERR_NULL_PTR);
        }
        let state = lock_recover(&unsafe { &*handle }.state);
        let last = state.router.last_receipt().ok_or(ARK_VK_ERR_NO_RECEIPT)?;
        let json = serde_json::to_string(last).map_err(|_| ARK_VK_ERR_EXECUTION)?;
        let bytes = json.as_bytes();
        unsafe { *out_written = bytes.len() };
        if out_buf.is_null() || out_cap < bytes.len() {
            return Err(ARK_VK_ERR_BUFFER_TOO_SMALL);
        }
        unsafe { core::ptr::copy_nonoverlapping(bytes.as_ptr(), out_buf, bytes.len()) };
        Ok(ARK_VK_OK)
    })
}

/// Drains GPU work and destroys an [`ArkVkPipelineHandle`] cleanly (null-safe, `0` leaks).
///
/// # Safety
/// `handle` must be null or a live pointer returned by [`ark_vk_pipeline_create`].
#[no_mangle]
pub unsafe extern "C" fn ark_vk_pipeline_destroy(handle: *mut ArkVkPipelineHandle) -> i32 {
    ffi_guard(|| {
        if handle.is_null() {
            return Ok(ARK_VK_OK);
        }
        let boxed = unsafe { Box::from_raw(handle) };
        let mut state = boxed.state.into_inner().unwrap_or_else(|e| e.into_inner());
        if let Some(ref mut exec) = state.executor {
            let _ = exec.cache_mut().flush();
        }
        drop(state);
        Ok(ARK_VK_OK)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::CStr;

    use ark_dxil_vk::difftest::{FIXTURE_CS_ALU, FIXTURE_MS_CLUSTER, FIXTURE_PS_MAT, FIXTURE_VS_MAT};
    use crate::pass_router::{combine_stage_hashes, spirv_words_sha256};

    fn c_buf_to_str(buf: &[u8]) -> &str {
        CStr::from_bytes_until_nul(buf).unwrap().to_str().unwrap()
    }

    #[test]
    fn arkv_cabi_validates_handshake_fail_closed_and_executes_real_vulkan_passes() {
        assert_eq!(ark_vk_pipeline_abi_version(), PIPELINE_ABI_VERSION);
        let mut handle = core::ptr::null_mut();
        unsafe {
            assert_eq!(ark_vk_pipeline_create(core::ptr::null(), &mut handle), ARK_VK_ERR_NULL_PTR);
            let bad = ArkVkPipelineConfigC { magic: 0xDEAD_BEEF, ..Default::default() };
            assert_eq!(ark_vk_pipeline_create(&bad, &mut handle), ARK_VK_ERR_ABI_MISMATCH);

            let cache_dir = std::env::temp_dir()
                .join(format!("ark-vk-cabi-test-{}", std::process::id()))
                .to_string_lossy()
                .into_owned();
            let cfg = ArkVkPipelineConfigC {
                enable_gpu: 1, validate_spirv: 1,
                allow_cpu_scratch: 1,
                cache_dir_utf8: cache_dir.as_ptr(), cache_dir_len: cache_dir.len() as u64,
                ..Default::default()
            };
            assert_eq!(ark_vk_pipeline_create(&cfg, &mut handle), ARK_VK_OK);
            let mut rec = ArkVkPassReceiptC::default();
            assert_eq!(ark_vk_pipeline_last_receipt(handle, &mut rec), ARK_VK_ERR_NO_RECEIPT);

            // Unknown PSO -> NativeOnly(UnknownPso)
            let sub_u = ArkVkPassSubmitC {
                frame_index: 1,
                pass_name_utf8: "RDG/Unknown".as_ptr(), pass_name_len: 11,
                pso_hash_utf8: "pso_unregistered".as_ptr(), pso_hash_len: 16,
                ..Default::default()
            };
            assert_eq!(ark_vk_pipeline_submit_pass(handle, &sub_u, &mut rec), ARK_VK_OK);
            assert_eq!((rec.decision, rec.fallback_reason, rec.executed_on_vulkan, rec.timeline_fence_value),
                (PassEligibility::NativeOnly as u32, NativeFallbackReason::UnknownPso as u32, 0, 0));

            // Mesh PSO -> rejected & routes fail-closed to NativeOnly(UnsupportedShaderFeature)
            let reg_m = ArkVkPsoRegistrationC {
                pso_kind: ARK_VK_PSO_KIND_MESH,
                pso_hash_utf8: "pso_mesh_0".as_ptr(), pso_hash_len: 10,
                vs_or_cs_dxil: FIXTURE_MS_CLUSTER.as_ptr(), vs_or_cs_dxil_len: FIXTURE_MS_CLUSTER.len() as u64,
                ..Default::default()
            };
            assert_eq!(ark_vk_pipeline_register_pso(handle, &reg_m), ARK_VK_ERR_PSO_MAP);
            let sub_m = ArkVkPassSubmitC {
                frame_index: 1, pass_name_utf8: "RDG/Mesh".as_ptr(), pass_name_len: 8,
                pso_hash_utf8: "pso_mesh_0".as_ptr(), pso_hash_len: 10, ..Default::default()
            };
            assert_eq!(ark_vk_pipeline_submit_pass(handle, &sub_m, &mut rec), ARK_VK_OK);
            assert_eq!(rec.fallback_reason, NativeFallbackReason::UnsupportedShaderFeature as u32);

            // Real Compute PSO with bound E010 receipt -> PixelExactCutover on Vulkan
            let cs = translate_dxil(FIXTURE_CS_ALU, &TranslateOptions::default()).unwrap();
            let cs_spv = spirv_words_sha256(&cs.spirv);
            let (cs_sig, cs_pso) = ("RDG/ComputeAlu#v1", "pso_cabi_cs_alu");
            let cs_e010 = E010ReceiptRecord::compute_hash(cs_sig, cs_pso, &cs_spv, true, 0.0, 0.0, 1.0, 0);
            let reg_cs = ArkVkPsoRegistrationC {
                pso_kind: ARK_VK_PSO_KIND_COMPUTE,
                desired_eligibility: PassEligibility::PixelExactCutover as u32,
                e010_pixel_exact: 1, e010_ssim: 1.0,
                pso_hash_utf8: cs_pso.as_ptr(), pso_hash_len: cs_pso.len() as u64,
                pass_signature_utf8: cs_sig.as_ptr(), pass_signature_len: cs_sig.len() as u64,
                e010_receipt_hash_utf8: cs_e010.as_ptr(), e010_receipt_hash_len: cs_e010.len() as u64,
                vs_or_cs_dxil: FIXTURE_CS_ALU.as_ptr(), vs_or_cs_dxil_len: FIXTURE_CS_ALU.len() as u64,
                ..Default::default()
            };
            assert_eq!(ark_vk_pipeline_register_pso(handle, &reg_cs), ARK_VK_OK);
            let sub_cs = ArkVkPassSubmitC {
                frame_index: 2, pass_kind: ARK_VK_PSO_KIND_COMPUTE, dispatch_x: 2,
                pass_name_utf8: "ComputeAlu".as_ptr(), pass_name_len: 10,
                pass_signature_utf8: cs_sig.as_ptr(), pass_signature_len: cs_sig.len() as u64,
                pso_hash_utf8: cs_pso.as_ptr(), pso_hash_len: cs_pso.len() as u64,
                ..Default::default()
            };
            assert_eq!(ark_vk_pipeline_submit_pass(handle, &sub_cs, &mut rec), ARK_VK_OK);
            assert_eq!((rec.decision, rec.executed_on_vulkan, rec.replaced_native, rec.timeline_fence_value),
                (PassEligibility::PixelExactCutover as u32, 1, 1, 1));
            assert_eq!(c_buf_to_str(&rec.spirv_hash), cs_spv);

            // Real Graphics VS+PS PSO with bound E010 receipt -> PixelExactCutover on Vulkan
            let vs = translate_dxil(FIXTURE_VS_MAT, &TranslateOptions::default()).unwrap();
            let ps = translate_dxil(
                FIXTURE_PS_MAT,
                &TranslateOptions { descriptor_set_offset: 1, ..Default::default() },
            )
            .unwrap();
            let gfx_spv = combine_stage_hashes(&[
                ("VS", &spirv_words_sha256(&vs.spirv)),
                ("PS", &spirv_words_sha256(&ps.spirv)),
            ]);
            let (gfx_sig, gfx_pso) = ("RDG/BasePass/Material#v1", "pso_cabi_gfx_mat");
            let gfx_e010 = E010ReceiptRecord::compute_hash(gfx_sig, gfx_pso, &gfx_spv, true, 0.0, 0.0, 1.0, 0);
            let mut rt_fmts = [0u32; 8];
            rt_fmts[0] = 28;
            let reg_gfx = ArkVkPsoRegistrationC {
                pso_kind: ARK_VK_PSO_KIND_GRAPHICS, rt_count: 1, rt_dxgi_formats: rt_fmts,
                dsv_dxgi_format: 40, desired_eligibility: PassEligibility::PixelExactCutover as u32,
                e010_pixel_exact: 1, e010_ssim: 1.0,
                pso_hash_utf8: gfx_pso.as_ptr(), pso_hash_len: gfx_pso.len() as u64,
                pass_signature_utf8: gfx_sig.as_ptr(), pass_signature_len: gfx_sig.len() as u64,
                e010_receipt_hash_utf8: gfx_e010.as_ptr(), e010_receipt_hash_len: gfx_e010.len() as u64,
                vs_or_cs_dxil: FIXTURE_VS_MAT.as_ptr(), vs_or_cs_dxil_len: FIXTURE_VS_MAT.len() as u64,
                ps_dxil: FIXTURE_PS_MAT.as_ptr(), ps_dxil_len: FIXTURE_PS_MAT.len() as u64,
                ..Default::default()
            };
            assert_eq!(ark_vk_pipeline_register_pso(handle, &reg_gfx), ARK_VK_OK);
            let sub_gfx = ArkVkPassSubmitC {
                frame_index: 2, pass_kind: ARK_VK_PSO_KIND_GRAPHICS, width: 32, height: 32,
                pass_name_utf8: "BasePass".as_ptr(), pass_name_len: 8,
                pass_signature_utf8: gfx_sig.as_ptr(), pass_signature_len: gfx_sig.len() as u64,
                pso_hash_utf8: gfx_pso.as_ptr(), pso_hash_len: gfx_pso.len() as u64,
                ..Default::default()
            };
            assert_eq!(ark_vk_pipeline_submit_pass(handle, &sub_gfx, &mut rec), ARK_VK_OK);
            assert_eq!((rec.decision, rec.executed_on_vulkan, rec.replaced_native, rec.timeline_fence_value),
                (PassEligibility::PixelExactCutover as u32, 1, 1, 2));

            let mut last = ArkVkPassReceiptC::default();
            assert_eq!(ark_vk_pipeline_last_receipt(handle, &mut last), ARK_VK_OK);
            assert_eq!((last.timeline_fence_value, c_buf_to_str(&last.pso_hash)), (2, gfx_pso));

            let mut json_buf = vec![0u8; 2048];
            let mut written = 0usize;
            assert_eq!(
                ark_vk_pipeline_last_receipt_json(handle, json_buf.as_mut_ptr(), json_buf.len(), &mut written),
                ARK_VK_OK
            );
            let parsed: PassExecutionReceipt = serde_json::from_slice(&json_buf[..written]).unwrap();
            assert_eq!((parsed.decision, parsed.timeline_fence_value), (PassEligibility::PixelExactCutover, 2));

            assert_eq!(ark_vk_pipeline_destroy(handle), ARK_VK_OK);
            assert_eq!(ark_vk_pipeline_destroy(core::ptr::null_mut()), ARK_VK_OK);
            let _ = std::fs::remove_dir_all(&cache_dir);
        }
    }

    #[test]
    fn poisoned_mutex_recovers_cleanly_across_cabi_calls() {
        let mut handle = core::ptr::null_mut();
        let cfg = ArkVkPipelineConfigC { enable_gpu: 0, validate_spirv: 1, ..Default::default() };
        unsafe {
            assert_eq!(ark_vk_pipeline_create(&cfg, &mut handle), ARK_VK_OK);
            let raw_addr = handle as usize;
            let _ = std::thread::spawn(move || {
                let h = &*(raw_addr as *const ArkVkPipelineHandle);
                let _guard = h.state.lock().unwrap();
                panic!("simulated transient panic while holding pipeline mutex");
            })
            .join();
            assert!((*handle).state.is_poisoned());

            let sub = ArkVkPassSubmitC {
                frame_index: 99,
                pass_name_utf8: "AfterPoison".as_ptr(), pass_name_len: 11,
                pso_hash_utf8: "pso_missing".as_ptr(), pso_hash_len: 11,
                ..Default::default()
            };
            let mut rec = ArkVkPassReceiptC::default();
            assert_eq!(ark_vk_pipeline_submit_pass(handle, &sub, &mut rec), ARK_VK_OK);
            assert_eq!((rec.decision, rec.fallback_reason, c_buf_to_str(&rec.pass_name)),
                (PassEligibility::NativeOnly as u32, NativeFallbackReason::UnknownPso as u32, "AfterPoison"));

            let mut last = ArkVkPassReceiptC::default();
            assert_eq!(ark_vk_pipeline_last_receipt(handle, &mut last), ARK_VK_OK);
            assert_eq!(last.frame_index, 99);
            assert_eq!(ark_vk_pipeline_destroy(handle), ARK_VK_OK);
        }
    }

    #[test]
    fn native_only_registration_is_lazy_and_promotes_cleanly_to_shadow_verify() {
        let mut handle = core::ptr::null_mut();
        let cache_dir = std::env::temp_dir()
            .join(format!("ark-vk-lazy-test-{}", std::process::id()))
            .to_string_lossy()
            .into_owned();
        let cfg = ArkVkPipelineConfigC {
            enable_gpu: 1,
            validate_spirv: 1,
            allow_cpu_scratch: 1,
            cache_dir_utf8: cache_dir.as_ptr(),
            cache_dir_len: cache_dir.len() as u64,
            ..Default::default()
        };
        unsafe {
            assert_eq!(ark_vk_pipeline_create(&cfg, &mut handle), ARK_VK_OK);

            // 1. Register a NativeOnly PSO with real DXIL: must NOT translate or compile VkPipeline.
            let pso_id = "pso_lazy_cs";
            let pass_sig = "RDG/LazyCompute#v1";
            let reg_native = ArkVkPsoRegistrationC {
                pso_kind: ARK_VK_PSO_KIND_COMPUTE,
                desired_eligibility: PassEligibility::NativeOnly as u32,
                pso_hash_utf8: pso_id.as_ptr(),
                pso_hash_len: pso_id.len() as u64,
                pass_signature_utf8: pass_sig.as_ptr(),
                pass_signature_len: pass_sig.len() as u64,
                vs_or_cs_dxil: FIXTURE_CS_ALU.as_ptr(),
                vs_or_cs_dxil_len: FIXTURE_CS_ALU.len() as u64,
                ..Default::default()
            };
            assert_eq!(ark_vk_pipeline_register_pso(handle, &reg_native), ARK_VK_OK);

            // 2. Register a second NativeOnly PSO with opaque/non-DXIL bytes to prove zero eager
            //    translation occurs during NativeOnly boot-time registration.
            let fake_bytes = b"not-yet-translated-dxil-placeholder";
            let fake_id = "pso_lazy_opaque_boot";
            let reg_fake = ArkVkPsoRegistrationC {
                pso_kind: ARK_VK_PSO_KIND_GRAPHICS,
                rt_count: 1,
                rt_dxgi_formats: [28, 0, 0, 0, 0, 0, 0, 0],
                desired_eligibility: PassEligibility::NativeOnly as u32,
                pso_hash_utf8: fake_id.as_ptr(),
                pso_hash_len: fake_id.len() as u64,
                vs_or_cs_dxil: fake_bytes.as_ptr(),
                vs_or_cs_dxil_len: fake_bytes.len() as u64,
                ..Default::default()
            };
            assert_eq!(ark_vk_pipeline_register_pso(handle, &reg_fake), ARK_VK_OK);

            {
                let st = lock_recover(&(*handle).state);
                assert_eq!(st.lazy_psos.len(), 2);
                assert!(st.compiled_psos.is_empty());
                let cstats = st.executor.as_ref().unwrap().cache().stats();
                assert_eq!(cstats.pipeline_mem_misses, 0);
                assert_eq!(cstats.spirv_misses, 0);
            }

            // 3. Submitting a NativeOnly pass must stay O(1) without triggering Vulkan compilation.
            let sub = ArkVkPassSubmitC {
                frame_index: 1,
                pass_kind: ARK_VK_PSO_KIND_COMPUTE,
                dispatch_x: 1,
                pass_name_utf8: "LazyCompute".as_ptr(),
                pass_name_len: 11,
                pass_signature_utf8: pass_sig.as_ptr(),
                pass_signature_len: pass_sig.len() as u64,
                pso_hash_utf8: pso_id.as_ptr(),
                pso_hash_len: pso_id.len() as u64,
                ..Default::default()
            };
            let mut rec = ArkVkPassReceiptC::default();
            assert_eq!(ark_vk_pipeline_submit_pass(handle, &sub, &mut rec), ARK_VK_OK);
            assert_eq!(
                (rec.decision, rec.fallback_reason, rec.executed_on_vulkan),
                (
                    PassEligibility::NativeOnly as u32,
                    NativeFallbackReason::PassPolicyNativeOnly as u32,
                    0
                )
            );
            assert!(lock_recover(&(*handle).state).compiled_psos.is_empty());

            // 4. Promote pso_lazy_cs to ShadowVerify (reusing retained lazy DXIL bytes): compiles
            //    on demand and executes cleanly on Vulkan.
            let promote = ArkVkPsoRegistrationC {
                pso_kind: ARK_VK_PSO_KIND_COMPUTE,
                desired_eligibility: PassEligibility::ShadowVerify as u32,
                pso_hash_utf8: pso_id.as_ptr(),
                pso_hash_len: pso_id.len() as u64,
                pass_signature_utf8: pass_sig.as_ptr(),
                pass_signature_len: pass_sig.len() as u64,
                ..Default::default()
            };
            assert_eq!(ark_vk_pipeline_register_pso(handle, &promote), ARK_VK_OK);
            {
                let st = lock_recover(&(*handle).state);
                assert!(st.compiled_psos.contains_key(pso_id));
                assert!(!st.lazy_psos.contains_key(pso_id));
            }
            assert_eq!(ark_vk_pipeline_submit_pass(handle, &sub, &mut rec), ARK_VK_OK);
            assert_eq!(
                (rec.decision, rec.executed_on_vulkan, rec.replaced_native),
                (PassEligibility::ShadowVerify as u32, 1, 0)
            );

            assert_eq!(ark_vk_pipeline_destroy(handle), ARK_VK_OK);
            let _ = std::fs::remove_dir_all(&cache_dir);
        }
    }

    #[test]
    fn layout_and_pipeline_guards_fail_closed_without_touching_driver() {
        use crate::cache::{CacheError, PipelineCacheManager};
        use crate::manifest::{DecodedRootSignature, ParsedRootParam};
        use crate::pso_map::{build_pipeline_layout_spec, DescriptorSetSpec};

        // Vendor-extension RootUav at space=999 (NVIDIA NvAPI / UE 5.8.3) + Mesh visibility (7)
        // must NOT inflate setLayoutCount to 1000 or emit MESH_EXT stage flags.
        let cs = translate_dxil(FIXTURE_CS_ALU, &TranslateOptions::default()).unwrap();
        let rs_vendor = DecodedRootSignature {
            version: 2,
            flags: 818,
            cbv_srv_uav_heap_directly_indexed: false,
            sampler_heap_directly_indexed: false,
            parameters: vec![
                ParsedRootParam::RootUav {
                    visibility: 0,
                    shader_register: 0,
                    register_space: 999,
                    flags: 0,
                },
                ParsedRootParam::RootCbv {
                    visibility: 7, // D3D12_SHADER_VISIBILITY_MESH
                    shader_register: 0,
                    register_space: 0,
                    flags: 0,
                },
            ],
            static_samplers: Vec::new(),
        };
        let layout = build_pipeline_layout_spec(&[&cs], Some(&rs_vendor), 1024);
        assert!(
            layout.sets.len() <= 8,
            "space=999 vendor UAV must not inflate sets to 1000 (got {})",
            layout.sets.len()
        );
        for s in &layout.sets {
            for b in &s.bindings {
                assert!(!b.stage_flags.intersects(vk::ShaderStageFlags::MESH_EXT | vk::ShaderStageFlags::TASK_EXT));
            }
        }

        // Pre-driver guards in PipelineCacheManager must reject out-of-range descriptor sets,
        // mismatched blend counts, UNDEFINED RT formats, and PATCH_LIST without tessellation.
        let ctx = Arc::new(VkDeviceContext::new(None).expect("init Vulkan 1.3 device"));
        let cache_dir = std::env::temp_dir().join(format!("ark-vk-guard-test-{}", std::process::id()));
        let mut cache = PipelineCacheManager::open(Arc::clone(&ctx), &cache_dir).unwrap();

        let mut bad_cs_pso = TranslatedComputePso::from_manifest(
            &default_compute_pso("pso_too_many_sets", &cs.reflection.sha256),
            &cs,
            None,
        )
        .unwrap();
        let over_limit = ctx.limits.max_bound_descriptor_sets as usize + 1;
        bad_cs_pso.layout_spec.sets = (0..over_limit)
            .map(|i| DescriptorSetSpec {
                set: i as u32,
                bindings: Vec::new(),
            })
            .collect();
        assert!(matches!(
            cache.get_or_create_compute_pipeline(&bad_cs_pso, &cs),
            Err(CacheError::InvalidPipelineSpec(_))
        ));

        let vs = translate_dxil(FIXTURE_VS_MAT, &TranslateOptions::default()).unwrap();
        let ps = translate_dxil(
            FIXTURE_PS_MAT,
            &TranslateOptions { descriptor_set_offset: 1, ..Default::default() },
        )
        .unwrap();
        let base_gfx = TranslatedGraphicsPso::from_manifest(
            &default_graphics_pso("pso_bad_gfx_1", &vs.reflection.sha256, &ps.reflection.sha256, &[28], None),
            &vs,
            Some(&ps),
            None,
            None,
        )
        .unwrap();

        let mut bad_undef = base_gfx.clone();
        bad_undef.pso_hash = "pso_bad_undef_rt".into();
        bad_undef.color_attachment_formats[0] = vk::Format::UNDEFINED;
        assert!(matches!(
            cache.get_or_create_graphics_pipeline(&bad_undef, &vs, Some(&ps)),
            Err(CacheError::InvalidPipelineSpec(_))
        ));

        let mut bad_blend = base_gfx.clone();
        bad_blend.pso_hash = "pso_bad_blend_count".into();
        bad_blend.color_blend_attachments.clear();
        assert!(matches!(
            cache.get_or_create_graphics_pipeline(&bad_blend, &vs, Some(&ps)),
            Err(CacheError::InvalidPipelineSpec(_))
        ));

        let mut bad_patch = base_gfx;
        bad_patch.pso_hash = "pso_bad_patch_list".into();
        bad_patch.topology = vk::PrimitiveTopology::PATCH_LIST;
        assert!(matches!(
            cache.get_or_create_graphics_pipeline(&bad_patch, &vs, Some(&ps)),
            Err(CacheError::InvalidPipelineSpec(_))
        ));

        drop(cache);
        let _ = std::fs::remove_dir_all(&cache_dir);
    }

    #[test]
    fn shadow_verify_executes_hdr_r11g11b10_and_r16g16b16a16_and_clamps_oversized_workloads() {
        let mut handle = core::ptr::null_mut();
        let cache_dir = std::env::temp_dir()
            .join(format!("ark-vk-hdr-shadow-test-{}", std::process::id()))
            .to_string_lossy()
            .into_owned();
        let cfg = ArkVkPipelineConfigC {
            enable_gpu: 1,
            validate_spirv: 1,
            allow_cpu_scratch: 1,
            cache_dir_utf8: cache_dir.as_ptr(),
            cache_dir_len: cache_dir.len() as u64,
            ..Default::default()
        };
        unsafe {
            assert_eq!(ark_vk_pipeline_create(&cfg, &mut handle), ARK_VK_OK);
            for (dxgi_fmt, pass_name, pso_id) in [
                (26u32, "rt_R11G11B10_FLOAT_42", "pso_hdr_r11g11b10"),
                (10u32, "rt_R16G16B16A16_FLOAT_99", "pso_hdr_rgba16f"),
            ] {
                let mut rt_fmts = [0u32; 8];
                rt_fmts[0] = dxgi_fmt;
                let reg_lazy = ArkVkPsoRegistrationC {
                    pso_kind: ARK_VK_PSO_KIND_GRAPHICS,
                    rt_count: 1,
                    rt_dxgi_formats: rt_fmts,
                    dsv_dxgi_format: 40,
                    desired_eligibility: PassEligibility::NativeOnly as u32,
                    pso_hash_utf8: pso_id.as_ptr(),
                    pso_hash_len: pso_id.len() as u64,
                    vs_or_cs_dxil: FIXTURE_VS_MAT.as_ptr(),
                    vs_or_cs_dxil_len: FIXTURE_VS_MAT.len() as u64,
                    ps_dxil: FIXTURE_PS_MAT.as_ptr(),
                    ps_dxil_len: FIXTURE_PS_MAT.len() as u64,
                    ..Default::default()
                };
                assert_eq!(ark_vk_pipeline_register_pso(handle, &reg_lazy), ARK_VK_OK);

                let pass_sig = format!("{pass_name}#deadbeefcafebabe");
                let reg_shadow = ArkVkPsoRegistrationC {
                    desired_eligibility: PassEligibility::ShadowVerify as u32,
                    pass_signature_utf8: pass_sig.as_ptr(),
                    pass_signature_len: pass_sig.len() as u64,
                    vs_or_cs_dxil: core::ptr::null(),
                    vs_or_cs_dxil_len: 0,
                    ps_dxil: core::ptr::null(),
                    ps_dxil_len: 0,
                    ..reg_lazy
                };
                assert_eq!(ark_vk_pipeline_register_pso(handle, &reg_shadow), ARK_VK_OK);

                // Submit with huge 4K extent and 50,000 instances — ShadowVerify must clamp cleanly.
                let sub = ArkVkPassSubmitC {
                    frame_index: 5,
                    pass_kind: ARK_VK_PSO_KIND_GRAPHICS,
                    width: 4096,
                    height: 4096,
                    vertex_or_index_count: 100_000,
                    instance_count: 50_000,
                    pass_name_utf8: pass_name.as_ptr(),
                    pass_name_len: pass_name.len() as u64,
                    pass_signature_utf8: pass_sig.as_ptr(),
                    pass_signature_len: pass_sig.len() as u64,
                    pso_hash_utf8: pso_id.as_ptr(),
                    pso_hash_len: pso_id.len() as u64,
                    ..Default::default()
                };
                let mut rec = ArkVkPassReceiptC::default();
                assert_eq!(ark_vk_pipeline_submit_pass(handle, &sub, &mut rec), ARK_VK_OK);
                assert_eq!(rec.decision, PassEligibility::ShadowVerify as u32);
                assert_eq!(rec.executed_on_vulkan, 1);
                assert_eq!(rec.replaced_native, 0);
                assert_eq!(c_buf_to_str(&rec.spirv_hash).len(), 64);
                assert!(rec.vulkan_gpu_ms.is_finite() && rec.vulkan_gpu_ms >= 0.0);
            }
            assert_eq!(ark_vk_pipeline_destroy(handle), ARK_VK_OK);
            let _ = std::fs::remove_dir_all(&cache_dir);
        }
    }

    #[test]
    fn hardware_gpu_hard_rejects_unbound_real_resources_with_zero_vulkan_submits() {
        let mut handle = core::ptr::null_mut();
        let cache_dir = std::env::temp_dir()
            .join(format!("ark-vk-hw-guard-test-{}", std::process::id()))
            .to_string_lossy()
            .into_owned();
        // Default `allow_cpu_scratch == 0`: MUST NOT allocate BridgeScratchResources even on CPU.
        let cfg = ArkVkPipelineConfigC {
            enable_gpu: 1,
            validate_spirv: 1,
            allow_cpu_scratch: 0,
            cache_dir_utf8: cache_dir.as_ptr(),
            cache_dir_len: cache_dir.len() as u64,
            ..Default::default()
        };
        unsafe {
            assert_eq!(ark_vk_pipeline_create(&cfg, &mut handle), ARK_VK_OK);
            {
                let mut st = lock_recover(&(*handle).state);
                assert!(st.scratch.is_none(), "scratch must not allocate when allow_cpu_scratch=0");
                // Simulate a discrete hardware GPU (e.g. RTX 3070) and verify that even if a caller
                // tried to flip allow_cpu_scratch, `!is_cpu_device` structurally blocks scratch.
                st.is_cpu_device = false;
                st.allow_cpu_scratch = true;
            }

            // 1. Register real UE5/DXIL Compute + Graphics PSOs for ShadowVerify.
            let (cs_pso, cs_sig) = ("pso_hw_guard_cs", "RDG/HwGuardCompute#v1");
            let reg_cs = ArkVkPsoRegistrationC {
                pso_kind: ARK_VK_PSO_KIND_COMPUTE,
                desired_eligibility: PassEligibility::ShadowVerify as u32,
                pso_hash_utf8: cs_pso.as_ptr(),
                pso_hash_len: cs_pso.len() as u64,
                pass_signature_utf8: cs_sig.as_ptr(),
                pass_signature_len: cs_sig.len() as u64,
                vs_or_cs_dxil: FIXTURE_CS_ALU.as_ptr(),
                vs_or_cs_dxil_len: FIXTURE_CS_ALU.len() as u64,
                ..Default::default()
            };
            assert_eq!(ark_vk_pipeline_register_pso(handle, &reg_cs), ARK_VK_OK);

            let (gfx_pso, gfx_sig) = ("pso_hw_guard_gfx", "RDG/HwGuardBasePass#v1");
            let mut rt_fmts = [0u32; 8];
            rt_fmts[0] = 28;
            let reg_gfx = ArkVkPsoRegistrationC {
                pso_kind: ARK_VK_PSO_KIND_GRAPHICS,
                rt_count: 1,
                rt_dxgi_formats: rt_fmts,
                dsv_dxgi_format: 40,
                desired_eligibility: PassEligibility::ShadowVerify as u32,
                pso_hash_utf8: gfx_pso.as_ptr(),
                pso_hash_len: gfx_pso.len() as u64,
                pass_signature_utf8: gfx_sig.as_ptr(),
                pass_signature_len: gfx_sig.len() as u64,
                vs_or_cs_dxil: FIXTURE_VS_MAT.as_ptr(),
                vs_or_cs_dxil_len: FIXTURE_VS_MAT.len() as u64,
                ps_dxil: FIXTURE_PS_MAT.as_ptr(),
                ps_dxil_len: FIXTURE_PS_MAT.len() as u64,
                ..Default::default()
            };
            assert_eq!(ark_vk_pipeline_register_pso(handle, &reg_gfx), ARK_VK_OK);

            // 2. Submitting Compute with 0 bound resources on simulated hardware GPU -> HARD-REJECTED!
            let sub_cs = ArkVkPassSubmitC {
                frame_index: 10,
                pass_kind: ARK_VK_PSO_KIND_COMPUTE,
                dispatch_x: 4,
                pass_name_utf8: "HwGuardCompute".as_ptr(),
                pass_name_len: 14,
                pass_signature_utf8: cs_sig.as_ptr(),
                pass_signature_len: cs_sig.len() as u64,
                pso_hash_utf8: cs_pso.as_ptr(),
                pso_hash_len: cs_pso.len() as u64,
                ..Default::default()
            };
            let mut rec = ArkVkPassReceiptC::default();
            assert_eq!(
                ark_vk_pipeline_submit_pass(handle, &sub_cs, &mut rec),
                ARK_VK_ERR_UNBOUND_RESOURCE
            );
            assert_eq!(rec.decision, PassEligibility::NativeOnly as u32);
            assert_eq!(rec.fallback_reason, NativeFallbackReason::UnboundRealResource as u32);
            assert_eq!(rec.executed_on_vulkan, 0);
            assert_eq!(rec.replaced_native, 0);
            assert_eq!(rec.timeline_fence_value, 0);
            assert_eq!(c_buf_to_str(&rec.spirv_hash).len(), 64);

            // 3. Submitting Graphics with 0 bound resources on simulated hardware GPU -> HARD-REJECTED!
            let sub_gfx = ArkVkPassSubmitC {
                frame_index: 10,
                pass_kind: ARK_VK_PSO_KIND_GRAPHICS,
                width: 64,
                height: 64,
                pass_name_utf8: "HwGuardBasePass".as_ptr(),
                pass_name_len: 15,
                pass_signature_utf8: gfx_sig.as_ptr(),
                pass_signature_len: gfx_sig.len() as u64,
                pso_hash_utf8: gfx_pso.as_ptr(),
                pso_hash_len: gfx_pso.len() as u64,
                ..Default::default()
            };
            assert_eq!(
                ark_vk_pipeline_submit_pass(handle, &sub_gfx, &mut rec),
                ARK_VK_ERR_UNBOUND_RESOURCE
            );
            assert_eq!(rec.decision, PassEligibility::NativeOnly as u32);
            assert_eq!(rec.fallback_reason, NativeFallbackReason::UnboundRealResource as u32);
            assert_eq!(rec.executed_on_vulkan, 0);

            // 4. Partial / null-handle bound_resources -> STILL HARD-REJECTED with 0 submits!
            let bad_res = [ArkVkBoundResourceC {
                kind: ARK_VK_RESOURCE_KIND_UNIFORM_BUFFER,
                set: 0,
                binding: 0,
                array_element: 0,
                vk_handle: 0,
                offset_or_layout: 0,
                range_bytes: 256,
            }];
            let sub_cs_bad = ArkVkPassSubmitC {
                bound_resources: bad_res.as_ptr(),
                bound_resource_count: bad_res.len() as u32,
                ..sub_cs
            };
            assert_eq!(
                ark_vk_pipeline_submit_pass(handle, &sub_cs_bad, &mut rec),
                ARK_VK_ERR_UNBOUND_RESOURCE
            );
            assert_eq!(rec.fallback_reason, NativeFallbackReason::UnboundRealResource as u32);
            assert_eq!(
                lock_recover(&(*handle).state).vk_submit_count,
                0,
                "ZERO Vulkan queue submits may occur when real resources are missing or incomplete"
            );

            // 5. Supplying 100% real VkBuffer handles for every declared binding of FIXTURE_CS_ALU
            //    on the simulated hardware GPU (`is_cpu_device = false`, `scratch = None`) executes cleanly!
            let (real_bufs, real_bindings) = {
                let st = lock_recover(&(*handle).state);
                let ctx = st.ctx.as_ref().expect("vk ctx present");
                let cs_shader = match st.compiled_psos.get(cs_pso).expect("compiled CS") {
                    CompiledBridgePso::Compute { cs, .. } => cs,
                    _ => unreachable!(),
                };
                let mut bufs = Vec::new();
                let mut binds = Vec::new();
                for b in &cs_shader.bindings {
                    if b.vk_descriptor == VulkanDescriptorKind::PushConstants {
                        continue;
                    }
                    let (kind, usage) = match b.vk_descriptor {
                        VulkanDescriptorKind::UniformBuffer => (
                            ARK_VK_RESOURCE_KIND_UNIFORM_BUFFER,
                            vk::BufferUsageFlags::UNIFORM_BUFFER,
                        ),
                        VulkanDescriptorKind::StorageBuffer => (
                            ARK_VK_RESOURCE_KIND_STORAGE_BUFFER,
                            vk::BufferUsageFlags::STORAGE_BUFFER,
                        ),
                        other => panic!("unexpected descriptor kind in FIXTURE_CS_ALU: {other:?}"),
                    };
                    let buf = ctx.create_host_buffer(1024, usage).unwrap();
                    ctx.write_buffer_bytes(&buf, &[0u8; 1024]).unwrap();
                    binds.push(ArkVkBoundResourceC {
                        kind,
                        set: b.vk_set,
                        binding: b.vk_binding,
                        array_element: 0,
                        vk_handle: buf.buffer.as_raw(),
                        offset_or_layout: 0,
                        range_bytes: buf.size,
                    });
                    bufs.push(buf);
                }
                (bufs, binds)
            };
            assert!(!real_bindings.is_empty());
            let sub_cs_real = ArkVkPassSubmitC {
                bound_resources: real_bindings.as_ptr(),
                bound_resource_count: real_bindings.len() as u32,
                ..sub_cs
            };
            assert_eq!(ark_vk_pipeline_submit_pass(handle, &sub_cs_real, &mut rec), ARK_VK_OK);
            assert_eq!(rec.decision, PassEligibility::ShadowVerify as u32);
            assert_eq!(rec.fallback_reason, NativeFallbackReason::None as u32);
            assert_eq!(rec.executed_on_vulkan, 1);
            assert_eq!(rec.replaced_native, 0);
            assert_eq!(lock_recover(&(*handle).state).vk_submit_count, 1);

            {
                let st = lock_recover(&(*handle).state);
                let ctx = st.ctx.as_ref().unwrap();
                for buf in real_bufs {
                    ctx.destroy_buffer(buf);
                }
            }
            assert_eq!(ark_vk_pipeline_destroy(handle), ARK_VK_OK);
            let _ = std::fs::remove_dir_all(&cache_dir);
        }
    }
}

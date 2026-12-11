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

use ark_dxil_vk::dxil_container::{
    sha256_hex, ComponentType, DxilContainerReflection, ShaderModel, ShaderStage, SignatureElement,
};
use ark_dxil_vk::translator::{
    translate_dxil, BoundResource, ResourceClass, ResourceKind, TranslateOptions, TranslatedShader, VertexInputBinding,
    VulkanDescriptorKind,
};
use ark_dxil_vk::validate::validate_spirv;
use ark_swapchain_interop::d3d12_resource_import::{
    BufferUsageFlags, D3d12ResourceFormat, SharedD3d12BufferDesc, SharedD3d12TextureDesc, TextureDimension,
    TextureUsageFlags,
};
use ark_swapchain_interop::vk_import::{
    destroy_imported_buffer_on_device, destroy_imported_texture_on_device, import_win32_buffer_on_device,
    import_win32_texture_on_device, VkImportedBuffer, VkImportedTexture,
};
use ark_swapchain_interop::{AdapterLuid, SharedHandleKind};
use ash::vk;
use ash::vk::Handle as _;

use crate::device::{
    cmd_transition_image, DeviceError, GpuBuffer, GpuImage, ImageCreateDesc, SamplerSpec, TextureUploadSpec,
    VkDeviceContext,
};
use crate::executor::{
    ComputePassDesc, DrawCommand, ExternalAttachment, ExternalGraphicsPassDesc, GraphicsPassDesc, IndexBufferBinding,
    PassExecutor, PassTiming, RawBufferBinding, RawIndexBufferBinding, ResourceBinding,
};
use crate::manifest::{parse_rts0_blob, ManifestPsoKind, SampleDescManifest};
use crate::pass_router::{
    combine_stage_hashes, E010ReceiptRecord, NativeFallbackReason, PassCutoverRouter, PassEligibility,
    PassExecutionReceipt, PassRouteDecision, RegisteredPsoEntry,
};
use crate::pso_map::{
    compact_graphics_shaders, default_compute_pso, default_graphics_pso, format_bytes_per_pixel, format_has_depth,
    format_has_stencil, TranslatedComputePso, TranslatedGraphicsPso,
};

pub use crate::abi::{
    ArkVkBoundResourceC, ArkVkPassReceiptC, ArkVkPassSubmitC, ArkVkPipelineConfigC, ArkVkPsoRegistrationC,
    ArkVkResourceImportC, ARK_VK_DIRECT_CBV_BINDING_BASE, ARK_VK_DIRECT_SAMPLER_BINDING_BASE,
    ARK_VK_DIRECT_SRV_BINDING_BASE, ARK_VK_DIRECT_UAV_BINDING_BASE, ARK_VK_ERR_ABI_MISMATCH,
    ARK_VK_ERR_BUFFER_TOO_SMALL, ARK_VK_ERR_EXECUTION, ARK_VK_ERR_GPU_INIT, ARK_VK_ERR_INVALID_ARG,
    ARK_VK_ERR_NO_RECEIPT, ARK_VK_ERR_NULL_PTR, ARK_VK_ERR_PANIC, ARK_VK_ERR_PSO_MAP, ARK_VK_ERR_SHADER_TRANSLATE,
    ARK_VK_ERR_SPIRV_INVALID, ARK_VK_ERR_UNBOUND_RESOURCE, ARK_VK_IMPORT_KIND_BUFFER, ARK_VK_IMPORT_KIND_SAMPLER,
    ARK_VK_IMPORT_KIND_TEXTURE_2D, ARK_VK_IMPORT_KIND_TEXTURE_2D_ARRAY, ARK_VK_IMPORT_KIND_TEXTURE_3D,
    ARK_VK_MAX_PUSH_CONST_LEN, ARK_VK_OK, ARK_VK_PSO_FLAG_SPIRV_PASSTHROUGH, ARK_VK_PSO_KIND_COMPUTE,
    ARK_VK_PSO_KIND_GRAPHICS, ARK_VK_PSO_KIND_MESH, ARK_VK_RESOURCE_FLAG_IMPORTED_ID,
    ARK_VK_RESOURCE_KIND_DEPTH_TARGET, ARK_VK_RESOURCE_KIND_INDEX_BUFFER, ARK_VK_RESOURCE_KIND_MASK,
    ARK_VK_RESOURCE_KIND_RENDER_TARGET, ARK_VK_RESOURCE_KIND_SAMPLED_IMAGE, ARK_VK_RESOURCE_KIND_SAMPLER,
    ARK_VK_RESOURCE_KIND_STORAGE_BUFFER, ARK_VK_RESOURCE_KIND_STORAGE_IMAGE, ARK_VK_RESOURCE_KIND_STORAGE_TEXEL_BUFFER,
    ARK_VK_RESOURCE_KIND_UNIFORM_BUFFER, ARK_VK_RESOURCE_KIND_UNIFORM_TEXEL_BUFFER, ARK_VK_RESOURCE_KIND_VERTEX_BUFFER,
    PIPELINE_ABI_MAGIC, PIPELINE_ABI_VERSION,
};

const MAX_STR_LEN: usize = 4096;
const MAX_DXIL_LEN: usize = 32 * 1024 * 1024;
const MAX_PUSH_CONST_LEN: usize = ARK_VK_MAX_PUSH_CONST_LEN;
const MAX_BOUND_RESOURCES: usize = 1024;
const MAX_INITIAL_UPLOAD_BYTES: usize = 64 * 1024 * 1024;
const SCRATCH_CBV_BYTES: usize = 65_536;
const SCRATCH_SSBO_BYTES: usize = 65_536;
const SCRATCH_VERTEX_BYTES: usize = 65_536;
const MAX_DIRECT_DESCRIPTOR_ARRAY: u32 = 64;
const MAX_SHADOW_EXTENT: u32 = 256;
const MAX_SHADOW_DISPATCH_XY: u32 = 8;
const MAX_SHADOW_DISPATCH_Z: u32 = 4;
const MAX_SHADOW_INSTANCES: u32 = 4;
/// Environment variable naming the directory for same-frame ShadowVerify Vulkan PNGs
/// (`shadow_<seq>_vulkan.png`), read at pipeline creation (same process env as the host).
pub const ENV_REAL_SHADER_SHADOW_OUT: &str = "ASA_REAL_SHADER_SHADOW_OUT";
/// Hard cap on same-frame ShadowVerify PNGs written per pipeline handle.
const MAX_SHADOW_PNGS: u64 = 64;

/// Canonical same-frame shadow PNG file name for a Vulkan pass sequence number.
pub fn shadow_png_filename(seq: u64) -> String {
    format!("shadow_{seq}_vulkan.png")
}

/// Pure env resolution for the shadow PNG output directory (empty = disabled).
pub fn shadow_out_from_env_fn<F>(get: F) -> Option<PathBuf>
where
    F: Fn(&str) -> Option<String>,
{
    get(ENV_REAL_SHADER_SHADOW_OUT)
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
}

enum CompiledBridgePso {
    Graphics {
        pso: TranslatedGraphicsPso,
        vs: TranslatedShader,
        ps: Option<TranslatedShader>,
        /// Logical (HLSL `register_space`) -> physical Vulkan set map from
        /// Cov A descriptor-set compaction. Live hosts build
        /// `ArkVkBoundResourceC.set` from the raw root-signature space, so
        /// incoming sets must be remapped through this table before binding
        /// validation (identity for already-dense sets).
        set_remap: std::collections::BTreeMap<u32, u32>,
        /// Static root-signature samplers as `(phys_set, binding, spec)`.
        /// D3D12 static samplers need no heap descriptor natively; the bridge
        /// creates real `VkSampler`s from these specs at validation time.
        static_samplers: Vec<(u32, u32, SamplerSpec)>,
    },
    Compute {
        pso: TranslatedComputePso,
        cs: TranslatedShader,
        /// Logical -> physical set map (see `Graphics::set_remap`).
        set_remap: std::collections::BTreeMap<u32, u32>,
        /// Static samplers (see `Graphics::static_samplers`).
        static_samplers: Vec<(u32, u32, SamplerSpec)>,
    },
}

/// Maps a decoded D3D12 static sampler to a full Vulkan `SamplerSpec`.
fn sampler_spec_from_static(s: &crate::manifest::ParsedStaticSampler) -> SamplerSpec {
    fn filt(v: u32) -> vk::Filter {
        if v == 0 {
            vk::Filter::NEAREST
        } else {
            vk::Filter::LINEAR
        }
    }
    // D3D12_FILTER low bits encode MIN/MAG/MIP point-vs-linear; bit 0x40 = anisotropic.
    let aniso = (s.filter & 0x40) != 0;
    let (mag, min, mip) = if aniso {
        (vk::Filter::LINEAR, vk::Filter::LINEAR, vk::SamplerMipmapMode::LINEAR)
    } else {
        // Values: 0=N/N/N, 1=N/N/L, 2=N/L/N, 3=N/L/L, 4=L/N/N, 5=L/N/L, 6=L/L/N, 0x15=L/L/L approx.
        match s.filter & 0x3F {
            0 => (vk::Filter::NEAREST, vk::Filter::NEAREST, vk::SamplerMipmapMode::NEAREST),
            1 => (vk::Filter::NEAREST, vk::Filter::NEAREST, vk::SamplerMipmapMode::LINEAR),
            2 => (vk::Filter::LINEAR, vk::Filter::NEAREST, vk::SamplerMipmapMode::NEAREST),
            3 => (vk::Filter::LINEAR, vk::Filter::NEAREST, vk::SamplerMipmapMode::LINEAR),
            4 => (vk::Filter::NEAREST, vk::Filter::LINEAR, vk::SamplerMipmapMode::NEAREST),
            5 => (vk::Filter::NEAREST, vk::Filter::LINEAR, vk::SamplerMipmapMode::LINEAR),
            6 => (vk::Filter::LINEAR, vk::Filter::LINEAR, vk::SamplerMipmapMode::NEAREST),
            _ => (vk::Filter::LINEAR, vk::Filter::LINEAR, vk::SamplerMipmapMode::LINEAR),
        }
    };
    fn addr(v: u32) -> vk::SamplerAddressMode {
        match v {
            1 => vk::SamplerAddressMode::REPEAT,
            2 => vk::SamplerAddressMode::MIRRORED_REPEAT,
            4 => vk::SamplerAddressMode::CLAMP_TO_BORDER,
            5 => vk::SamplerAddressMode::MIRROR_CLAMP_TO_EDGE,
            _ => vk::SamplerAddressMode::CLAMP_TO_EDGE, // 3 = CLAMP
        }
    }
    let compare_op = if s.filter >= 0x80 || s.comparison_func != 0 {
        Some(match s.comparison_func {
            0 => vk::CompareOp::NEVER,
            1 => vk::CompareOp::LESS,
            2 => vk::CompareOp::EQUAL,
            3 => vk::CompareOp::LESS_OR_EQUAL,
            4 => vk::CompareOp::GREATER,
            5 => vk::CompareOp::NOT_EQUAL,
            6 => vk::CompareOp::GREATER_OR_EQUAL,
            _ => vk::CompareOp::ALWAYS,
        })
    } else {
        None
    };
    let _ = filt;
    SamplerSpec {
        mag_filter: mag,
        min_filter: min,
        mipmap_mode: mip,
        address_u: addr(s.address_u),
        address_v: addr(s.address_v),
        address_w: addr(s.address_w),
        mip_lod_bias: s.mip_lod_bias,
        max_anisotropy: if aniso && s.max_anisotropy > 0 {
            s.max_anisotropy as f32
        } else {
            1.0
        },
        compare_op,
        min_lod: s.min_lod,
        max_lod: if s.max_lod == 0.0 {
            vk::LOD_CLAMP_NONE
        } else {
            s.max_lod
        },
        border_color: vk::BorderColor::FLOAT_TRANSPARENT_BLACK,
    }
}

/// Builds `(phys_set, binding, spec)` for every static sampler in a decoded
/// root signature, applying the PSO's logical->physical set remap and the
/// VS/PS visibility expansion used by live binding construction.
fn static_sampler_bindings(
    decoded_rs: Option<&crate::manifest::DecodedRootSignature>,
    set_remap: &std::collections::BTreeMap<u32, u32>,
) -> Vec<(u32, u32, SamplerSpec)> {
    let mut out = Vec::new();
    let Some(rs) = decoded_rs else { return out };
    for s in &rs.static_samplers {
        let logical_sets: &[u32] = match s.shader_visibility {
            1 => &[s.register_space],
            5 => &[s.register_space.saturating_add(1)],
            _ => &[s.register_space, s.register_space.saturating_add(1)],
        };
        let spec = sampler_spec_from_static(s);
        for &ls in logical_sets {
            let phys = set_remap.get(&ls).copied().unwrap_or(ls);
            out.push((
                phys,
                ARK_VK_DIRECT_SAMPLER_BINDING_BASE.saturating_add(s.shader_register),
                spec,
            ));
        }
    }
    out
}

impl CompiledBridgePso {
    fn set_remap(&self) -> &std::collections::BTreeMap<u32, u32> {
        match self {
            CompiledBridgePso::Graphics { set_remap, .. } => set_remap,
            CompiledBridgePso::Compute { set_remap, .. } => set_remap,
        }
    }

    fn static_samplers(&self) -> &[(u32, u32, SamplerSpec)] {
        match self {
            CompiledBridgePso::Graphics { static_samplers, .. } => static_samplers,
            CompiledBridgePso::Compute { static_samplers, .. } => static_samplers,
        }
    }
}

/// Remaps incoming logical descriptor sets (`register_space`) to the compiled
/// PSO's physical Vulkan sets. A set absent from the map passes through
/// unchanged (identity fast-path for already-physical sets); attachment and
/// vertex/index bindings (slot-indexed, not descriptor sets) are untouched.
fn remap_bound_resource_sets(
    bound_resources: &mut [ArkVkBoundResourceC],
    set_remap: &std::collections::BTreeMap<u32, u32>,
) {
    if set_remap.is_empty() || set_remap.iter().all(|(&raw, &phys)| raw == phys) {
        return;
    }
    for r in bound_resources.iter_mut() {
        let base = r.kind & ARK_VK_RESOURCE_KIND_MASK;
        let is_descriptor = matches!(
            base,
            ARK_VK_RESOURCE_KIND_UNIFORM_BUFFER
                | ARK_VK_RESOURCE_KIND_STORAGE_BUFFER
                | ARK_VK_RESOURCE_KIND_SAMPLED_IMAGE
                | ARK_VK_RESOURCE_KIND_STORAGE_IMAGE
                | ARK_VK_RESOURCE_KIND_SAMPLER
                | ARK_VK_RESOURCE_KIND_UNIFORM_TEXEL_BUFFER
                | ARK_VK_RESOURCE_KIND_STORAGE_TEXEL_BUFFER
        );
        if is_descriptor {
            if let Some(&phys) = set_remap.get(&r.set) {
                r.set = phys;
            }
        }
    }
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
    /// `ARK_VK_PSO_FLAG_SPIRV_PASSTHROUGH`: slots carry raw SPIR-V, not DXIL.
    spirv_passthrough: bool,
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
    /// Real `VkBufferView`s over the CBV/SSBO scratch buffers (CPU scratch path only).
    uniform_texel_view: vk::BufferView,
    storage_texel_view: vk::BufferView,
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
        let ssbo_buf = ctx.create_host_buffer(SCRATCH_SSBO_BYTES as u64, vk::BufferUsageFlags::STORAGE_BUFFER)?;
        ctx.write_buffer_bytes(&ssbo_buf, &vec![0u8; SCRATCH_SSBO_BYTES])?;

        #[repr(C)]
        #[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
        struct DefaultVert {
            pos: [f32; 4],
            uv: [f32; 2],
            color: [f32; 4],
        }
        let verts = [
            DefaultVert {
                pos: [-1.0, -1.0, 0.25, 1.0],
                uv: [0.0, 0.0],
                color: [1.0; 4],
            },
            DefaultVert {
                pos: [1.0, -1.0, 0.25, 1.0],
                uv: [1.0, 0.0],
                color: [1.0; 4],
            },
            DefaultVert {
                pos: [1.0, 1.0, 0.25, 1.0],
                uv: [1.0, 1.0],
                color: [1.0; 4],
            },
            DefaultVert {
                pos: [-1.0, 1.0, 0.25, 1.0],
                uv: [0.0, 1.0],
                color: [1.0; 4],
            },
        ];
        let mut vb_bytes = vec![0u8; SCRATCH_VERTEX_BYTES];
        let vert_raw = bytemuck::cast_slice(&verts);
        vb_bytes[..vert_raw.len()].copy_from_slice(vert_raw);
        let vertex_buf = ctx.create_host_buffer(SCRATCH_VERTEX_BYTES as u64, vk::BufferUsageFlags::VERTEX_BUFFER)?;
        ctx.write_buffer_bytes(&vertex_buf, &vb_bytes)?;
        let indices: [u16; 6] = [0, 1, 2, 0, 2, 3];
        let index_buf = ctx.create_host_buffer(
            std::mem::size_of_val(&indices) as u64,
            vk::BufferUsageFlags::INDEX_BUFFER,
        )?;
        ctx.write_buffer(&index_buf, &indices)?;

        let px4 = [[0.5f32, 0.5, 0.5, 1.0]; 4];
        let px8 = [[0.5f32, 0.5, 0.5, 1.0]; 8];
        let ext2 = vk::Extent3D {
            width: 2,
            height: 2,
            depth: 1,
        };
        let ext3d = vk::Extent3D {
            width: 2,
            height: 2,
            depth: 2,
        };
        let tex_2d = Self::upload_rgba32f(
            ctx,
            vk::ImageType::TYPE_2D,
            vk::ImageViewType::TYPE_2D,
            ext2,
            1,
            vk::ImageUsageFlags::SAMPLED,
            vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
            &px4,
        )?;
        let tex_2d_array = Self::upload_rgba32f(
            ctx,
            vk::ImageType::TYPE_2D,
            vk::ImageViewType::TYPE_2D_ARRAY,
            ext2,
            2,
            vk::ImageUsageFlags::SAMPLED,
            vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
            &px8,
        )?;
        let tex_3d = Self::upload_rgba32f(
            ctx,
            vk::ImageType::TYPE_3D,
            vk::ImageViewType::TYPE_3D,
            ext3d,
            1,
            vk::ImageUsageFlags::SAMPLED,
            vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
            &px8,
        )?;
        let storage_img_2d = Self::upload_rgba32f(
            ctx,
            vk::ImageType::TYPE_2D,
            vk::ImageViewType::TYPE_2D,
            ext2,
            1,
            vk::ImageUsageFlags::STORAGE | vk::ImageUsageFlags::SAMPLED,
            vk::ImageLayout::GENERAL,
            &px4,
        )?;
        let storage_img_2d_array = Self::upload_rgba32f(
            ctx,
            vk::ImageType::TYPE_2D,
            vk::ImageViewType::TYPE_2D_ARRAY,
            ext2,
            2,
            vk::ImageUsageFlags::STORAGE | vk::ImageUsageFlags::SAMPLED,
            vk::ImageLayout::GENERAL,
            &px8,
        )?;
        let storage_img_3d = Self::upload_rgba32f(
            ctx,
            vk::ImageType::TYPE_3D,
            vk::ImageViewType::TYPE_3D,
            ext3d,
            1,
            vk::ImageUsageFlags::STORAGE | vk::ImageUsageFlags::SAMPLED,
            vk::ImageLayout::GENERAL,
            &px8,
        )?;
        let sampler = ctx.create_sampler(&SamplerSpec::nearest_clamp())?;
        let texel_view = |buf: vk::Buffer| -> Result<vk::BufferView, DeviceError> {
            let info = vk::BufferViewCreateInfo::default()
                .buffer(buf)
                .format(vk::Format::R32G32B32A32_SFLOAT)
                .offset(0)
                .range(vk::WHOLE_SIZE);
            unsafe { ctx.device.create_buffer_view(&info, None) }.map_err(|err| DeviceError::Vulkan {
                op: "create_buffer_view(scratch)",
                err,
            })
        };
        let uniform_texel_view = texel_view(cbv_buf.buffer)?;
        let storage_texel_view = texel_view(ssbo_buf.buffer)?;
        Ok(Self {
            cbv_buf,
            ssbo_buf,
            vertex_buf,
            index_buf,
            tex_2d,
            tex_2d_array,
            tex_3d,
            storage_img_2d,
            storage_img_2d_array,
            storage_img_3d,
            sampler,
            uniform_texel_view,
            storage_texel_view,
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
                                set: b.vk_set,
                                binding: 0,
                                array_element: 0,
                                view: self.storage_img_2d.view,
                                layout: vk::ImageLayout::GENERAL,
                            });
                        }
                        VulkanDescriptorKind::UniformBuffer => {
                            out.push(ResourceBinding::UniformBuffer {
                                set: b.vk_set,
                                binding: 0,
                                array_element: 0,
                                buffer: self.cbv_buf.buffer,
                                offset: 0,
                                range: self.cbv_buf.size,
                            });
                        }
                        VulkanDescriptorKind::Sampler => {
                            out.push(ResourceBinding::bindless_sampler(b.vk_set, 0, self.sampler));
                        }
                        VulkanDescriptorKind::UniformTexelBuffer => {
                            out.push(ResourceBinding::TexelBuffer {
                                set: b.vk_set,
                                binding: 0,
                                array_element: 0,
                                view: self.uniform_texel_view,
                                storage: false,
                            });
                        }
                        VulkanDescriptorKind::StorageTexelBuffer => {
                            out.push(ResourceBinding::TexelBuffer {
                                set: b.vk_set,
                                binding: 0,
                                array_element: 0,
                                view: self.storage_texel_view,
                                storage: true,
                            });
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
                            set: b.vk_set,
                            binding: b.vk_binding,
                            array_element: elem,
                            buffer: self.cbv_buf.buffer,
                            offset: 0,
                            range: self.cbv_buf.size,
                        }),
                        VulkanDescriptorKind::StorageBuffer => out.push(ResourceBinding::StorageBuffer {
                            set: b.vk_set,
                            binding: b.vk_binding,
                            array_element: elem,
                            buffer: self.ssbo_buf.buffer,
                            offset: 0,
                            range: self.ssbo_buf.size,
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
                                set: b.vk_set,
                                binding: b.vk_binding,
                                array_element: elem,
                                view: img.view,
                                layout: vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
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
                                set: b.vk_set,
                                binding: b.vk_binding,
                                array_element: elem,
                                view: img.view,
                                layout: vk::ImageLayout::GENERAL,
                            });
                        }
                        VulkanDescriptorKind::Sampler => out.push(ResourceBinding::Sampler {
                            set: b.vk_set,
                            binding: b.vk_binding,
                            array_element: elem,
                            sampler: self.sampler,
                        }),
                        VulkanDescriptorKind::UniformTexelBuffer => {
                            out.push(ResourceBinding::TexelBuffer {
                                set: b.vk_set,
                                binding: b.vk_binding,
                                array_element: elem,
                                view: self.uniform_texel_view,
                                storage: false,
                            });
                        }
                        VulkanDescriptorKind::StorageTexelBuffer => {
                            out.push(ResourceBinding::TexelBuffer {
                                set: b.vk_set,
                                binding: b.vk_binding,
                                array_element: elem,
                                view: self.storage_texel_view,
                                storage: true,
                            });
                        }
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
        unsafe {
            ctx.device.destroy_buffer_view(self.uniform_texel_view, None);
            ctx.device.destroy_buffer_view(self.storage_texel_view, None);
            ctx.device.destroy_sampler(self.sampler, None);
        }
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

enum ImportedVkResource {
    ExternalBuffer(VkImportedBuffer),
    ExternalTexture(VkImportedTexture),
    LocalBuffer(GpuBuffer),
    LocalTexture(GpuImage),
    Sampler(vk::Sampler),
    /// Lightweight metadata-only record when `enable_gpu == 0` (routing-only mode).
    MetadataOnly,
}

struct ImportedResourceEntry {
    generation: u64,
    resource: ImportedVkResource,
    format: vk::Format,
    aspect: vk::ImageAspectFlags,
    extent: vk::Extent3D,
    /// Vulkan sample count the image was created/imported with. `vkCmdCopyImage`
    /// requires src/dst sample counts to match; anything else kills the driver.
    samples: vk::SampleCountFlags,
    /// Vulkan usage flags the image was created/imported with (transfer preflight).
    usage: vk::ImageUsageFlags,
    /// Array layers of the image (base layer 0 must exist for mip-0 copies).
    array_layers: u32,
    size_bytes: u64,
    current_layout: vk::ImageLayout,
}

impl ImportedResourceEntry {
    fn as_buffer(&self) -> Option<(vk::Buffer, u64)> {
        match &self.resource {
            ImportedVkResource::ExternalBuffer(b) => Some((b.buffer, self.size_bytes)),
            ImportedVkResource::LocalBuffer(b) => Some((b.buffer, b.size)),
            _ => None,
        }
    }

    fn as_texture(
        &self,
    ) -> Option<(
        vk::Image,
        vk::ImageView,
        vk::Format,
        vk::ImageAspectFlags,
        vk::Extent3D,
        vk::ImageLayout,
    )> {
        match &self.resource {
            ImportedVkResource::ExternalTexture(t) => Some((
                t.image,
                t.view,
                self.format,
                self.aspect,
                self.extent,
                self.current_layout,
            )),
            ImportedVkResource::LocalTexture(img) => Some((
                img.image,
                img.view,
                img.format,
                img.aspect,
                img.extent,
                self.current_layout,
            )),
            _ => None,
        }
    }

    fn as_sampler(&self) -> Option<vk::Sampler> {
        match &self.resource {
            ImportedVkResource::Sampler(s) => Some(*s),
            _ => None,
        }
    }

    fn destroy(mut self, ctx: Option<&VkDeviceContext>) {
        let Some(ctx) = ctx else {
            return;
        };
        match &mut self.resource {
            ImportedVkResource::ExternalBuffer(buf) => unsafe {
                destroy_imported_buffer_on_device(&ctx.device, buf);
            },
            ImportedVkResource::ExternalTexture(tex) => unsafe {
                destroy_imported_texture_on_device(&ctx.device, tex);
            },
            ImportedVkResource::LocalBuffer(_) => {
                if let ImportedVkResource::LocalBuffer(buf) = self.resource {
                    ctx.destroy_buffer(buf);
                }
            }
            ImportedVkResource::LocalTexture(_) => {
                if let ImportedVkResource::LocalTexture(img) = self.resource {
                    ctx.destroy_image(img);
                }
            }
            ImportedVkResource::Sampler(s) => unsafe {
                ctx.device.destroy_sampler(*s, None);
            },
            ImportedVkResource::MetadataOnly => {}
        }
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
    imported_resources: HashMap<u64, ImportedResourceEntry>,
    scratch: Option<BridgeScratchResources>,
    executor: Option<PassExecutor>,
    ctx: Option<Arc<VkDeviceContext>>,
    /// Same-frame ShadowVerify PNG output directory (`ASA_REAL_SHADER_SHADOW_OUT`).
    shadow_out: Option<PathBuf>,
    shadow_png_count: u64,
}

/// Copy-relevant metadata for one resolved attachment (format/samples/usage/
/// extent/layers), captured at resolve time so `copy_image_mip0` can fail
/// closed BEFORE `vkQueueSubmit` instead of killing the driver.
#[derive(Clone, Copy, Debug)]
struct AttachmentCopyMeta {
    format: vk::Format,
    aspect: vk::ImageAspectFlags,
    extent: vk::Extent3D,
    samples: vk::SampleCountFlags,
    usage: vk::ImageUsageFlags,
    array_layers: u32,
}

struct ResolvedPassBindings {
    descriptors: Vec<ResourceBinding>,
    color_attachments: Vec<ExternalAttachment>,
    /// Per-color-attachment copy metadata, parallel to `color_attachments`.
    color_copy_meta: Vec<AttachmentCopyMeta>,
    depth_attachment: Option<ExternalAttachment>,
    /// Copy metadata for `depth_attachment` (parallel, `None` when absent).
    depth_copy_meta: Option<AttachmentCopyMeta>,
    vertex_buffers: Vec<RawBufferBinding>,
    index_buffer: Option<RawIndexBufferBinding>,
    /// Maximum safe `(width, height)` clamped to all imported attachment extents.
    attachment_max_extent: Option<(u32, u32)>,
    /// Imported texture IDs whose layout transitions to `GENERAL` upon pass execution.
    transitioned_texture_ids: Vec<u64>,
    /// `VkBufferView`s created for texel-buffer descriptors during this validation; the
    /// submit path destroys them immediately after execution (0 leaks).
    texel_views: Vec<vk::BufferView>,
    /// `VkSampler`s created for static-sampler bindings during this validation;
    /// destroyed by the submit path after execution (0 leaks).
    owned_samplers: Vec<vk::Sampler>,
}

fn expected_resource_kind(vk_desc: VulkanDescriptorKind) -> Option<u32> {
    match vk_desc {
        VulkanDescriptorKind::UniformBuffer => Some(ARK_VK_RESOURCE_KIND_UNIFORM_BUFFER),
        VulkanDescriptorKind::StorageBuffer => Some(ARK_VK_RESOURCE_KIND_STORAGE_BUFFER),
        VulkanDescriptorKind::SampledImage => Some(ARK_VK_RESOURCE_KIND_SAMPLED_IMAGE),
        VulkanDescriptorKind::StorageImage => Some(ARK_VK_RESOURCE_KIND_STORAGE_IMAGE),
        VulkanDescriptorKind::Sampler => Some(ARK_VK_RESOURCE_KIND_SAMPLER),
        VulkanDescriptorKind::UniformTexelBuffer => Some(ARK_VK_RESOURCE_KIND_UNIFORM_TEXEL_BUFFER),
        VulkanDescriptorKind::StorageTexelBuffer => Some(ARK_VK_RESOURCE_KIND_STORAGE_TEXEL_BUFFER),
        _ => None,
    }
}

/// Creates a real `VkBufferView` over a resolved buffer for one texel descriptor, honoring
/// `minTexelBufferOffsetAlignment` / `maxTexelBufferElements` and the format's texel-buffer
/// feature bit. Fails closed (Err) BEFORE any `vkQueueSubmit` on any mismatch.
#[allow(clippy::too_many_arguments)]
fn create_texel_buffer_view(
    ctx: &VkDeviceContext,
    r: &ArkVkBoundResourceC,
    imported_resources: &HashMap<u64, ImportedResourceEntry>,
    storage: bool,
    texel_views: &mut Vec<vk::BufferView>,
) -> Result<ResourceBinding, String> {
    // offset_or_layout packs byte offset (low 32) | raw VkFormat (high 32, 0 = default vec4f).
    let offset = (r.offset_or_layout & 0xFFFF_FFFF) as u64;
    let format_raw = (r.offset_or_layout >> 32) as u32;
    let format = if format_raw == 0 {
        vk::Format::R32G32B32A32_SFLOAT
    } else {
        vk::Format::from_raw(format_raw as i32)
    };
    let texel_bytes = format_bytes_per_pixel(format).ok_or_else(|| {
        format!(
            "unsupported texel buffer format {format:?} at set={} binding={}",
            r.set, r.binding
        )
    })? as u64;
    if texel_bytes == 0 {
        return Err(format!("zero-byte texel format {format:?}"));
    }
    let required_feature = if storage {
        vk::FormatFeatureFlags::STORAGE_TEXEL_BUFFER
    } else {
        vk::FormatFeatureFlags::UNIFORM_TEXEL_BUFFER
    };
    let props = unsafe {
        ctx.instance
            .get_physical_device_format_properties(ctx.physical_device, format)
    };
    if !props.buffer_features.contains(required_feature) {
        return Err(format!(
            "format {format:?} lacks {:?} feature for set={} binding={}",
            required_feature, r.set, r.binding
        ));
    }
    // Resolve the backing buffer with the same imported-ID semantics as uniform/storage.
    let probe = ArkVkBoundResourceC {
        offset_or_layout: offset,
        ..*r
    };
    let (buffer, buf_offset, total_range) = resolve_buffer_binding(&probe, imported_resources)?;
    debug_assert_eq!(buf_offset, offset);
    let align = ctx.limits.min_texel_buffer_offset_alignment.max(1);
    if buf_offset % align != 0 {
        return Err(format!(
            "texel buffer offset {buf_offset} not multiple of minTexelBufferOffsetAlignment {align} (set={} binding={})",
            r.set, r.binding
        ));
    }
    let range = (total_range / texel_bytes) * texel_bytes;
    if range == 0 {
        return Err(format!(
            "texel buffer range {total_range} smaller than one texel ({texel_bytes} B)"
        ));
    }
    let elements = range / texel_bytes;
    if elements > ctx.limits.max_texel_buffer_elements as u64 {
        return Err(format!(
            "texel buffer elements {elements} exceed maxTexelBufferElements {}",
            ctx.limits.max_texel_buffer_elements
        ));
    }
    let info = vk::BufferViewCreateInfo::default()
        .buffer(buffer)
        .format(format)
        .offset(buf_offset)
        .range(range);
    let view = unsafe { ctx.device.create_buffer_view(&info, None) }.map_err(|e| {
        format!(
            "vkCreateBufferView failed {e:?} for set={} binding={}",
            r.set, r.binding
        )
    })?;
    texel_views.push(view);
    Ok(ResourceBinding::TexelBuffer {
        set: r.set,
        binding: r.binding,
        array_element: r.array_element,
        view,
        storage,
    })
}

fn destroy_texel_buffer_views(ctx: &VkDeviceContext, views: Vec<vk::BufferView>) {
    for view in views {
        unsafe { ctx.device.destroy_buffer_view(view, None) };
    }
}

fn destroy_owned_samplers(ctx: &VkDeviceContext, samplers: Vec<vk::Sampler>) {
    for sampler in samplers {
        unsafe { ctx.device.destroy_sampler(sampler, None) };
    }
}

fn resolve_buffer_binding(
    r: &ArkVkBoundResourceC,
    imported_resources: &HashMap<u64, ImportedResourceEntry>,
) -> Result<(vk::Buffer, u64, u64), String> {
    let is_imported_id = (r.kind & ARK_VK_RESOURCE_FLAG_IMPORTED_ID) != 0;
    if r.vk_handle == 0 {
        return Err(format!(
            "unbound zero handle at set={} binding={} elem={} kind={}",
            r.set, r.binding, r.array_element, r.kind
        ));
    }
    if is_imported_id {
        let entry = imported_resources.get(&r.vk_handle).ok_or_else(|| {
            format!(
                "imported buffer resource_id={:#x} not found or evicted (set={} binding={})",
                r.vk_handle, r.set, r.binding
            )
        })?;
        let (buf, total_size) = entry.as_buffer().ok_or_else(|| {
            format!(
                "imported resource_id={:#x} is not a Vulkan buffer (set={} binding={})",
                r.vk_handle, r.set, r.binding
            )
        })?;
        let offset = r.offset_or_layout;
        if offset >= total_size {
            return Err(format!(
                "buffer offset {offset} >= size {total_size} for resource_id={:#x}",
                r.vk_handle
            ));
        }
        let range = if r.range_bytes == 0 {
            total_size - offset
        } else {
            r.range_bytes
        };
        if range == 0 || offset.saturating_add(range) > total_size {
            return Err(format!(
                "buffer range {offset}..+{} exceeds size {total_size} for resource_id={:#x}",
                range, r.vk_handle
            ));
        }
        Ok((buf, offset, range))
    } else {
        if r.range_bytes == 0 {
            return Err(format!(
                "zero-range raw buffer at set={} binding={} elem={}",
                r.set, r.binding, r.array_element
            ));
        }
        Ok((vk::Buffer::from_raw(r.vk_handle), r.offset_or_layout, r.range_bytes))
    }
}

fn convert_bound_resource(
    r: &ArkVkBoundResourceC,
    imported_resources: &HashMap<u64, ImportedResourceEntry>,
    ctx: Option<&VkDeviceContext>,
    texel_views: &mut Vec<vk::BufferView>,
) -> Result<ResourceBinding, String> {
    if r.vk_handle == 0 {
        return Err(format!(
            "unbound zero VkHandle at set={} binding={} elem={} kind={}",
            r.set, r.binding, r.array_element, r.kind
        ));
    }
    let base_kind = r.kind & ARK_VK_RESOURCE_KIND_MASK;
    let is_imported_id = (r.kind & ARK_VK_RESOURCE_FLAG_IMPORTED_ID) != 0;
    match base_kind {
        ARK_VK_RESOURCE_KIND_UNIFORM_BUFFER => {
            let (buffer, offset, range) = resolve_buffer_binding(r, imported_resources)?;
            Ok(ResourceBinding::UniformBuffer {
                set: r.set,
                binding: r.binding,
                array_element: r.array_element,
                buffer,
                offset,
                range,
            })
        }
        ARK_VK_RESOURCE_KIND_STORAGE_BUFFER => {
            let (buffer, offset, range) = resolve_buffer_binding(r, imported_resources)?;
            Ok(ResourceBinding::StorageBuffer {
                set: r.set,
                binding: r.binding,
                array_element: r.array_element,
                buffer,
                offset,
                range,
            })
        }
        ARK_VK_RESOURCE_KIND_SAMPLED_IMAGE => {
            let (view, default_layout) = if is_imported_id {
                let entry = imported_resources.get(&r.vk_handle).ok_or_else(|| {
                    format!(
                        "imported sampled image resource_id={:#x} not found or evicted",
                        r.vk_handle
                    )
                })?;
                let (_, view, _, _, _, cur_layout) = entry
                    .as_texture()
                    .ok_or_else(|| format!("imported resource_id={:#x} is not a Vulkan texture", r.vk_handle))?;
                let layout = if cur_layout == vk::ImageLayout::UNDEFINED {
                    vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL
                } else {
                    cur_layout
                };
                (view, layout)
            } else {
                (
                    vk::ImageView::from_raw(r.vk_handle),
                    vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                )
            };
            Ok(ResourceBinding::SampledImage {
                set: r.set,
                binding: r.binding,
                array_element: r.array_element,
                view,
                layout: if r.offset_or_layout == 0 {
                    default_layout
                } else {
                    vk::ImageLayout::from_raw(r.offset_or_layout as i32)
                },
            })
        }
        ARK_VK_RESOURCE_KIND_STORAGE_IMAGE => {
            let (view, default_layout) = if is_imported_id {
                let entry = imported_resources.get(&r.vk_handle).ok_or_else(|| {
                    format!(
                        "imported storage image resource_id={:#x} not found or evicted",
                        r.vk_handle
                    )
                })?;
                let (_, view, _, _, _, _) = entry
                    .as_texture()
                    .ok_or_else(|| format!("imported resource_id={:#x} is not a Vulkan texture", r.vk_handle))?;
                (view, vk::ImageLayout::GENERAL)
            } else {
                (vk::ImageView::from_raw(r.vk_handle), vk::ImageLayout::GENERAL)
            };
            Ok(ResourceBinding::StorageImage {
                set: r.set,
                binding: r.binding,
                array_element: r.array_element,
                view,
                layout: if r.offset_or_layout == 0 {
                    default_layout
                } else {
                    vk::ImageLayout::from_raw(r.offset_or_layout as i32)
                },
            })
        }
        ARK_VK_RESOURCE_KIND_UNIFORM_TEXEL_BUFFER => {
            let ctx = ctx.ok_or_else(|| "texel buffer binding requires a live Vulkan device (no ctx)".to_owned())?;
            // Bindless texel heaps land at binding 0; create_texel_buffer_view uses r.binding.
            create_texel_buffer_view(ctx, r, imported_resources, false, texel_views)
        }
        ARK_VK_RESOURCE_KIND_STORAGE_TEXEL_BUFFER => {
            let ctx = ctx.ok_or_else(|| "texel buffer binding requires a live Vulkan device (no ctx)".to_owned())?;
            create_texel_buffer_view(ctx, r, imported_resources, true, texel_views)
        }
        ARK_VK_RESOURCE_KIND_SAMPLER => {
            let sampler = if is_imported_id {
                let entry = imported_resources
                    .get(&r.vk_handle)
                    .ok_or_else(|| format!("imported sampler resource_id={:#x} not found or evicted", r.vk_handle))?;
                entry
                    .as_sampler()
                    .ok_or_else(|| format!("imported resource_id={:#x} is not a Vulkan sampler", r.vk_handle))?
            } else {
                vk::Sampler::from_raw(r.vk_handle)
            };
            Ok(ResourceBinding::Sampler {
                set: r.set,
                binding: r.binding,
                array_element: r.array_element,
                sampler,
            })
        }
        other => Err(format!("non-descriptor resource kind {other}")),
    }
}

fn resolve_attachment_binding(
    r: &ArkVkBoundResourceC,
    imported_resources: &HashMap<u64, ImportedResourceEntry>,
    expected_format: vk::Format,
    is_depth: bool,
) -> Result<(ExternalAttachment, Option<(u32, u32)>, Option<u64>, AttachmentCopyMeta), String> {
    if r.vk_handle == 0 {
        return Err("attachment has null VkHandle / resource_id".to_owned());
    }
    let is_imported_id = (r.kind & ARK_VK_RESOURCE_FLAG_IMPORTED_ID) != 0;
    let load_op = if r.offset_or_layout == 1 {
        vk::AttachmentLoadOp::LOAD
    } else {
        vk::AttachmentLoadOp::CLEAR
    };
    if is_imported_id {
        let entry = imported_resources.get(&r.vk_handle).ok_or_else(|| {
            format!(
                "imported {} attachment resource_id={:#x} not found or evicted",
                if is_depth { "depth" } else { "color" },
                r.vk_handle
            )
        })?;
        let (image, view, fmt, aspect, extent, cur_layout) = entry.as_texture().ok_or_else(|| {
            format!(
                "imported attachment resource_id={:#x} is not a Vulkan texture",
                r.vk_handle
            )
        })?;
        if fmt != expected_format {
            return Err(format!(
                "imported {} attachment resource_id={:#x} format {fmt:?} != PSO format {expected_format:?}",
                if is_depth { "depth" } else { "color" },
                r.vk_handle
            ));
        }
        let att = ExternalAttachment {
            image,
            view,
            format: fmt,
            aspect,
            initial_layout: if load_op == vk::AttachmentLoadOp::CLEAR && cur_layout == vk::ImageLayout::UNDEFINED {
                vk::ImageLayout::UNDEFINED
            } else {
                cur_layout
            },
            final_layout: vk::ImageLayout::GENERAL,
            load_op,
        };
        let meta = AttachmentCopyMeta {
            format: fmt,
            aspect,
            extent,
            samples: entry.samples,
            usage: entry.usage,
            array_layers: entry.array_layers,
        };
        Ok((att, Some((extent.width, extent.height)), Some(r.vk_handle), meta))
    } else {
        let att = ExternalAttachment {
            image: vk::Image::null(),
            view: vk::ImageView::from_raw(r.vk_handle),
            format: expected_format,
            aspect: if is_depth {
                vk::ImageAspectFlags::DEPTH
            } else {
                vk::ImageAspectFlags::COLOR
            },
            initial_layout: if is_depth {
                vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL
            } else {
                vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL
            },
            final_layout: if is_depth {
                vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL
            } else {
                vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL
            },
            load_op,
        };
        // Raw (non-imported) attachments carry no trustworthy copy metadata:
        // zero extent + empty usage make any mip-0 copy preflight fail closed.
        let meta = AttachmentCopyMeta {
            format: expected_format,
            aspect: att.aspect,
            extent: vk::Extent3D {
                width: 0,
                height: 0,
                depth: 1,
            },
            samples: vk::SampleCountFlags::TYPE_1,
            usage: vk::ImageUsageFlags::empty(),
            array_layers: 1,
        };
        Ok((att, None, None, meta))
    }
}

/// Validates and resolves EVERY shader-declared binding (and for graphics passes, every color RT,
/// DSV, vertex buffer slot, and optional index buffer) against imported or raw Vulkan handles in
/// `bound_resources`. Fails closed with a descriptive reason BEFORE `vkQueueSubmit` if anything
/// is missing, evicted, null, or type-mismatched.
fn validate_real_pass_bindings(
    compiled: &CompiledBridgePso,
    bound_resources: &[ArkVkBoundResourceC],
    imported_resources: &HashMap<u64, ImportedResourceEntry>,
    ctx: Option<&VkDeviceContext>,
) -> Result<ResolvedPassBindings, String> {
    let mut texel_views: Vec<vk::BufferView> = Vec::new();
    let mut owned_samplers: Vec<vk::Sampler> = Vec::new();
    let result = validate_real_pass_bindings_inner(
        compiled,
        bound_resources,
        imported_resources,
        ctx,
        &mut texel_views,
        &mut owned_samplers,
    );
    match result {
        Ok(mut resolved) => {
            resolved.texel_views = texel_views;
            resolved.owned_samplers = owned_samplers;
            Ok(resolved)
        }
        Err(e) => {
            // Fail-closed BEFORE vkQueueSubmit: destroy any views created so far (0 leaks).
            if let Some(ctx) = ctx {
                destroy_texel_buffer_views(ctx, texel_views);
                destroy_owned_samplers(ctx, owned_samplers);
            }
            Err(e)
        }
    }
}

fn validate_real_pass_bindings_inner(
    compiled: &CompiledBridgePso,
    bound_resources: &[ArkVkBoundResourceC],
    imported_resources: &HashMap<u64, ImportedResourceEntry>,
    ctx: Option<&VkDeviceContext>,
    texel_views: &mut Vec<vk::BufferView>,
    owned_samplers: &mut Vec<vk::Sampler>,
) -> Result<ResolvedPassBindings, String> {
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

    // Bounded diagnostic: first 2 validations dump expected bindings (live triage).
    {
        use std::sync::atomic::{AtomicU64, Ordering as AOrd};
        static BINDING_DUMP: AtomicU64 = AtomicU64::new(0);
        let n = BINDING_DUMP.fetch_add(1, AOrd::AcqRel);
        if n < 2 {
            for (si, shader) in shaders.iter().enumerate() {
                for b in &shader.bindings {
                    eprintln!(
                        "ark_vk_pipeline expected_bindings shader#{si} kind={:?} set={} binding={} bindless={} range={} d3d_space={} d3d_reg={} class={:?}",
                        b.vk_descriptor,
                        b.vk_set,
                        b.vk_binding,
                        b.is_bindless_heap,
                        b.range_size,
                        b.d3d_space,
                        b.d3d_register,
                        b.class
                    );
                }
            }
            for (i, r) in bound_resources.iter().enumerate() {
                eprintln!(
                    "ark_vk_pipeline bound[{i}] kind={} set={} binding={} elem={} handle={:#x}",
                    r.kind, r.set, r.binding, r.array_element, r.vk_handle
                );
            }
        }
    }

    let mut descriptors = Vec::new();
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
                    .filter(|r| (r.kind & ARK_VK_RESOURCE_KIND_MASK) == exp_kind && r.set == b.vk_set)
                {
                    descriptors.push(convert_bound_resource(r, imported_resources, ctx, texel_views)?);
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
                    (r.kind & ARK_VK_RESOURCE_KIND_MASK) == exp_kind
                        && r.set == b.vk_set
                        && r.binding == b.vk_binding
                        && r.array_element == elem
                }) else {
                    // Static root-signature samplers are not heap resources:
                    // satisfy from the PSO's decoded static sampler spec by
                    // creating a real VkSampler (destroyed after execution).
                    if exp_kind == ARK_VK_RESOURCE_KIND_SAMPLER {
                        if let Some(&(_, _, spec)) = compiled
                            .static_samplers()
                            .iter()
                            .find(|(s, bind, _)| *s == b.vk_set && *bind == b.vk_binding)
                        {
                            let Some(c) = ctx else {
                                return Err(format!(
                                    "missing real imported {:?} at set={} binding={} elem={} (static sampler requires Vulkan context)",
                                    b.vk_descriptor, b.vk_set, b.vk_binding, elem
                                ));
                            };
                            let sampler = c.create_sampler(&spec).map_err(|e| {
                                format!(
                                    "static sampler create failed at set={} binding={}: {e}",
                                    b.vk_set, b.vk_binding
                                )
                            })?;
                            owned_samplers.push(sampler);
                            descriptors.push(ResourceBinding::Sampler {
                                set: b.vk_set,
                                binding: b.vk_binding,
                                array_element: elem,
                                sampler,
                            });
                            continue;
                        }
                    }
                    return Err(format!(
                        "missing real imported {:?} at set={} binding={} elem={}",
                        b.vk_descriptor, b.vk_set, b.vk_binding, elem
                    ));
                };
                descriptors.push(convert_bound_resource(found, imported_resources, ctx, texel_views)?);
            }
        }
    }

    let mut color_attachments = Vec::new();
    let mut color_copy_meta = Vec::new();
    let mut depth_attachment = None;
    let mut depth_copy_meta = None;
    let mut vertex_buffers = Vec::new();
    let mut index_buffer = None;
    let mut attachment_max_extent: Option<(u32, u32)> = None;
    let mut transitioned_texture_ids = Vec::new();

    if let CompiledBridgePso::Graphics { pso, .. } = compiled {
        let mut clamp_extent = |ext: Option<(u32, u32)>| {
            if let Some((w, h)) = ext {
                attachment_max_extent = Some(match attachment_max_extent {
                    Some((cw, ch)) => (cw.min(w), ch.min(h)),
                    None => (w, h),
                });
            }
        };

        for (rt_idx, &expected_fmt) in pso.color_attachment_formats.iter().enumerate() {
            let Some(found_rt) = bound_resources.iter().find(|r| {
                (r.kind & ARK_VK_RESOURCE_KIND_MASK) == ARK_VK_RESOURCE_KIND_RENDER_TARGET && r.set == rt_idx as u32
            }) else {
                return Err(format!(
                    "missing real imported render target attachment for RT[{rt_idx}]"
                ));
            };
            let (att, ext, tex_id, meta) =
                resolve_attachment_binding(found_rt, imported_resources, expected_fmt, false)?;
            clamp_extent(ext);
            if let Some(id) = tex_id {
                transitioned_texture_ids.push(id);
            }
            color_attachments.push(att);
            color_copy_meta.push(meta);
        }

        if pso.depth_attachment_format != vk::Format::UNDEFINED {
            let Some(found_dsv) = bound_resources
                .iter()
                .find(|r| (r.kind & ARK_VK_RESOURCE_KIND_MASK) == ARK_VK_RESOURCE_KIND_DEPTH_TARGET)
            else {
                return Err("missing real imported depth-stencil target attachment".to_owned());
            };
            let (att, ext, tex_id, meta) =
                resolve_attachment_binding(found_dsv, imported_resources, pso.depth_attachment_format, true)?;
            clamp_extent(ext);
            if let Some(id) = tex_id {
                transitioned_texture_ids.push(id);
            }
            depth_attachment = Some(att);
            depth_copy_meta = Some(meta);
        }

        if !pso.vertex_bindings.is_empty() {
            let max_slot = pso.vertex_bindings.iter().map(|vb| vb.binding).max().unwrap_or(0);
            let mut slot_map: HashMap<u32, RawBufferBinding> = HashMap::new();
            for vb in &pso.vertex_bindings {
                let Some(found_vb) = bound_resources.iter().find(|r| {
                    (r.kind & ARK_VK_RESOURCE_KIND_MASK) == ARK_VK_RESOURCE_KIND_VERTEX_BUFFER && r.set == vb.binding
                }) else {
                    return Err(format!(
                        "missing real imported vertex buffer for VB slot {}",
                        vb.binding
                    ));
                };
                let (buffer, offset, _) = resolve_buffer_binding(found_vb, imported_resources)?;
                slot_map.insert(vb.binding, RawBufferBinding { buffer, offset });
            }
            for slot in 0..=max_slot {
                if let Some(binding) = slot_map.get(&slot) {
                    vertex_buffers.push(*binding);
                } else {
                    return Err(format!(
                        "non-contiguous vertex buffer slot {slot} missing in bound_resources"
                    ));
                }
            }
        }

        if let Some(found_ib) = bound_resources
            .iter()
            .find(|r| (r.kind & ARK_VK_RESOURCE_KIND_MASK) == ARK_VK_RESOURCE_KIND_INDEX_BUFFER)
        {
            let (buffer, offset, _) = resolve_buffer_binding(found_ib, imported_resources)?;
            let index_type = if found_ib.array_element == 42 {
                vk::IndexType::UINT32
            } else {
                vk::IndexType::UINT16
            };
            index_buffer = Some(RawIndexBufferBinding {
                buffer,
                offset,
                index_type,
            });
        }
    }

    Ok(ResolvedPassBindings {
        descriptors,
        color_attachments,
        color_copy_meta,
        depth_attachment,
        depth_copy_meta,
        vertex_buffers,
        index_buffer,
        attachment_max_extent,
        transitioned_texture_ids,
        texel_views: Vec::new(),
        owned_samplers: Vec::new(),
    })
}

/// Full preflight description of one mip-0 attachment seed copy.
#[derive(Clone, Copy, Debug)]
struct CopyImageMip0Desc {
    src: AttachmentCopyMeta,
    dst: AttachmentCopyMeta,
    src_layout: vk::ImageLayout,
    width: u32,
    height: u32,
}

/// Marker returned by [`plan_copy_image_mip0`] on success: the only legal
/// seed transfer is a plain `vkCmdCopyImage` between equal-sample-count
/// images (see the planner for why resolve is never submitted).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum CopyImageMip0Plan {
    Copy,
}

/// Canonical aspect a format carries (mirrors `device::create_image`).
fn canonical_format_aspect(fmt: vk::Format) -> vk::ImageAspectFlags {
    if format_has_depth(fmt) {
        let mut a = vk::ImageAspectFlags::DEPTH;
        if format_has_stencil(fmt) {
            a |= vk::ImageAspectFlags::STENCIL;
        }
        a
    } else {
        vk::ImageAspectFlags::COLOR
    }
}

/// Block-compressed texel block extent, or `None` for uncompressed formats.
fn bc_block_extent(fmt: vk::Format) -> Option<(u32, u32)> {
    use vk::Format as F;
    match fmt {
        F::BC1_RGB_UNORM_BLOCK
        | F::BC1_RGB_SRGB_BLOCK
        | F::BC1_RGBA_UNORM_BLOCK
        | F::BC1_RGBA_SRGB_BLOCK
        | F::BC2_UNORM_BLOCK
        | F::BC2_SRGB_BLOCK
        | F::BC3_UNORM_BLOCK
        | F::BC3_SRGB_BLOCK
        | F::BC4_UNORM_BLOCK
        | F::BC4_SNORM_BLOCK
        | F::BC5_UNORM_BLOCK
        | F::BC5_SNORM_BLOCK
        | F::BC6H_UFLOAT_BLOCK
        | F::BC6H_SFLOAT_BLOCK
        | F::BC7_UNORM_BLOCK
        | F::BC7_SRGB_BLOCK => Some((4, 4)),
        _ => None,
    }
}

/// Pure `vkCmdCopyImage`/`vkCmdResolveImage` validity preflight. Every rule
/// here is a hard Vulkan validity requirement on real NVIDIA-class drivers:
/// submitting a violation returns `ERROR_DEVICE_LOST` and wedges the context,
/// so a mismatch MUST fail closed BEFORE any submit (native D3D12 fallback
/// keeps correct pixels; the shadow pass is simply not executed).
fn plan_copy_image_mip0(desc: &CopyImageMip0Desc) -> Result<CopyImageMip0Plan, String> {
    let (s, d) = (&desc.src, &desc.dst);
    if desc.width == 0 || desc.height == 0 {
        return Err(format!(
            "copy_image_mip0 preflight: zero extent {}x{}",
            desc.width, desc.height
        ));
    }
    if s.format == vk::Format::UNDEFINED || d.format == vk::Format::UNDEFINED {
        return Err(format!(
            "copy_image_mip0 preflight: UNDEFINED format (src={:?} dst={:?})",
            s.format, d.format
        ));
    }
    if s.format != d.format {
        return Err(format!(
            "copy_image_mip0 preflight: format mismatch src={:?} dst={:?}",
            s.format, d.format
        ));
    }
    let canonical = canonical_format_aspect(s.format);
    if s.aspect != canonical || d.aspect != canonical {
        return Err(format!(
            "copy_image_mip0 preflight: aspect mismatch for {:?} (src={:?} dst={:?}, canonical={canonical:?})",
            s.format, s.aspect, d.aspect
        ));
    }
    if desc.src_layout == vk::ImageLayout::UNDEFINED {
        return Err("copy_image_mip0 preflight: src layout is UNDEFINED".to_owned());
    }
    if !s.usage.contains(vk::ImageUsageFlags::TRANSFER_SRC) {
        return Err(format!(
            "copy_image_mip0 preflight: src usage {:?} lacks TRANSFER_SRC",
            s.usage
        ));
    }
    if !d.usage.contains(vk::ImageUsageFlags::TRANSFER_DST) {
        return Err(format!(
            "copy_image_mip0 preflight: dst usage {:?} lacks TRANSFER_DST",
            d.usage
        ));
    }
    if s.array_layers == 0 || d.array_layers == 0 {
        return Err(format!(
            "copy_image_mip0 preflight: zero array layers (src={} dst={})",
            s.array_layers, d.array_layers
        ));
    }
    if s.extent.depth == 0 || d.extent.depth == 0 {
        return Err(format!(
            "copy_image_mip0 preflight: zero extent depth (src={:?} dst={:?})",
            s.extent, d.extent
        ));
    }
    if desc.width > s.extent.width
        || desc.height > s.extent.height
        || desc.width > d.extent.width
        || desc.height > d.extent.height
    {
        return Err(format!(
            "copy_image_mip0 preflight: copy {}x{} exceeds src {:?} or dst {:?}",
            desc.width, desc.height, s.extent, d.extent
        ));
    }
    if let Some((bw, bh)) = bc_block_extent(s.format) {
        if desc.width % bw != 0 || desc.height % bh != 0 {
            return Err(format!(
                "copy_image_mip0 preflight: BC extent {}x{} not block-aligned to {bw}x{bh} for {:?}",
                desc.width, desc.height, s.format
            ));
        }
    }
    let (ss, ds) = (s.samples.as_raw(), d.samples.as_raw());
    if ss == ds {
        return Ok(CopyImageMip0Plan::Copy);
    }
    // Any sample-count mismatch fails closed BEFORE submit. A plain copy
    // across different sample counts is invalid Vulkan (the driver returns
    // ERROR_DEVICE_LOST), and `vkCmdResolveImage` from a D3D12-imported MSAA
    // image deadlocks the NVIDIA driver in the fence wait (live rung
    // seq=0..20 froze at the first MSAA LOAD attachment, 2026-12-11). The
    // shadow executor degrades to a CLEAR-seeded offscreen attachment.
    Err(format!(
        "copy_image_mip0 preflight: sample count mismatch src={ss} dst={ds} for {:?} (fail closed before submit)",
        s.format
    ))
}

/// Bounded fence wait for a mip-0 seed copy. The generic one-shot helper
/// waits forever (`u64::MAX`); a cross-API-stalled transfer (imported D3D12
/// image touched while D3D12 GPU work is still in flight) would wedge the
/// recording thread until the driver watchdog kills the device
/// (`ERROR_DEVICE_LOST`). 2 s is orders of magnitude beyond a real copy yet
/// degrades to a CLEAR seed long before any driver timeout.
const COPY_IMAGE_MIP0_WAIT_TIMEOUT_NS: u64 = 2_000_000_000;

/// Maps a bounded fence-wait outcome: success passes, a timeout becomes a
/// fail-closed seed error (caller degrades to CLEAR), any other Vulkan
/// result surfaces verbatim.
fn classify_copy_fence_wait(res: Result<(), vk::Result>) -> Result<(), String> {
    match res {
        Ok(()) => Ok(()),
        Err(vk::Result::TIMEOUT) => Err(format!(
            "copy_image_mip0 fence wait timed out after {} ms (cross-API sync hazard suspected; fail closed before submit-deadlock)",
            COPY_IMAGE_MIP0_WAIT_TIMEOUT_NS / 1_000_000
        )),
        Err(e) => Err(format!("copy_image_mip0 fence wait failed: {e:?}")),
    }
}

/// One-shot submit with a bounded fence wait (see
/// [`COPY_IMAGE_MIP0_WAIT_TIMEOUT_NS`]). On timeout the command buffer and
/// fence are intentionally leaked (destroying a still-pending fence is
/// invalid Vulkan); the device is presumed lost and later submits fail
/// closed natively instead of hanging the host thread.
fn submit_copy_image_bounded<F>(ctx: &VkDeviceContext, record: F) -> Result<(), String>
where
    F: FnOnce(vk::CommandBuffer) -> Result<(), DeviceError>,
{
    let alloc = vk::CommandBufferAllocateInfo::default()
        .command_pool(ctx.cmd_pool)
        .level(vk::CommandBufferLevel::PRIMARY)
        .command_buffer_count(1);
    let cmd = unsafe { ctx.device.allocate_command_buffers(&alloc) }
        .map_err(|e| format!("copy_image_mip0 allocate_command_buffers failed: {e:?}"))?[0];
    let begin = vk::CommandBufferBeginInfo::default().flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT);
    unsafe { ctx.device.begin_command_buffer(cmd, &begin) }
        .map_err(|e| format!("copy_image_mip0 begin_command_buffer failed: {e:?}"))?;
    if let Err(e) = record(cmd) {
        unsafe {
            let _ = ctx.device.end_command_buffer(cmd);
            ctx.device.free_command_buffers(ctx.cmd_pool, &[cmd]);
        }
        return Err(format!("copy_image_mip0 record failed: {e}"));
    }
    unsafe { ctx.device.end_command_buffer(cmd) }
        .map_err(|e| format!("copy_image_mip0 end_command_buffer failed: {e:?}"))?;
    let fence = unsafe { ctx.device.create_fence(&vk::FenceCreateInfo::default(), None) }
        .map_err(|e| format!("copy_image_mip0 create_fence failed: {e:?}"))?;
    let submit = vk::SubmitInfo::default().command_buffers(std::slice::from_ref(&cmd));
    if let Err(e) = unsafe { ctx.device.queue_submit(ctx.queue, &[submit], fence) } {
        unsafe {
            ctx.device.destroy_fence(fence, None);
            ctx.device.free_command_buffers(ctx.cmd_pool, &[cmd]);
        }
        return Err(format!("copy_image_mip0 queue_submit failed: {e:?}"));
    }
    let waited = classify_copy_fence_wait(unsafe {
        ctx.device
            .wait_for_fences(&[fence], true, COPY_IMAGE_MIP0_WAIT_TIMEOUT_NS)
    });
    match waited {
        Ok(()) => {
            unsafe {
                ctx.device.destroy_fence(fence, None);
                ctx.device.free_command_buffers(ctx.cmd_pool, &[cmd]);
            }
            Ok(())
        }
        Err(e) => {
            eprintln!("ark_vk_pipeline: {e}; leaking pending copy cmd/fence (device presumed lost)");
            Err(e)
        }
    }
}

/// Copies `width`×`height` of mip 0 from `src_image` (restored to
/// `desc.src_layout` afterwards) into `dst_image` (left in `GENERAL`). Used to
/// seed ShadowVerify offscreen attachments with the imported RT/DSV contents
/// for `LOAD` passes without ever writing the live RT. Runs the pure
/// preflight plus a device format-feature gate BEFORE submitting.
fn copy_image_mip0(
    ctx: &VkDeviceContext,
    src_image: vk::Image,
    dst_image: vk::Image,
    desc: &CopyImageMip0Desc,
) -> Result<(), String> {
    let plan = plan_copy_image_mip0(desc)?;
    let (aspect, width, height, src_layout) = (desc.src.aspect, desc.width, desc.height, desc.src_layout);
    let props = unsafe {
        ctx.instance
            .get_physical_device_format_properties(ctx.physical_device, desc.src.format)
    };
    let feats = props.optimal_tiling_features;
    if !feats.contains(vk::FormatFeatureFlags::TRANSFER_SRC) || !feats.contains(vk::FormatFeatureFlags::TRANSFER_DST) {
        return Err(format!(
            "copy_image_mip0 preflight: format {:?} lacks TRANSFER_SRC/TRANSFER_DST optimal features ({feats:?})",
            desc.src.format
        ));
    }
    let src_range = vk::ImageSubresourceRange {
        aspect_mask: aspect,
        base_mip_level: 0,
        level_count: 1,
        base_array_layer: 0,
        layer_count: 1,
    };
    submit_copy_image_bounded(ctx, |cmd| {
        cmd_transition_image(
            &ctx.device,
            cmd,
            src_image,
            src_range,
            src_layout,
            vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
            vk::AccessFlags::MEMORY_READ | vk::AccessFlags::MEMORY_WRITE,
            vk::AccessFlags::TRANSFER_READ,
            vk::PipelineStageFlags::ALL_COMMANDS,
            vk::PipelineStageFlags::TRANSFER,
        );
        cmd_transition_image(
            &ctx.device,
            cmd,
            dst_image,
            src_range,
            vk::ImageLayout::UNDEFINED,
            vk::ImageLayout::TRANSFER_DST_OPTIMAL,
            vk::AccessFlags::empty(),
            vk::AccessFlags::TRANSFER_WRITE,
            vk::PipelineStageFlags::TOP_OF_PIPE,
            vk::PipelineStageFlags::TRANSFER,
        );
        let subresource = vk::ImageSubresourceLayers {
            aspect_mask: aspect,
            mip_level: 0,
            base_array_layer: 0,
            layer_count: 1,
        };
        let extent = vk::Extent3D {
            width,
            height,
            depth: 1,
        };
        // `plan` is always `Copy` here: preflight rejected every mismatch
        // (including MSAA resolve) before this submit exists.
        let _ = plan;
        let region = vk::ImageCopy {
            src_subresource: subresource,
            src_offset: vk::Offset3D::default(),
            dst_subresource: subresource,
            dst_offset: vk::Offset3D::default(),
            extent,
        };
        unsafe {
            ctx.device.cmd_copy_image(
                cmd,
                src_image,
                vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                dst_image,
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                &[region],
            );
        }
        cmd_transition_image(
            &ctx.device,
            cmd,
            dst_image,
            src_range,
            vk::ImageLayout::TRANSFER_DST_OPTIMAL,
            vk::ImageLayout::GENERAL,
            vk::AccessFlags::TRANSFER_WRITE,
            vk::AccessFlags::MEMORY_READ | vk::AccessFlags::MEMORY_WRITE,
            vk::PipelineStageFlags::TRANSFER,
            vk::PipelineStageFlags::ALL_COMMANDS,
        );
        cmd_transition_image(
            &ctx.device,
            cmd,
            src_image,
            src_range,
            vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
            src_layout,
            vk::AccessFlags::TRANSFER_READ,
            vk::AccessFlags::MEMORY_READ | vk::AccessFlags::MEMORY_WRITE,
            vk::PipelineStageFlags::TRANSFER,
            vk::PipelineStageFlags::ALL_COMMANDS,
        );
        Ok(())
    })
    .map_err(|e| format!("shadow offscreen image copy failed: {e}"))
}

/// Executes a `ShadowVerify` graphics pass against dedicated offscreen Vulkan copies of
/// every color/depth attachment (never the imported live RTV0/DSV), seeding `LOAD`
/// attachments by copying the imported contents first. Optionally writes the same-frame
/// color-0 readback as `shadow_<seq>_vulkan.png` under `shadow_out`. All offscreen
/// images are destroyed before returning (`0` leaks), on success and on error alike.
#[allow(clippy::too_many_arguments)]
fn execute_shadow_graphics_offscreen(
    exec: &mut PassExecutor,
    pso: &TranslatedGraphicsPso,
    vs: &TranslatedShader,
    ps: Option<&TranslatedShader>,
    resolved: &ResolvedPassBindings,
    pass_name: &str,
    width: u32,
    height: u32,
    draw: DrawCommand,
    push_constants: &[u8],
    shadow_out: Option<&std::path::Path>,
    shadow_seq: u64,
    shadow_png_count: &mut u64,
) -> Result<PassTiming, String> {
    let ctx = Arc::clone(exec.device_ctx());
    let create_offscreen = |format: vk::Format, is_depth: bool| -> Result<(GpuImage, vk::ImageUsageFlags), String> {
        let usage = if is_depth {
            vk::ImageUsageFlags::DEPTH_STENCIL_ATTACHMENT
                | vk::ImageUsageFlags::TRANSFER_SRC
                | vk::ImageUsageFlags::TRANSFER_DST
        } else {
            vk::ImageUsageFlags::COLOR_ATTACHMENT
                | vk::ImageUsageFlags::TRANSFER_SRC
                | vk::ImageUsageFlags::TRANSFER_DST
        };
        let img = ctx
            .create_image(&ImageCreateDesc {
                image_type: vk::ImageType::TYPE_2D,
                view_type: vk::ImageViewType::TYPE_2D,
                format,
                extent: vk::Extent3D {
                    width,
                    height,
                    depth: 1,
                },
                mip_levels: 1,
                array_layers: 1,
                samples: pso.sample_count,
                usage,
            })
            .map_err(|e| format!("shadow offscreen image alloc ({format:?}) failed: {e}"))?;
        Ok((img, usage))
    };

    let mut color_imgs: Vec<(GpuImage, vk::ImageUsageFlags)> = Vec::new();
    let mut depth_img: Option<(GpuImage, vk::ImageUsageFlags)> = None;
    let run = (|| -> Result<PassTiming, String> {
        for &fmt in &pso.color_attachment_formats {
            color_imgs.push(create_offscreen(fmt, false)?);
        }
        if pso.depth_attachment_format != vk::Format::UNDEFINED {
            depth_img = Some(create_offscreen(pso.depth_attachment_format, true)?);
        }

        let mut color_atts: Vec<ExternalAttachment> = Vec::with_capacity(color_imgs.len());
        for (idx, (img, dst_usage)) in color_imgs.iter().enumerate() {
            let src = &resolved.color_attachments[idx];
            let mut copied = src.load_op == vk::AttachmentLoadOp::LOAD
                && src.image != vk::Image::null()
                && src.initial_layout != vk::ImageLayout::UNDEFINED;
            if copied {
                // Fail closed BEFORE submit: any copy-invalid attachment
                // (sample mismatch, missing TRANSFER_SRC, ...) degrades to a
                // CLEAR-seeded offscreen copy instead of submitting an
                // invalid transfer (ERROR_DEVICE_LOST / driver deadlock).
                let seed = (|| -> Result<(), String> {
                    let src_meta = resolved.color_copy_meta.get(idx).copied().ok_or_else(|| {
                        format!("shadow color[{idx}] copy metadata missing (fail closed before submit)")
                    })?;
                    let desc = CopyImageMip0Desc {
                        src: src_meta,
                        dst: AttachmentCopyMeta {
                            format: img.format,
                            aspect: img.aspect,
                            extent: img.extent,
                            samples: pso.sample_count,
                            usage: *dst_usage,
                            array_layers: img.array_layers,
                        },
                        src_layout: src.initial_layout,
                        width,
                        height,
                    };
                    copy_image_mip0(&ctx, src.image, img.image, &desc)
                })();
                if let Err(e) = seed {
                    eprintln!("ark_vk_pipeline: shadow color[{idx}] seed skipped ({e}); CLEAR offscreen");
                    copied = false;
                }
            }
            color_atts.push(ExternalAttachment {
                image: img.image,
                view: img.view,
                format: img.format,
                aspect: vk::ImageAspectFlags::COLOR,
                initial_layout: if copied {
                    vk::ImageLayout::GENERAL
                } else {
                    vk::ImageLayout::UNDEFINED
                },
                final_layout: vk::ImageLayout::GENERAL,
                load_op: if copied {
                    vk::AttachmentLoadOp::LOAD
                } else {
                    vk::AttachmentLoadOp::CLEAR
                },
            });
        }
        let depth_att = match (&depth_img, &resolved.depth_attachment) {
            (Some((img, dst_usage)), src_opt) => {
                let mut copied = src_opt.as_ref().is_some_and(|s| {
                    s.load_op == vk::AttachmentLoadOp::LOAD
                        && s.image != vk::Image::null()
                        && s.initial_layout != vk::ImageLayout::UNDEFINED
                });
                if copied {
                    let s = src_opt.as_ref().expect("copied source present");
                    // Same fail-closed degradation as color: invalid seed
                    // copies become CLEAR-seeded offscreen depth, never an
                    // invalid Vulkan transfer.
                    let seed = (|| -> Result<(), String> {
                        let src_meta = resolved.depth_copy_meta.ok_or_else(|| {
                            "shadow depth copy metadata missing (fail closed before submit)".to_owned()
                        })?;
                        let desc = CopyImageMip0Desc {
                            src: src_meta,
                            dst: AttachmentCopyMeta {
                                format: img.format,
                                aspect: img.aspect,
                                extent: img.extent,
                                samples: pso.sample_count,
                                usage: *dst_usage,
                                array_layers: img.array_layers,
                            },
                            src_layout: s.initial_layout,
                            width,
                            height,
                        };
                        copy_image_mip0(&ctx, s.image, img.image, &desc)
                    })();
                    if let Err(e) = seed {
                        eprintln!("ark_vk_pipeline: shadow depth seed skipped ({e}); CLEAR offscreen");
                        copied = false;
                    }
                }
                Some(ExternalAttachment {
                    image: img.image,
                    view: img.view,
                    format: img.format,
                    aspect: img.aspect,
                    initial_layout: if copied {
                        vk::ImageLayout::GENERAL
                    } else {
                        vk::ImageLayout::UNDEFINED
                    },
                    final_layout: vk::ImageLayout::GENERAL,
                    load_op: if copied {
                        vk::AttachmentLoadOp::LOAD
                    } else {
                        vk::AttachmentLoadOp::CLEAR
                    },
                })
            }
            _ => None,
        };

        let timing = exec
            .execute_graphics_pass_external(
                pso,
                vs,
                ps,
                &ExternalGraphicsPassDesc {
                    name: pass_name,
                    width,
                    height,
                    clear_color: [0.0, 0.0, 0.0, 1.0],
                    clear_depth: 1.0,
                    clear_stencil: 0,
                    color_attachments: &color_atts,
                    depth_attachment: depth_att,
                    vertex_buffers: &resolved.vertex_buffers,
                    index_buffer: resolved.index_buffer,
                    draw,
                    bindings: &resolved.descriptors,
                    push_constants,
                },
            )
            .map_err(|e| e.to_string())?;

        if let (Some(dir), Some((img0, _)), Some(&fmt0)) =
            (shadow_out, color_imgs.first(), pso.color_attachment_formats.first())
        {
            if *shadow_png_count < MAX_SHADOW_PNGS {
                let readback = ctx.read_image_bytes(img0.image, fmt0, width, height, vk::ImageLayout::GENERAL);
                if let Ok(raw) = readback {
                    if let Some(rgba) = crate::readback::decode_packed_to_rgba8(fmt0, &raw, width, height) {
                        let path = dir.join(shadow_png_filename(shadow_seq));
                        if crate::readback::write_rgba8_png(&path, width, height, &rgba).is_ok() {
                            *shadow_png_count += 1;
                        } else {
                            eprintln!("ark_vk_pipeline: shadow PNG write failed for {}", path.display());
                        }
                    }
                } else {
                    eprintln!("ark_vk_pipeline: shadow PNG readback failed for {pass_name}");
                }
            }
            // Native pair PNG: read back the imported source RT (pre-draw
            // D3D12 contents via the Vulkan import) so the E010 pair compares
            // same-frame native vs shadow-Vulkan without host-side D3D12
            // barrier transitions (which desync UE RDG state).
            if let Some(src) = resolved.color_attachments.first() {
                if src.image != vk::Image::null() && src.initial_layout != vk::ImageLayout::UNDEFINED {
                    if let Ok(raw) = ctx.read_image_bytes(src.image, fmt0, width, height, src.initial_layout) {
                        if let Some(rgba) = crate::readback::decode_packed_to_rgba8(fmt0, &raw, width, height) {
                            let native_path = dir.join(format!("shadow_{shadow_seq}_native.png"));
                            if crate::readback::write_rgba8_png(&native_path, width, height, &rgba).is_ok() {
                                eprintln!(
                                    "ark_vk_pipeline: native shadow PNG seq={shadow_seq} -> {}",
                                    native_path.display()
                                );
                            }
                        }
                    }
                }
            }
        }
        Ok(timing)
    })();
    for (img, _) in color_imgs {
        ctx.destroy_image(img);
    }
    if let Some((img, _)) = depth_img {
        ctx.destroy_image(img);
    }
    run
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
        let sha = if dxil.is_empty() {
            String::new()
        } else {
            sha256_hex(dxil)
        };
        self.router.register_pso(RegisteredPsoEntry::failed(
            pso_hash,
            kind,
            sha,
            unsupported,
            false,
            false,
            detail,
        ));
    }

    fn compile_and_register_pso(&mut self, raw: &LazyBridgePso) -> Result<(String, String, bool), i32> {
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
                let mut vs = match load_stage_shader(
                    self.executor.as_ref(),
                    &raw.vs_or_cs_dxil,
                    0,
                    raw.spirv_passthrough,
                    ShaderStage::Vertex,
                ) {
                    Ok(s) => s,
                    Err((code, err)) => {
                        self.record_failed_pso(
                            &raw.pso_hash,
                            ManifestPsoKind::Graphics,
                            &raw.vs_or_cs_dxil,
                            Vec::new(),
                            format!("VS translation failed: {err}"),
                        );
                        return Err(code);
                    }
                };
                let mut ps = if raw.ps_dxil.is_empty() {
                    None
                } else {
                    match load_stage_shader(
                        self.executor.as_ref(),
                        &raw.ps_dxil,
                        1,
                        raw.spirv_passthrough,
                        ShaderStage::Pixel,
                    ) {
                        Ok(s) => Some(s),
                        Err((code, err)) => {
                            self.record_failed_pso(
                                &raw.pso_hash,
                                ManifestPsoKind::Graphics,
                                &raw.ps_dxil,
                                Vec::new(),
                                format!("PS translation failed: {err}"),
                            );
                            return Err(code);
                        }
                    }
                };
                // Cov A: densely compact sparse UE 5.8.3 bindless spaces
                // (e.g. {0, 3, 999, 1000}) to physical Vulkan sets {0, 1, 2, 3}
                // in-place (SPIR-V decorations + reflected vk_set) before any
                // layout spec or shader module is built from these shaders.
                let gfx_set_remap = match compact_graphics_shaders(&mut vs, ps.as_mut()) {
                    Ok(m) => m,
                    Err(e) => {
                        self.record_failed_pso(
                            &raw.pso_hash,
                            ManifestPsoKind::Graphics,
                            &raw.vs_or_cs_dxil,
                            vec!["descriptor_set_compaction".to_owned()],
                            format!("descriptor-set compaction failed: {e}"),
                        );
                        return Err(ARK_VK_ERR_PSO_MAP);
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
                if raw.spirv_passthrough {
                    // Bind the router policy to SHA-256(vs_spirv || ps_spirv) —
                    // the exact material ASE submits as `shader_sha256`.
                    let mut material = vs.spirv_bytes();
                    if let Some(p) = &ps {
                        material.extend_from_slice(&p.spirv_bytes());
                    }
                    entry.dxil_sha256 = sha256_hex(&material);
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
                let translated =
                    match TranslatedGraphicsPso::from_manifest(&pso_rec, &vs, ps.as_ref(), decoded_rs.as_ref(), None) {
                        Ok(t) => t,
                        Err(e) => {
                            entry.pso_translated = false;
                            entry.pipeline_ready = false;
                            entry.validation_detail = Some(format!("graphics PSO map failed: {e}"));
                            self.router.register_pso(entry);
                            return Err(ARK_VK_ERR_PSO_MAP);
                        }
                    };
                // Align shader decorations with the layout spec's physical
                // set table (covers any root-signature-only set ranking);
                // identity after the pre-compaction above in the common case.
                let apply_gfx_map =
                    ark_dxil_vk::set_remap::apply_set_map_to_shader(&mut vs, &translated.layout_spec.set_remap)
                        .and_then(|()| match ps.as_mut() {
                            Some(p) => {
                                ark_dxil_vk::set_remap::apply_set_map_to_shader(p, &translated.layout_spec.set_remap)
                            }
                            None => Ok(()),
                        });
                if let Err(e) = apply_gfx_map {
                    entry.pipeline_ready = false;
                    entry.validation_detail = Some(format!("descriptor-set spec map apply failed: {e}"));
                    self.router.register_pso(entry);
                    self.lazy_psos.remove(&raw.pso_hash);
                    return Err(ARK_VK_ERR_PSO_MAP);
                }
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
                let gfx_static_samplers = static_sampler_bindings(decoded_rs.as_ref(), &gfx_set_remap);
                (
                    entry,
                    CompiledBridgePso::Graphics {
                        pso: translated,
                        vs,
                        ps,
                        set_remap: gfx_set_remap,
                        static_samplers: gfx_static_samplers,
                    },
                )
            }
            ManifestPsoKind::Compute => {
                let mut cs = match load_stage_shader(
                    self.executor.as_ref(),
                    &raw.vs_or_cs_dxil,
                    0,
                    raw.spirv_passthrough,
                    ShaderStage::Compute,
                ) {
                    Ok(s) => s,
                    Err((code, err)) => {
                        self.record_failed_pso(
                            &raw.pso_hash,
                            ManifestPsoKind::Compute,
                            &raw.vs_or_cs_dxil,
                            Vec::new(),
                            format!("CS translation failed: {err}"),
                        );
                        return Err(code);
                    }
                };
                // Cov A: densely compact sparse bindless descriptor sets
                // before any layout spec or shader module is built.
                let cs_set_remap = match ark_dxil_vk::set_remap::compact_translated_shader(
                    &mut cs,
                    crate::pso_map::MAX_VULKAN_DESCRIPTOR_SETS,
                ) {
                    Ok(m) => m,
                    Err(e) => {
                        self.record_failed_pso(
                            &raw.pso_hash,
                            ManifestPsoKind::Compute,
                            &raw.vs_or_cs_dxil,
                            vec!["descriptor_set_compaction".to_owned()],
                            format!("descriptor-set compaction failed: {e}"),
                        );
                        return Err(ARK_VK_ERR_PSO_MAP);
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
                if raw.spirv_passthrough {
                    entry.dxil_sha256 = sha256_hex(&cs.spirv_bytes());
                }
                let pso_rec = default_compute_pso(&raw.pso_hash, &cs.reflection.sha256);
                let translated = match TranslatedComputePso::from_manifest(&pso_rec, &cs, decoded_rs.as_ref()) {
                    Ok(t) => t,
                    Err(e) => {
                        entry.pso_translated = false;
                        entry.pipeline_ready = false;
                        entry.validation_detail = Some(format!("compute PSO map failed: {e}"));
                        self.router.register_pso(entry);
                        return Err(ARK_VK_ERR_PSO_MAP);
                    }
                };
                // Align shader decorations with the layout spec's physical
                // set table before shader-module creation (see graphics path).
                if let Err(e) =
                    ark_dxil_vk::set_remap::apply_set_map_to_shader(&mut cs, &translated.layout_spec.set_remap)
                {
                    entry.pipeline_ready = false;
                    entry.validation_detail = Some(format!("descriptor-set spec map apply failed: {e}"));
                    self.router.register_pso(entry);
                    self.lazy_psos.remove(&raw.pso_hash);
                    return Err(ARK_VK_ERR_PSO_MAP);
                }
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
                    if let Err(e) = exec.cache_mut().get_or_create_compute_pipeline(&translated, &cs) {
                        entry.pipeline_ready = false;
                        entry.validation_detail = Some(format!("VkPipeline compile failed: {e}"));
                        self.router.register_pso(entry);
                        self.lazy_psos.remove(&raw.pso_hash);
                        return Err(ARK_VK_ERR_PSO_MAP);
                    }
                }
                let cs_static_samplers = static_sampler_bindings(decoded_rs.as_ref(), &cs_set_remap);
                (
                    entry,
                    CompiledBridgePso::Compute {
                        pso: translated,
                        cs,
                        set_remap: cs_set_remap,
                        static_samplers: cs_static_samplers,
                    },
                )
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
        let ctx_ref = self.ctx.as_deref();
        for (_, entry) in self.imported_resources.drain() {
            entry.destroy(ctx_ref);
        }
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

/// Crate-internal proof accessor: exact number of Vulkan pass submissions dispatched to
/// `PassExecutor` (`vkQueueSubmit`) so far. Lets offline replay tests verify the Zero-TDR
/// invariant (`0` submits on unbound resources) without changing the public `'ARKV'` ABI.
#[must_use]
pub(crate) fn pipeline_submit_count(handle: &ArkVkPipelineHandle) -> u64 {
    lock_recover(&handle.state).vk_submit_count
}

/// Crate-internal diagnostic accessor: the router's recorded validation detail for one PSO
/// (e.g. the exact `VkPipeline` compile error), so offline replay can report *why* registration
/// failed instead of a bare status code. Does not change the public `'ARKV'` ABI.
#[must_use]
pub(crate) fn pipeline_pso_validation_detail(handle: &ArkVkPipelineHandle, pso_hash: &str) -> Option<String> {
    lock_recover(&handle.state)
        .router
        .get_pso(pso_hash)
        .and_then(|e| e.validation_detail.clone())
}

/// Crate-internal diagnostic accessor: the most recent receipt's fallback detail
/// (e.g. the exact missing binding from `validate_real_pass_bindings`), so offline
/// replay can report *why* a real-resource submit stayed UNBOUND instead of a bare
/// status code. Does not change the public `'ARKV'` ABI.
#[must_use]
pub(crate) fn pipeline_last_fallback_detail(handle: &ArkVkPipelineHandle) -> Option<String> {
    lock_recover(&handle.state)
        .router
        .last_receipt()
        .and_then(|r| r.fallback_detail.clone())
}

/// Crate-internal proof accessor: clones the pipeline's Vulkan device context (if GPU-backed)
/// so offline replay can attach a Khronos validation debug messenger to the *same* instance the
/// `'ARKV'` bridge submitted through. Does not change the public `'ARKV'` ABI.
#[must_use]
pub(crate) fn pipeline_device_ctx(handle: &ArkVkPipelineHandle) -> Option<Arc<VkDeviceContext>> {
    lock_recover(&handle.state).ctx.clone()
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
    core::str::from_utf8(unsafe { read_bytes(ptr, len, MAX_STR_LEN)? }).map_err(|_| ARK_VK_ERR_INVALID_ARG)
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

// =============================================================================
// SPIR-V passthrough reflection (`ARK_VK_PSO_FLAG_SPIRV_PASSTHROUGH`)
//
// ASE forwards locally translated `DXBC -> SPIR-V` words in the DXIL slots.
// `translated_shader_from_spirv` validates the stream (`0x07230203` magic,
// 4-byte alignment, `spirv-val` when present) and extracts everything the
// shared pipeline needs — entry point, descriptor bindings, push constants,
// vertex inputs, compute local size — directly from `OpEntryPoint` /
// `OpVariable` / decoration operands, producing the identical
// `TranslatedShader` shape the DXIL translator returns.
// =============================================================================

const SPIRV_MAGIC_PASSTHROUGH: u32 = 0x0723_0203;
const SPIRV_OP_TYPE_VOID: u16 = 19;
const SPIRV_OP_TYPE_BOOL: u16 = 20;
const SPIRV_OP_TYPE_INT: u16 = 21;
const SPIRV_OP_TYPE_FLOAT: u16 = 22;
const SPIRV_OP_TYPE_VECTOR: u16 = 23;
const SPIRV_OP_TYPE_MATRIX: u16 = 24;
const SPIRV_OP_TYPE_IMAGE: u16 = 25;
const SPIRV_OP_TYPE_SAMPLER: u16 = 26;
const SPIRV_OP_TYPE_SAMPLED_IMAGE: u16 = 27;
const SPIRV_OP_TYPE_ARRAY: u16 = 28;
const SPIRV_OP_TYPE_RUNTIME_ARRAY: u16 = 29;
const SPIRV_OP_TYPE_STRUCT: u16 = 30;
const SPIRV_OP_TYPE_POINTER: u16 = 32;
const SPIRV_OP_CONSTANT: u16 = 43;
const SPIRV_OP_VARIABLE: u16 = 59;
const SPIRV_OP_DECORATE: u16 = 71;
const SPIRV_OP_MEMBER_DECORATE: u16 = 72;
const SPIRV_OP_ENTRY_POINT_PT: u16 = 15;
const SPIRV_OP_EXECUTION_MODE: u16 = 16;
const SPIRV_DECORATION_BLOCK: u32 = 2;
const SPIRV_DECORATION_BUFFER_BLOCK: u32 = 3;
const SPIRV_DECORATION_LOCATION: u32 = 30;
const SPIRV_DECORATION_BINDING: u32 = 33;
const SPIRV_DECORATION_DESCRIPTOR_SET: u32 = 34;
const SPIRV_STORAGE_UNIFORM_CONSTANT: u32 = 0;
const SPIRV_STORAGE_INPUT: u32 = 1;
const SPIRV_STORAGE_UNIFORM: u32 = 2;
const SPIRV_STORAGE_OUTPUT: u32 = 3;
const SPIRV_STORAGE_PUSH_CONSTANT: u32 = 9;
const SPIRV_STORAGE_STORAGE_BUFFER: u32 = 12;
const SPIRV_EXEC_MODE_LOCAL_SIZE: u32 = 17;
const SPIRV_DIM_BUFFER: u32 = 5;

#[derive(Debug, Clone, PartialEq, Eq)]
enum SpirvType {
    Void,
    Bool,
    Int { width: u32, signed: bool },
    Float { width: u32 },
    Vector { component: u32, count: u32 },
    Matrix { column_type: u32, columns: u32 },
    Image { dim: u32, arrayed: u32, sampled: u32 },
    Sampler,
    SampledImage { image: u32 },
    Array { elem: u32, length_id: u32 },
    RuntimeArray { elem: u32 },
    Struct { members: Vec<u32> },
    Pointer { storage: u32, pointee: u32 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SpirvScalar {
    Float,
    Sint,
    Uint,
    Bool,
}

fn spirv_exec_model_stage(exec_model: u32) -> ShaderStage {
    match exec_model {
        0 => ShaderStage::Vertex,
        1 => ShaderStage::Hull,
        2 => ShaderStage::Domain,
        3 => ShaderStage::Geometry,
        4 => ShaderStage::Pixel,
        5 => ShaderStage::Compute,
        other => ShaderStage::Unknown(other as u16),
    }
}

fn spirv_words_from_bytes(bytes: &[u8]) -> Result<Vec<u32>, String> {
    if bytes.len() % 4 != 0 {
        return Err(format!(
            "SPIR-V passthrough stream is not 4-byte aligned ({} bytes)",
            bytes.len()
        ));
    }
    if bytes.len() < 20 {
        return Err(format!(
            "SPIR-V passthrough stream shorter than 5-word header ({} bytes)",
            bytes.len()
        ));
    }
    let magic = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
    if magic != SPIRV_MAGIC_PASSTHROUGH {
        return Err(format!(
            "SPIR-V passthrough magic mismatch: got 0x{magic:08x}, expected 0x{SPIRV_MAGIC_PASSTHROUGH:08x}"
        ));
    }
    Ok(bytes
        .chunks_exact(4)
        .map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]))
        .collect())
}

fn spirv_type_word_size(
    id: u32,
    types: &std::collections::HashMap<u32, SpirvType>,
    constants: &std::collections::HashMap<u32, u64>,
    depth: u32,
) -> u32 {
    if depth > 16 {
        return 0;
    }
    match types.get(&id) {
        Some(SpirvType::Int { width, .. }) | Some(SpirvType::Float { width }) => (width.div_ceil(32)).max(1),
        Some(SpirvType::Bool) => 1,
        Some(SpirvType::Vector { component, count }) => {
            spirv_type_word_size(*component, types, constants, depth + 1) * count
        }
        Some(SpirvType::Matrix { column_type, columns }) => {
            spirv_type_word_size(*column_type, types, constants, depth + 1) * columns
        }
        Some(SpirvType::Array { elem, length_id }) => {
            let len = constants.get(length_id).copied().unwrap_or(1) as u32;
            spirv_type_word_size(*elem, types, constants, depth + 1) * len.max(1)
        }
        Some(SpirvType::RuntimeArray { elem }) => spirv_type_word_size(*elem, types, constants, depth + 1),
        Some(SpirvType::Struct { members }) => members
            .iter()
            .map(|m| spirv_type_word_size(*m, types, constants, depth + 1))
            .sum(),
        _ => 0,
    }
}

/// `(scalar kind, component count, scalar width)` for scalar/vector/matrix types.
fn spirv_type_shape(
    id: u32,
    types: &std::collections::HashMap<u32, SpirvType>,
    depth: u32,
) -> Option<(SpirvScalar, u32, u32)> {
    if depth > 16 {
        return None;
    }
    match types.get(&id)? {
        SpirvType::Int { width, signed } => {
            Some((if *signed { SpirvScalar::Sint } else { SpirvScalar::Uint }, 1, *width))
        }
        SpirvType::Float { width } => Some((SpirvScalar::Float, 1, *width)),
        SpirvType::Bool => Some((SpirvScalar::Bool, 1, 32)),
        SpirvType::Vector { component, count } => {
            spirv_type_shape(*component, types, depth + 1).map(|(k, _, w)| (k, *count, w))
        }
        SpirvType::Matrix { column_type, columns } => {
            spirv_type_shape(*column_type, types, depth + 1).map(|(k, cols, w)| (k, cols * columns, w))
        }
        _ => None,
    }
}

fn spirv_image_resource_kind(dim: u32, arrayed: u32) -> ResourceKind {
    match (dim, arrayed) {
        (2, 0) => ResourceKind::Texture3D,
        (_, 1) => ResourceKind::Texture2DArray,
        _ => ResourceKind::Texture2D,
    }
}

/// Validates raw SPIR-V bytes and builds a [`TranslatedShader`] by direct
/// SPIR-V reflection. Fails closed (`Err`) on bad magic/alignment, failed
/// `spirv-val`, missing/mismatched `OpEntryPoint`, or malformed framing.
pub fn translated_shader_from_spirv(bytes: &[u8], expected_stage: ShaderStage) -> Result<TranslatedShader, String> {
    let words = spirv_words_from_bytes(bytes)?;
    let report = validate_spirv(&words, false);
    if !report.valid {
        return Err(format!(
            "SPIR-V passthrough validation failed ({}): {}",
            report.validator,
            report.message.unwrap_or_else(|| "unknown error".to_owned())
        ));
    }

    use std::collections::{HashMap, HashSet};
    let mut types: HashMap<u32, SpirvType> = HashMap::new();
    let mut constants: HashMap<u32, u64> = HashMap::new();
    let mut decorations: HashMap<u32, HashMap<u32, Vec<u32>>> = HashMap::new();
    let mut block_structs: HashSet<u32> = HashSet::new();
    let mut buffer_block_structs: HashSet<u32> = HashSet::new();
    let mut variables: Vec<(u32, u32, u32)> = Vec::new(); // (result id, storage, pointee)
    let mut entry_points: Vec<(u32, u32, String, Vec<u32>)> = Vec::new(); // (exec model, entry id, name, interface)
    let mut local_sizes: HashMap<u32, [u32; 3]> = HashMap::new();

    let mut i = 5usize;
    while i < words.len() {
        let head = words[i];
        let wc = (head >> 16) as usize;
        let op = (head & 0xFFFF) as u16;
        if wc == 0 || i + wc > words.len() {
            return Err(format!(
                "malformed SPIR-V instruction at word {i} (opcode={op}, word_count={wc})"
            ));
        }
        let operands = &words[i + 1..i + wc];
        match op {
            SPIRV_OP_TYPE_VOID => {
                if let Some(&id) = operands.first() {
                    types.insert(id, SpirvType::Void);
                }
            }
            SPIRV_OP_TYPE_BOOL => {
                if let Some(&id) = operands.first() {
                    types.insert(id, SpirvType::Bool);
                }
            }
            SPIRV_OP_TYPE_INT => {
                if operands.len() >= 3 {
                    types.insert(
                        operands[0],
                        SpirvType::Int {
                            width: operands[1],
                            signed: operands[2] != 0,
                        },
                    );
                }
            }
            SPIRV_OP_TYPE_FLOAT => {
                if operands.len() >= 2 {
                    types.insert(operands[0], SpirvType::Float { width: operands[1] });
                }
            }
            SPIRV_OP_TYPE_VECTOR => {
                if operands.len() >= 3 {
                    types.insert(
                        operands[0],
                        SpirvType::Vector {
                            component: operands[1],
                            count: operands[2],
                        },
                    );
                }
            }
            SPIRV_OP_TYPE_MATRIX => {
                if operands.len() >= 3 {
                    types.insert(
                        operands[0],
                        SpirvType::Matrix {
                            column_type: operands[1],
                            columns: operands[2],
                        },
                    );
                }
            }
            SPIRV_OP_TYPE_IMAGE => {
                if operands.len() >= 7 {
                    types.insert(
                        operands[0],
                        SpirvType::Image {
                            dim: operands[2],
                            arrayed: operands[4],
                            sampled: operands[6],
                        },
                    );
                }
            }
            SPIRV_OP_TYPE_SAMPLER => {
                if let Some(&id) = operands.first() {
                    types.insert(id, SpirvType::Sampler);
                }
            }
            SPIRV_OP_TYPE_SAMPLED_IMAGE => {
                if operands.len() >= 2 {
                    types.insert(operands[0], SpirvType::SampledImage { image: operands[1] });
                }
            }
            SPIRV_OP_TYPE_ARRAY => {
                if operands.len() >= 3 {
                    types.insert(
                        operands[0],
                        SpirvType::Array {
                            elem: operands[1],
                            length_id: operands[2],
                        },
                    );
                }
            }
            SPIRV_OP_TYPE_RUNTIME_ARRAY => {
                if operands.len() >= 2 {
                    types.insert(operands[0], SpirvType::RuntimeArray { elem: operands[1] });
                }
            }
            SPIRV_OP_TYPE_STRUCT => {
                if let Some((&id, members)) = operands.split_first() {
                    types.insert(
                        id,
                        SpirvType::Struct {
                            members: members.to_vec(),
                        },
                    );
                }
            }
            SPIRV_OP_TYPE_POINTER => {
                if operands.len() >= 3 {
                    types.insert(
                        operands[0],
                        SpirvType::Pointer {
                            storage: operands[1],
                            pointee: operands[2],
                        },
                    );
                }
            }
            SPIRV_OP_CONSTANT => {
                if operands.len() >= 3 {
                    let lo = operands[2] as u64;
                    let hi = operands.get(3).copied().unwrap_or(0) as u64;
                    constants.insert(operands[1], lo | (hi << 32));
                }
            }
            SPIRV_OP_VARIABLE => {
                if operands.len() >= 3 {
                    let pointee = match types.get(&operands[0]) {
                        Some(SpirvType::Pointer { pointee, .. }) => *pointee,
                        _ => operands[0],
                    };
                    variables.push((operands[1], operands[2], pointee));
                }
            }
            SPIRV_OP_DECORATE => {
                if operands.len() >= 2 {
                    let (target, deco) = (operands[0], operands[1]);
                    if deco == SPIRV_DECORATION_BLOCK {
                        block_structs.insert(target);
                    } else if deco == SPIRV_DECORATION_BUFFER_BLOCK {
                        buffer_block_structs.insert(target);
                    }
                    decorations
                        .entry(target)
                        .or_default()
                        .insert(deco, operands[2..].to_vec());
                }
            }
            SPIRV_OP_MEMBER_DECORATE => {
                if operands.len() >= 3 && operands[2] == SPIRV_DECORATION_BUFFER_BLOCK {
                    buffer_block_structs.insert(operands[0]);
                }
            }
            SPIRV_OP_ENTRY_POINT_PT => {
                if operands.len() >= 3 {
                    let exec_model = operands[0];
                    let entry_id = operands[1];
                    let name_words = &operands[2..];
                    let mut name_bytes = Vec::new();
                    for &w in name_words {
                        name_bytes.extend_from_slice(&w.to_le_bytes());
                    }
                    let nul = name_bytes.iter().position(|&b| b == 0).unwrap_or(name_bytes.len());
                    let name = String::from_utf8_lossy(&name_bytes[..nul]).into_owned();
                    let name_word_len = nul.div_ceil(4).max(1);
                    let interface = if 2 + name_word_len < operands.len() {
                        operands[2 + name_word_len..].to_vec()
                    } else {
                        Vec::new()
                    };
                    entry_points.push((exec_model, entry_id, name, interface));
                }
            }
            SPIRV_OP_EXECUTION_MODE => {
                if operands.len() >= 5 && operands[1] == SPIRV_EXEC_MODE_LOCAL_SIZE {
                    local_sizes.insert(operands[0], [operands[2], operands[3], operands[4]]);
                }
            }
            _ => {}
        }
        i += wc;
    }

    let (exec_model, entry_id, entry_name, interface) = entry_points
        .iter()
        .find(|(model, _, _, _)| spirv_exec_model_stage(*model) == expected_stage)
        .cloned()
        .ok_or_else(|| {
            format!(
                "SPIR-V passthrough has no OpEntryPoint for expected stage {expected_stage:?} (found {} entries)",
                entry_points.len()
            )
        })?;
    let stage = spirv_exec_model_stage(exec_model);
    let interface_set: HashSet<u32> = interface.iter().copied().collect();
    let deco_of = |id: u32, deco: u32| -> Option<u32> {
        decorations
            .get(&id)
            .and_then(|m| m.get(&deco))
            .and_then(|v| v.first())
            .copied()
    };

    let mut bindings: Vec<BoundResource> = Vec::new();
    let mut vertex_inputs: Vec<VertexInputBinding> = Vec::new();
    let mut reflection_inputs: Vec<SignatureElement> = Vec::new();
    let mut reflection_outputs: Vec<SignatureElement> = Vec::new();
    let mut push_constant_words: u32 = 0;

    for &(var_id, storage, pointee) in &variables {
        if storage == SPIRV_STORAGE_PUSH_CONSTANT {
            push_constant_words =
                push_constant_words.saturating_add(spirv_type_word_size(pointee, &types, &constants, 0));
            continue;
        }
        if storage == SPIRV_STORAGE_INPUT || storage == SPIRV_STORAGE_OUTPUT {
            // Some translators (dxil-spirv) emit an empty OpEntryPoint
            // interface list; only filter by it when it is non-empty.
            if !interface_set.is_empty() && !interface_set.contains(&var_id) {
                continue;
            }
            // BuiltIn-decorated interface variables (e.g. gl_VertexIndex) are
            // not user vertex attributes — skip them like DXIL reflection does.
            if deco_of(var_id, 11).is_some() {
                continue;
            }
            let Some((scalar, comps, _width)) = spirv_type_shape(pointee, &types, 0) else {
                continue;
            };
            let location = deco_of(var_id, SPIRV_DECORATION_LOCATION).unwrap_or(if storage == SPIRV_STORAGE_INPUT {
                vertex_inputs.len() as u32
            } else {
                reflection_outputs.len() as u32
            });
            let component_type = match scalar {
                SpirvScalar::Float => ComponentType::Float32,
                SpirvScalar::Sint => ComponentType::Sint32,
                SpirvScalar::Uint => ComponentType::Uint32,
                SpirvScalar::Bool => ComponentType::Uint32,
            };
            let mask: u8 = if comps >= 4 { 0xF } else { ((1u16 << comps) - 1) as u8 };
            let element = SignatureElement {
                semantic_name: if storage == SPIRV_STORAGE_INPUT {
                    "INPUT".into()
                } else {
                    "OUTPUT".into()
                },
                semantic_index: location,
                system_value_type: 0,
                component_type,
                register: location,
                mask,
                rw_mask: mask,
                stream: 0,
                min_precision: 0,
            };
            if storage == SPIRV_STORAGE_INPUT {
                vertex_inputs.push(VertexInputBinding {
                    semantic: "INPUT".into(),
                    semantic_index: location,
                    vk_location: location,
                });
                reflection_inputs.push(element);
            } else {
                reflection_outputs.push(element);
            }
            continue;
        }

        // Descriptor classification (unwrap one array level for kind + range).
        let (mut desc_kind, mut class, mut res_kind, mut range_size, mut bindless) = {
            let mut inner = pointee;
            let mut range: u32 = 1;
            let mut is_bindless = false;
            if let Some(SpirvType::Array { elem, length_id }) = types.get(&pointee) {
                range = (constants.get(length_id).copied().unwrap_or(1) as u32).max(1);
                inner = *elem;
            } else if let Some(SpirvType::RuntimeArray { elem }) = types.get(&pointee) {
                range = u32::MAX;
                is_bindless = true;
                inner = *elem;
            }
            let classified = match types.get(&inner) {
                Some(SpirvType::Sampler) => Some((
                    VulkanDescriptorKind::Sampler,
                    ResourceClass::Sampler,
                    ResourceKind::Sampler,
                )),
                Some(SpirvType::SampledImage { image }) => {
                    let kind = match types.get(image) {
                        Some(SpirvType::Image { dim, arrayed, .. }) => spirv_image_resource_kind(*dim, *arrayed),
                        _ => ResourceKind::Texture2D,
                    };
                    Some((VulkanDescriptorKind::SampledImage, ResourceClass::Srv, kind))
                }
                Some(SpirvType::Image { dim, arrayed, sampled }) => {
                    let kind = spirv_image_resource_kind(*dim, *arrayed);
                    if *dim == SPIRV_DIM_BUFFER {
                        Some((
                            if *sampled == 2 {
                                VulkanDescriptorKind::StorageTexelBuffer
                            } else {
                                VulkanDescriptorKind::UniformTexelBuffer
                            },
                            if *sampled == 2 {
                                ResourceClass::Uav
                            } else {
                                ResourceClass::Srv
                            },
                            ResourceKind::TypedBuffer,
                        ))
                    } else if *sampled == 2 {
                        Some((VulkanDescriptorKind::StorageImage, ResourceClass::Uav, kind))
                    } else {
                        Some((VulkanDescriptorKind::SampledImage, ResourceClass::Srv, kind))
                    }
                }
                Some(SpirvType::Struct { .. }) if buffer_block_structs.contains(&inner) => Some((
                    VulkanDescriptorKind::StorageBuffer,
                    ResourceClass::Srv,
                    ResourceKind::StructuredBuffer,
                )),
                Some(SpirvType::Struct { .. }) if block_structs.contains(&inner) => Some((
                    VulkanDescriptorKind::UniformBuffer,
                    ResourceClass::Cbv,
                    ResourceKind::ConstantBuffer,
                )),
                Some(SpirvType::RuntimeArray { .. }) | Some(SpirvType::Array { .. }) => Some((
                    VulkanDescriptorKind::StorageBuffer,
                    ResourceClass::Srv,
                    ResourceKind::StructuredBuffer,
                )),
                _ => match storage {
                    SPIRV_STORAGE_UNIFORM => Some((
                        VulkanDescriptorKind::UniformBuffer,
                        ResourceClass::Cbv,
                        ResourceKind::ConstantBuffer,
                    )),
                    SPIRV_STORAGE_STORAGE_BUFFER => Some((
                        VulkanDescriptorKind::StorageBuffer,
                        ResourceClass::Srv,
                        ResourceKind::StructuredBuffer,
                    )),
                    SPIRV_STORAGE_UNIFORM_CONSTANT => Some((
                        VulkanDescriptorKind::SampledImage,
                        ResourceClass::Srv,
                        ResourceKind::Texture2D,
                    )),
                    _ => None,
                },
            };
            match classified {
                Some((k, c, rk)) => (k, c, rk, range, is_bindless),
                None => continue,
            }
        };
        let _ = (
            &mut desc_kind,
            &mut class,
            &mut res_kind,
            &mut range_size,
            &mut bindless,
        );

        let set = deco_of(var_id, SPIRV_DECORATION_DESCRIPTOR_SET).unwrap_or(0);
        let binding = deco_of(var_id, SPIRV_DECORATION_BINDING).unwrap_or(0);
        bindings.push(BoundResource {
            class,
            kind: res_kind,
            d3d_space: set,
            d3d_register: binding,
            range_size,
            is_bindless_heap: bindless,
            vk_set: set,
            vk_binding: binding,
            vk_descriptor: desc_kind,
            push_constant_offset_words: None,
        });
    }

    vertex_inputs.sort_by_key(|vi| vi.vk_location);

    let workgroup_size = if stage == ShaderStage::Compute {
        local_sizes.get(&entry_id).copied()
    } else {
        None
    };

    Ok(TranslatedShader {
        reflection: DxilContainerReflection {
            sha256: sha256_hex(bytes),
            total_size: bytes.len(),
            is_dxil: false,
            stage,
            shader_model: ShaderModel { major: 6, minor: 0 },
            profile: format!("{}_6_0", stage.short_prefix()),
            dxil_version: None,
            bitcode_size: None,
            chunks: Vec::new(),
            inputs: reflection_inputs,
            outputs: reflection_outputs,
            patch_constants: Vec::new(),
            root_signature: None,
            feature_flags: 0,
            feature_names: Vec::new(),
            psv: None,
            has_shader_hash: false,
            has_stat_reflection: false,
        },
        entry_point: entry_name,
        stage,
        shader_model: ShaderModel { major: 6, minor: 0 },
        workgroup_size,
        uses_subgroup_size: false,
        push_constant_words,
        bindings,
        vertex_inputs,
        warnings: Vec::new(),
        opt_metrics: None,
        spirv: words,
    })
}

fn load_stage_shader(
    exec: Option<&PassExecutor>,
    bytes: &[u8],
    set_offset: u32,
    spirv_passthrough: bool,
    expected_stage: ShaderStage,
) -> Result<TranslatedShader, (i32, String)> {
    if spirv_passthrough {
        translated_shader_from_spirv(bytes, expected_stage).map_err(|e| (ARK_VK_ERR_SPIRV_INVALID, e))
    } else {
        translate_stage_dxil(exec, bytes, set_offset).map_err(|e| (ARK_VK_ERR_SHADER_TRANSLATE, e))
    }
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
        ex.cache()
            .get_or_translate_dxil(bytes, &opts)
            .map(|(s, _)| s)
            .map_err(|e| e.to_string())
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
                    imported_resources: HashMap::new(),
                    scratch,
                    executor,
                    ctx,
                    shadow_out: shadow_out_from_env_fn(|k| std::env::var(k).ok()),
                    shadow_png_count: 0,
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
        let spirv_passthrough = d.is_spirv_passthrough();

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
                    spirv_passthrough,
                    vs_or_cs_dxil: vs_or_cs.to_vec(),
                    ps_dxil: ps_bytes.to_vec(),
                    root_sig_rts0: rts0_bytes.to_vec(),
                };
                state.lazy_psos.insert(pso_hash.clone(), raw);
                state
                    .router
                    .register_pso(RegisteredPsoEntry::deferred_native(&pso_hash, kind, &dxil_sha));
            }
            if !pass_sig.is_empty() {
                let _ = state
                    .router
                    .set_pass_policy(pass_sig, pso_hash, dxil_sha, PassEligibility::NativeOnly, None);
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
                spirv_passthrough,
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
            let _ = state
                .router
                .set_pass_policy(pass_sig, pso_hash, dxil_sha, desired_elig, receipt);
        }
        Ok(if has_unsupported { ARK_VK_ERR_PSO_MAP } else { ARK_VK_OK })
    })
}

fn split_texture_mip_slices<'a>(desc: &SharedD3d12TextureDesc, data: &'a [u8]) -> Result<Vec<&'a [u8]>, i32> {
    let bpp = format_bytes_per_pixel(desc.format.as_vk()).ok_or(ARK_VK_ERR_INVALID_ARG)?;
    let layers = desc.vk_array_layers() as usize;
    let mut slices = Vec::with_capacity(desc.mip_levels as usize);
    let mut cursor = 0usize;
    for mip in 0..desc.mip_levels {
        let mw = (desc.width >> mip).max(1) as usize;
        let mh = (desc.height >> mip).max(1) as usize;
        let md = if desc.dimension == TextureDimension::Tex3D {
            (desc.depth_or_array_layers >> mip).max(1) as usize
        } else {
            1
        };
        let mip_bytes = mw
            .checked_mul(mh)
            .and_then(|v| v.checked_mul(md))
            .and_then(|v| v.checked_mul(layers))
            .and_then(|v| v.checked_mul(bpp))
            .ok_or(ARK_VK_ERR_INVALID_ARG)?;
        let end = cursor.checked_add(mip_bytes).ok_or(ARK_VK_ERR_INVALID_ARG)?;
        if end > data.len() {
            return Err(ARK_VK_ERR_INVALID_ARG);
        }
        slices.push(&data[cursor..end]);
        cursor = end;
    }
    if cursor != data.len() {
        return Err(ARK_VK_ERR_INVALID_ARG);
    }
    Ok(slices)
}

fn build_shared_texture_desc(d: &ArkVkResourceImportC) -> Result<SharedD3d12TextureDesc, i32> {
    let dimension = match d.import_kind {
        ARK_VK_IMPORT_KIND_TEXTURE_2D => TextureDimension::Tex2D,
        ARK_VK_IMPORT_KIND_TEXTURE_2D_ARRAY => TextureDimension::Tex2DArray,
        ARK_VK_IMPORT_KIND_TEXTURE_3D => TextureDimension::Tex3D,
        _ => return Err(ARK_VK_ERR_INVALID_ARG),
    };
    let format = D3d12ResourceFormat::from_dxgi(d.dxgi_format).ok_or(ARK_VK_ERR_INVALID_ARG)?;
    let usage = if d.usage_flags == 0 {
        TextureUsageFlags::default_for_format(format)
    } else {
        TextureUsageFlags(d.usage_flags)
    };
    let desc = SharedD3d12TextureDesc {
        dimension,
        width: d.width,
        height: d.height,
        depth_or_array_layers: d.depth_or_array_layers.max(1),
        mip_levels: d.mip_levels.max(1),
        sample_count: d.sample_count.max(1),
        format,
        usage,
        handle_kind: SharedHandleKind::D3d12Resource,
    };
    desc.validate().map_err(|_| ARK_VK_ERR_INVALID_ARG)?;
    Ok(desc)
}

fn build_shared_buffer_desc(d: &ArkVkResourceImportC) -> Result<SharedD3d12BufferDesc, i32> {
    let usage = if d.usage_flags == 0 {
        BufferUsageFlags::ALL_GPU_PASS
    } else {
        BufferUsageFlags(d.usage_flags)
    };
    let desc = SharedD3d12BufferDesc::new(d.size_bytes, 0, usage);
    desc.validate().map_err(|_| ARK_VK_ERR_INVALID_ARG)?;
    Ok(desc)
}

/// Imports a real zero-copy D3D12 shared resource (`VK_KHR_external_memory_win32`) — or, strictly
/// on CPU Lavapipe (`is_cpu_device`) when `win32_handle == 0`, creates a real Vulkan resource for
/// offline proof — and registers it under `desc.resource_id` with generation tracking.
///
/// # Safety
/// `handle` and `desc` must be valid non-null pointers. Any non-empty `initial_data` slice must
/// remain valid for the duration of the call.
#[no_mangle]
pub unsafe extern "C" fn ark_vk_pipeline_import_resource(
    handle: *mut ArkVkPipelineHandle,
    desc: *const ArkVkResourceImportC,
) -> i32 {
    ffi_guard(|| {
        if handle.is_null() || desc.is_null() {
            return Err(ARK_VK_ERR_NULL_PTR);
        }
        let d = unsafe { &*desc };
        if d.magic != PIPELINE_ABI_MAGIC || d.abi_version != PIPELINE_ABI_VERSION {
            return Err(ARK_VK_ERR_ABI_MISMATCH);
        }
        if d.resource_id == 0 {
            return Err(ARK_VK_ERR_INVALID_ARG);
        }
        let initial_data = unsafe { read_bytes(d.initial_data, d.initial_data_len, MAX_INITIAL_UPLOAD_BYTES)? };
        if d.win32_handle != 0 && !initial_data.is_empty() {
            return Err(ARK_VK_ERR_INVALID_ARG);
        }

        let mut state = lock_recover(&unsafe { &*handle }.state);

        // Idempotent hit for identical generation; fail closed on stale generation downgrade.
        if let Some(existing) = state.imported_resources.get(&d.resource_id) {
            if d.generation != 0 && d.generation < existing.generation {
                return Err(ARK_VK_ERR_INVALID_ARG);
            }
            if d.generation != 0 && d.generation == existing.generation {
                return Ok(ARK_VK_OK);
            }
        }

        // Validate descriptor up front before touching Vulkan state.
        let new_entry = if let Some(ctx) = state.ctx.clone() {
            match d.import_kind {
                ARK_VK_IMPORT_KIND_SAMPLER => {
                    let spec = if d.usage_flags == 1 {
                        SamplerSpec::linear_clamp()
                    } else {
                        SamplerSpec::nearest_clamp()
                    };
                    let sampler = ctx.create_sampler(&spec).map_err(|_| ARK_VK_ERR_EXECUTION)?;
                    ImportedResourceEntry {
                        generation: d.generation,
                        resource: ImportedVkResource::Sampler(sampler),
                        format: vk::Format::UNDEFINED,
                        aspect: vk::ImageAspectFlags::empty(),
                        extent: vk::Extent3D::default(),
                        samples: vk::SampleCountFlags::TYPE_1,
                        usage: vk::ImageUsageFlags::empty(),
                        array_layers: 1,
                        size_bytes: 0,
                        current_layout: vk::ImageLayout::UNDEFINED,
                    }
                }
                ARK_VK_IMPORT_KIND_BUFFER => {
                    let buf_desc = build_shared_buffer_desc(d)?;
                    if d.win32_handle != 0 {
                        if !ctx.has_external_memory_win32 {
                            return Err(ARK_VK_ERR_GPU_INIT);
                        }
                        let req_luid = AdapterLuid::from_u64(d.adapter_luid);
                        let dev_luid = ctx.adapter_luid.map(AdapterLuid).unwrap_or(AdapterLuid::ZERO);
                        if !req_luid.matches_strict(dev_luid) {
                            return Err(ARK_VK_ERR_INVALID_ARG);
                        }
                        let imported = unsafe {
                            import_win32_buffer_on_device(
                                &ctx.instance,
                                ctx.physical_device,
                                &ctx.device,
                                d.win32_handle as vk::HANDLE,
                                buf_desc,
                            )
                        }
                        .map_err(|_| ARK_VK_ERR_EXECUTION)?;
                        ImportedResourceEntry {
                            generation: d.generation,
                            size_bytes: buf_desc.size_bytes,
                            resource: ImportedVkResource::ExternalBuffer(imported),
                            format: vk::Format::UNDEFINED,
                            aspect: vk::ImageAspectFlags::empty(),
                            extent: vk::Extent3D::default(),
                            samples: vk::SampleCountFlags::TYPE_1,
                            usage: vk::ImageUsageFlags::empty(),
                            array_layers: 1,
                            current_layout: vk::ImageLayout::UNDEFINED,
                        }
                    } else {
                        // Zero-TDR invariant: hardware GPUs MUST NOT fabricate
                        // zeroed buffers. A non-external buffer import is only
                        // legal with real caller bytes (`initial_data`):
                        // the client snapshots CPU-visible UPLOAD-heap CBV
                        // ranges (live mapped ring bytes) into the Vulkan
                        // buffer below. Empty/zeroed fabrication still fails
                        // closed on hardware exactly as before.
                        if !state.is_cpu_device && initial_data.is_empty() {
                            return Err(ARK_VK_ERR_INVALID_ARG);
                        }
                        if !state.is_cpu_device && (initial_data.len() as u64) != buf_desc.size_bytes {
                            return Err(ARK_VK_ERR_INVALID_ARG);
                        }
                        // Texel buffer views require UNIFORM_TEXEL_BUFFER /
                        // STORAGE_TEXEL_BUFFER usage on the backing buffer
                        // (VUID-VkBufferViewCreateInfo-buffer-00932); any imported
                        // buffer may back a texel view, so always request both.
                        let vk_usage = buf_desc.vk_buffer_usage()
                            | vk::BufferUsageFlags::TRANSFER_SRC
                            | vk::BufferUsageFlags::TRANSFER_DST
                            | vk::BufferUsageFlags::UNIFORM_TEXEL_BUFFER
                            | vk::BufferUsageFlags::STORAGE_TEXEL_BUFFER;
                        let buf = ctx
                            .create_host_buffer(buf_desc.size_bytes, vk_usage)
                            .map_err(|_| ARK_VK_ERR_EXECUTION)?;
                        if !initial_data.is_empty() {
                            if (initial_data.len() as u64) > buf.size {
                                ctx.destroy_buffer(buf);
                                return Err(ARK_VK_ERR_INVALID_ARG);
                            }
                            if ctx.write_buffer_bytes(&buf, initial_data).is_err() {
                                ctx.destroy_buffer(buf);
                                return Err(ARK_VK_ERR_EXECUTION);
                            }
                        }
                        let sz = buf.size;
                        ImportedResourceEntry {
                            generation: d.generation,
                            size_bytes: sz,
                            resource: ImportedVkResource::LocalBuffer(buf),
                            format: vk::Format::UNDEFINED,
                            aspect: vk::ImageAspectFlags::empty(),
                            extent: vk::Extent3D::default(),
                            samples: vk::SampleCountFlags::TYPE_1,
                            usage: vk::ImageUsageFlags::empty(),
                            array_layers: 1,
                            current_layout: vk::ImageLayout::UNDEFINED,
                        }
                    }
                }
                ARK_VK_IMPORT_KIND_TEXTURE_2D | ARK_VK_IMPORT_KIND_TEXTURE_2D_ARRAY | ARK_VK_IMPORT_KIND_TEXTURE_3D => {
                    let tex_desc = build_shared_texture_desc(d)?;
                    let vk_fmt = tex_desc.format.as_vk();
                    let aspect = tex_desc.format.vk_aspect_mask();
                    let extent = tex_desc.vk_extent();
                    if d.win32_handle != 0 {
                        if !ctx.has_external_memory_win32 {
                            return Err(ARK_VK_ERR_GPU_INIT);
                        }
                        let req_luid = AdapterLuid::from_u64(d.adapter_luid);
                        let dev_luid = ctx.adapter_luid.map(AdapterLuid).unwrap_or(AdapterLuid::ZERO);
                        if !req_luid.matches_strict(dev_luid) {
                            return Err(ARK_VK_ERR_INVALID_ARG);
                        }
                        let imported = unsafe {
                            import_win32_texture_on_device(
                                &ctx.instance,
                                ctx.physical_device,
                                &ctx.device,
                                d.win32_handle as vk::HANDLE,
                                tex_desc,
                            )
                        }
                        .map_err(|_| ARK_VK_ERR_EXECUTION)?;
                        ImportedResourceEntry {
                            generation: d.generation,
                            resource: ImportedVkResource::ExternalTexture(imported),
                            format: vk_fmt,
                            aspect,
                            extent,
                            samples: tex_desc.vk_sample_count().map_err(|_| ARK_VK_ERR_INVALID_ARG)?,
                            usage: tex_desc.vk_image_usage(),
                            array_layers: tex_desc.vk_array_layers(),
                            size_bytes: tex_desc.estimated_byte_size(),
                            // D3D12 COMMON interop resources map to Vulkan GENERAL.
                            current_layout: vk::ImageLayout::GENERAL,
                        }
                    } else {
                        // Zero-TDR invariant: hardware GPUs MUST NOT fabricate non-external textures.
                        if !state.is_cpu_device {
                            return Err(ARK_VK_ERR_INVALID_ARG);
                        }
                        let mut vk_usage = tex_desc.vk_image_usage();
                        if !tex_desc.format.is_depth() && !tex_desc.format.is_block_compressed() {
                            vk_usage |= vk::ImageUsageFlags::TRANSFER_SRC | vk::ImageUsageFlags::TRANSFER_DST;
                        }
                        if !initial_data.is_empty() {
                            let mips = split_texture_mip_slices(&tex_desc, initial_data)?;
                            let final_layout = if vk_usage.contains(vk::ImageUsageFlags::STORAGE)
                                && !vk_usage.contains(vk::ImageUsageFlags::SAMPLED)
                            {
                                vk::ImageLayout::GENERAL
                            } else {
                                vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL
                            };
                            let img = ctx
                                .create_texture_with_mips(&TextureUploadSpec {
                                    image_type: tex_desc.dimension.as_vk_image_type(),
                                    view_type: tex_desc.dimension.as_vk_view_type(),
                                    format: vk_fmt,
                                    extent,
                                    array_layers: tex_desc.vk_array_layers(),
                                    usage: vk_usage,
                                    final_layout,
                                    mips,
                                })
                                .map_err(|_| ARK_VK_ERR_EXECUTION)?;
                            ImportedResourceEntry {
                                generation: d.generation,
                                resource: ImportedVkResource::LocalTexture(img),
                                format: vk_fmt,
                                aspect,
                                extent,
                                // `create_texture_with_mips` always uses TYPE_1.
                                samples: vk::SampleCountFlags::TYPE_1,
                                usage: vk_usage,
                                array_layers: tex_desc.vk_array_layers(),
                                size_bytes: tex_desc.estimated_byte_size(),
                                current_layout: final_layout,
                            }
                        } else {
                            let samples = tex_desc.vk_sample_count().map_err(|_| ARK_VK_ERR_INVALID_ARG)?;
                            let img = ctx
                                .create_image(&ImageCreateDesc {
                                    image_type: tex_desc.dimension.as_vk_image_type(),
                                    view_type: tex_desc.dimension.as_vk_view_type(),
                                    format: vk_fmt,
                                    extent,
                                    mip_levels: tex_desc.mip_levels,
                                    array_layers: tex_desc.vk_array_layers(),
                                    samples,
                                    usage: vk_usage,
                                })
                                .map_err(|_| ARK_VK_ERR_EXECUTION)?;
                            ImportedResourceEntry {
                                generation: d.generation,
                                resource: ImportedVkResource::LocalTexture(img),
                                format: vk_fmt,
                                aspect,
                                extent,
                                samples,
                                usage: vk_usage,
                                array_layers: tex_desc.vk_array_layers(),
                                size_bytes: tex_desc.estimated_byte_size(),
                                current_layout: vk::ImageLayout::UNDEFINED,
                            }
                        }
                    }
                }
                _ => return Err(ARK_VK_ERR_INVALID_ARG),
            }
        } else {
            // Routing-only mode (`enable_gpu == 0`): validate descriptor and retain metadata.
            let (fmt, ext, sz, samples, usage, array_layers) = match d.import_kind {
                ARK_VK_IMPORT_KIND_BUFFER => {
                    let b = build_shared_buffer_desc(d)?;
                    (
                        vk::Format::UNDEFINED,
                        vk::Extent3D::default(),
                        b.size_bytes,
                        vk::SampleCountFlags::TYPE_1,
                        vk::ImageUsageFlags::empty(),
                        1,
                    )
                }
                ARK_VK_IMPORT_KIND_TEXTURE_2D | ARK_VK_IMPORT_KIND_TEXTURE_2D_ARRAY | ARK_VK_IMPORT_KIND_TEXTURE_3D => {
                    let t = build_shared_texture_desc(d)?;
                    (
                        t.format.as_vk(),
                        t.vk_extent(),
                        t.estimated_byte_size(),
                        t.vk_sample_count().unwrap_or(vk::SampleCountFlags::TYPE_1),
                        t.vk_image_usage(),
                        t.vk_array_layers(),
                    )
                }
                ARK_VK_IMPORT_KIND_SAMPLER => (
                    vk::Format::UNDEFINED,
                    vk::Extent3D::default(),
                    0,
                    vk::SampleCountFlags::TYPE_1,
                    vk::ImageUsageFlags::empty(),
                    1,
                ),
                _ => return Err(ARK_VK_ERR_INVALID_ARG),
            };
            ImportedResourceEntry {
                generation: d.generation,
                resource: ImportedVkResource::MetadataOnly,
                format: fmt,
                aspect: vk::ImageAspectFlags::empty(),
                extent: ext,
                samples,
                usage,
                array_layers,
                size_bytes: sz,
                current_layout: vk::ImageLayout::UNDEFINED,
            }
        };

        // Deterministically destroy any replaced older-generation resource (0 leaks).
        if let Some(old) = state.imported_resources.insert(d.resource_id, new_entry) {
            let ctx_ref = state.ctx.as_deref();
            old.destroy(ctx_ref);
        }
        Ok(ARK_VK_OK)
    })
}

/// Deterministically evicts and destroys an imported Vulkan resource by `resource_id` (`0` leaks).
/// Idempotent when `resource_id` is absent.
///
/// # Safety
/// `handle` must be a valid non-null pointer returned by [`ark_vk_pipeline_create`].
#[no_mangle]
pub unsafe extern "C" fn ark_vk_pipeline_evict_resource(handle: *mut ArkVkPipelineHandle, resource_id: u64) -> i32 {
    ffi_guard(|| {
        if handle.is_null() {
            return Err(ARK_VK_ERR_NULL_PTR);
        }
        if resource_id == 0 {
            return Err(ARK_VK_ERR_INVALID_ARG);
        }
        let mut state = lock_recover(&unsafe { &*handle }.state);
        if let Some(old) = state.imported_resources.remove(&resource_id) {
            let ctx_ref = state.ctx.as_deref();
            old.destroy(ctx_ref);
        }
        Ok(ARK_VK_OK)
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
        let pass_sig = if pass_sig_raw.is_empty() {
            pass_name.clone()
        } else {
            pass_sig_raw.to_owned()
        };
        let pso_hash = unsafe { read_utf8(s.pso_hash_utf8, s.pso_hash_len)? }.to_owned();
        if pso_hash.is_empty() {
            return Err(ARK_VK_ERR_INVALID_ARG);
        }
        let shader_sha = {
            let v = unsafe { read_utf8(s.shader_sha256_utf8, s.shader_sha256_len)? };
            (!v.is_empty()).then(|| v.to_owned())
        };
        let push_bytes = unsafe { read_bytes(s.push_constants, s.push_constants_len, MAX_PUSH_CONST_LEN)? };
        let bound_resources = unsafe { read_bound_resources(s.bound_resources, s.bound_resource_count)? };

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
        // Remap logical `register_space` descriptor sets to the compiled
        // PSO's physical Vulkan sets before any binding validation (the live
        // host builds sets from raw root-signature spaces such as 999/1000).
        let bound_resources = if let Some(compiled) = state.compiled_psos.get(&pso_hash) {
            let set_remap = compiled.set_remap().clone();
            let mut remapped: Vec<ArkVkBoundResourceC> = bound_resources.to_vec();
            remap_bound_resource_sets(&mut remapped, &set_remap);
            remapped
        } else {
            bound_resources.to_vec()
        };
        let decision = state.router.route_pass(&pass_sig, &pso_hash, shader_sha.as_deref());
        let explicit_fence = (s.signal_timeline_value != 0).then_some(s.signal_timeline_value);

        if !decision.execute_on_vulkan {
            let receipt =
                state
                    .router
                    .record_receipt(s.frame_index, &pass_name, &pass_sig, &pso_hash, &decision, 0.0, None);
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
            let can_use_cpu_scratch = state.is_cpu_device && state.allow_cpu_scratch && state.scratch.is_some();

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
                    ref ctx,
                    ref mut imported_resources,
                    ref mut vk_submit_count,
                    ref shadow_out,
                    ref mut shadow_png_count,
                    ..
                } = *state;
                let exec = executor.as_mut().expect("executor present");

                if !bound_resources.is_empty() {
                    // Explicit real imported GPU resources supplied: validate 100% completeness
                    // BEFORE any vkQueueSubmit (zero dummy scratch buffers permitted).
                    match compiled_psos.get(&pso_hash) {
                        Some(compiled) => match validate_real_pass_bindings(
                            compiled,
                            &bound_resources,
                            imported_resources,
                            ctx.as_deref(),
                        ) {
                            Ok(mut resolved) => {
                                let texel_views = std::mem::take(&mut resolved.texel_views);
                                let owned_samplers = std::mem::take(&mut resolved.owned_samplers);
                                let outcome_inner = match compiled {
                                    CompiledBridgePso::Compute { pso, cs, .. } => {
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
                                            (65535, 65535)
                                        };
                                        *vk_submit_count = vk_submit_count.saturating_add(1);
                                        match exec.execute_compute_pass_async(
                                            pso,
                                            cs,
                                            &ComputePassDesc {
                                                name: &pass_name,
                                                dispatch: [
                                                    s.dispatch_x.clamp(1, max_xy),
                                                    s.dispatch_y.clamp(1, max_xy),
                                                    s.dispatch_z.clamp(1, max_z),
                                                ],
                                                bindings: &resolved.descriptors,
                                                push_constants: &pc_buf[..needed_pc],
                                            },
                                        ) {
                                            Ok(r) => ExecutionOutcome::Executed(r.timing.gpu_time_ms),
                                            Err(e) => ExecutionOutcome::Failed(e.to_string()),
                                        }
                                    }
                                    CompiledBridgePso::Graphics { pso, vs, ps, .. } => {
                                        let needed_pc = pso
                                            .layout_spec
                                            .push_constant_ranges
                                            .first()
                                            .map(|r| r.size as usize)
                                            .unwrap_or(0);
                                        let mut pc_buf = vec![0u8; needed_pc.max(push_bytes.len())];
                                        pc_buf[..push_bytes.len()].copy_from_slice(push_bytes);
                                        let (eff_w, eff_h) = match resolved.attachment_max_extent {
                                            Some((mw, mh)) => (s.width.clamp(1, mw), s.height.clamp(1, mh)),
                                            None => (s.width.max(1), s.height.max(1)),
                                        };
                                        let draw_cmd = if resolved.index_buffer.is_some() {
                                            DrawCommand::DrawIndexed {
                                                index_count: s.vertex_or_index_count.max(1),
                                                instance_count: s.instance_count.max(1),
                                                first_index: 0,
                                                vertex_offset: 0,
                                                first_instance: 0,
                                            }
                                        } else {
                                            DrawCommand::Draw {
                                                vertex_count: s.vertex_or_index_count.max(1),
                                                instance_count: s.instance_count.max(1),
                                                first_vertex: 0,
                                                first_instance: 0,
                                            }
                                        };
                                        *vk_submit_count = vk_submit_count.saturating_add(1);
                                        // ShadowVerify NEVER writes the imported live RTV0/DSV:
                                        // render into dedicated offscreen copies (optionally
                                        // emitting the same-frame `shadow_<seq>_vulkan.png`).
                                        let external_res = if is_shadow {
                                            execute_shadow_graphics_offscreen(
                                                exec,
                                                pso,
                                                vs,
                                                ps.as_ref(),
                                                &resolved,
                                                &pass_name,
                                                eff_w,
                                                eff_h,
                                                draw_cmd,
                                                &pc_buf[..needed_pc],
                                                shadow_out.as_deref(),
                                                *vk_submit_count,
                                                shadow_png_count,
                                            )
                                        } else {
                                            exec.execute_graphics_pass_external(
                                                pso,
                                                vs,
                                                ps.as_ref(),
                                                &ExternalGraphicsPassDesc {
                                                    name: &pass_name,
                                                    width: eff_w,
                                                    height: eff_h,
                                                    clear_color: [0.0, 0.0, 0.0, 1.0],
                                                    clear_depth: 1.0,
                                                    clear_stencil: 0,
                                                    color_attachments: &resolved.color_attachments,
                                                    depth_attachment: resolved.depth_attachment,
                                                    vertex_buffers: &resolved.vertex_buffers,
                                                    index_buffer: resolved.index_buffer,
                                                    draw: draw_cmd,
                                                    bindings: &resolved.descriptors,
                                                    push_constants: &pc_buf[..needed_pc],
                                                },
                                            )
                                            .map_err(|e| e.to_string())
                                        };
                                        match external_res {
                                            Ok(t) => {
                                                // Only true cutover transitions the imported RTs;
                                                // ShadowVerify rendered into offscreen copies and
                                                // left every imported layout/content untouched.
                                                if !is_shadow {
                                                    for tex_id in resolved.transitioned_texture_ids {
                                                        if let Some(entry) = imported_resources.get_mut(&tex_id) {
                                                            entry.current_layout = vk::ImageLayout::GENERAL;
                                                        }
                                                    }
                                                }
                                                ExecutionOutcome::Executed(t.gpu_time_ms)
                                            }
                                            Err(e) => ExecutionOutcome::Failed(e),
                                        }
                                    }
                                };
                                // Execution is complete (or failed): destroy this submit's
                                // texel buffer views now — 0 leaks across submit/evict/destroy.
                                destroy_texel_buffer_views(exec.device_ctx(), texel_views);
                                destroy_owned_samplers(exec.device_ctx(), owned_samplers);
                                outcome_inner
                            }
                            Err(detail) => ExecutionOutcome::Unbound(detail),
                        },
                        None => {
                            ExecutionOutcome::Failed(format!("compiled PSO `{pso_hash}` missing from bridge table"))
                        }
                    }
                } else if !can_use_cpu_scratch {
                    // Hard fail-closed BEFORE `vkQueueSubmit`: hardware GPU (or CPU device without
                    // explicit `allow_cpu_scratch`) with 0 real imported resources MUST NEVER submit!
                    let detail = match compiled_psos.get(&pso_hash) {
                        Some(compiled) => match validate_real_pass_bindings(
                            compiled,
                            &bound_resources,
                            imported_resources,
                            ctx.as_deref(),
                        ) {
                            Err(msg) => msg,
                            Ok(resolved) => {
                                // Probe path: never executes; destroy any views defensively.
                                destroy_texel_buffer_views(exec.device_ctx(), resolved.texel_views);
                                destroy_owned_samplers(exec.device_ctx(), resolved.owned_samplers);
                                "ArkVkPassSubmitC supplied 0 real imported GPU resources".to_owned()
                            }
                        },
                        None => {
                            format!("no real imported resources supplied for PSO `{pso_hash}` on non-scratch device")
                        }
                    };
                    ExecutionOutcome::Unbound(detail)
                } else {
                    // Software CPU device (Lavapipe) with explicit `allow_cpu_scratch=1` offline test path.
                    let scr = scratch.as_ref().expect("cpu scratch verified present");
                    match compiled_psos.get(&pso_hash) {
                        Some(CompiledBridgePso::Compute { pso, cs, .. }) => match scr.bindings_for_shaders(&[cs]) {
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
                                match exec.execute_compute_pass_async(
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
                        },
                        Some(CompiledBridgePso::Graphics { pso, vs, ps, .. }) => {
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
                                    let vbs: Vec<&GpuBuffer> = vec![&scr.vertex_buf; pso.vertex_bindings.len()];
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
                        None => {
                            ExecutionOutcome::Failed(format!("compiled PSO `{pso_hash}` missing from bridge table"))
                        }
                    }
                }
            };

            // Bounded diagnostic: first 24 real submissions identify any pass that
            // hangs the GPU (last logged pass before a TDR is the prime suspect).
            {
                use std::sync::atomic::{AtomicU64, Ordering as AOrd};
                static SUBMIT_LOG: AtomicU64 = AtomicU64::new(0);
                let n = SUBMIT_LOG.fetch_add(1, AOrd::AcqRel);
                if n < 24 {
                    let state_str = match &outcome {
                        ExecutionOutcome::Executed(_) => "EXECUTED",
                        ExecutionOutcome::Unbound(_) => "UNBOUND",
                        ExecutionOutcome::Failed(_) => "FAILED",
                    };
                    let detail_str = match &outcome {
                        ExecutionOutcome::Executed(ms) => format!(" gpu_ms={ms:.3}"),
                        ExecutionOutcome::Unbound(d) => format!(" unbound: {d}"),
                        ExecutionOutcome::Failed(e) => format!(" failed: {e}"),
                    };
                    eprintln!(
                        "ark_vk_pipeline submit#{n} pass={pass_name} pso={pso_hash} bound={} shadow={is_shadow} -> {state_str}{detail_str}",
                        bound_resources.len()
                    );
                }
            }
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
                        s.frame_index,
                        &pass_name,
                        &pass_sig,
                        &pso_hash,
                        NativeFallbackReason::ExecutionFailed,
                        err_msg,
                    );
                    if !out_receipt.is_null() {
                        unsafe { *out_receipt = receipt_to_c(&receipt) };
                    }
                    return Err(ARK_VK_ERR_EXECUTION);
                }
            }
        }

        let receipt = state.router.record_receipt(
            s.frame_index,
            &pass_name,
            &pass_sig,
            &pso_hash,
            &decision,
            gpu_ms,
            explicit_fence,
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

    use crate::pass_router::{combine_stage_hashes, spirv_words_sha256};
    use ark_dxil_vk::difftest::{FIXTURE_CS_ALU, FIXTURE_MS_CLUSTER, FIXTURE_PS_MAT, FIXTURE_VS_MAT};

    fn c_buf_to_str(buf: &[u8]) -> &str {
        CStr::from_bytes_until_nul(buf).unwrap().to_str().unwrap()
    }

    #[test]
    fn remap_bound_resource_sets_maps_logical_spaces_and_skips_attachments() {
        let map: std::collections::BTreeMap<u32, u32> = [(0, 0), (3, 1), (999, 2), (1000, 3)].into_iter().collect();
        let mut res = vec![
            ArkVkBoundResourceC::imported(ARK_VK_RESOURCE_KIND_UNIFORM_BUFFER, 1000, 0, 0, 7, 0, 256),
            ArkVkBoundResourceC::imported(ARK_VK_RESOURCE_KIND_SAMPLED_IMAGE, 999, 0, 0, 8, 0, 0),
            ArkVkBoundResourceC::imported(ARK_VK_RESOURCE_KIND_RENDER_TARGET, 0, 0, 0, 9, 0, 0),
            ArkVkBoundResourceC::imported(ARK_VK_RESOURCE_KIND_VERTEX_BUFFER, 2, 0, 0, 10, 0, 128),
            ArkVkBoundResourceC::imported(ARK_VK_RESOURCE_KIND_STORAGE_BUFFER, 42, 0, 0, 11, 0, 64),
        ];
        remap_bound_resource_sets(&mut res, &map);
        assert_eq!(res[0].set, 3, "space1000 -> phys 3");
        assert_eq!(res[1].set, 2, "space999 -> phys 2");
        assert_eq!(res[2].set, 0, "RT slot untouched");
        assert_eq!(res[3].set, 2, "VB slot untouched");
        assert_eq!(res[4].set, 42, "unmapped logical set passes through");
        // Identity map is a no-op.
        let id: std::collections::BTreeMap<u32, u32> = [(0, 0), (1, 1)].into_iter().collect();
        let mut res2 = vec![ArkVkBoundResourceC::imported(
            ARK_VK_RESOURCE_KIND_UNIFORM_BUFFER,
            1,
            0,
            0,
            7,
            0,
            256,
        )];
        remap_bound_resource_sets(&mut res2, &id);
        assert_eq!(res2[0].set, 1);
    }

    #[test]
    fn shadow_png_filename_and_env_resolution_are_pure() {
        assert_eq!(shadow_png_filename(0), "shadow_0_vulkan.png");
        assert_eq!(shadow_png_filename(42), "shadow_42_vulkan.png");
        assert_eq!(shadow_out_from_env_fn(|_| None), None);
        assert_eq!(shadow_out_from_env_fn(|_| Some("  ".into())), None);
        assert_eq!(
            shadow_out_from_env_fn(|k| (k == ENV_REAL_SHADER_SHADOW_OUT).then(|| "C:/runs/passes".into())),
            Some(PathBuf::from("C:/runs/passes"))
        );
    }

    fn copy_meta(
        format: vk::Format,
        aspect: vk::ImageAspectFlags,
        samples: vk::SampleCountFlags,
        usage: vk::ImageUsageFlags,
    ) -> AttachmentCopyMeta {
        AttachmentCopyMeta {
            format,
            aspect,
            extent: vk::Extent3D {
                width: 64,
                height: 64,
                depth: 1,
            },
            samples,
            usage,
            array_layers: 1,
        }
    }

    fn copy_desc(src: AttachmentCopyMeta, dst: AttachmentCopyMeta) -> CopyImageMip0Desc {
        CopyImageMip0Desc {
            src,
            dst,
            src_layout: vk::ImageLayout::GENERAL,
            width: 32,
            height: 32,
        }
    }

    const XFER_SRC: vk::ImageUsageFlags = vk::ImageUsageFlags::TRANSFER_SRC;
    const XFER_DST: vk::ImageUsageFlags = vk::ImageUsageFlags::TRANSFER_DST;

    #[test]
    fn copy_image_mip0_bounded_wait_classifies_timeout_as_fail_closed() {
        // Bounded wait: finite, far beyond a real mip-0 copy, far below any
        // driver watchdog that would turn a stalled cross-API transfer into
        // ERROR_DEVICE_LOST on the host recording thread.
        assert!(COPY_IMAGE_MIP0_WAIT_TIMEOUT_NS >= 100_000_000);
        assert!(COPY_IMAGE_MIP0_WAIT_TIMEOUT_NS <= 10_000_000_000);
        assert_eq!(classify_copy_fence_wait(Ok(())), Ok(()));
        let timeout = classify_copy_fence_wait(Err(vk::Result::TIMEOUT)).unwrap_err();
        assert!(timeout.contains("timed out"), "timeout msg: {timeout}");
        assert!(timeout.contains("fail closed"), "timeout msg: {timeout}");
        let lost = classify_copy_fence_wait(Err(vk::Result::ERROR_DEVICE_LOST)).unwrap_err();
        assert!(lost.contains("ERROR_DEVICE_LOST"), "lost msg: {lost}");
    }

    #[test]
    fn copy_image_mip0_preflight_accepts_valid_rgba_hdr_and_depth() {
        // Plain RGBA8 1x -> 1x.
        let rgba = copy_meta(
            vk::Format::R8G8B8A8_UNORM,
            vk::ImageAspectFlags::COLOR,
            vk::SampleCountFlags::TYPE_1,
            XFER_SRC,
        );
        let rgba_dst = copy_meta(
            vk::Format::R8G8B8A8_UNORM,
            vk::ImageAspectFlags::COLOR,
            vk::SampleCountFlags::TYPE_1,
            XFER_DST,
        );
        assert_eq!(
            plan_copy_image_mip0(&copy_desc(rgba, rgba_dst)),
            Ok(CopyImageMip0Plan::Copy)
        );
        // HDR float RT (the live ASA scene target class).
        let hdr = copy_meta(
            vk::Format::R16G16B16A16_SFLOAT,
            vk::ImageAspectFlags::COLOR,
            vk::SampleCountFlags::TYPE_1,
            XFER_SRC,
        );
        let hdr_dst = copy_meta(
            vk::Format::R16G16B16A16_SFLOAT,
            vk::ImageAspectFlags::COLOR,
            vk::SampleCountFlags::TYPE_1,
            XFER_DST,
        );
        assert_eq!(
            plan_copy_image_mip0(&copy_desc(hdr, hdr_dst)),
            Ok(CopyImageMip0Plan::Copy)
        );
        // Depth-only and depth+stencil with canonical aspects.
        let d32 = copy_meta(
            vk::Format::D32_SFLOAT,
            vk::ImageAspectFlags::DEPTH,
            vk::SampleCountFlags::TYPE_1,
            XFER_SRC,
        );
        let d32_dst = copy_meta(
            vk::Format::D32_SFLOAT,
            vk::ImageAspectFlags::DEPTH,
            vk::SampleCountFlags::TYPE_1,
            XFER_DST,
        );
        assert_eq!(
            plan_copy_image_mip0(&copy_desc(d32, d32_dst)),
            Ok(CopyImageMip0Plan::Copy)
        );
        let ds = vk::ImageAspectFlags::DEPTH | vk::ImageAspectFlags::STENCIL;
        let d24 = copy_meta(
            vk::Format::D24_UNORM_S8_UINT,
            ds,
            vk::SampleCountFlags::TYPE_1,
            XFER_SRC,
        );
        let d24_dst = copy_meta(
            vk::Format::D24_UNORM_S8_UINT,
            ds,
            vk::SampleCountFlags::TYPE_1,
            XFER_DST,
        );
        assert_eq!(
            plan_copy_image_mip0(&copy_desc(d24, d24_dst)),
            Ok(CopyImageMip0Plan::Copy)
        );
        // Equal MSAA counts copy legally.
        let ms4 = copy_meta(
            vk::Format::R8G8B8A8_UNORM,
            vk::ImageAspectFlags::COLOR,
            vk::SampleCountFlags::TYPE_4,
            XFER_SRC,
        );
        let ms4_dst = copy_meta(
            vk::Format::R8G8B8A8_UNORM,
            vk::ImageAspectFlags::COLOR,
            vk::SampleCountFlags::TYPE_4,
            XFER_DST,
        );
        assert_eq!(
            plan_copy_image_mip0(&copy_desc(ms4, ms4_dst)),
            Ok(CopyImageMip0Plan::Copy)
        );
    }

    #[test]
    fn copy_image_mip0_preflight_rejects_msaa_resolve_from_imported_image() {
        // Live evidence (rung seq=0..20, 2026-12-11): `vkCmdResolveImage`
        // from a D3D12-imported MSAA image froze the NVIDIA fence wait at the
        // first MSAA LOAD attachment. Mismatch must fail closed pre-submit so
        // the shadow executor degrades to a CLEAR-seeded offscreen copy.
        let src = copy_meta(
            vk::Format::B10G11R11_UFLOAT_PACK32,
            vk::ImageAspectFlags::COLOR,
            vk::SampleCountFlags::TYPE_4,
            XFER_SRC,
        );
        let dst = copy_meta(
            vk::Format::B10G11R11_UFLOAT_PACK32,
            vk::ImageAspectFlags::COLOR,
            vk::SampleCountFlags::TYPE_1,
            XFER_DST,
        );
        let err = plan_copy_image_mip0(&copy_desc(src, dst)).unwrap_err();
        assert!(err.contains("sample count mismatch"), "{err}");
    }

    #[test]
    fn copy_image_mip0_preflight_rejects_every_driver_killing_mismatch() {
        let base_src = copy_meta(
            vk::Format::R8G8B8A8_UNORM,
            vk::ImageAspectFlags::COLOR,
            vk::SampleCountFlags::TYPE_1,
            XFER_SRC,
        );
        let base_dst = copy_meta(
            vk::Format::R8G8B8A8_UNORM,
            vk::ImageAspectFlags::COLOR,
            vk::SampleCountFlags::TYPE_1,
            XFER_DST,
        );
        // 1x -> MSAA: no legal copy/resolve form; must fail closed pre-submit.
        let msaa_dst = AttachmentCopyMeta {
            samples: vk::SampleCountFlags::TYPE_4,
            ..base_dst
        };
        let err = plan_copy_image_mip0(&copy_desc(base_src, msaa_dst)).unwrap_err();
        assert!(err.contains("sample count mismatch"), "{err}");
        // Zero extent.
        let mut d = copy_desc(base_src, base_dst);
        d.width = 0;
        assert!(plan_copy_image_mip0(&d).unwrap_err().contains("zero extent"));
        // Format-class mismatch (RGBA8 src vs HDR dst).
        let hdr_dst = copy_meta(
            vk::Format::R16G16B16A16_SFLOAT,
            vk::ImageAspectFlags::COLOR,
            vk::SampleCountFlags::TYPE_1,
            XFER_DST,
        );
        assert!(plan_copy_image_mip0(&copy_desc(base_src, hdr_dst))
            .unwrap_err()
            .contains("format mismatch"));
        // Aspect mismatch (depth format carrying COLOR aspect).
        let bad_depth = copy_meta(
            vk::Format::D32_SFLOAT,
            vk::ImageAspectFlags::COLOR,
            vk::SampleCountFlags::TYPE_1,
            XFER_SRC,
        );
        let bad_depth_dst = copy_meta(
            vk::Format::D32_SFLOAT,
            vk::ImageAspectFlags::COLOR,
            vk::SampleCountFlags::TYPE_1,
            XFER_DST,
        );
        assert!(plan_copy_image_mip0(&copy_desc(bad_depth, bad_depth_dst))
            .unwrap_err()
            .contains("aspect mismatch"));
        // Missing transfer usage on either side.
        let no_xfer_src = AttachmentCopyMeta {
            usage: vk::ImageUsageFlags::SAMPLED,
            ..base_src
        };
        assert!(plan_copy_image_mip0(&copy_desc(no_xfer_src, base_dst))
            .unwrap_err()
            .contains("TRANSFER_SRC"));
        let no_xfer_dst = AttachmentCopyMeta {
            usage: vk::ImageUsageFlags::COLOR_ATTACHMENT,
            ..base_dst
        };
        assert!(plan_copy_image_mip0(&copy_desc(base_src, no_xfer_dst))
            .unwrap_err()
            .contains("TRANSFER_DST"));
        // Extent beyond the source image.
        let mut d = copy_desc(base_src, base_dst);
        d.width = 128;
        assert!(plan_copy_image_mip0(&d).unwrap_err().contains("exceeds"));
        // UNDEFINED source layout.
        let mut d = copy_desc(base_src, base_dst);
        d.src_layout = vk::ImageLayout::UNDEFINED;
        assert!(plan_copy_image_mip0(&d).unwrap_err().contains("UNDEFINED"));
        // MSAA depth -> 1x must fail closed like every other mismatch.
        let msaa_depth = copy_meta(
            vk::Format::D32_SFLOAT,
            vk::ImageAspectFlags::DEPTH,
            vk::SampleCountFlags::TYPE_4,
            XFER_SRC,
        );
        let depth_dst = copy_meta(
            vk::Format::D32_SFLOAT,
            vk::ImageAspectFlags::DEPTH,
            vk::SampleCountFlags::TYPE_1,
            XFER_DST,
        );
        assert!(plan_copy_image_mip0(&copy_desc(msaa_depth, depth_dst))
            .unwrap_err()
            .contains("sample count mismatch"));
        // BC format with non-block-aligned extent.
        let bc_src = copy_meta(
            vk::Format::BC7_UNORM_BLOCK,
            vk::ImageAspectFlags::COLOR,
            vk::SampleCountFlags::TYPE_1,
            XFER_SRC,
        );
        let bc_dst = copy_meta(
            vk::Format::BC7_UNORM_BLOCK,
            vk::ImageAspectFlags::COLOR,
            vk::SampleCountFlags::TYPE_1,
            XFER_DST,
        );
        let mut d = copy_desc(bc_src, bc_dst);
        d.width = 30;
        assert!(plan_copy_image_mip0(&d).unwrap_err().contains("block-aligned"));
        d.width = 32;
        assert_eq!(plan_copy_image_mip0(&d), Ok(CopyImageMip0Plan::Copy));
    }

    #[test]
    fn arkv_cabi_validates_handshake_fail_closed_and_executes_real_vulkan_passes() {
        assert_eq!(ark_vk_pipeline_abi_version(), PIPELINE_ABI_VERSION);
        let mut handle = core::ptr::null_mut();
        unsafe {
            assert_eq!(
                ark_vk_pipeline_create(core::ptr::null(), &mut handle),
                ARK_VK_ERR_NULL_PTR
            );
            let bad = ArkVkPipelineConfigC {
                magic: 0xDEAD_BEEF,
                ..Default::default()
            };
            assert_eq!(ark_vk_pipeline_create(&bad, &mut handle), ARK_VK_ERR_ABI_MISMATCH);

            let cache_dir = std::env::temp_dir()
                .join(format!("ark-vk-cabi-test-{}", std::process::id()))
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
            assert_eq!(ark_vk_pipeline_create(&cfg, &mut handle), ARK_VK_OK);
            let mut rec = ArkVkPassReceiptC::default();
            assert_eq!(ark_vk_pipeline_last_receipt(handle, &mut rec), ARK_VK_ERR_NO_RECEIPT);

            // Unknown PSO -> NativeOnly(UnknownPso)
            let sub_u = ArkVkPassSubmitC {
                frame_index: 1,
                pass_name_utf8: "RDG/Unknown".as_ptr(),
                pass_name_len: 11,
                pso_hash_utf8: "pso_unregistered".as_ptr(),
                pso_hash_len: 16,
                ..Default::default()
            };
            assert_eq!(ark_vk_pipeline_submit_pass(handle, &sub_u, &mut rec), ARK_VK_OK);
            assert_eq!(
                (
                    rec.decision,
                    rec.fallback_reason,
                    rec.executed_on_vulkan,
                    rec.timeline_fence_value
                ),
                (
                    PassEligibility::NativeOnly as u32,
                    NativeFallbackReason::UnknownPso as u32,
                    0,
                    0
                )
            );

            // Mesh PSO -> rejected & routes fail-closed to NativeOnly(UnsupportedShaderFeature)
            let reg_m = ArkVkPsoRegistrationC {
                pso_kind: ARK_VK_PSO_KIND_MESH,
                pso_hash_utf8: "pso_mesh_0".as_ptr(),
                pso_hash_len: 10,
                vs_or_cs_dxil: FIXTURE_MS_CLUSTER.as_ptr(),
                vs_or_cs_dxil_len: FIXTURE_MS_CLUSTER.len() as u64,
                ..Default::default()
            };
            assert_eq!(ark_vk_pipeline_register_pso(handle, &reg_m), ARK_VK_ERR_PSO_MAP);
            let sub_m = ArkVkPassSubmitC {
                frame_index: 1,
                pass_name_utf8: "RDG/Mesh".as_ptr(),
                pass_name_len: 8,
                pso_hash_utf8: "pso_mesh_0".as_ptr(),
                pso_hash_len: 10,
                ..Default::default()
            };
            assert_eq!(ark_vk_pipeline_submit_pass(handle, &sub_m, &mut rec), ARK_VK_OK);
            assert_eq!(
                rec.fallback_reason,
                NativeFallbackReason::UnsupportedShaderFeature as u32
            );

            // Real Compute PSO with bound E010 receipt -> PixelExactCutover on Vulkan
            let cs = translate_dxil(FIXTURE_CS_ALU, &TranslateOptions::default()).unwrap();
            let cs_spv = spirv_words_sha256(&cs.spirv);
            let (cs_sig, cs_pso) = ("RDG/ComputeAlu#v1", "pso_cabi_cs_alu");
            let cs_e010 = E010ReceiptRecord::compute_hash(cs_sig, cs_pso, &cs_spv, true, 0.0, 0.0, 1.0, 0);
            let reg_cs = ArkVkPsoRegistrationC {
                pso_kind: ARK_VK_PSO_KIND_COMPUTE,
                desired_eligibility: PassEligibility::PixelExactCutover as u32,
                e010_pixel_exact: 1,
                e010_ssim: 1.0,
                pso_hash_utf8: cs_pso.as_ptr(),
                pso_hash_len: cs_pso.len() as u64,
                pass_signature_utf8: cs_sig.as_ptr(),
                pass_signature_len: cs_sig.len() as u64,
                e010_receipt_hash_utf8: cs_e010.as_ptr(),
                e010_receipt_hash_len: cs_e010.len() as u64,
                vs_or_cs_dxil: FIXTURE_CS_ALU.as_ptr(),
                vs_or_cs_dxil_len: FIXTURE_CS_ALU.len() as u64,
                ..Default::default()
            };
            assert_eq!(ark_vk_pipeline_register_pso(handle, &reg_cs), ARK_VK_OK);
            let sub_cs = ArkVkPassSubmitC {
                frame_index: 2,
                pass_kind: ARK_VK_PSO_KIND_COMPUTE,
                dispatch_x: 2,
                pass_name_utf8: "ComputeAlu".as_ptr(),
                pass_name_len: 10,
                pass_signature_utf8: cs_sig.as_ptr(),
                pass_signature_len: cs_sig.len() as u64,
                pso_hash_utf8: cs_pso.as_ptr(),
                pso_hash_len: cs_pso.len() as u64,
                ..Default::default()
            };
            assert_eq!(ark_vk_pipeline_submit_pass(handle, &sub_cs, &mut rec), ARK_VK_OK);
            assert_eq!(
                (
                    rec.decision,
                    rec.executed_on_vulkan,
                    rec.replaced_native,
                    rec.timeline_fence_value
                ),
                (PassEligibility::PixelExactCutover as u32, 1, 1, 1)
            );
            assert_eq!(c_buf_to_str(&rec.spirv_hash), cs_spv);

            // Real Graphics VS+PS PSO with bound E010 receipt -> PixelExactCutover on Vulkan
            let vs = translate_dxil(FIXTURE_VS_MAT, &TranslateOptions::default()).unwrap();
            let ps = translate_dxil(
                FIXTURE_PS_MAT,
                &TranslateOptions {
                    descriptor_set_offset: 1,
                    ..Default::default()
                },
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
                pso_kind: ARK_VK_PSO_KIND_GRAPHICS,
                rt_count: 1,
                rt_dxgi_formats: rt_fmts,
                dsv_dxgi_format: 40,
                desired_eligibility: PassEligibility::PixelExactCutover as u32,
                e010_pixel_exact: 1,
                e010_ssim: 1.0,
                pso_hash_utf8: gfx_pso.as_ptr(),
                pso_hash_len: gfx_pso.len() as u64,
                pass_signature_utf8: gfx_sig.as_ptr(),
                pass_signature_len: gfx_sig.len() as u64,
                e010_receipt_hash_utf8: gfx_e010.as_ptr(),
                e010_receipt_hash_len: gfx_e010.len() as u64,
                vs_or_cs_dxil: FIXTURE_VS_MAT.as_ptr(),
                vs_or_cs_dxil_len: FIXTURE_VS_MAT.len() as u64,
                ps_dxil: FIXTURE_PS_MAT.as_ptr(),
                ps_dxil_len: FIXTURE_PS_MAT.len() as u64,
                ..Default::default()
            };
            assert_eq!(ark_vk_pipeline_register_pso(handle, &reg_gfx), ARK_VK_OK);
            let sub_gfx = ArkVkPassSubmitC {
                frame_index: 2,
                pass_kind: ARK_VK_PSO_KIND_GRAPHICS,
                width: 32,
                height: 32,
                pass_name_utf8: "BasePass".as_ptr(),
                pass_name_len: 8,
                pass_signature_utf8: gfx_sig.as_ptr(),
                pass_signature_len: gfx_sig.len() as u64,
                pso_hash_utf8: gfx_pso.as_ptr(),
                pso_hash_len: gfx_pso.len() as u64,
                ..Default::default()
            };
            assert_eq!(ark_vk_pipeline_submit_pass(handle, &sub_gfx, &mut rec), ARK_VK_OK);
            assert_eq!(
                (
                    rec.decision,
                    rec.executed_on_vulkan,
                    rec.replaced_native,
                    rec.timeline_fence_value
                ),
                (PassEligibility::PixelExactCutover as u32, 1, 1, 2)
            );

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
            assert_eq!(
                (parsed.decision, parsed.timeline_fence_value),
                (PassEligibility::PixelExactCutover, 2)
            );

            assert_eq!(ark_vk_pipeline_destroy(handle), ARK_VK_OK);
            assert_eq!(ark_vk_pipeline_destroy(core::ptr::null_mut()), ARK_VK_OK);
            let _ = std::fs::remove_dir_all(&cache_dir);
        }
    }

    #[test]
    fn poisoned_mutex_recovers_cleanly_across_cabi_calls() {
        let mut handle = core::ptr::null_mut();
        let cfg = ArkVkPipelineConfigC {
            enable_gpu: 0,
            validate_spirv: 1,
            ..Default::default()
        };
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
                pass_name_utf8: "AfterPoison".as_ptr(),
                pass_name_len: 11,
                pso_hash_utf8: "pso_missing".as_ptr(),
                pso_hash_len: 11,
                ..Default::default()
            };
            let mut rec = ArkVkPassReceiptC::default();
            assert_eq!(ark_vk_pipeline_submit_pass(handle, &sub, &mut rec), ARK_VK_OK);
            assert_eq!(
                (rec.decision, rec.fallback_reason, c_buf_to_str(&rec.pass_name)),
                (
                    PassEligibility::NativeOnly as u32,
                    NativeFallbackReason::UnknownPso as u32,
                    "AfterPoison"
                )
            );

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
                assert!(!b
                    .stage_flags
                    .intersects(vk::ShaderStageFlags::MESH_EXT | vk::ShaderStageFlags::TASK_EXT));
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
            &TranslateOptions {
                descriptor_set_offset: 1,
                ..Default::default()
            },
        )
        .unwrap();
        let base_gfx = TranslatedGraphicsPso::from_manifest(
            &default_graphics_pso(
                "pso_bad_gfx_1",
                &vs.reflection.sha256,
                &ps.reflection.sha256,
                &[28],
                None,
            ),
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
                assert!(
                    st.scratch.is_none(),
                    "scratch must not allocate when allow_cpu_scratch=0"
                );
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

    #[test]
    fn arkv_cabi_imported_resources_execute_compute_and_graphics_e010_and_reject_evicted() {
        use bytemuck::{Pod, Zeroable};

        use crate::readback::{rgba32f_to_rgba8, verify_png_e010, write_rgba8_png};
        use crate::selftest::{compute_material_reference, MatVertex, MaterialParams, ViewParams};

        #[repr(C)]
        #[derive(Clone, Copy, Pod, Zeroable)]
        struct AluParams {
            scale: f32,
            bias: f32,
            count: u32,
            xor_mask: u32,
            weights: [f32; 4],
        }
        #[repr(C)]
        #[derive(Clone, Copy, Pod, Zeroable)]
        struct AluInput {
            v: [f32; 4],
            flags: u32,
            exponent: f32,
            pad: [u32; 2],
        }
        #[repr(C)]
        #[derive(Clone, Copy, Pod, Zeroable)]
        struct AluOutput {
            result: [f32; 4],
            mixed_bits: u32,
            dot_val: f32,
            mag: f32,
            branch_tag: u32,
        }

        let work_dir = std::env::temp_dir().join(format!("ark-vk-real-res-cabi-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&work_dir);
        std::fs::create_dir_all(&work_dir).unwrap();
        let cache_dir = work_dir.join("cache").to_string_lossy().into_owned();

        // Strictly `allow_cpu_scratch = 0`: ZERO scratch buffers may be allocated or used.
        let cfg = ArkVkPipelineConfigC {
            enable_gpu: 1,
            validate_spirv: 1,
            allow_cpu_scratch: 0,
            cache_dir_utf8: cache_dir.as_ptr(),
            cache_dir_len: cache_dir.len() as u64,
            ..Default::default()
        };
        let mut handle = core::ptr::null_mut();
        unsafe {
            assert_eq!(ark_vk_pipeline_create(&cfg, &mut handle), ARK_VK_OK);
            assert!(
                lock_recover(&(*handle).state).scratch.is_none(),
                "allow_cpu_scratch=0 must allocate 0 BridgeScratchResources"
            );

            // -----------------------------------------------------------------
            // 1. Real Compute Pass (FIXTURE_CS_ALU) via imported C-ABI buffers
            // -----------------------------------------------------------------
            let cs = translate_dxil(FIXTURE_CS_ALU, &TranslateOptions::default()).unwrap();
            let cs_spv = spirv_words_sha256(&cs.spirv);
            let (cs_pso, cs_sig) = ("pso_real_cabi_cs", "RDG/RealImportCompute#v1");
            let cs_e010 = E010ReceiptRecord::compute_hash(cs_sig, cs_pso, &cs_spv, true, 0.0, 0.0, 1.0, 0);
            let reg_cs = ArkVkPsoRegistrationC {
                pso_kind: ARK_VK_PSO_KIND_COMPUTE,
                desired_eligibility: PassEligibility::PixelExactCutover as u32,
                e010_pixel_exact: 1,
                e010_ssim: 1.0,
                pso_hash_utf8: cs_pso.as_ptr(),
                pso_hash_len: cs_pso.len() as u64,
                pass_signature_utf8: cs_sig.as_ptr(),
                pass_signature_len: cs_sig.len() as u64,
                e010_receipt_hash_utf8: cs_e010.as_ptr(),
                e010_receipt_hash_len: cs_e010.len() as u64,
                vs_or_cs_dxil: FIXTURE_CS_ALU.as_ptr(),
                vs_or_cs_dxil_len: FIXTURE_CS_ALU.len() as u64,
                ..Default::default()
            };
            assert_eq!(ark_vk_pipeline_register_pso(handle, &reg_cs), ARK_VK_OK);

            let count = 16usize;
            let params = AluParams {
                scale: 1.75,
                bias: -0.5,
                count: count as u32,
                xor_mask: 0xA55A_1234,
                weights: [0.25, -0.5, 0.75, 1.25],
            };
            let inputs: Vec<AluInput> = (0..count)
                .map(|i| AluInput {
                    v: [
                        (i as f32) * 0.5 - 3.0,
                        (i as f32) * -0.25 + 1.5,
                        (i as f32) * 0.125 + 0.25,
                        1.0 + (i as f32) * 0.1,
                    ],
                    flags: (i as u32) * 3 + 1,
                    exponent: 2.0,
                    pad: [0, 0],
                })
                .collect();
            let zero_outputs = vec![AluOutput::zeroed(); count];

            let params_bytes = bytemuck::bytes_of(&params);
            let input_bytes: &[u8] = bytemuck::cast_slice(&inputs);
            let out_bytes: &[u8] = bytemuck::cast_slice(&zero_outputs);

            for (res_id, usage, data) in [
                (101u64, BufferUsageFlags::UNIFORM.0, params_bytes),
                (102u64, BufferUsageFlags::STORAGE.0, input_bytes),
                (103u64, BufferUsageFlags::STORAGE.0, out_bytes),
            ] {
                let imp = ArkVkResourceImportC {
                    resource_id: res_id,
                    generation: 1,
                    import_kind: ARK_VK_IMPORT_KIND_BUFFER,
                    usage_flags: usage,
                    size_bytes: data.len() as u64,
                    initial_data: data.as_ptr(),
                    initial_data_len: data.len() as u64,
                    ..Default::default()
                };
                assert_eq!(ark_vk_pipeline_import_resource(handle, &imp), ARK_VK_OK);
            }

            let cs_binds_full = [
                ArkVkBoundResourceC::imported(
                    ARK_VK_RESOURCE_KIND_UNIFORM_BUFFER,
                    0,
                    ARK_VK_DIRECT_CBV_BINDING_BASE,
                    0,
                    101,
                    0,
                    params_bytes.len() as u64,
                ),
                ArkVkBoundResourceC::imported(
                    ARK_VK_RESOURCE_KIND_STORAGE_BUFFER,
                    0,
                    ARK_VK_DIRECT_SRV_BINDING_BASE,
                    0,
                    102,
                    0,
                    input_bytes.len() as u64,
                ),
                ArkVkBoundResourceC::imported(
                    ARK_VK_RESOURCE_KIND_STORAGE_BUFFER,
                    0,
                    ARK_VK_DIRECT_UAV_BINDING_BASE,
                    0,
                    103,
                    0,
                    out_bytes.len() as u64,
                ),
            ];

            // Missing 3rd binding -> hard-rejected BEFORE vkQueueSubmit (0 submits!).
            let sub_cs_missing = ArkVkPassSubmitC {
                frame_index: 1,
                pass_kind: ARK_VK_PSO_KIND_COMPUTE,
                dispatch_x: (count as u32).div_ceil(8),
                pass_name_utf8: "RealComputeAlu".as_ptr(),
                pass_name_len: 14,
                pass_signature_utf8: cs_sig.as_ptr(),
                pass_signature_len: cs_sig.len() as u64,
                pso_hash_utf8: cs_pso.as_ptr(),
                pso_hash_len: cs_pso.len() as u64,
                bound_resources: cs_binds_full.as_ptr(),
                bound_resource_count: 2,
                ..Default::default()
            };
            let mut rec = ArkVkPassReceiptC::default();
            assert_eq!(
                ark_vk_pipeline_submit_pass(handle, &sub_cs_missing, &mut rec),
                ARK_VK_ERR_UNBOUND_RESOURCE
            );
            assert_eq!(rec.decision, PassEligibility::NativeOnly as u32);
            assert_eq!(rec.fallback_reason, NativeFallbackReason::UnboundRealResource as u32);
            assert_eq!(lock_recover(&(*handle).state).vk_submit_count, 0);

            // 100% imported compute bindings -> executes cleanly with 0 scratch buffers!
            let sub_cs = ArkVkPassSubmitC {
                bound_resource_count: cs_binds_full.len() as u32,
                ..sub_cs_missing
            };
            assert_eq!(ark_vk_pipeline_submit_pass(handle, &sub_cs, &mut rec), ARK_VK_OK);
            assert_eq!(rec.decision, PassEligibility::PixelExactCutover as u32);
            assert_eq!(rec.executed_on_vulkan, 1);
            assert_eq!(rec.replaced_native, 1);
            assert_eq!(lock_recover(&(*handle).state).vk_submit_count, 1);

            // Read back real imported UAV buffer (resource_id=103) and verify value-by-value!
            let got_outputs: Vec<AluOutput> = {
                let st = lock_recover(&(*handle).state);
                let ctx = st.ctx.as_ref().unwrap();
                match &st.imported_resources.get(&103).unwrap().resource {
                    ImportedVkResource::LocalBuffer(buf) => ctx.read_buffer(buf, count).unwrap(),
                    _ => panic!("expected LocalBuffer for resource_id=103"),
                }
            };
            for (i, (inp, got)) in inputs.iter().zip(got_outputs.iter()).enumerate() {
                let scaled = [
                    inp.v[0] * params.scale + params.bias,
                    inp.v[1] * params.scale + params.bias,
                    inp.v[2] * params.scale + params.bias,
                    inp.v[3] * params.scale + params.bias,
                ];
                let exp_dot = scaled[0] * params.weights[0]
                    + scaled[1] * params.weights[1]
                    + scaled[2] * params.weights[2]
                    + scaled[3] * params.weights[3];
                let exp_mixed = ((inp.flags ^ params.xor_mask) << 2) | ((i as u32) & 3);
                let exp_tag = if (inp.flags & 1) != 0 { 10u32 } else { 20u32 };
                assert!(
                    (got.dot_val - exp_dot).abs() < 1e-4,
                    "item {i} dot_val mismatch: got {} exp {exp_dot}",
                    got.dot_val
                );
                assert_eq!(got.mixed_bits, exp_mixed, "item {i} mixed_bits mismatch");
                assert_eq!(got.branch_tag, exp_tag, "item {i} branch_tag mismatch");
            }

            // Evict resource_id=103 -> resubmitting MUST hard-reject with 0 additional submits!
            assert_eq!(ark_vk_pipeline_evict_resource(handle, 103), ARK_VK_OK);
            assert_eq!(
                ark_vk_pipeline_submit_pass(handle, &sub_cs, &mut rec),
                ARK_VK_ERR_UNBOUND_RESOURCE
            );
            assert_eq!(rec.fallback_reason, NativeFallbackReason::UnboundRealResource as u32);
            assert_eq!(lock_recover(&(*handle).state).vk_submit_count, 1);

            // -----------------------------------------------------------------
            // 2. Real Graphics VS+PS Pass (FIXTURE_VS_MAT + FIXTURE_PS_MAT)
            //    100% imported resources -> exact E010 (deltaE == 0.0, ssim == 1.0)
            // -----------------------------------------------------------------
            let (width, height) = (64u32, 64u32);
            let vs = translate_dxil(FIXTURE_VS_MAT, &TranslateOptions::default()).unwrap();
            let ps = translate_dxil(
                FIXTURE_PS_MAT,
                &TranslateOptions {
                    descriptor_set_offset: 1,
                    ..Default::default()
                },
            )
            .unwrap();
            let gfx_spv = combine_stage_hashes(&[
                ("VS", &spirv_words_sha256(&vs.spirv)),
                ("PS", &spirv_words_sha256(&ps.spirv)),
            ]);
            let (gfx_pso, gfx_sig) = ("pso_real_cabi_gfx_mat", "RDG/RealImportMaterial#v1");
            let gfx_e010 = E010ReceiptRecord::compute_hash(gfx_sig, gfx_pso, &gfx_spv, true, 0.0, 0.0, 1.0, 0);
            let mut rt_fmts = [0u32; 8];
            rt_fmts[0] = 28; // DXGI_FORMAT_R8G8B8A8_UNORM
            let reg_gfx = ArkVkPsoRegistrationC {
                pso_kind: ARK_VK_PSO_KIND_GRAPHICS,
                rt_count: 1,
                rt_dxgi_formats: rt_fmts,
                dsv_dxgi_format: 40, // DXGI_FORMAT_D32_FLOAT
                desired_eligibility: PassEligibility::PixelExactCutover as u32,
                e010_pixel_exact: 1,
                e010_ssim: 1.0,
                pso_hash_utf8: gfx_pso.as_ptr(),
                pso_hash_len: gfx_pso.len() as u64,
                pass_signature_utf8: gfx_sig.as_ptr(),
                pass_signature_len: gfx_sig.len() as u64,
                e010_receipt_hash_utf8: gfx_e010.as_ptr(),
                e010_receipt_hash_len: gfx_e010.len() as u64,
                vs_or_cs_dxil: FIXTURE_VS_MAT.as_ptr(),
                vs_or_cs_dxil_len: FIXTURE_VS_MAT.len() as u64,
                ps_dxil: FIXTURE_PS_MAT.as_ptr(),
                ps_dxil_len: FIXTURE_PS_MAT.len() as u64,
                ..Default::default()
            };
            assert_eq!(ark_vk_pipeline_register_pso(handle, &reg_gfx), ARK_VK_OK);

            let verts: [MatVertex; 4] = [
                MatVertex {
                    pos: [-1.0, -1.0, 0.25, 1.0],
                    uv: [0.0, 0.0],
                    color: [0.9, 0.8, 0.7, 1.0],
                },
                MatVertex {
                    pos: [1.0, -1.0, 0.25, 1.0],
                    uv: [1.0, 0.0],
                    color: [0.9, 0.8, 0.7, 1.0],
                },
                MatVertex {
                    pos: [1.0, 1.0, 0.25, 1.0],
                    uv: [1.0, 1.0],
                    color: [0.9, 0.8, 0.7, 1.0],
                },
                MatVertex {
                    pos: [-1.0, 1.0, 0.25, 1.0],
                    uv: [0.0, 1.0],
                    color: [0.9, 0.8, 0.7, 1.0],
                },
            ];
            let indices: [u16; 6] = [0, 1, 2, 0, 2, 3];
            let view_params = ViewParams {
                pos_scale_offset: [1.0, 1.0, 0.0, 0.0],
                uv_scale_offset: [1.0, 1.0, 0.0, 0.0],
            };
            let mat_params = MaterialParams {
                tint_region_r: [0.2, 0.9, 0.4, 1.0],
                tint_region_g: [0.8, 0.3, 0.95, 1.0],
                emissive_boost: [0.4, 0.25, 0.1, 0.0],
            };
            let albedo_mip0: [[f32; 4]; 4] = [
                [0.80, 0.25, 0.15, 1.0],
                [0.20, 0.75, 0.45, 1.0],
                [0.30, 0.50, 0.90, 1.0],
                [0.90, 0.80, 0.30, 1.0],
            ];
            let albedo_mip1: [[f32; 4]; 1] = [[0.55, 0.575, 0.45, 1.0]];
            let mut albedo_packed = Vec::new();
            albedo_packed.extend_from_slice(bytemuck::cast_slice(&albedo_mip0));
            albedo_packed.extend_from_slice(bytemuck::cast_slice(&albedo_mip1));

            let mask_mip0: [[f32; 4]; 4] = [
                [1.0, 0.0, 0.2, 1.0],
                [0.0, 1.0, 0.5, 1.0],
                [0.5, 0.5, 0.0, 1.0],
                [0.25, 0.75, 1.0, 1.0],
            ];
            let mask_mip1: [[f32; 4]; 1] = [[0.4375, 0.5625, 0.425, 1.0]];
            let mut mask_packed = Vec::new();
            mask_packed.extend_from_slice(bytemuck::cast_slice(&mask_mip0));
            mask_packed.extend_from_slice(bytemuck::cast_slice(&mask_mip1));

            // Import VB (201), IB (202), VS CBV (203), PS CBV (204)
            let vb_bytes: &[u8] = bytemuck::cast_slice(&verts);
            let ib_bytes: &[u8] = bytemuck::cast_slice(&indices);
            let vs_cb_bytes = bytemuck::bytes_of(&view_params);
            let ps_cb_bytes = bytemuck::bytes_of(&mat_params);
            for (res_id, usage, data) in [
                (201u64, BufferUsageFlags::VERTEX.0, vb_bytes),
                (202u64, BufferUsageFlags::INDEX.0, ib_bytes),
                (203u64, BufferUsageFlags::UNIFORM.0, vs_cb_bytes),
                (204u64, BufferUsageFlags::UNIFORM.0, ps_cb_bytes),
            ] {
                let imp = ArkVkResourceImportC {
                    resource_id: res_id,
                    generation: 1,
                    import_kind: ARK_VK_IMPORT_KIND_BUFFER,
                    usage_flags: usage,
                    size_bytes: data.len() as u64,
                    initial_data: data.as_ptr(),
                    initial_data_len: data.len() as u64,
                    ..Default::default()
                };
                assert_eq!(ark_vk_pipeline_import_resource(handle, &imp), ARK_VK_OK);
            }

            // Import 2-mip Albedo (205) & Mask (206) Texture2D, Sampler (207), Color RT (208), Depth DSV (209)
            for (res_id, packed) in [(205u64, &albedo_packed), (206u64, &mask_packed)] {
                let imp = ArkVkResourceImportC {
                    resource_id: res_id,
                    generation: 1,
                    import_kind: ARK_VK_IMPORT_KIND_TEXTURE_2D,
                    dxgi_format: 2, // R32G32B32A32_FLOAT
                    width: 2,
                    height: 2,
                    depth_or_array_layers: 1,
                    mip_levels: 2,
                    sample_count: 1,
                    usage_flags: TextureUsageFlags::SAMPLED.0,
                    initial_data: packed.as_ptr(),
                    initial_data_len: packed.len() as u64,
                    ..Default::default()
                };
                assert_eq!(ark_vk_pipeline_import_resource(handle, &imp), ARK_VK_OK);
            }
            let imp_sampler = ArkVkResourceImportC {
                resource_id: 207,
                generation: 1,
                import_kind: ARK_VK_IMPORT_KIND_SAMPLER,
                usage_flags: 0, // nearest_clamp
                ..Default::default()
            };
            assert_eq!(ark_vk_pipeline_import_resource(handle, &imp_sampler), ARK_VK_OK);

            let imp_rt = ArkVkResourceImportC {
                resource_id: 208,
                generation: 1,
                import_kind: ARK_VK_IMPORT_KIND_TEXTURE_2D,
                dxgi_format: 28, // R8G8B8A8_UNORM
                width,
                height,
                depth_or_array_layers: 1,
                mip_levels: 1,
                sample_count: 1,
                usage_flags: (TextureUsageFlags::COLOR_ATTACHMENT | TextureUsageFlags::TRANSFER_SRC).0,
                ..Default::default()
            };
            assert_eq!(ark_vk_pipeline_import_resource(handle, &imp_rt), ARK_VK_OK);

            let imp_dsv = ArkVkResourceImportC {
                resource_id: 209,
                generation: 1,
                import_kind: ARK_VK_IMPORT_KIND_TEXTURE_2D,
                dxgi_format: 40, // D32_FLOAT
                width,
                height,
                depth_or_array_layers: 1,
                mip_levels: 1,
                sample_count: 1,
                usage_flags: TextureUsageFlags::DEPTH_STENCIL_ATTACHMENT.0,
                ..Default::default()
            };
            assert_eq!(ark_vk_pipeline_import_resource(handle, &imp_dsv), ARK_VK_OK);

            let gfx_binds = [
                ArkVkBoundResourceC::imported(
                    ARK_VK_RESOURCE_KIND_UNIFORM_BUFFER,
                    0,
                    ARK_VK_DIRECT_CBV_BINDING_BASE,
                    0,
                    203,
                    0,
                    vs_cb_bytes.len() as u64,
                ),
                ArkVkBoundResourceC::imported(
                    ARK_VK_RESOURCE_KIND_UNIFORM_BUFFER,
                    1,
                    ARK_VK_DIRECT_CBV_BINDING_BASE,
                    0,
                    204,
                    0,
                    ps_cb_bytes.len() as u64,
                ),
                ArkVkBoundResourceC::imported(
                    ARK_VK_RESOURCE_KIND_SAMPLED_IMAGE,
                    1,
                    ARK_VK_DIRECT_SRV_BINDING_BASE,
                    0,
                    205,
                    0,
                    0,
                ),
                ArkVkBoundResourceC::imported(
                    ARK_VK_RESOURCE_KIND_SAMPLED_IMAGE,
                    1,
                    ARK_VK_DIRECT_SRV_BINDING_BASE + 1,
                    0,
                    206,
                    0,
                    0,
                ),
                ArkVkBoundResourceC::imported(
                    ARK_VK_RESOURCE_KIND_SAMPLER,
                    1,
                    ARK_VK_DIRECT_SAMPLER_BINDING_BASE,
                    0,
                    207,
                    0,
                    0,
                ),
                ArkVkBoundResourceC::imported(
                    ARK_VK_RESOURCE_KIND_VERTEX_BUFFER,
                    0,
                    0,
                    0,
                    201,
                    0,
                    vb_bytes.len() as u64,
                ),
                ArkVkBoundResourceC::imported(
                    ARK_VK_RESOURCE_KIND_INDEX_BUFFER,
                    0,
                    0,
                    57, // DXGI_FORMAT_R16_UINT
                    202,
                    0,
                    ib_bytes.len() as u64,
                ),
                ArkVkBoundResourceC::imported(ARK_VK_RESOURCE_KIND_RENDER_TARGET, 0, 0, 0, 208, 0, 0),
                ArkVkBoundResourceC::imported(ARK_VK_RESOURCE_KIND_DEPTH_TARGET, 0, 0, 0, 209, 0, 0),
            ];

            // Omitting DSV (last binding) -> hard-rejected with 0 submits!
            let sub_gfx_missing = ArkVkPassSubmitC {
                frame_index: 2,
                pass_kind: ARK_VK_PSO_KIND_GRAPHICS,
                width,
                height,
                vertex_or_index_count: 6,
                instance_count: 1,
                pass_name_utf8: "RealMaterialPass".as_ptr(),
                pass_name_len: 16,
                pass_signature_utf8: gfx_sig.as_ptr(),
                pass_signature_len: gfx_sig.len() as u64,
                pso_hash_utf8: gfx_pso.as_ptr(),
                pso_hash_len: gfx_pso.len() as u64,
                bound_resources: gfx_binds.as_ptr(),
                bound_resource_count: (gfx_binds.len() - 1) as u32,
                ..Default::default()
            };
            assert_eq!(
                ark_vk_pipeline_submit_pass(handle, &sub_gfx_missing, &mut rec),
                ARK_VK_ERR_UNBOUND_RESOURCE
            );
            assert_eq!(lock_recover(&(*handle).state).vk_submit_count, 1);

            // Full 100% imported bindings -> renders directly into imported Color RT (208)!
            let sub_gfx = ArkVkPassSubmitC {
                bound_resource_count: gfx_binds.len() as u32,
                ..sub_gfx_missing
            };
            assert_eq!(ark_vk_pipeline_submit_pass(handle, &sub_gfx, &mut rec), ARK_VK_OK);
            assert_eq!(rec.decision, PassEligibility::PixelExactCutover as u32);
            assert_eq!(rec.executed_on_vulkan, 1);
            assert_eq!(rec.replaced_native, 1);
            assert_eq!(lock_recover(&(*handle).state).vk_submit_count, 2);

            // Read back real imported Color RT (208) and verify E010 pixel-exactness!
            let vk_rgba8 = {
                let st = lock_recover(&(*handle).state);
                let ctx = st.ctx.as_ref().unwrap();
                let entry = st.imported_resources.get(&208).unwrap();
                let (image, _, format, _, extent, layout) = entry.as_texture().unwrap();
                assert_eq!((extent.width, extent.height), (width, height));
                ctx.read_image_bytes(image, format, width, height, layout).unwrap()
            };
            let ref_f32 = compute_material_reference(
                width,
                height,
                &albedo_mip0,
                &mask_mip0,
                &mat_params,
                [0.9, 0.8, 0.7, 1.0],
            );
            let ref_rgba8 = rgba32f_to_rgba8(&ref_f32);
            let ref_png = work_dir.join("ref_cabi.png");
            let vk_png = work_dir.join("vk_cabi.png");
            write_rgba8_png(&ref_png, width, height, &ref_rgba8).unwrap();
            write_rgba8_png(&vk_png, width, height, &vk_rgba8).unwrap();

            let (e010, _) = verify_png_e010(&ref_png, &vk_png).unwrap();
            assert!(e010.passed, "E010 must pass: {e010:?}");
            assert!(e010.pixel_exact, "E010 must be pixel-exact: {e010:?}");
            assert_eq!(e010.delta_e_mean, 0.0);
            assert_eq!(e010.delta_e_max, 0.0);
            assert!((e010.ssim - 1.0).abs() <= 1e-12, "expected ssim=1.0, got {}", e010.ssim);
            assert_eq!(e010.failing_tile_count, 0);

            // Same-frame ShadowVerify: renders into an offscreen copy (never the live
            // imported RT 208), emits `shadow_3_vulkan.png`, and leaves RT bytes intact.
            let shadow_sig = "RDG/RealImportMaterialShadow#v1";
            let reg_shadow_gfx = ArkVkPsoRegistrationC {
                desired_eligibility: PassEligibility::ShadowVerify as u32,
                e010_pixel_exact: 0,
                e010_ssim: 0.0,
                pass_signature_utf8: shadow_sig.as_ptr(),
                pass_signature_len: shadow_sig.len() as u64,
                e010_receipt_hash_utf8: core::ptr::null(),
                e010_receipt_hash_len: 0,
                ..reg_gfx
            };
            assert_eq!(ark_vk_pipeline_register_pso(handle, &reg_shadow_gfx), ARK_VK_OK);
            {
                let mut st = lock_recover(&(*handle).state);
                st.shadow_out = Some(work_dir.join("passes"));
            }
            let sub_shadow = ArkVkPassSubmitC {
                pass_name_utf8: "RealMaterialShadow".as_ptr(),
                pass_name_len: 18,
                pass_signature_utf8: shadow_sig.as_ptr(),
                pass_signature_len: shadow_sig.len() as u64,
                ..sub_gfx
            };
            assert_eq!(ark_vk_pipeline_submit_pass(handle, &sub_shadow, &mut rec), ARK_VK_OK);
            assert_eq!(rec.decision, PassEligibility::ShadowVerify as u32);
            assert_eq!(rec.executed_on_vulkan, 1);
            assert_eq!(rec.replaced_native, 0);
            assert_eq!(lock_recover(&(*handle).state).vk_submit_count, 3);
            assert_eq!(lock_recover(&(*handle).state).shadow_png_count, 1);
            let shadow_png = work_dir.join("passes").join(shadow_png_filename(3));
            assert!(
                shadow_png.exists(),
                "same-frame shadow PNG must exist at {shadow_png:?}"
            );
            let (shadow_e010, _) = verify_png_e010(&ref_png, &shadow_png).unwrap();
            assert!(
                shadow_e010.pixel_exact,
                "offscreen shadow PNG must be pixel-exact: {shadow_e010:?}"
            );
            // Imported live RT (208) bytes are untouched by the shadow execution.
            let rt_after_shadow = {
                let st = lock_recover(&(*handle).state);
                let ctx = st.ctx.as_ref().unwrap();
                let entry = st.imported_resources.get(&208).unwrap();
                let (image, _, format, _, _, layout) = entry.as_texture().unwrap();
                ctx.read_image_bytes(image, format, width, height, layout).unwrap()
            };
            assert_eq!(rt_after_shadow, vk_rgba8);

            // Generation replacement (gen=2) replaces cleanly; stale gen=1 rejected;
            // evicting RT (208) hard-rejects subsequent graphics submit with 0 additional submits!
            let imp_rt_gen2 = ArkVkResourceImportC {
                generation: 2,
                ..imp_rt
            };
            assert_eq!(ark_vk_pipeline_import_resource(handle, &imp_rt_gen2), ARK_VK_OK);
            assert_eq!(ark_vk_pipeline_import_resource(handle, &imp_rt), ARK_VK_ERR_INVALID_ARG);
            assert_eq!(ark_vk_pipeline_evict_resource(handle, 208), ARK_VK_OK);
            assert_eq!(
                ark_vk_pipeline_submit_pass(handle, &sub_gfx, &mut rec),
                ARK_VK_ERR_UNBOUND_RESOURCE
            );
            assert_eq!(lock_recover(&(*handle).state).vk_submit_count, 3);

            // Hardware GPU Zero-TDR invariant: zero-handle buffer/texture import MUST fail closed!
            {
                lock_recover(&(*handle).state).is_cpu_device = false;
            }
            let hw_zero_buf = ArkVkResourceImportC {
                resource_id: 999,
                generation: 1,
                win32_handle: 0,
                import_kind: ARK_VK_IMPORT_KIND_BUFFER,
                size_bytes: 256,
                ..Default::default()
            };
            assert_eq!(
                ark_vk_pipeline_import_resource(handle, &hw_zero_buf),
                ARK_VK_ERR_INVALID_ARG
            );

            assert_eq!(ark_vk_pipeline_destroy(handle), ARK_VK_OK);
            let _ = std::fs::remove_dir_all(&work_dir);
        }
    }

    #[test]
    fn spirv_passthrough_reflection_and_rejection_are_fail_closed() {
        use ark_dxil_vk::dxil_container::ShaderStage as Stage;

        // Bad magic, misaligned length, truncated header, wrong stage: all fail closed.
        let mut bad_magic = vec![0u8; 32];
        bad_magic[0..4].copy_from_slice(b"DXIL");
        let err = translated_shader_from_spirv(&bad_magic, Stage::Vertex).unwrap_err();
        assert!(
            err.contains("magic"),
            "bad-magic error must name the magic check: {err}"
        );

        let vs = translate_dxil(FIXTURE_VS_MAT, &TranslateOptions::default()).unwrap();
        let vs_bytes = vs.spirv_bytes();
        let err = translated_shader_from_spirv(&vs_bytes[..vs_bytes.len() - 1], Stage::Vertex).unwrap_err();
        assert!(err.contains("aligned"), "odd-length error must name alignment: {err}");

        let err = translated_shader_from_spirv(&vs_bytes[..16], Stage::Vertex).unwrap_err();
        assert!(
            err.contains("header"),
            "truncated error must name the header check: {err}"
        );

        let err = translated_shader_from_spirv(&vs_bytes, Stage::Compute).unwrap_err();
        assert!(
            err.contains("OpEntryPoint"),
            "wrong-stage error must name OpEntryPoint: {err}"
        );

        // Valid VS SPIR-V reflects stage, entry point, vertex inputs, and bindings.
        let reflected = translated_shader_from_spirv(&vs_bytes, Stage::Vertex).unwrap();
        assert_eq!(reflected.stage, Stage::Vertex);
        assert!(!reflected.entry_point.is_empty());
        assert_eq!(reflected.spirv, vs.spirv);
        assert!(
            reflected.vertex_inputs.len() >= 2,
            "fixture VS must expose >=2 user vertex inputs, got {:?}",
            reflected.vertex_inputs
        );
        assert!(
            !reflected.bindings.is_empty(),
            "fixture VS must reflect at least one descriptor binding"
        );

        // Valid CS SPIR-V reflects compute local size + bindings.
        let cs = translate_dxil(FIXTURE_CS_ALU, &TranslateOptions::default()).unwrap();
        let cs_reflected = translated_shader_from_spirv(&cs.spirv_bytes(), Stage::Compute).unwrap();
        assert_eq!(cs_reflected.stage, Stage::Compute);
        assert_eq!(cs_reflected.workgroup_size, cs.workgroup_size);
        assert!(!cs_reflected.bindings.is_empty());
    }

    #[test]
    fn spirv_passthrough_cabi_register_submit_and_invalid_rejection() {
        let mut handle = core::ptr::null_mut();
        let cache_dir = std::env::temp_dir()
            .join(format!("ark-vk-spirv-passthrough-test-{}", std::process::id()))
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

            // Invalid passthrough bytes (DXIL container in a SPIR-V slot) fail closed.
            let bad_id = "pso_spirv_bad";
            let reg_bad = ArkVkPsoRegistrationC {
                pso_kind: ARK_VK_PSO_KIND_COMPUTE,
                desired_eligibility: PassEligibility::ShadowVerify as u32,
                flags: ARK_VK_PSO_FLAG_SPIRV_PASSTHROUGH,
                pso_hash_utf8: bad_id.as_ptr(),
                pso_hash_len: bad_id.len() as u64,
                vs_or_cs_dxil: FIXTURE_CS_ALU.as_ptr(),
                vs_or_cs_dxil_len: FIXTURE_CS_ALU.len() as u64,
                ..Default::default()
            };
            assert_eq!(ark_vk_pipeline_register_pso(handle, &reg_bad), ARK_VK_ERR_SPIRV_INVALID);
            let sub_bad = ArkVkPassSubmitC {
                frame_index: 1,
                pass_name_utf8: "BadSpirv".as_ptr(),
                pass_name_len: 8,
                pso_hash_utf8: bad_id.as_ptr(),
                pso_hash_len: bad_id.len() as u64,
                ..Default::default()
            };
            let mut rec = ArkVkPassReceiptC::default();
            assert_eq!(ark_vk_pipeline_submit_pass(handle, &sub_bad, &mut rec), ARK_VK_OK);
            assert_eq!(rec.fallback_reason, NativeFallbackReason::SpirvValidationFailed as u32);
            assert_eq!(rec.executed_on_vulkan, 0);

            // Real compute SPIR-V passthrough executes on Vulkan (CPU scratch path).
            let cs = translate_dxil(FIXTURE_CS_ALU, &TranslateOptions::default()).unwrap();
            let cs_bytes = cs.spirv_bytes();
            let cs_sha = sha256_hex(&cs_bytes);
            let (cs_pso, cs_sig) = ("pso_spirv_cs", "RDG/SpirvPassthroughCompute#v1");
            let reg_cs = ArkVkPsoRegistrationC {
                pso_kind: ARK_VK_PSO_KIND_COMPUTE,
                desired_eligibility: PassEligibility::ShadowVerify as u32,
                flags: ARK_VK_PSO_FLAG_SPIRV_PASSTHROUGH,
                pso_hash_utf8: cs_pso.as_ptr(),
                pso_hash_len: cs_pso.len() as u64,
                pass_signature_utf8: cs_sig.as_ptr(),
                pass_signature_len: cs_sig.len() as u64,
                vs_or_cs_dxil: cs_bytes.as_ptr(),
                vs_or_cs_dxil_len: cs_bytes.len() as u64,
                ..Default::default()
            };
            assert_eq!(ark_vk_pipeline_register_pso(handle, &reg_cs), ARK_VK_OK);
            let sub_cs = ArkVkPassSubmitC {
                frame_index: 2,
                pass_kind: ARK_VK_PSO_KIND_COMPUTE,
                dispatch_x: 2,
                pass_name_utf8: "SpirvCompute".as_ptr(),
                pass_name_len: 11,
                pass_signature_utf8: cs_sig.as_ptr(),
                pass_signature_len: cs_sig.len() as u64,
                pso_hash_utf8: cs_pso.as_ptr(),
                pso_hash_len: cs_pso.len() as u64,
                shader_sha256_utf8: cs_sha.as_ptr(),
                shader_sha256_len: cs_sha.len() as u64,
                ..Default::default()
            };
            assert_eq!(ark_vk_pipeline_submit_pass(handle, &sub_cs, &mut rec), ARK_VK_OK);
            assert_eq!(rec.decision, PassEligibility::ShadowVerify as u32);
            assert_eq!(rec.executed_on_vulkan, 1);
            assert_eq!(rec.replaced_native, 0);
            assert_eq!(c_buf_to_str(&rec.spirv_hash), spirv_words_sha256(&cs.spirv));

            // Real graphics SPIR-V passthrough (VS+PS) executes on Vulkan.
            let vs = translate_dxil(FIXTURE_VS_MAT, &TranslateOptions::default()).unwrap();
            let ps = translate_dxil(
                FIXTURE_PS_MAT,
                &TranslateOptions {
                    descriptor_set_offset: 1,
                    ..Default::default()
                },
            )
            .unwrap();
            let vs_bytes = vs.spirv_bytes();
            let ps_bytes = ps.spirv_bytes();
            let mut material = vs_bytes.clone();
            material.extend_from_slice(&ps_bytes);
            let gfx_sha = sha256_hex(&material);
            let gfx_spv = combine_stage_hashes(&[
                ("VS", &spirv_words_sha256(&vs.spirv)),
                ("PS", &spirv_words_sha256(&ps.spirv)),
            ]);
            let (gfx_pso, gfx_sig) = ("pso_spirv_gfx", "RDG/SpirvPassthroughBasePass#v1");
            let mut rt_fmts = [0u32; 8];
            rt_fmts[0] = 28;
            let reg_gfx = ArkVkPsoRegistrationC {
                pso_kind: ARK_VK_PSO_KIND_GRAPHICS,
                rt_count: 1,
                rt_dxgi_formats: rt_fmts,
                dsv_dxgi_format: 40,
                desired_eligibility: PassEligibility::ShadowVerify as u32,
                flags: ARK_VK_PSO_FLAG_SPIRV_PASSTHROUGH,
                pso_hash_utf8: gfx_pso.as_ptr(),
                pso_hash_len: gfx_pso.len() as u64,
                pass_signature_utf8: gfx_sig.as_ptr(),
                pass_signature_len: gfx_sig.len() as u64,
                vs_or_cs_dxil: vs_bytes.as_ptr(),
                vs_or_cs_dxil_len: vs_bytes.len() as u64,
                ps_dxil: ps_bytes.as_ptr(),
                ps_dxil_len: ps_bytes.len() as u64,
                ..Default::default()
            };
            assert_eq!(ark_vk_pipeline_register_pso(handle, &reg_gfx), ARK_VK_OK);
            let sub_gfx = ArkVkPassSubmitC {
                frame_index: 3,
                pass_kind: ARK_VK_PSO_KIND_GRAPHICS,
                width: 32,
                height: 32,
                pass_name_utf8: "SpirvBasePass".as_ptr(),
                pass_name_len: 12,
                pass_signature_utf8: gfx_sig.as_ptr(),
                pass_signature_len: gfx_sig.len() as u64,
                pso_hash_utf8: gfx_pso.as_ptr(),
                pso_hash_len: gfx_pso.len() as u64,
                shader_sha256_utf8: gfx_sha.as_ptr(),
                shader_sha256_len: gfx_sha.len() as u64,
                ..Default::default()
            };
            assert_eq!(ark_vk_pipeline_submit_pass(handle, &sub_gfx, &mut rec), ARK_VK_OK);
            assert_eq!(rec.decision, PassEligibility::ShadowVerify as u32);
            assert_eq!(rec.executed_on_vulkan, 1);
            assert_eq!(c_buf_to_str(&rec.spirv_hash), gfx_spv);

            assert_eq!(ark_vk_pipeline_destroy(handle), ARK_VK_OK);
            let _ = std::fs::remove_dir_all(&cache_dir);
        }
    }

    #[test]
    fn spirv_passthrough_graphics_matches_e010_pixel_exact_reference() {
        use std::sync::Arc;

        use ark_dxil_vk::dxil_container::ShaderStage as Stage;

        use crate::device::{SamplerSpec, TextureUploadSpec, VkDeviceContext};
        use crate::executor::{DrawCommand, GraphicsPassDesc, IndexBufferBinding, PassExecutor, ResourceBinding};
        use crate::pso_map::{default_graphics_pso, TranslatedGraphicsPso};
        use crate::readback::{rgba32f_to_rgba8, verify_png_e010, write_rgba8_png};
        use crate::selftest::{compute_material_reference, MatVertex, MaterialParams, ViewParams};

        let work_dir = std::env::temp_dir().join(format!("ark-vk-spirv-e010-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&work_dir);
        std::fs::create_dir_all(&work_dir).unwrap();
        let cache_dir = work_dir.join("cache");
        let ctx = Arc::new(VkDeviceContext::new(None).expect("init Vulkan 1.3 device"));
        let mut exec = PassExecutor::new(Arc::clone(&ctx), &cache_dir).unwrap();

        // Passthrough shaders: identical SPIR-V words ASE would forward.
        let vs_dxil = translate_dxil(FIXTURE_VS_MAT, &TranslateOptions::default()).unwrap();
        let ps_dxil = translate_dxil(
            FIXTURE_PS_MAT,
            &TranslateOptions {
                descriptor_set_offset: 1,
                ..Default::default()
            },
        )
        .unwrap();
        let vs = translated_shader_from_spirv(&vs_dxil.spirv_bytes(), Stage::Vertex).unwrap();
        let ps = translated_shader_from_spirv(&ps_dxil.spirv_bytes(), Stage::Pixel).unwrap();
        let pso = TranslatedGraphicsPso::from_manifest(
            &default_graphics_pso(
                "spirv_e010_pso",
                &vs.reflection.sha256,
                &ps.reflection.sha256,
                &[28],
                None,
            ),
            &vs,
            Some(&ps),
            None,
            None,
        )
        .unwrap();
        assert!(
            !pso.vertex_bindings.is_empty() && !pso.vertex_attributes.is_empty(),
            "passthrough VS reflection must infer a vertex layout"
        );

        let (width, height) = (64u32, 64u32);
        let albedo_mip0: [[f32; 4]; 4] = [
            [0.80, 0.25, 0.15, 1.0],
            [0.20, 0.75, 0.45, 1.0],
            [0.30, 0.50, 0.90, 1.0],
            [0.90, 0.80, 0.30, 1.0],
        ];
        let mask_mip0: [[f32; 4]; 4] = [
            [1.0, 0.0, 0.2, 1.0],
            [0.0, 1.0, 0.5, 1.0],
            [0.5, 0.5, 0.0, 1.0],
            [0.25, 0.75, 1.0, 1.0],
        ];
        let upload = |px: &[[f32; 4]; 4]| {
            ctx.create_texture_with_mips(&TextureUploadSpec {
                image_type: vk::ImageType::TYPE_2D,
                view_type: vk::ImageViewType::TYPE_2D,
                format: vk::Format::R32G32B32A32_SFLOAT,
                extent: vk::Extent3D {
                    width: 2,
                    height: 2,
                    depth: 1,
                },
                array_layers: 1,
                usage: vk::ImageUsageFlags::SAMPLED,
                final_layout: vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                mips: vec![bytemuck::cast_slice(px)],
            })
            .unwrap()
        };
        let albedo_img = upload(&albedo_mip0);
        let mask_img = upload(&mask_mip0);
        let sampler = ctx.create_sampler(&SamplerSpec::nearest_clamp()).unwrap();

        let vert_color = [0.9f32, 0.8, 0.7, 1.0];
        let verts: [MatVertex; 4] = [
            MatVertex {
                pos: [-1.0, -1.0, 0.25, 1.0],
                uv: [0.0, 0.0],
                color: vert_color,
            },
            MatVertex {
                pos: [1.0, -1.0, 0.25, 1.0],
                uv: [1.0, 0.0],
                color: vert_color,
            },
            MatVertex {
                pos: [1.0, 1.0, 0.25, 1.0],
                uv: [1.0, 1.0],
                color: vert_color,
            },
            MatVertex {
                pos: [-1.0, 1.0, 0.25, 1.0],
                uv: [0.0, 1.0],
                color: vert_color,
            },
        ];
        let indices: [u16; 6] = [0, 1, 2, 0, 2, 3];
        let view_params = ViewParams {
            pos_scale_offset: [1.0, 1.0, 0.0, 0.0],
            uv_scale_offset: [1.0, 1.0, 0.0, 0.0],
        };
        let mat_params = MaterialParams {
            tint_region_r: [0.2, 0.9, 0.4, 1.0],
            tint_region_g: [0.8, 0.3, 0.95, 1.0],
            emissive_boost: [0.4, 0.25, 0.1, 0.0],
        };
        let vb = ctx
            .create_host_buffer(
                std::mem::size_of_val(&verts) as vk::DeviceSize,
                vk::BufferUsageFlags::VERTEX_BUFFER,
            )
            .unwrap();
        let ib = ctx
            .create_host_buffer(
                std::mem::size_of_val(&indices) as vk::DeviceSize,
                vk::BufferUsageFlags::INDEX_BUFFER,
            )
            .unwrap();
        let vs_cbv = ctx
            .create_host_buffer(
                std::mem::size_of::<ViewParams>() as vk::DeviceSize,
                vk::BufferUsageFlags::UNIFORM_BUFFER,
            )
            .unwrap();
        let ps_cbv = ctx
            .create_host_buffer(
                std::mem::size_of::<MaterialParams>() as vk::DeviceSize,
                vk::BufferUsageFlags::UNIFORM_BUFFER,
            )
            .unwrap();
        ctx.write_buffer(&vb, &verts).unwrap();
        ctx.write_buffer(&ib, &indices).unwrap();
        ctx.write_buffer(&vs_cbv, &[view_params]).unwrap();
        ctx.write_buffer(&ps_cbv, &[mat_params]).unwrap();

        let bindings = [
            ResourceBinding::cbv(0, 0, &vs_cbv),
            ResourceBinding::cbv(1, 0, &ps_cbv),
            ResourceBinding::srv_image(1, 0, &albedo_img),
            ResourceBinding::srv_image(1, 1, &mask_img),
            ResourceBinding::sampler(1, 0, sampler),
        ];
        let vbs = [&vb];
        let res = exec
            .execute_graphics_pass(
                &pso,
                &vs,
                Some(&ps),
                &GraphicsPassDesc {
                    name: "SpirvPassthrough/Material",
                    width,
                    height,
                    clear_color: [0.0, 0.0, 0.0, 1.0],
                    clear_depth: 1.0,
                    clear_stencil: 0,
                    vertex_buffers: &vbs,
                    index_buffer: Some(IndexBufferBinding {
                        buffer: &ib,
                        index_type: vk::IndexType::UINT16,
                        offset: 0,
                    }),
                    draw: DrawCommand::DrawIndexed {
                        index_count: 6,
                        instance_count: 1,
                        first_index: 0,
                        vertex_offset: 0,
                        first_instance: 0,
                    },
                    bindings: &bindings,
                    push_constants: &[],
                },
            )
            .expect("passthrough graphics pass must execute on Vulkan");

        unsafe { ctx.device.destroy_sampler(sampler, None) };
        ctx.destroy_image(albedo_img);
        ctx.destroy_image(mask_img);
        ctx.destroy_buffer(vb);
        ctx.destroy_buffer(ib);
        ctx.destroy_buffer(vs_cbv);
        ctx.destroy_buffer(ps_cbv);

        let vk_png = work_dir.join("spirv_vulkan.png");
        let ref_png = work_dir.join("spirv_reference.png");
        res.pixels.write_png(&vk_png).unwrap();
        let expected = compute_material_reference(width, height, &albedo_mip0, &mask_mip0, &mat_params, vert_color);
        write_rgba8_png(&ref_png, width, height, &rgba32f_to_rgba8(&expected)).unwrap();
        let (e010, _) = verify_png_e010(&ref_png, &vk_png).unwrap();
        assert!(e010.pixel_exact, "passthrough E010 must be pixel-exact: {e010:?}");
        assert_eq!(e010.delta_e_mean, 0.0);
        assert!(
            (e010.ssim - 1.0).abs() <= 1e-12,
            "ssim must be 1.0 within tolerance: {}",
            e010.ssim
        );

        let _ = std::fs::remove_dir_all(&work_dir);
    }

    /// Compute SPIR-V declaring a uniform texel buffer (set 0, binding 0) and a
    /// storage texel buffer (set 0, binding 1, rgba32f), generated by
    /// `glslangValidator -V --target-env vulkan1.3` from
    /// `layout(set=0,binding=0) uniform samplerBuffer u_in;`
    /// `layout(set=0,binding=1,rgba32f) uniform writeonly imageBuffer u_out;`
    /// with `imageStore(u_out, 0, texelFetch(u_in, 0))`, and verified clean with
    /// `spirv-val --target-env vulkan1.3`. Exercises bridge reflection, layout,
    /// descriptor writes, and Zero-TDR gating for texel kinds.
    fn texel_compute_spirv() -> Vec<u32> {
        vec![
            0x07230203, 0x00010600, 0x0008000b, 0x00000017, 0x00000000, 0x00020011, 0x00000001, 0x00020011, 0x0000002e,
            0x00020011, 0x0000002f, 0x0006000b, 0x00000001, 0x4c534c47, 0x6474732e, 0x3035342e, 0x00000000, 0x0003000e,
            0x00000000, 0x00000001, 0x0007000f, 0x00000005, 0x00000004, 0x6e69616d, 0x00000000, 0x00000009, 0x0000000f,
            0x00060010, 0x00000004, 0x00000011, 0x00000001, 0x00000001, 0x00000001, 0x00030003, 0x00000002, 0x000001c2,
            0x00040005, 0x00000004, 0x6e69616d, 0x00000000, 0x00040005, 0x00000009, 0x756f5f75, 0x00000074, 0x00040005,
            0x0000000f, 0x6e695f75, 0x00000000, 0x00030047, 0x00000009, 0x00000019, 0x00040047, 0x00000009, 0x00000021,
            0x00000001, 0x00040047, 0x00000009, 0x00000022, 0x00000000, 0x00040047, 0x0000000f, 0x00000021, 0x00000000,
            0x00040047, 0x0000000f, 0x00000022, 0x00000000, 0x00020013, 0x00000002, 0x00030021, 0x00000003, 0x00000002,
            0x00030016, 0x00000006, 0x00000020, 0x00090019, 0x00000007, 0x00000006, 0x00000005, 0x00000000, 0x00000000,
            0x00000000, 0x00000002, 0x00000001, 0x00040020, 0x00000008, 0x00000000, 0x00000007, 0x0004003b, 0x00000008,
            0x00000009, 0x00000000, 0x00040015, 0x0000000b, 0x00000020, 0x00000001, 0x0004002b, 0x0000000b, 0x0000000c,
            0x00000000, 0x00090019, 0x0000000d, 0x00000006, 0x00000005, 0x00000000, 0x00000000, 0x00000000, 0x00000001,
            0x00000000, 0x00040020, 0x0000000e, 0x00000000, 0x0000000d, 0x0004003b, 0x0000000e, 0x0000000f, 0x00000000,
            0x00040017, 0x00000011, 0x00000006, 0x00000004, 0x00040015, 0x00000013, 0x00000020, 0x00000000, 0x00040017,
            0x00000014, 0x00000013, 0x00000003, 0x0004002b, 0x00000013, 0x00000015, 0x00000001, 0x0006002c, 0x00000014,
            0x00000016, 0x00000015, 0x00000015, 0x00000015, 0x00050036, 0x00000002, 0x00000004, 0x00000000, 0x00000003,
            0x000200f8, 0x00000005, 0x0004003d, 0x00000007, 0x0000000a, 0x00000009, 0x0004003d, 0x0000000d, 0x00000010,
            0x0000000f, 0x0005005f, 0x00000011, 0x00000012, 0x00000010, 0x0000000c, 0x00040063, 0x0000000a, 0x0000000c,
            0x00000012, 0x000100fd, 0x00010038,
        ]
    }

    #[test]
    fn texel_buffers_execute_with_real_views_and_fail_closed_when_unbound() {
        let spirv = texel_compute_spirv();
        let report = validate_spirv(&spirv, false);
        assert!(
            report.valid,
            "glslang texel SPIR-V must be spirv-val clean: {:?}",
            report.message
        );
        let reflected = translated_shader_from_spirv(
            bytemuck::cast_slice(&spirv),
            ark_dxil_vk::dxil_container::ShaderStage::Compute,
        )
        .expect("texel SPIR-V reflection");
        assert!(
            reflected
                .bindings
                .iter()
                .any(|b| b.vk_descriptor == VulkanDescriptorKind::UniformTexelBuffer),
            "must reflect a uniform texel buffer: {:?}",
            reflected.bindings.iter().map(|b| b.vk_descriptor).collect::<Vec<_>>()
        );
        assert!(
            reflected
                .bindings
                .iter()
                .any(|b| b.vk_descriptor == VulkanDescriptorKind::StorageTexelBuffer),
            "must reflect a storage texel buffer"
        );

        let mut handle = core::ptr::null_mut();
        let cache_dir = std::env::temp_dir()
            .join(format!("ark-vk-texel-test-{}", std::process::id()))
            .to_string_lossy()
            .into_owned();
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
            let spirv_bytes: Vec<u8> = bytemuck::cast_slice(&spirv).to_vec();
            let (pso_id, sig) = ("pso_texel_cs", "RDG/TexelBuffers#v1");
            let reg = ArkVkPsoRegistrationC {
                pso_kind: ARK_VK_PSO_KIND_COMPUTE,
                desired_eligibility: PassEligibility::ShadowVerify as u32,
                flags: ARK_VK_PSO_FLAG_SPIRV_PASSTHROUGH,
                pso_hash_utf8: pso_id.as_ptr(),
                pso_hash_len: pso_id.len() as u64,
                pass_signature_utf8: sig.as_ptr(),
                pass_signature_len: sig.len() as u64,
                vs_or_cs_dxil: spirv_bytes.as_ptr(),
                vs_or_cs_dxil_len: spirv_bytes.len() as u64,
                ..Default::default()
            };
            let reg_code = ark_vk_pipeline_register_pso(handle, &reg);
            assert_eq!(
                reg_code,
                ARK_VK_OK,
                "texel PSO register failed code={reg_code} detail={:?}",
                pipeline_pso_validation_detail(&*handle, pso_id)
            );

            // Real imported backing buffers (CPU-local proof path on Lavapipe).
            for (res_id, usage) in [
                (301u64, BufferUsageFlags::UNIFORM.0),
                (302u64, BufferUsageFlags::STORAGE.0),
            ] {
                let imp = ArkVkResourceImportC {
                    resource_id: res_id,
                    generation: 1,
                    import_kind: ARK_VK_IMPORT_KIND_BUFFER,
                    usage_flags: usage,
                    size_bytes: 4096,
                    ..Default::default()
                };
                assert_eq!(ark_vk_pipeline_import_resource(handle, &imp), ARK_VK_OK);
            }
            let fmt_pack = (vk::Format::R32G32B32A32_SFLOAT.as_raw() as u32 as u64) << 32;
            let binds = [
                ArkVkBoundResourceC::imported(ARK_VK_RESOURCE_KIND_UNIFORM_TEXEL_BUFFER, 0, 0, 0, 301, fmt_pack, 0),
                ArkVkBoundResourceC::imported(ARK_VK_RESOURCE_KIND_STORAGE_TEXEL_BUFFER, 0, 1, 0, 302, fmt_pack, 0),
            ];
            let mk_sub = |count: u32| ArkVkPassSubmitC {
                frame_index: 1,
                pass_kind: ARK_VK_PSO_KIND_COMPUTE,
                dispatch_x: 1,
                pass_name_utf8: "TexelCompute".as_ptr(),
                pass_name_len: 12,
                pass_signature_utf8: sig.as_ptr(),
                pass_signature_len: sig.len() as u64,
                pso_hash_utf8: pso_id.as_ptr(),
                pso_hash_len: pso_id.len() as u64,
                bound_resources: binds.as_ptr(),
                bound_resource_count: count,
                ..Default::default()
            };
            let mut rec = ArkVkPassReceiptC::default();

            // Missing storage texel buffer -> fail closed BEFORE submit (0 submits).
            assert_eq!(
                ark_vk_pipeline_submit_pass(handle, &mk_sub(1), &mut rec),
                ARK_VK_ERR_UNBOUND_RESOURCE
            );
            assert_eq!(lock_recover(&(*handle).state).vk_submit_count, 0);

            // Lavapipe segfaults inside vkUpdateDescriptorSets on texel-buffer
            // writes (proven with a minimal C probe on stock Mesa and Mesa
            // 26.3; buffer writes on the same device are fine), so the executor
            // fails closed on llvmpipe instead of executing. Real GPUs run the
            // full execute path asserted in the else branch.
            let is_llvmpipe = {
                let st = lock_recover(&(*handle).state);
                st.ctx
                    .as_ref()
                    .is_some_and(|c| c.identity.device_name.to_ascii_lowercase().contains("llvmpipe"))
            };
            if is_llvmpipe {
                assert_eq!(
                    ark_vk_pipeline_submit_pass(handle, &mk_sub(2), &mut rec),
                    ARK_VK_ERR_EXECUTION
                );
                assert_eq!(rec.executed_on_vulkan, 0);
                assert_eq!(rec.fallback_reason, NativeFallbackReason::ExecutionFailed as u32);
                // Second submit: the router quarantines the PSO after the runtime
                // failure, so it short-circuits to a native-fallback receipt with
                // executed_on_vulkan=0 and no further submit-counter increment.
                assert_eq!(ark_vk_pipeline_submit_pass(handle, &mk_sub(2), &mut rec), ARK_VK_OK);
                assert_eq!(rec.executed_on_vulkan, 0);
                assert_eq!(lock_recover(&(*handle).state).vk_submit_count, 1);
            } else {
                // Both texel buffers -> views created, pass executes, views destroyed.
                assert_eq!(ark_vk_pipeline_submit_pass(handle, &mk_sub(2), &mut rec), ARK_VK_OK);
                assert_eq!(rec.decision, PassEligibility::ShadowVerify as u32);
                assert_eq!(rec.executed_on_vulkan, 1);
                assert_eq!(lock_recover(&(*handle).state).vk_submit_count, 1);
                // Second submit re-creates/destroys views cleanly (no leaked view state).
                assert_eq!(ark_vk_pipeline_submit_pass(handle, &mk_sub(2), &mut rec), ARK_VK_OK);
                assert_eq!(lock_recover(&(*handle).state).vk_submit_count, 2);
            }

            // Evict storage backing buffer -> Zero-TDR rejection, 0 additional submits.
            // (On llvmpipe the quarantined PSO short-circuits before validation,
            // so the receipt is a native fallback with executed_on_vulkan=0.)
            assert_eq!(ark_vk_pipeline_evict_resource(handle, 302), ARK_VK_OK);
            let evict_code = ark_vk_pipeline_submit_pass(handle, &mk_sub(2), &mut rec);
            if is_llvmpipe {
                assert_eq!(evict_code, ARK_VK_OK);
                assert_eq!(rec.executed_on_vulkan, 0);
            } else {
                assert_eq!(evict_code, ARK_VK_ERR_UNBOUND_RESOURCE);
                assert_eq!(rec.fallback_reason, NativeFallbackReason::UnboundRealResource as u32);
            }
            assert_eq!(
                lock_recover(&(*handle).state).vk_submit_count,
                if is_llvmpipe { 1 } else { 2 }
            );

            assert_eq!(ark_vk_pipeline_destroy(handle), ARK_VK_OK);
            let _ = std::fs::remove_dir_all(&cache_dir);
        }
    }
}

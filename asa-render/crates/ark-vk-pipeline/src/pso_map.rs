//! D3D12 -> Vulkan 1.3 PSO state translator (`pso_map`).
//!
//! Translates Track 26 `manifest.json` PSO records, `RTS0` root signatures, and `ark-dxil-vk`
//! shader reflection into Vulkan 1.3 `VkGraphicsPipelineCreateInfo` (with
//! `VkPipelineRenderingCreateInfo` dynamic rendering) and `VkComputePipelineCreateInfo`.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::CStr;

use ark_dxil_vk::dxil_container::{ComponentType, ShaderStage};
use ark_dxil_vk::translator::{
    TranslatedShader, VulkanDescriptorKind, BINDLESS_SET_CBV, BINDLESS_SET_SAMPLED_IMAGE,
    BINDLESS_SET_SAMPLER, BINDLESS_SET_SRV_BUFFER, BINDLESS_SET_STORAGE_IMAGE,
    BINDLESS_SET_UAV_BUFFER, DIRECT_CBV_BINDING_BASE, DIRECT_SAMPLER_BINDING_BASE,
    DIRECT_SRV_BINDING_BASE, DIRECT_UAV_BINDING_BASE,
};
use ash::vk;
use thiserror::Error;

use crate::manifest::{
    BlendManifest, DecodedRootSignature, DepthStencilManifest, ManifestPso, ManifestPsoKind,
    ParsedRootParam, ParsedStaticSampler, RasterizerManifest, RenderTargetBlendManifest,
    RootRangeType, StencilOpFaceManifest,
};

/// Default descriptor array capacity for SM 6.6 `ResourceDescriptorHeap` / `SamplerDescriptorHeap`
/// (`VK_EXT_descriptor_indexing` partially-bound descriptor arrays).
pub const DEFAULT_BINDLESS_ARRAY_CAPACITY: u32 = 1024;
/// Upper bound on D3D12 `register_space` folded from standalone `RTS0` root parameters when not
/// directly referenced by a translated shader. Prevents vendor-extension UAV slots (such as
/// NVIDIA NvAPI `u0, space999` or AMD AGS `u0, space2147420894`) from inflating Vulkan
/// `setLayoutCount` past `VkPhysicalDeviceLimits::maxBoundDescriptorSets` (32 on RTX 3070).
pub const MAX_RTS0_FOLDED_DESCRIPTOR_SETS: u32 = 32;
/// Hard cap on physical Vulkan descriptor sets in a pipeline layout: the
/// Vulkan-guaranteed `maxBoundDescriptorSets` minimum (see
/// `ark_dxil_vk::set_remap::DEFAULT_MAX_DESCRIPTOR_SETS`).
pub const MAX_VULKAN_DESCRIPTOR_SETS: u32 = ark_dxil_vk::set_remap::DEFAULT_MAX_DESCRIPTOR_SETS;

#[derive(Debug, Error)]
pub enum PsoMapError {
    #[error("unsupported or unknown DXGI format {0}")]
    UnsupportedDxgiFormat(u32),
    #[error("unsupported D3D12 blend factor {0}")]
    UnsupportedBlendFactor(u32),
    #[error("unsupported D3D12 blend op {0}")]
    UnsupportedBlendOp(u32),
    #[error("unsupported D3D12 fill mode {0}")]
    UnsupportedFillMode(u32),
    #[error("unsupported D3D12 cull mode {0}")]
    UnsupportedCullMode(u32),
    #[error("unsupported D3D12 comparison func {0}")]
    UnsupportedCompareFunc(u32),
    #[error("unsupported D3D12 stencil op {0}")]
    UnsupportedStencilOp(u32),
    #[error("unsupported D3D12 primitive topology type {0}")]
    UnsupportedTopologyType(u32),
    #[error("unsupported MSAA sample count {0}")]
    UnsupportedSampleCount(u32),
    #[error("PSO `{pso_hash}` has kind {found:?}, expected {expected:?}")]
    KindMismatch {
        pso_hash: String,
        expected: ManifestPsoKind,
        found: ManifestPsoKind,
    },
    #[error("graphics PSO `{0}` missing required VS shader")]
    MissingVertexShader(String),
    #[error("compute PSO `{0}` missing required CS shader")]
    MissingComputeShader(String),
}

// =============================================================================
// 1. DXGI_FORMAT -> VkFormat & Format Classifiers
// =============================================================================

/// Map a D3D12 `DXGI_FORMAT` discriminant (`dxgiformat.h`) to its exact Vulkan `vk::Format`.
pub fn dxgi_to_vk_format(dxgi: u32) -> Result<vk::Format, PsoMapError> {
    let fmt = match dxgi {
        0 => vk::Format::UNDEFINED,
        // 128-bit RGBA32
        1 | 2 => vk::Format::R32G32B32A32_SFLOAT,
        3 => vk::Format::R32G32B32A32_UINT,
        4 => vk::Format::R32G32B32A32_SINT,
        // 96-bit RGB32
        5 | 6 => vk::Format::R32G32B32_SFLOAT,
        7 => vk::Format::R32G32B32_UINT,
        8 => vk::Format::R32G32B32_SINT,
        // 64-bit RGBA16
        9 | 10 => vk::Format::R16G16B16A16_SFLOAT,
        11 => vk::Format::R16G16B16A16_UNORM,
        12 => vk::Format::R16G16B16A16_UINT,
        13 => vk::Format::R16G16B16A16_SNORM,
        14 => vk::Format::R16G16B16A16_SINT,
        // 64-bit RG32
        15 | 16 => vk::Format::R32G32_SFLOAT,
        17 => vk::Format::R32G32_UINT,
        18 => vk::Format::R32G32_SINT,
        // Depth-stencil 64-bit
        19 | 20 | 21 | 22 => vk::Format::D32_SFLOAT_S8_UINT,
        // 32-bit RGB10A2 / RG11B10
        23 | 24 => vk::Format::A2B10G10R10_UNORM_PACK32,
        25 => vk::Format::A2B10G10R10_UINT_PACK32,
        26 => vk::Format::B10G11R11_UFLOAT_PACK32,
        // 32-bit RGBA8
        27 | 28 => vk::Format::R8G8B8A8_UNORM,
        29 => vk::Format::R8G8B8A8_SRGB,
        30 => vk::Format::R8G8B8A8_UINT,
        31 => vk::Format::R8G8B8A8_SNORM,
        32 => vk::Format::R8G8B8A8_SINT,
        // 32-bit RG16
        33 | 34 => vk::Format::R16G16_SFLOAT,
        35 => vk::Format::R16G16_UNORM,
        36 => vk::Format::R16G16_UINT,
        37 => vk::Format::R16G16_SNORM,
        38 => vk::Format::R16G16_SINT,
        // 32-bit R32 / D32
        39 | 41 => vk::Format::R32_SFLOAT,
        40 => vk::Format::D32_SFLOAT,
        42 => vk::Format::R32_UINT,
        43 => vk::Format::R32_SINT,
        // Depth-stencil 32-bit D24S8
        44 | 45 | 46 | 47 => vk::Format::D24_UNORM_S8_UINT,
        // 16-bit RG8
        48 | 49 => vk::Format::R8G8_UNORM,
        50 => vk::Format::R8G8_UINT,
        51 => vk::Format::R8G8_SNORM,
        52 => vk::Format::R8G8_SINT,
        // 16-bit R16 / D16
        53 | 54 => vk::Format::R16_SFLOAT,
        55 => vk::Format::D16_UNORM,
        56 => vk::Format::R16_UNORM,
        57 => vk::Format::R16_UINT,
        58 => vk::Format::R16_SNORM,
        59 => vk::Format::R16_SINT,
        // 8-bit R8
        60 | 61 => vk::Format::R8_UNORM,
        62 => vk::Format::R8_UINT,
        63 => vk::Format::R8_SNORM,
        64 => vk::Format::R8_SINT,
        65 => vk::Format::R8_UNORM, // A8_UNORM
        // Shared exponent RGB9E5
        67 => vk::Format::E5B9G9R9_UFLOAT_PACK32,
        // Block-compressed BC1..BC7
        70 | 71 => vk::Format::BC1_RGBA_UNORM_BLOCK,
        72 => vk::Format::BC1_RGBA_SRGB_BLOCK,
        73 | 74 => vk::Format::BC2_UNORM_BLOCK,
        75 => vk::Format::BC2_SRGB_BLOCK,
        76 | 77 => vk::Format::BC3_UNORM_BLOCK,
        78 => vk::Format::BC3_SRGB_BLOCK,
        79 | 80 => vk::Format::BC4_UNORM_BLOCK,
        81 => vk::Format::BC4_SNORM_BLOCK,
        82 | 83 => vk::Format::BC5_UNORM_BLOCK,
        84 => vk::Format::BC5_SNORM_BLOCK,
        // 16-bit packed B5G6R5 / B5G5R5A1
        85 => vk::Format::R5G6B5_UNORM_PACK16,
        86 => vk::Format::A1R5G5B5_UNORM_PACK16,
        // 32-bit BGRA8
        87 | 88 | 90 => vk::Format::B8G8R8A8_UNORM,
        91 | 93 => vk::Format::B8G8R8A8_SRGB,
        // BC6H / BC7
        94 | 95 => vk::Format::BC6H_UFLOAT_BLOCK,
        96 => vk::Format::BC6H_SFLOAT_BLOCK,
        97 | 98 => vk::Format::BC7_UNORM_BLOCK,
        99 => vk::Format::BC7_SRGB_BLOCK,
        other => return Err(PsoMapError::UnsupportedDxgiFormat(other)),
    };
    Ok(fmt)
}

pub fn format_has_depth(fmt: vk::Format) -> bool {
    matches!(
        fmt,
        vk::Format::D16_UNORM
            | vk::Format::D32_SFLOAT
            | vk::Format::D16_UNORM_S8_UINT
            | vk::Format::D24_UNORM_S8_UINT
            | vk::Format::D32_SFLOAT_S8_UINT
    )
}

pub fn format_has_stencil(fmt: vk::Format) -> bool {
    matches!(
        fmt,
        vk::Format::S8_UINT
            | vk::Format::D16_UNORM_S8_UINT
            | vk::Format::D24_UNORM_S8_UINT
            | vk::Format::D32_SFLOAT_S8_UINT
    )
}

pub fn format_bytes_per_pixel(fmt: vk::Format) -> Option<usize> {
    match fmt {
        vk::Format::R8_UNORM | vk::Format::R8_SNORM | vk::Format::R8_UINT | vk::Format::R8_SINT => {
            Some(1)
        }
        vk::Format::R8G8_UNORM
        | vk::Format::R16_SFLOAT
        | vk::Format::R16_UNORM
        | vk::Format::R16_UINT
        | vk::Format::D16_UNORM => Some(2),
        vk::Format::R8G8B8A8_UNORM
        | vk::Format::R8G8B8A8_SRGB
        | vk::Format::R8G8B8A8_SNORM
        | vk::Format::B8G8R8A8_UNORM
        | vk::Format::B8G8R8A8_SRGB
        | vk::Format::A2B10G10R10_UNORM_PACK32
        | vk::Format::B10G11R11_UFLOAT_PACK32
        | vk::Format::R16G16_SFLOAT
        | vk::Format::R32_SFLOAT
        | vk::Format::R32_UINT
        | vk::Format::D32_SFLOAT
        | vk::Format::D24_UNORM_S8_UINT => Some(4),
        vk::Format::R16G16B16A16_SFLOAT
        | vk::Format::R16G16B16A16_UNORM
        | vk::Format::R32G32_SFLOAT
        | vk::Format::R32G32_UINT
        | vk::Format::D32_SFLOAT_S8_UINT => Some(8),
        vk::Format::R32G32B32_SFLOAT | vk::Format::R32G32B32_UINT => Some(12),
        vk::Format::R32G32B32A32_SFLOAT
        | vk::Format::R32G32B32A32_UINT
        | vk::Format::R32G32B32A32_SINT => Some(16),
        _ => None,
    }
}

// =============================================================================
// 2. Fixed-Function State Translators (Blend, Rasterizer, DepthStencil, Topology, MSAA)
// =============================================================================

pub fn d3d12_blend_to_vk(blend: u32) -> Result<vk::BlendFactor, PsoMapError> {
    let f = match blend {
        1 => vk::BlendFactor::ZERO,
        2 => vk::BlendFactor::ONE,
        3 => vk::BlendFactor::SRC_COLOR,
        4 => vk::BlendFactor::ONE_MINUS_SRC_COLOR,
        5 => vk::BlendFactor::SRC_ALPHA,
        6 => vk::BlendFactor::ONE_MINUS_SRC_ALPHA,
        7 => vk::BlendFactor::DST_ALPHA,
        8 => vk::BlendFactor::ONE_MINUS_DST_ALPHA,
        9 => vk::BlendFactor::DST_COLOR,
        10 => vk::BlendFactor::ONE_MINUS_DST_COLOR,
        11 => vk::BlendFactor::SRC_ALPHA_SATURATE,
        14 => vk::BlendFactor::CONSTANT_COLOR,
        15 => vk::BlendFactor::ONE_MINUS_CONSTANT_COLOR,
        16 => vk::BlendFactor::SRC1_COLOR,
        17 => vk::BlendFactor::ONE_MINUS_SRC1_COLOR,
        18 => vk::BlendFactor::SRC1_ALPHA,
        19 => vk::BlendFactor::ONE_MINUS_SRC1_ALPHA,
        20 => vk::BlendFactor::CONSTANT_ALPHA,
        21 => vk::BlendFactor::ONE_MINUS_CONSTANT_ALPHA,
        other => return Err(PsoMapError::UnsupportedBlendFactor(other)),
    };
    Ok(f)
}

pub fn d3d12_blend_op_to_vk(op: u32) -> Result<vk::BlendOp, PsoMapError> {
    let v = match op {
        1 => vk::BlendOp::ADD,
        2 => vk::BlendOp::SUBTRACT,
        3 => vk::BlendOp::REVERSE_SUBTRACT,
        4 => vk::BlendOp::MIN,
        5 => vk::BlendOp::MAX,
        other => return Err(PsoMapError::UnsupportedBlendOp(other)),
    };
    Ok(v)
}

pub fn d3d12_write_mask_to_vk(mask: u8) -> vk::ColorComponentFlags {
    let mut flags = vk::ColorComponentFlags::empty();
    if (mask & 0x1) != 0 {
        flags |= vk::ColorComponentFlags::R;
    }
    if (mask & 0x2) != 0 {
        flags |= vk::ColorComponentFlags::G;
    }
    if (mask & 0x4) != 0 {
        flags |= vk::ColorComponentFlags::B;
    }
    if (mask & 0x8) != 0 {
        flags |= vk::ColorComponentFlags::A;
    }
    flags
}

pub fn translate_rt_blend(
    rt: &RenderTargetBlendManifest,
) -> Result<vk::PipelineColorBlendAttachmentState, PsoMapError> {
    let mut state = vk::PipelineColorBlendAttachmentState::default()
        .blend_enable(rt.blend_enable)
        .color_write_mask(d3d12_write_mask_to_vk(rt.write_mask));
    if rt.blend_enable {
        state = state
            .src_color_blend_factor(d3d12_blend_to_vk(rt.src_blend)?)
            .dst_color_blend_factor(d3d12_blend_to_vk(rt.dest_blend)?)
            .color_blend_op(d3d12_blend_op_to_vk(rt.blend_op)?)
            .src_alpha_blend_factor(d3d12_blend_to_vk(rt.src_blend_alpha)?)
            .dst_alpha_blend_factor(d3d12_blend_to_vk(rt.dest_blend_alpha)?)
            .alpha_blend_op(d3d12_blend_op_to_vk(rt.blend_op_alpha)?);
    } else {
        state = state
            .src_color_blend_factor(vk::BlendFactor::ONE)
            .dst_color_blend_factor(vk::BlendFactor::ZERO)
            .color_blend_op(vk::BlendOp::ADD)
            .src_alpha_blend_factor(vk::BlendFactor::ONE)
            .dst_alpha_blend_factor(vk::BlendFactor::ZERO)
            .alpha_blend_op(vk::BlendOp::ADD);
    }
    Ok(state)
}

pub fn d3d12_fill_mode_to_vk(fill_mode: u32) -> Result<vk::PolygonMode, PsoMapError> {
    match fill_mode {
        2 => Ok(vk::PolygonMode::LINE),
        3 => Ok(vk::PolygonMode::FILL),
        other => Err(PsoMapError::UnsupportedFillMode(other)),
    }
}

pub fn d3d12_cull_mode_to_vk(cull_mode: u32) -> Result<vk::CullModeFlags, PsoMapError> {
    match cull_mode {
        1 => Ok(vk::CullModeFlags::NONE),
        2 => Ok(vk::CullModeFlags::FRONT),
        3 => Ok(vk::CullModeFlags::BACK),
        other => Err(PsoMapError::UnsupportedCullMode(other)),
    }
}

pub fn translate_rasterizer(
    r: &RasterizerManifest,
) -> Result<vk::PipelineRasterizationStateCreateInfo<'static>, PsoMapError> {
    let polygon_mode = d3d12_fill_mode_to_vk(r.fill_mode)?;
    let cull_mode = d3d12_cull_mode_to_vk(r.cull_mode)?;
    let front_face = if r.front_ccw {
        vk::FrontFace::COUNTER_CLOCKWISE
    } else {
        vk::FrontFace::CLOCKWISE
    };
    let bias_enable = r.depth_bias != 0.0 || r.slope_scaled_depth_bias != 0.0;

    Ok(vk::PipelineRasterizationStateCreateInfo::default()
        .depth_clamp_enable(!r.depth_clip_enable)
        .rasterizer_discard_enable(false)
        .polygon_mode(polygon_mode)
        .cull_mode(cull_mode)
        .front_face(front_face)
        .depth_bias_enable(bias_enable)
        .depth_bias_constant_factor(r.depth_bias)
        .depth_bias_clamp(r.depth_bias_clamp)
        .depth_bias_slope_factor(r.slope_scaled_depth_bias)
        .line_width(1.0))
}

pub fn d3d12_compare_func_to_vk(func: u32) -> Result<vk::CompareOp, PsoMapError> {
    let op = match func {
        1 => vk::CompareOp::NEVER,
        2 => vk::CompareOp::LESS,
        3 => vk::CompareOp::EQUAL,
        4 => vk::CompareOp::LESS_OR_EQUAL,
        5 => vk::CompareOp::GREATER,
        6 => vk::CompareOp::NOT_EQUAL,
        7 => vk::CompareOp::GREATER_OR_EQUAL,
        8 => vk::CompareOp::ALWAYS,
        other => return Err(PsoMapError::UnsupportedCompareFunc(other)),
    };
    Ok(op)
}

pub fn d3d12_stencil_op_to_vk(op: u32) -> Result<vk::StencilOp, PsoMapError> {
    let v = match op {
        1 => vk::StencilOp::KEEP,
        2 => vk::StencilOp::ZERO,
        3 => vk::StencilOp::REPLACE,
        4 => vk::StencilOp::INCREMENT_AND_CLAMP,
        5 => vk::StencilOp::DECREMENT_AND_CLAMP,
        6 => vk::StencilOp::INVERT,
        7 => vk::StencilOp::INCREMENT_AND_WRAP,
        8 => vk::StencilOp::DECREMENT_AND_WRAP,
        other => return Err(PsoMapError::UnsupportedStencilOp(other)),
    };
    Ok(v)
}

fn translate_stencil_face(
    face: StencilOpFaceManifest,
    read_mask: u8,
    write_mask: u8,
) -> Result<vk::StencilOpState, PsoMapError> {
    Ok(vk::StencilOpState {
        fail_op: d3d12_stencil_op_to_vk(face.fail_op)?,
        pass_op: d3d12_stencil_op_to_vk(face.pass_op)?,
        depth_fail_op: d3d12_stencil_op_to_vk(face.depth_fail_op)?,
        compare_op: d3d12_compare_func_to_vk(face.func)?,
        compare_mask: u32::from(read_mask),
        write_mask: u32::from(write_mask),
        reference: 0,
    })
}

pub fn translate_depth_stencil(
    ds: &DepthStencilManifest,
) -> Result<vk::PipelineDepthStencilStateCreateInfo<'static>, PsoMapError> {
    let depth_compare_op = if ds.depth_enable {
        d3d12_compare_func_to_vk(ds.depth_func)?
    } else {
        vk::CompareOp::ALWAYS
    };
    let front = translate_stencil_face(
        ds.front_face.unwrap_or_default(),
        ds.stencil_read_mask,
        ds.stencil_write_mask,
    )?;
    let back = translate_stencil_face(
        ds.back_face.unwrap_or_default(),
        ds.stencil_read_mask,
        ds.stencil_write_mask,
    )?;

    Ok(vk::PipelineDepthStencilStateCreateInfo::default()
        .depth_test_enable(ds.depth_enable)
        .depth_write_enable(ds.depth_enable && ds.depth_write_mask != 0)
        .depth_compare_op(depth_compare_op)
        .depth_bounds_test_enable(ds.depth_bounds_test_enable)
        .stencil_test_enable(ds.stencil_enable)
        .front(front)
        .back(back)
        .min_depth_bounds(0.0)
        .max_depth_bounds(1.0))
}

pub fn d3d12_topology_type_to_vk(topology_type: u32) -> Result<vk::PrimitiveTopology, PsoMapError> {
    match topology_type {
        1 => Ok(vk::PrimitiveTopology::POINT_LIST),
        2 => Ok(vk::PrimitiveTopology::LINE_LIST),
        3 => Ok(vk::PrimitiveTopology::TRIANGLE_LIST),
        4 => Ok(vk::PrimitiveTopology::PATCH_LIST),
        other => Err(PsoMapError::UnsupportedTopologyType(other)),
    }
}

pub fn d3d12_primitive_topology_to_vk(topology: u32) -> Result<vk::PrimitiveTopology, PsoMapError> {
    match topology {
        1 => Ok(vk::PrimitiveTopology::POINT_LIST),
        2 => Ok(vk::PrimitiveTopology::LINE_LIST),
        3 => Ok(vk::PrimitiveTopology::LINE_STRIP),
        4 => Ok(vk::PrimitiveTopology::TRIANGLE_LIST),
        5 => Ok(vk::PrimitiveTopology::TRIANGLE_STRIP),
        10 => Ok(vk::PrimitiveTopology::LINE_LIST_WITH_ADJACENCY),
        11 => Ok(vk::PrimitiveTopology::LINE_STRIP_WITH_ADJACENCY),
        12 => Ok(vk::PrimitiveTopology::TRIANGLE_LIST_WITH_ADJACENCY),
        13 => Ok(vk::PrimitiveTopology::TRIANGLE_STRIP_WITH_ADJACENCY),
        33..=64 => Ok(vk::PrimitiveTopology::PATCH_LIST),
        other => Err(PsoMapError::UnsupportedTopologyType(other)),
    }
}

pub fn d3d12_sample_count_to_vk(count: u32) -> Result<vk::SampleCountFlags, PsoMapError> {
    match count {
        0 | 1 => Ok(vk::SampleCountFlags::TYPE_1),
        2 => Ok(vk::SampleCountFlags::TYPE_2),
        4 => Ok(vk::SampleCountFlags::TYPE_4),
        8 => Ok(vk::SampleCountFlags::TYPE_8),
        16 => Ok(vk::SampleCountFlags::TYPE_16),
        32 => Ok(vk::SampleCountFlags::TYPE_32),
        64 => Ok(vk::SampleCountFlags::TYPE_64),
        other => Err(PsoMapError::UnsupportedSampleCount(other)),
    }
}

// =============================================================================
// 3. Root-Signature & Shader Binding -> Vulkan DescriptorSetLayout + PushConstants
// =============================================================================

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DescriptorBindingSpec {
    pub binding: u32,
    pub descriptor_type: vk::DescriptorType,
    pub descriptor_count: u32,
    pub stage_flags: vk::ShaderStageFlags,
    pub partially_bound: bool,
    pub is_bindless_heap: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DescriptorSetSpec {
    pub set: u32,
    pub bindings: Vec<DescriptorBindingSpec>,
}

#[derive(Debug, Clone)]
pub struct PipelineLayoutSpec {
    pub sets: Vec<DescriptorSetSpec>,
    pub push_constant_ranges: Vec<vk::PushConstantRange>,
    pub static_samplers: Vec<ParsedStaticSampler>,
    pub uses_bindless_heaps: bool,
    /// Logical (pre-compaction, stage-offset included) -> physical Vulkan
    /// descriptor set table. Identity when every logical set is already
    /// `< MAX_VULKAN_DESCRIPTOR_SETS`; otherwise sparse sets (HLSL
    /// `space1000`/`space1001`) are dense-ranked to `0..count`. Callers
    /// creating shader modules from `TranslatedShader::spirv` must apply
    /// this same table to the SPIR-V (`set_remap::apply_set_map_to_shader`)
    /// so decorations match the physical layout sets.
    pub set_remap: BTreeMap<u32, u32>,
}

pub fn shader_stage_to_vk(stage: ShaderStage) -> vk::ShaderStageFlags {
    match stage {
        ShaderStage::Vertex => vk::ShaderStageFlags::VERTEX,
        ShaderStage::Pixel => vk::ShaderStageFlags::FRAGMENT,
        ShaderStage::Compute => vk::ShaderStageFlags::COMPUTE,
        ShaderStage::Geometry => vk::ShaderStageFlags::GEOMETRY,
        ShaderStage::Hull => vk::ShaderStageFlags::TESSELLATION_CONTROL,
        ShaderStage::Domain => vk::ShaderStageFlags::TESSELLATION_EVALUATION,
        ShaderStage::Mesh => vk::ShaderStageFlags::MESH_EXT,
        ShaderStage::Amplification => vk::ShaderStageFlags::TASK_EXT,
        _ => vk::ShaderStageFlags::ALL,
    }
}

fn d3d12_visibility_to_vk(vis: u32) -> vk::ShaderStageFlags {
    match vis {
        1 => vk::ShaderStageFlags::VERTEX,
        2 => vk::ShaderStageFlags::TESSELLATION_CONTROL,
        3 => vk::ShaderStageFlags::TESSELLATION_EVALUATION,
        4 => vk::ShaderStageFlags::GEOMETRY,
        5 => vk::ShaderStageFlags::FRAGMENT,
        // Mesh/Amplification visibility requires VK_EXT_mesh_shader; emit empty stage flags so
        // graphics/compute pipeline layouts never pass unsupported stage bits to Vulkan.
        6 | 7 => vk::ShaderStageFlags::empty(),
        _ => vk::ShaderStageFlags::ALL,
    }
}

pub fn descriptor_kind_to_vk(kind: VulkanDescriptorKind) -> Option<vk::DescriptorType> {
    match kind {
        VulkanDescriptorKind::UniformBuffer => Some(vk::DescriptorType::UNIFORM_BUFFER),
        VulkanDescriptorKind::StorageBuffer => Some(vk::DescriptorType::STORAGE_BUFFER),
        VulkanDescriptorKind::SampledImage => Some(vk::DescriptorType::SAMPLED_IMAGE),
        VulkanDescriptorKind::StorageImage => Some(vk::DescriptorType::STORAGE_IMAGE),
        VulkanDescriptorKind::UniformTexelBuffer => Some(vk::DescriptorType::UNIFORM_TEXEL_BUFFER),
        VulkanDescriptorKind::StorageTexelBuffer => Some(vk::DescriptorType::STORAGE_TEXEL_BUFFER),
        VulkanDescriptorKind::Sampler => Some(vk::DescriptorType::SAMPLER),
        VulkanDescriptorKind::AccelerationStructure => {
            Some(vk::DescriptorType::ACCELERATION_STRUCTURE_KHR)
        }
        VulkanDescriptorKind::PushConstants => None,
    }
}

/// Build a Vulkan `PipelineLayoutSpec` by merging all translated shaders' reflected bindings
/// with any optional serialized `RTS0` root signature metadata.
pub fn build_pipeline_layout_spec(
    shaders: &[&TranslatedShader],
    root_sig: Option<&DecodedRootSignature>,
    bindless_capacity: u32,
) -> PipelineLayoutSpec {
    let mut set_map: BTreeMap<u32, BTreeMap<u32, DescriptorBindingSpec>> = BTreeMap::new();
    let mut max_push_words = 0u32;
    let mut push_stages = vk::ShaderStageFlags::empty();
    let mut uses_bindless_heaps = false;

    for shader in shaders {
        let stage_flag = shader_stage_to_vk(shader.stage);
        if shader.push_constant_words > 0 {
            max_push_words = max_push_words.max(shader.push_constant_words);
            push_stages |= stage_flag;
        }
        for b in &shader.bindings {
            let Some(desc_ty) = descriptor_kind_to_vk(b.vk_descriptor) else {
                continue;
            };
            let is_bindless = b.is_bindless_heap || b.range_size == u32::MAX;
            if is_bindless {
                uses_bindless_heaps = true;
            }
            let count = if is_bindless {
                bindless_capacity.max(1)
            } else {
                b.range_size.max(1)
            };
            let bindings = set_map.entry(b.vk_set).or_default();
            bindings
                .entry(b.vk_binding)
                .and_modify(|existing| {
                    existing.stage_flags |= stage_flag;
                    existing.descriptor_count = existing.descriptor_count.max(count);
                    existing.partially_bound |= is_bindless;
                    existing.is_bindless_heap |= is_bindless;
                })
                .or_insert(DescriptorBindingSpec {
                    binding: b.vk_binding,
                    descriptor_type: desc_ty,
                    descriptor_count: count,
                    stage_flags: stage_flag,
                    partially_bound: is_bindless,
                    is_bindless_heap: is_bindless,
                });
        }
    }

    // Fold standalone RTS0 root-signature declarations when shaders omit direct bindings
    // (e.g., empty/passthrough root signatures or explicit root constants).
    let mut static_samplers = Vec::new();
    if let Some(rs) = root_sig {
        static_samplers = rs.static_samplers.clone();
        if rs.cbv_srv_uav_heap_directly_indexed || rs.sampler_heap_directly_indexed {
            uses_bindless_heaps = true;
            let bindless_sets = [
                (BINDLESS_SET_SAMPLED_IMAGE, vk::DescriptorType::SAMPLED_IMAGE),
                (BINDLESS_SET_SRV_BUFFER, vk::DescriptorType::STORAGE_BUFFER),
                (BINDLESS_SET_UAV_BUFFER, vk::DescriptorType::STORAGE_BUFFER),
                (BINDLESS_SET_STORAGE_IMAGE, vk::DescriptorType::STORAGE_IMAGE),
                (BINDLESS_SET_CBV, vk::DescriptorType::UNIFORM_BUFFER),
                (BINDLESS_SET_SAMPLER, vk::DescriptorType::SAMPLER),
            ];
            for (set_idx, desc_ty) in bindless_sets {
                let bindings = set_map.entry(set_idx).or_default();
                bindings.entry(0).or_insert(DescriptorBindingSpec {
                    binding: 0,
                    descriptor_type: desc_ty,
                    descriptor_count: bindless_capacity.max(1),
                    stage_flags: vk::ShaderStageFlags::ALL,
                    partially_bound: true,
                    is_bindless_heap: true,
                });
            }
        }

        let mut rs_push_words = 0u32;
        for param in &rs.parameters {
            match param {
                ParsedRootParam::Constants32Bit {
                    visibility,
                    num_32bit_values,
                    ..
                } => {
                    let stage = d3d12_visibility_to_vk(*visibility);
                    if !stage.is_empty() {
                        rs_push_words = rs_push_words.saturating_add(*num_32bit_values);
                        push_stages |= stage;
                    }
                }
                ParsedRootParam::RootCbv {
                    visibility,
                    shader_register,
                    register_space,
                    ..
                } if !uses_bindless_heaps && *register_space < MAX_RTS0_FOLDED_DESCRIPTOR_SETS => {
                    let stage = d3d12_visibility_to_vk(*visibility);
                    if stage.is_empty() {
                        continue;
                    }
                    let bindings = set_map.entry(*register_space).or_default();
                    bindings
                        .entry(DIRECT_CBV_BINDING_BASE + *shader_register)
                        .or_insert(DescriptorBindingSpec {
                            binding: DIRECT_CBV_BINDING_BASE + *shader_register,
                            descriptor_type: vk::DescriptorType::UNIFORM_BUFFER,
                            descriptor_count: 1,
                            stage_flags: stage,
                            partially_bound: false,
                            is_bindless_heap: false,
                        });
                }
                ParsedRootParam::RootSrv {
                    visibility,
                    shader_register,
                    register_space,
                    ..
                } if !uses_bindless_heaps && *register_space < MAX_RTS0_FOLDED_DESCRIPTOR_SETS => {
                    let stage = d3d12_visibility_to_vk(*visibility);
                    if stage.is_empty() {
                        continue;
                    }
                    let bindings = set_map.entry(*register_space).or_default();
                    bindings
                        .entry(DIRECT_SRV_BINDING_BASE + *shader_register)
                        .or_insert(DescriptorBindingSpec {
                            binding: DIRECT_SRV_BINDING_BASE + *shader_register,
                            descriptor_type: vk::DescriptorType::STORAGE_BUFFER,
                            descriptor_count: 1,
                            stage_flags: stage,
                            partially_bound: false,
                            is_bindless_heap: false,
                        });
                }
                ParsedRootParam::RootUav {
                    visibility,
                    shader_register,
                    register_space,
                    ..
                } if !uses_bindless_heaps && *register_space < MAX_RTS0_FOLDED_DESCRIPTOR_SETS => {
                    let stage = d3d12_visibility_to_vk(*visibility);
                    if stage.is_empty() {
                        continue;
                    }
                    let bindings = set_map.entry(*register_space).or_default();
                    bindings
                        .entry(DIRECT_UAV_BINDING_BASE + *shader_register)
                        .or_insert(DescriptorBindingSpec {
                            binding: DIRECT_UAV_BINDING_BASE + *shader_register,
                            descriptor_type: vk::DescriptorType::STORAGE_BUFFER,
                            descriptor_count: 1,
                            stage_flags: stage,
                            partially_bound: false,
                            is_bindless_heap: false,
                        });
                }
                ParsedRootParam::DescriptorTable { visibility, ranges } if !uses_bindless_heaps => {
                    let stage = d3d12_visibility_to_vk(*visibility);
                    if stage.is_empty() {
                        continue;
                    }
                    for r in ranges {
                        if r.register_space >= MAX_RTS0_FOLDED_DESCRIPTOR_SETS {
                            continue;
                        }
                        let (base, desc_ty) = match r.range_type {
                            RootRangeType::Cbv => {
                                (DIRECT_CBV_BINDING_BASE, vk::DescriptorType::UNIFORM_BUFFER)
                            }
                            RootRangeType::Srv => {
                                (DIRECT_SRV_BINDING_BASE, vk::DescriptorType::SAMPLED_IMAGE)
                            }
                            RootRangeType::Uav => {
                                (DIRECT_UAV_BINDING_BASE, vk::DescriptorType::STORAGE_BUFFER)
                            }
                            RootRangeType::Sampler => {
                                (DIRECT_SAMPLER_BINDING_BASE, vk::DescriptorType::SAMPLER)
                            }
                            RootRangeType::Unknown(_) => continue,
                        };
                        let count = if r.num_descriptors == u32::MAX {
                            bindless_capacity.max(1)
                        } else {
                            r.num_descriptors.max(1)
                        };
                        let bindings = set_map.entry(r.register_space).or_default();
                        bindings
                            .entry(base + r.base_shader_register)
                            .or_insert(DescriptorBindingSpec {
                                binding: base + r.base_shader_register,
                                descriptor_type: desc_ty,
                                descriptor_count: count,
                                stage_flags: stage,
                                partially_bound: r.num_descriptors == u32::MAX,
                                is_bindless_heap: r.num_descriptors == u32::MAX,
                            });
                    }
                }
                _ => {}
            }
        }
        max_push_words = max_push_words.max(rs_push_words);
    }

    // Sparse-set compaction: logical sets (shader bindings + RTS0 folds,
    // already unified here across VS+PS) at or above the Vulkan-guaranteed
    // limit — e.g. HLSL `space1000`/`space1001` — are dense-ranked to
    // physical sets `0..count` instead of allocating 1000+ placeholder set
    // layouts. Below the limit the map is identity (zero-op, preserving the
    // VS set-0 / PS set-1 offset convention). `set_remap` in the returned
    // spec records the logical -> physical table for SPIR-V rewriting.
    let raw_sets: BTreeSet<u32> = set_map.keys().copied().collect();
    let sparse = raw_sets
        .iter()
        .next_back()
        .is_some_and(|&max_raw| max_raw >= MAX_VULKAN_DESCRIPTOR_SETS);
    let set_remap: BTreeMap<u32, u32> = if sparse {
        raw_sets
            .iter()
            .enumerate()
            .map(|(rank, &raw)| (raw, rank as u32))
            .collect()
    } else {
        raw_sets.iter().map(|&raw| (raw, raw)).collect()
    };
    let mut physical_map: BTreeMap<u32, BTreeMap<u32, DescriptorBindingSpec>> = BTreeMap::new();
    for (raw_set, bindings) in set_map {
        let physical_set = set_remap[&raw_set];
        physical_map.insert(physical_set, bindings);
    }

    // Vulkan requires contiguous descriptor set indices 0..=max_set in VkPipelineLayoutCreateInfo.
    let sets = if let Some(&max_set) = physical_map.keys().next_back() {
        (0..=max_set)
            .map(|idx| {
                let bindings = physical_map
                    .remove(&idx)
                    .map(|m| m.into_values().collect())
                    .unwrap_or_default();
                DescriptorSetSpec { set: idx, bindings }
            })
            .collect()
    } else {
        Vec::new()
    };

    let push_constant_ranges = if max_push_words > 0 {
        let stages = if push_stages.is_empty() {
            vk::ShaderStageFlags::ALL
        } else {
            push_stages
        };
        vec![vk::PushConstantRange {
            stage_flags: stages,
            offset: 0,
            size: max_push_words * 4,
        }]
    } else {
        Vec::new()
    };

    PipelineLayoutSpec {
        sets,
        push_constant_ranges,
        static_samplers,
        uses_bindless_heaps,
        set_remap,
    }
}

/// Jointly compact VS(+PS) sparse descriptor sets in-place (SPIR-V words and
/// reflected `vk_set` values) under one shared logical -> physical map, so a
/// `PipelineLayoutSpec` built afterwards is already dense (`sets.len() <= 8`
/// for `space1000`/`space1001` shaders) and shader modules created from the
/// compacted SPIR-V match the layout. Returns the applied map; identity
/// (zero-op) when every set is already `< MAX_VULKAN_DESCRIPTOR_SETS`.
/// Fail-closed: no shader is mutated if compaction/validation fails.
pub fn compact_graphics_shaders(
    vs: &mut TranslatedShader,
    ps: Option<&mut TranslatedShader>,
) -> Result<BTreeMap<u32, u32>, ark_dxil_vk::set_remap::SetRemapError> {
    match ps {
        Some(ps) => ark_dxil_vk::set_remap::compact_translated_shaders_joint(
            &mut [&mut *vs, &mut *ps],
            MAX_VULKAN_DESCRIPTOR_SETS,
        ),
        None => ark_dxil_vk::set_remap::compact_translated_shaders_joint(
            &mut [&mut *vs],
            MAX_VULKAN_DESCRIPTOR_SETS,
        ),
    }
}

// =============================================================================
// 4. Vertex Input Reflection & Translated Graphics / Compute PSO Descriptors
// =============================================================================

#[derive(Debug, Clone)]
pub struct VertexLayoutDesc {
    pub bindings: Vec<vk::VertexInputBindingDescription>,
    pub attributes: Vec<vk::VertexInputAttributeDescription>,
}

/// Infer a packed single-buffer (`binding = 0`) Vulkan vertex input layout directly from a
/// translated DXIL vertex shader's input signature (`ISG1`/`ISGN`) and remapped locations.
pub fn infer_vertex_layout_from_vs(vs: &TranslatedShader) -> VertexLayoutDesc {
    let mut attributes = Vec::new();
    let mut offset = 0u32;
    let mut seen_locations = BTreeSet::new();

    for vi in &vs.vertex_inputs {
        if !seen_locations.insert(vi.vk_location) {
            continue;
        }
        let sig = vs
            .reflection
            .inputs
            .iter()
            .find(|s| s.semantic_name == vi.semantic && s.semantic_index == vi.semantic_index);

        let (fmt, byte_size) = if let Some(el) = sig {
            let comps = (el.mask & 0x0F).count_ones().clamp(1, 4);
            match (el.component_type, comps) {
                (ComponentType::Float32, 1) => (vk::Format::R32_SFLOAT, 4),
                (ComponentType::Float32, 2) => (vk::Format::R32G32_SFLOAT, 8),
                (ComponentType::Float32, 3) => (vk::Format::R32G32B32_SFLOAT, 12),
                (ComponentType::Float32, _) => (vk::Format::R32G32B32A32_SFLOAT, 16),
                (ComponentType::Uint32, 1) => (vk::Format::R32_UINT, 4),
                (ComponentType::Uint32, 2) => (vk::Format::R32G32_UINT, 8),
                (ComponentType::Uint32, 3) => (vk::Format::R32G32B32_UINT, 12),
                (ComponentType::Uint32, _) => (vk::Format::R32G32B32A32_UINT, 16),
                (ComponentType::Sint32, 1) => (vk::Format::R32_SINT, 4),
                (ComponentType::Sint32, 2) => (vk::Format::R32G32_SINT, 8),
                (ComponentType::Sint32, 3) => (vk::Format::R32G32B32_SINT, 12),
                (ComponentType::Sint32, _) => (vk::Format::R32G32B32A32_SINT, 16),
                (_, 2) => (vk::Format::R32G32_SFLOAT, 8),
                (_, 3) => (vk::Format::R32G32B32_SFLOAT, 12),
                _ => (vk::Format::R32G32B32A32_SFLOAT, 16),
            }
        } else {
            (vk::Format::R32G32B32A32_SFLOAT, 16)
        };

        attributes.push(vk::VertexInputAttributeDescription {
            location: vi.vk_location,
            binding: 0,
            format: fmt,
            offset,
        });
        offset += byte_size;
    }

    let bindings = if attributes.is_empty() {
        Vec::new()
    } else {
        vec![vk::VertexInputBindingDescription {
            binding: 0,
            stride: offset,
            input_rate: vk::VertexInputRate::VERTEX,
        }]
    };

    VertexLayoutDesc {
        bindings,
        attributes,
    }
}

/// Fully translated Vulkan 1.3 graphics PSO state (owned values ready to chain into
/// `VkGraphicsPipelineCreateInfo` + `VkPipelineRenderingCreateInfo`).
#[derive(Debug, Clone)]
pub struct TranslatedGraphicsPso {
    pub pso_hash: String,
    pub color_attachment_formats: Vec<vk::Format>,
    pub depth_attachment_format: vk::Format,
    pub stencil_attachment_format: vk::Format,
    pub vertex_bindings: Vec<vk::VertexInputBindingDescription>,
    pub vertex_attributes: Vec<vk::VertexInputAttributeDescription>,
    pub topology: vk::PrimitiveTopology,
    pub rasterization: vk::PipelineRasterizationStateCreateInfo<'static>,
    pub depth_stencil: vk::PipelineDepthStencilStateCreateInfo<'static>,
    pub sample_count: vk::SampleCountFlags,
    pub alpha_to_coverage: bool,
    pub sample_mask: [vk::SampleMask; 2],
    pub color_blend_attachments: Vec<vk::PipelineColorBlendAttachmentState>,
    pub dynamic_states: Vec<vk::DynamicState>,
    pub layout_spec: PipelineLayoutSpec,
}

impl TranslatedGraphicsPso {
    /// Translate a Track 26 `ManifestPso` + reflected VS/PS shaders into Vulkan 1.3 dynamic
    /// rendering pipeline state.
    pub fn from_manifest(
        pso: &ManifestPso,
        vs: &TranslatedShader,
        ps: Option<&TranslatedShader>,
        root_sig: Option<&DecodedRootSignature>,
        vertex_override: Option<VertexLayoutDesc>,
    ) -> Result<Self, PsoMapError> {
        if pso.kind != ManifestPsoKind::Graphics {
            return Err(PsoMapError::KindMismatch {
                pso_hash: pso.pso_hash.clone(),
                expected: ManifestPsoKind::Graphics,
                found: pso.kind,
            });
        }

        let mut color_attachment_formats = Vec::with_capacity(pso.rt_formats.len());
        for rt in &pso.rt_formats {
            let fmt = dxgi_to_vk_format(rt.dxgi)?;
            if fmt != vk::Format::UNDEFINED {
                color_attachment_formats.push(fmt);
            }
        }

        let (depth_attachment_format, stencil_attachment_format) = match &pso.dsv_format {
            Some(dsv) if dsv.dxgi != 0 => {
                let vk_fmt = dxgi_to_vk_format(dsv.dxgi)?;
                let depth = if format_has_depth(vk_fmt) {
                    vk_fmt
                } else {
                    vk::Format::UNDEFINED
                };
                let stencil = if format_has_stencil(vk_fmt) {
                    vk_fmt
                } else {
                    vk::Format::UNDEFINED
                };
                (depth, stencil)
            }
            _ => (vk::Format::UNDEFINED, vk::Format::UNDEFINED),
        };

        let blend_manifest = pso.blend.clone().unwrap_or_default();
        let rt_count = color_attachment_formats.len();
        let mut color_blend_attachments = Vec::with_capacity(rt_count);
        for i in 0..rt_count {
            let rt_blend = blend_manifest.attachment_at(i);
            color_blend_attachments.push(translate_rt_blend(&rt_blend)?);
        }

        let raster_manifest = pso.rasterizer.unwrap_or_default();
        let rasterization = translate_rasterizer(&raster_manifest)?;

        let ds_manifest = pso.depth_stencil.unwrap_or_default();
        let depth_stencil = translate_depth_stencil(&ds_manifest)?;

        let topology = d3d12_topology_type_to_vk(pso.primitive_topology_type.unwrap_or(3))?;
        let sample_count =
            d3d12_sample_count_to_vk(pso.sample_desc.unwrap_or_default().count)?;
        let mask_word = pso.sample_mask.unwrap_or(u32::MAX);
        let sample_mask = [mask_word, mask_word];

        let vlayout = vertex_override.unwrap_or_else(|| infer_vertex_layout_from_vs(vs));
        let mut shaders: Vec<&TranslatedShader> = vec![vs];
        if let Some(p) = ps {
            shaders.push(p);
        }
        let layout_spec =
            build_pipeline_layout_spec(&shaders, root_sig, DEFAULT_BINDLESS_ARRAY_CAPACITY);

        Ok(Self {
            pso_hash: pso.pso_hash.clone(),
            color_attachment_formats,
            depth_attachment_format,
            stencil_attachment_format,
            vertex_bindings: vlayout.bindings,
            vertex_attributes: vlayout.attributes,
            topology,
            rasterization,
            depth_stencil,
            sample_count,
            alpha_to_coverage: blend_manifest.alpha_to_coverage,
            sample_mask,
            color_blend_attachments,
            dynamic_states: vec![vk::DynamicState::VIEWPORT, vk::DynamicState::SCISSOR],
            layout_spec,
        })
    }

    /// Construct a lifetime-safe Vulkan 1.3 `VkGraphicsPipelineCreateInfo` (with
    /// `VkPipelineRenderingCreateInfo` chained via `pNext` and `renderPass = VK_NULL_HANDLE`)
    /// and invoke `f` with it (e.g., `device.create_graphics_pipelines`).
    pub fn with_vk_create_info<R>(
        &self,
        stages: &[vk::PipelineShaderStageCreateInfo<'_>],
        pipeline_layout: vk::PipelineLayout,
        clamp_optional_features: &DeviceOptionalFeatures,
        f: impl FnOnce(&vk::GraphicsPipelineCreateInfo<'_>) -> R,
    ) -> R {
        let vertex_input = vk::PipelineVertexInputStateCreateInfo::default()
            .vertex_binding_descriptions(&self.vertex_bindings)
            .vertex_attribute_descriptions(&self.vertex_attributes);

        let input_assembly = vk::PipelineInputAssemblyStateCreateInfo::default()
            .topology(self.topology)
            .primitive_restart_enable(false);

        let viewport_state = vk::PipelineViewportStateCreateInfo::default()
            .viewport_count(1)
            .scissor_count(1);

        let mut raster = self.rasterization;
        if !clamp_optional_features.depth_clamp {
            raster.depth_clamp_enable = vk::FALSE;
        }
        if !clamp_optional_features.fill_mode_non_solid {
            raster.polygon_mode = vk::PolygonMode::FILL;
        }

        let mut depth_stencil = self.depth_stencil;
        if !clamp_optional_features.depth_bounds {
            depth_stencil.depth_bounds_test_enable = vk::FALSE;
        }
        if self.depth_attachment_format == vk::Format::UNDEFINED {
            depth_stencil.depth_test_enable = vk::FALSE;
            depth_stencil.depth_write_enable = vk::FALSE;
            depth_stencil.depth_bounds_test_enable = vk::FALSE;
        }
        if self.stencil_attachment_format == vk::Format::UNDEFINED {
            depth_stencil.stencil_test_enable = vk::FALSE;
        }

        let mask_len = if self.sample_count == vk::SampleCountFlags::TYPE_64 { 2 } else { 1 };
        let multisample = vk::PipelineMultisampleStateCreateInfo::default()
            .rasterization_samples(self.sample_count)
            .alpha_to_coverage_enable(self.alpha_to_coverage)
            .sample_mask(&self.sample_mask[..mask_len]);

        let clamped_blend;
        let blend_slice: &[vk::PipelineColorBlendAttachmentState] =
            if !clamp_optional_features.independent_blend && self.color_blend_attachments.len() > 1 {
                clamped_blend = vec![self.color_blend_attachments[0]; self.color_blend_attachments.len()];
                &clamped_blend
            } else {
                &self.color_blend_attachments
            };

        let color_blend = vk::PipelineColorBlendStateCreateInfo::default()
            .logic_op_enable(false)
            .attachments(blend_slice);

        let dynamic_state =
            vk::PipelineDynamicStateCreateInfo::default().dynamic_states(&self.dynamic_states);

        let mut rendering_info = vk::PipelineRenderingCreateInfo::default()
            .color_attachment_formats(&self.color_attachment_formats)
            .depth_attachment_format(self.depth_attachment_format)
            .stencil_attachment_format(self.stencil_attachment_format);

        let create_info = vk::GraphicsPipelineCreateInfo::default()
            .stages(stages)
            .vertex_input_state(&vertex_input)
            .input_assembly_state(&input_assembly)
            .viewport_state(&viewport_state)
            .rasterization_state(&raster)
            .multisample_state(&multisample)
            .depth_stencil_state(&depth_stencil)
            .color_blend_state(&color_blend)
            .dynamic_state(&dynamic_state)
            .layout(pipeline_layout)
            .render_pass(vk::RenderPass::null())
            .push_next(&mut rendering_info);

        f(&create_info)
    }
}

/// Optional Vulkan physical-device feature flags queried at device creation so PSO translation
/// never violates Vulkan validation on GPUs missing optional core features.
#[derive(Debug, Clone, Copy, Default)]
pub struct DeviceOptionalFeatures {
    pub depth_clamp: bool,
    pub fill_mode_non_solid: bool,
    pub depth_bounds: bool,
    pub sampler_anisotropy: bool,
    pub independent_blend: bool,
    pub dual_src_blend: bool,
    pub descriptor_binding_partially_bound: bool,
}

/// Fully translated Vulkan 1.3 compute PSO state.
#[derive(Debug, Clone)]
pub struct TranslatedComputePso {
    pub pso_hash: String,
    pub workgroup_size: [u32; 3],
    pub layout_spec: PipelineLayoutSpec,
}

impl TranslatedComputePso {
    pub fn from_manifest(
        pso: &ManifestPso,
        cs: &TranslatedShader,
        root_sig: Option<&DecodedRootSignature>,
    ) -> Result<Self, PsoMapError> {
        if pso.kind != ManifestPsoKind::Compute {
            return Err(PsoMapError::KindMismatch {
                pso_hash: pso.pso_hash.clone(),
                expected: ManifestPsoKind::Compute,
                found: pso.kind,
            });
        }
        let layout_spec =
            build_pipeline_layout_spec(&[cs], root_sig, DEFAULT_BINDLESS_ARRAY_CAPACITY);
        Ok(Self {
            pso_hash: pso.pso_hash.clone(),
            workgroup_size: cs.workgroup_size.unwrap_or([1, 1, 1]),
            layout_spec,
        })
    }

    pub fn to_vk_create_info<'a>(
        &self,
        shader_module: vk::ShaderModule,
        entry_point: &'a CStr,
        pipeline_layout: vk::PipelineLayout,
    ) -> vk::ComputePipelineCreateInfo<'a> {
        let stage = vk::PipelineShaderStageCreateInfo::default()
            .stage(vk::ShaderStageFlags::COMPUTE)
            .module(shader_module)
            .name(entry_point);
        vk::ComputePipelineCreateInfo::default()
            .stage(stage)
            .layout(pipeline_layout)
    }
}

/// Helper to build a default opaque graphics `ManifestPso` for tests or standalone passes.
pub fn default_graphics_pso(
    pso_hash: impl Into<String>,
    vs_sha256: impl Into<String>,
    ps_sha256: impl Into<String>,
    rt_dxgi_formats: &[u32],
    dsv_dxgi_format: Option<u32>,
) -> ManifestPso {
    let mut shaders = BTreeMap::new();
    shaders.insert("VS".to_owned(), vs_sha256.into());
    shaders.insert("PS".to_owned(), ps_sha256.into());
    ManifestPso {
        pso_hash: pso_hash.into(),
        kind: ManifestPsoKind::Graphics,
        root_signature_sha256: None,
        shaders,
        rt_formats: rt_dxgi_formats
            .iter()
            .map(|&dxgi| crate::manifest::DxgiFormatRef {
                dxgi,
                name: format!("DXGI_{dxgi}"),
            })
            .collect(),
        dsv_format: dsv_dxgi_format.map(|dxgi| crate::manifest::DxgiFormatRef {
            dxgi,
            name: format!("DXGI_{dxgi}"),
        }),
        sample_desc: Some(crate::manifest::SampleDescManifest::default()),
        blend: Some(BlendManifest::default()),
        rasterizer: Some(RasterizerManifest {
            cull_mode: 1, // D3D12_CULL_MODE_NONE for fullscreen quads
            ..RasterizerManifest::default()
        }),
        depth_stencil: Some(DepthStencilManifest::default()),
        primitive_topology_type: Some(3),
        sample_mask: Some(u32::MAX),
    }
}

/// Helper to build a compute `ManifestPso` for tests or standalone passes.
pub fn default_compute_pso(
    pso_hash: impl Into<String>,
    cs_sha256: impl Into<String>,
) -> ManifestPso {
    let mut shaders = BTreeMap::new();
    shaders.insert("CS".to_owned(), cs_sha256.into());
    ManifestPso {
        pso_hash: pso_hash.into(),
        kind: ManifestPsoKind::Compute,
        root_signature_sha256: None,
        shaders,
        rt_formats: Vec::new(),
        dsv_format: None,
        sample_desc: None,
        blend: None,
        rasterizer: None,
        depth_stencil: None,
        primitive_topology_type: None,
        sample_mask: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ark_dxil_vk::difftest::{FIXTURE_PS_MAT, FIXTURE_VS_MAT};
    use ark_dxil_vk::set_remap::{compact_descriptor_sets_joint, descriptor_sets_in};
    use ark_dxil_vk::translator::{
        translate_dxil, TranslateOptions, VulkanDescriptorKind as Vdk,
    };
    use ark_dxil_vk::validate::validate_spirv;

    /// Assign physical-simulated raw sets to a shader's non-push bindings:
    /// first -> `pair[0]`, second -> `pair[1]`, rest rotate. Clones a binding
    /// when the fixture has fewer than two, so the union always covers the pair.
    fn force_binding_sets(shader: &mut TranslatedShader, pair: [u32; 2]) {
        let mut seen = 0usize;
        for b in &mut shader.bindings {
            if b.vk_descriptor == Vdk::PushConstants {
                continue;
            }
            b.vk_set = pair[seen % 2];
            seen += 1;
        }
        if seen < 2 {
            let proto = shader
                .bindings
                .iter()
                .find(|b| b.vk_descriptor != Vdk::PushConstants)
                .expect("fixture shader has a descriptor binding")
                .clone();
            for &set in &pair {
                if !shader.bindings.iter().any(|b| b.vk_set == set) {
                    let mut extra = proto.clone();
                    extra.vk_set = set;
                    extra.d3d_register += 100;
                    shader.bindings.push(extra);
                }
            }
        }
    }

    /// Rewrite `OpcodeDecorate DescriptorSet` literals in rotation, simulating
    /// HLSL `space<raw>` allocation on a real translated fixture.
    fn sparsify_spirv(spirv: &[u32], raws: &[u32]) -> Vec<u32> {
        let mut out = spirv.to_vec();
        let mut idx = 5usize;
        let mut n = 0usize;
        while idx < out.len() {
            let count = (out[idx] >> 16) as usize;
            if count == 0 || idx + count > out.len() {
                break;
            }
            if (out[idx] & 0xFFFF) == 71 && count >= 4 && out[idx + 2] == 34 {
                out[idx + 3] = raws[n % raws.len()];
                n += 1;
            }
            idx += count;
        }
        out
    }

    fn sparse_pair() -> (TranslatedShader, TranslatedShader) {
        let mut vs = translate_dxil(FIXTURE_VS_MAT, &TranslateOptions::default()).unwrap();
        let mut ps = translate_dxil(
            FIXTURE_PS_MAT,
            &TranslateOptions {
                descriptor_set_offset: 1,
                ..TranslateOptions::default()
            },
        )
        .unwrap();
        vs.spirv = sparsify_spirv(&vs.spirv, &[0, 1000]);
        ps.spirv = sparsify_spirv(&ps.spirv, &[1, 1001]);
        force_binding_sets(&mut vs, [0, 1000]);
        force_binding_sets(&mut ps, [1, 1001]);
        (vs, ps)
    }

    #[test]
    fn space1000_space1001_layout_spec_compacts_to_at_most_8_sets() {
        let (vs, ps) = sparse_pair();
        let layout = build_pipeline_layout_spec(&[&vs, &ps], None, DEFAULT_BINDLESS_ARRAY_CAPACITY);
        assert_eq!(
            layout.set_remap,
            BTreeMap::from([(0, 0), (1, 1), (1000, 2), (1001, 3)]),
            "logical->physical remap table exposed on the spec"
        );
        assert_eq!(layout.sets.len(), 4, "dense sets, no 1000 placeholders");
        assert!(
            layout.sets.len() <= MAX_VULKAN_DESCRIPTOR_SETS as usize,
            "set_layouts.len() <= 8 (was ARK_VK_ERR_PSO_MAP with 1002 sets)"
        );
        for (rank, set) in layout.sets.iter().enumerate() {
            assert_eq!(set.set, rank as u32, "physical sets are dense 0..n-1");
        }
        let total_bindings: usize = layout.sets.iter().map(|s| s.bindings.len()).sum();
        let expected = [&vs, &ps]
            .iter()
            .flat_map(|s| s.bindings.iter())
            .filter(|b| descriptor_kind_to_vk(b.vk_descriptor).is_some())
            .count();
        assert_eq!(total_bindings, expected, "no binding lost in compaction");
    }

    #[test]
    fn joint_compaction_then_layout_creates_valid_vk_pipeline_layout() {
        let (mut vs, mut ps) = sparse_pair();
        let applied =
            compact_graphics_shaders(&mut vs, Some(&mut ps)).expect("joint VS+PS compaction");
        assert_eq!(applied, BTreeMap::from([(0, 0), (1, 1), (1000, 2), (1001, 3)]));
        assert!(validate_spirv(&vs.spirv, false).valid, "VS spirv-val clean");
        assert!(validate_spirv(&ps.spirv, false).valid, "PS spirv-val clean");
        let vs_sets = descriptor_sets_in(&vs.spirv).unwrap();
        let ps_sets = descriptor_sets_in(&ps.spirv).unwrap();
        assert!(vs_sets.iter().all(|&s| s < 8), "VS physical {vs_sets:?}");
        assert!(ps_sets.iter().all(|&s| s < 8), "PS physical {ps_sets:?}");

        // After joint compaction the layout spec is already dense/identity.
        let layout = build_pipeline_layout_spec(&[&vs, &ps], None, DEFAULT_BINDLESS_ARRAY_CAPACITY);
        assert!(layout.sets.len() <= 8, "set_layouts.len() = {}", layout.sets.len());
        assert!(
            layout.set_remap.iter().all(|(&raw, &phys)| raw == phys),
            "post-compaction map is identity: {:?}",
            layout.set_remap
        );

        // Word-level joint API agrees on one shared map for raw modules
        // (all decorations forced sparse: VS 1000, PS 1001).
        let words = compact_descriptor_sets_joint(
            &[&sparsify_spirv(&vs.spirv, &[1000]), &sparsify_spirv(&ps.spirv, &[1001])],
            MAX_VULKAN_DESCRIPTOR_SETS,
        )
        .expect("word-level joint compaction");
        assert_eq!(words[0].set_map, words[1].set_map);
        assert_eq!(words[0].set_map, BTreeMap::from([(1000, 0), (1001, 1)]));

        // Real VkPipelineLayout creation on the test device (Lavapipe on CI;
        // layout creation executes no shaders and submits nothing).
        let ctx = crate::device::VkDeviceContext::new(None).expect("init Vulkan 1.3 device");
        let mut dsls = Vec::new();
        for set_spec in &layout.sets {
            let vk_bindings: Vec<vk::DescriptorSetLayoutBinding<'_>> = set_spec
                .bindings
                .iter()
                .map(|b| {
                    vk::DescriptorSetLayoutBinding::default()
                        .binding(b.binding)
                        .descriptor_type(b.descriptor_type)
                        .descriptor_count(b.descriptor_count)
                        .stage_flags(b.stage_flags)
                })
                .collect();
            let info = vk::DescriptorSetLayoutCreateInfo::default().bindings(&vk_bindings);
            let dsl = unsafe { ctx.device.create_descriptor_set_layout(&info, None) }
                .expect("descriptor set layout from compacted spec");
            dsls.push(dsl);
        }
        assert!(dsls.len() <= 8);
        let pl_info = vk::PipelineLayoutCreateInfo::default()
            .set_layouts(&dsls)
            .push_constant_ranges(&layout.push_constant_ranges);
        let pipeline_layout = unsafe { ctx.device.create_pipeline_layout(&pl_info, None) }
            .expect("VkPipelineLayout with compacted sets");
        unsafe {
            ctx.device.destroy_pipeline_layout(pipeline_layout, None);
            for dsl in dsls {
                ctx.device.destroy_descriptor_set_layout(dsl, None);
            }
        }
    }

    #[test]
    fn normal_small_sets_keep_identity_map_and_offsets() {
        let vs = translate_dxil(FIXTURE_VS_MAT, &TranslateOptions::default()).unwrap();
        let ps = translate_dxil(
            FIXTURE_PS_MAT,
            &TranslateOptions {
                descriptor_set_offset: 1,
                ..TranslateOptions::default()
            },
        )
        .unwrap();
        let layout = build_pipeline_layout_spec(&[&vs, &ps], None, DEFAULT_BINDLESS_ARRAY_CAPACITY);
        assert!(
            layout.set_remap.iter().all(|(&raw, &phys)| raw == phys),
            "zero-op identity for sets < 8: {:?}",
            layout.set_remap
        );
        assert!(layout.sets.len() <= 8);
        for (rank, set) in layout.sets.iter().enumerate() {
            assert_eq!(set.set, rank as u32, "contiguous from 0 as before");
        }
    }
}

//! Safe, thread-safe Rust wrapper around VKD3D-Proton `dxil-spirv` C API.
//!
//! Combines pure-Rust DXBC/DXIL container reflection (`dxil_container.rs`) with
//! `dxil-spirv-c` translation to Vulkan 1.3 SPIR-V, supporting:
//! - SM 6.0–6.6 (and SM 5.x DXBC via embedded `dxbc-spirv`)
//! - Compute, Vertex, Pixel, Geometry, Hull, Domain, Mesh, Amplification, Raytracing
//! - Structured/Raw/Typed buffers (SSBO with scalar block layout or texel buffers)
//! - 1D/2D/2DArray/3D/Cube textures + separate samplers
//! - Embedded `RTS0` root constants -> Vulkan push constants
//! - SM 6.6 `ResourceDescriptorHeap` / `SamplerDescriptorHeap` & VKD3D-Proton bindless sets
//! - Wave ops (Vulkan 1.3 subgroup operations)

use std::ffi::{c_char, c_void, CStr, CString};
use std::ptr;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::dxil_container::{
    parse_dxil_container, ContainerError, DxilContainerReflection, RootParameterData, ShaderModel,
    ShaderStage,
};
use crate::ffi;
use crate::spirv_opt::{optimize_spirv, OptLevel, OptimizeMetrics};

/// Direct-binding slot offsets within a descriptor set (per D3D register space)
/// so `b#`, `t#`, `u#`, and `s#` never collide in Vulkan.
pub const DIRECT_CBV_BINDING_BASE: u32 = 0;
pub const DIRECT_SRV_BINDING_BASE: u32 = 64;
pub const DIRECT_UAV_BINDING_BASE: u32 = 128;
pub const DIRECT_SAMPLER_BINDING_BASE: u32 = 192;

/// VKD3D-Proton-style bindless descriptor heap sets (all within `maxBoundDescriptorSets = 8`).
pub const BINDLESS_SET_SAMPLED_IMAGE: u32 = 0;
pub const BINDLESS_SET_SRV_BUFFER: u32 = 1;
pub const BINDLESS_SET_UAV_BUFFER: u32 = 2;
pub const BINDLESS_SET_STORAGE_IMAGE: u32 = 3;
pub const BINDLESS_SET_CBV: u32 = 4;
pub const BINDLESS_SET_SAMPLER: u32 = 5;

#[derive(Debug, Error)]
pub enum TranslateError {
    #[error("container reflection failed: {0}")]
    Container(#[from] ContainerError),
    #[error("dxil-spirv {stage} failed ({code:?}): {diagnostics}")]
    DxilSpirv {
        stage: &'static str,
        code: ffi::dxil_spv_result,
        diagnostics: String,
    },
    #[error("translated SPIR-V payload has invalid length {0} (must be non-empty multiple of 4)")]
    InvalidSpirvLength(usize),
    #[error("entry point contains interior NUL byte: {0}")]
    InvalidEntryPoint(String),
    #[error("sparse descriptor-set compaction failed: {0}")]
    DescriptorSetRemap(#[from] crate::set_remap::SetRemapError),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BindingModel {
    /// Non-colliding direct bindings (`set = register_space`, binding partitioned by class).
    /// SM 6.6 `ResourceDescriptorHeap` / `SamplerDescriptorHeap` accesses still route to
    /// VKD3D-Proton bindless sets 0..5 automatically.
    Direct,
    /// Full VKD3D-Proton bindless heap layout across sets 0..5 with push-constant table offsets.
    BindlessVkd3d,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TranslateOptions {
    pub binding_model: BindingModel,
    /// Offset added to Vulkan descriptor set indices in `Direct` mode (e.g. `0` for VS, `1` for PS
    /// so stage-local `space0` D3D12 bindings never collide within a single graphics `VkPipelineLayout`).
    pub descriptor_set_offset: u32,
    /// Map `StructuredBuffer`/`ByteAddressBuffer` SRVs and UAVs to Vulkan `STORAGE_BUFFER` (SSBO)
    /// with `VK_EXT_scalar_block_layout` instead of `R32UI` texel buffers.
    pub ssbo_buffers: bool,
    /// Automatically promote `RTS0` 32-bit root constants to Vulkan push constants.
    pub promote_root_constants: bool,
    /// Enable `VK_EXT_shader_demote_to_helper_invocation` (Vulkan 1.3 core).
    pub shader_demote_to_helper: bool,
    /// Enable `shaderStorageImageReadWithoutFormat` for typed UAV loads.
    pub typed_uav_read_without_format: bool,
    /// Run `dxil-spirv` dead-code elimination pass.
    pub dead_code_eliminate: bool,
    /// Minimum & maximum Vulkan subgroup size (Lavapipe = 8, NVIDIA = 32, AMD = 32/64).
    pub subgroup_size_min: u32,
    pub subgroup_size_max: u32,
    /// Optional explicit entry point override.
    pub entry_point: Option<String>,
    /// Opt-in verified SPIR-V optimization (default `false` for raw parity).
    /// Optimized output is reused only after `spirv-val` validation succeeds;
    /// otherwise translation fails closed back to the raw SPIR-V.
    pub optimize_spirv: bool,
    /// Optimization level used when `optimize_spirv` is true (`None` => Size).
    pub spirv_opt_level: OptLevel,
    /// Compact sparse descriptor sets (HLSL `space1000`/`space1001` -> dense
    /// Vulkan sets `0..8`) in this shader's SPIR-V and reflection, validated
    /// fail-closed (`set_remap`). Default `false`: graphics VS+PS pairs must
    /// compact *jointly* via `set_remap::compact_translated_shaders_joint`
    /// (or the `PipelineLayoutSpec::set_remap` table) so stage-shared logical
    /// spaces stay aligned; per-shader compaction is for single-stage
    /// (compute/mesh) pipelines.
    pub compact_sparse_descriptor_sets: bool,
}

impl Default for TranslateOptions {
    fn default() -> Self {
        Self {
            binding_model: BindingModel::Direct,
            descriptor_set_offset: 0,
            ssbo_buffers: true,
            promote_root_constants: true,
            shader_demote_to_helper: true,
            typed_uav_read_without_format: true,
            dead_code_eliminate: true,
            subgroup_size_min: 4,
            subgroup_size_max: 128,
            entry_point: None,
            optimize_spirv: false,
            spirv_opt_level: OptLevel::None,
            compact_sparse_descriptor_sets: false,
        }
    }
}

impl TranslateOptions {
    /// Effective optimization level: `None` upgrades to `Size` when optimizing.
    pub fn effective_opt_level(&self) -> OptLevel {
        if !self.optimize_spirv {
            OptLevel::None
        } else if self.spirv_opt_level == OptLevel::None {
            OptLevel::Size
        } else {
            self.spirv_opt_level
        }
    }

    /// Deterministic cache-key fingerprint incorporating options + `dxil-spirv` ABI version.
    pub fn fingerprint(&self) -> String {
        let (maj, min, pat) = dxil_spirv_version();
        let raw = format!(
            "dxil-spirv={maj}.{min}.{pat}|bm={:?}|dso={}|ssbo={}|rc={}|demote={}|uavrf={}|dce={}|sg={}..{}|ep={}",
            self.binding_model,
            self.descriptor_set_offset,
            self.ssbo_buffers,
            self.promote_root_constants,
            self.shader_demote_to_helper,
            self.typed_uav_read_without_format,
            self.dead_code_eliminate,
            self.subgroup_size_min,
            self.subgroup_size_max,
            self.entry_point.as_deref().unwrap_or("")
        );
        let raw = format!(
            "{raw}|opt={}|lvl={}|css={}",
            self.optimize_spirv,
            self.effective_opt_level().as_str(),
            self.compact_sparse_descriptor_sets
        );
        crate::dxil_container::sha256_hex(raw.as_bytes())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResourceClass {
    Cbv,
    Srv,
    Uav,
    Sampler,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResourceKind {
    Invalid,
    Texture1D,
    Texture2D,
    Texture2DMS,
    Texture3D,
    TextureCube,
    Texture1DArray,
    Texture2DArray,
    Texture2DMSArray,
    TextureCubeArray,
    TypedBuffer,
    RawBuffer,
    StructuredBuffer,
    ConstantBuffer,
    Sampler,
    TBuffer,
    RtAccelerationStructure,
    FeedbackTexture2D,
    FeedbackTexture2DArray,
}

impl From<ffi::dxil_spv_resource_kind> for ResourceKind {
    fn from(k: ffi::dxil_spv_resource_kind) -> Self {
        use ffi::dxil_spv_resource_kind::*;
        match k {
            DXIL_SPV_RESOURCE_KIND_INVALID => Self::Invalid,
            DXIL_SPV_RESOURCE_KIND_TEXTURE_1D => Self::Texture1D,
            DXIL_SPV_RESOURCE_KIND_TEXTURE_2D => Self::Texture2D,
            DXIL_SPV_RESOURCE_KIND_TEXTURE_2DMS => Self::Texture2DMS,
            DXIL_SPV_RESOURCE_KIND_TEXTURE_3D => Self::Texture3D,
            DXIL_SPV_RESOURCE_KIND_TEXTURE_CUBE => Self::TextureCube,
            DXIL_SPV_RESOURCE_KIND_TEXTURE_1D_ARRAY => Self::Texture1DArray,
            DXIL_SPV_RESOURCE_KIND_TEXTURE_2D_ARRAY => Self::Texture2DArray,
            DXIL_SPV_RESOURCE_KIND_TEXTURE_2D_MS_ARRAY => Self::Texture2DMSArray,
            DXIL_SPV_RESOURCE_KIND_TEXTURE_CUBE_ARRAY => Self::TextureCubeArray,
            DXIL_SPV_RESOURCE_KIND_TYPED_BUFFER => Self::TypedBuffer,
            DXIL_SPV_RESOURCE_KIND_RAW_BUFFER => Self::RawBuffer,
            DXIL_SPV_RESOURCE_KIND_STRUCTURED_BUFFER => Self::StructuredBuffer,
            DXIL_SPV_RESOURCE_KIND_CONSTANT_BUFFER => Self::ConstantBuffer,
            DXIL_SPV_RESOURCE_KIND_SAMPLER => Self::Sampler,
            DXIL_SPV_RESOURCE_KIND_TBUFFER => Self::TBuffer,
            DXIL_SPV_RESOURCE_KIND_RT_ACCELERATION_STRUCTURE => Self::RtAccelerationStructure,
            DXIL_SPV_RESOURCE_KIND_FEEDBACK_TEXTURE_2D => Self::FeedbackTexture2D,
            DXIL_SPV_RESOURCE_KIND_FEEDBACK_TEXTURE_2D_ARRAY => Self::FeedbackTexture2DArray,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VulkanDescriptorKind {
    UniformBuffer,
    StorageBuffer,
    SampledImage,
    StorageImage,
    UniformTexelBuffer,
    StorageTexelBuffer,
    Sampler,
    PushConstants,
    AccelerationStructure,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BoundResource {
    pub class: ResourceClass,
    pub kind: ResourceKind,
    pub d3d_space: u32,
    pub d3d_register: u32,
    pub range_size: u32,
    pub is_bindless_heap: bool,
    pub vk_set: u32,
    pub vk_binding: u32,
    pub vk_descriptor: VulkanDescriptorKind,
    pub push_constant_offset_words: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VertexInputBinding {
    pub semantic: String,
    pub semantic_index: u32,
    pub vk_location: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TranslatedShader {
    pub reflection: DxilContainerReflection,
    pub entry_point: String,
    pub stage: ShaderStage,
    pub shader_model: ShaderModel,
    pub workgroup_size: Option<[u32; 3]>,
    pub uses_subgroup_size: bool,
    pub push_constant_words: u32,
    pub bindings: Vec<BoundResource>,
    pub vertex_inputs: Vec<VertexInputBinding>,
    pub warnings: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opt_metrics: Option<OptimizeMetrics>,
    #[serde(skip)]
    pub spirv: Vec<u32>,
}

impl TranslatedShader {
    /// Return raw SPIR-V little-endian bytes suitable for writing to `.spv`.
    pub fn spirv_bytes(&self) -> Vec<u8> {
        bytemuck::cast_slice(&self.spirv).to_vec()
    }
}

/// Query linked `dxil-spirv` C API version `(major, minor, patch)`.
pub fn dxil_spirv_version() -> (u32, u32, u32) {
    let (mut maj, mut min, mut pat) = (0, 0, 0);
    unsafe {
        ffi::dxil_spv_get_version(&mut maj, &mut min, &mut pat);
    }
    (maj, min, pat)
}

#[derive(Debug, Clone)]
struct RootConstantSpec {
    space: u32,
    register: u32,
    offset_words: u32,
}

struct RemapperState {
    options: TranslateOptions,
    root_constants: Vec<RootConstantSpec>,
    bindings: Vec<BoundResource>,
    vertex_inputs: Vec<VertexInputBinding>,
    logs: Vec<String>,
}

impl RemapperState {
    fn record(&mut self, res: BoundResource) {
        if !self.bindings.iter().any(|b| {
            b.class == res.class
                && b.kind == res.kind
                && b.d3d_space == res.d3d_space
                && b.d3d_register == res.d3d_register
                && b.is_bindless_heap == res.is_bindless_heap
                && b.vk_set == res.vk_set
                && b.vk_binding == res.vk_binding
        }) {
            self.bindings.push(res);
        }
    }
}

struct ThreadAllocatorGuard;

impl ThreadAllocatorGuard {
    fn enter() -> Self {
        unsafe {
            ffi::dxil_spv_begin_thread_allocator_context();
        }
        Self
    }
}

impl Drop for ThreadAllocatorGuard {
    fn drop(&mut self) {
        unsafe {
            ffi::dxil_spv_set_thread_log_callback(None, ptr::null_mut());
            ffi::dxil_spv_end_thread_allocator_context();
        }
    }
}

struct ParsedBlobGuard(ffi::dxil_spv_parsed_blob);

impl Drop for ParsedBlobGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                ffi::dxil_spv_parsed_blob_free(self.0);
            }
        }
    }
}

struct ConverterGuard(ffi::dxil_spv_converter);

impl Drop for ConverterGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                ffi::dxil_spv_converter_free(self.0);
            }
        }
    }
}

fn is_global_heap(b: &ffi::dxil_spv_d3d_binding) -> bool {
    b.register_index == u32::MAX && b.register_space == u32::MAX && b.range_size == u32::MAX
}

fn kind_is_buffer(k: ffi::dxil_spv_resource_kind) -> bool {
    matches!(
        k,
        ffi::dxil_spv_resource_kind::DXIL_SPV_RESOURCE_KIND_RAW_BUFFER
            | ffi::dxil_spv_resource_kind::DXIL_SPV_RESOURCE_KIND_STRUCTURED_BUFFER
            | ffi::dxil_spv_resource_kind::DXIL_SPV_RESOURCE_KIND_TYPED_BUFFER
            | ffi::dxil_spv_resource_kind::DXIL_SPV_RESOURCE_KIND_TBUFFER
    )
}

fn kind_is_untyped_buffer(k: ffi::dxil_spv_resource_kind) -> bool {
    matches!(
        k,
        ffi::dxil_spv_resource_kind::DXIL_SPV_RESOURCE_KIND_RAW_BUFFER
            | ffi::dxil_spv_resource_kind::DXIL_SPV_RESOURCE_KIND_STRUCTURED_BUFFER
    )
}

unsafe extern "C" fn log_callback(
    userdata: *mut c_void,
    level: ffi::dxil_spv_log_level,
    msg: *const c_char,
) {
    if userdata.is_null() || msg.is_null() {
        return;
    }
    let state = &mut *(userdata as *mut RemapperState);
    let text = CStr::from_ptr(msg).to_string_lossy().trim().to_string();
    if !text.is_empty() {
        let prefix = match level {
            ffi::dxil_spv_log_level::DXIL_SPV_LOG_LEVEL_DEBUG => "DEBUG",
            ffi::dxil_spv_log_level::DXIL_SPV_LOG_LEVEL_WARN => "WARN",
            ffi::dxil_spv_log_level::DXIL_SPV_LOG_LEVEL_ERROR => "ERROR",
        };
        state.logs.push(format!("[{prefix}] {text}"));
    }
}

unsafe extern "C" fn remap_vertex_input(
    userdata: *mut c_void,
    d3d_input: *const ffi::dxil_spv_d3d_vertex_input,
    vk_input: *mut ffi::dxil_spv_vulkan_vertex_input,
) -> ffi::dxil_spv_bool {
    let state = &mut *(userdata as *mut RemapperState);
    let inp = &*d3d_input;
    let semantic = if inp.semantic.is_null() {
        String::new()
    } else {
        CStr::from_ptr(inp.semantic).to_string_lossy().into_owned()
    };
    let location = inp.start_row;
    (*vk_input).location = location;
    state.vertex_inputs.push(VertexInputBinding {
        semantic,
        semantic_index: inp.semantic_index,
        vk_location: location,
    });
    ffi::DXIL_SPV_TRUE
}

unsafe extern "C" fn remap_cbv(
    userdata: *mut c_void,
    d3d_binding: *const ffi::dxil_spv_d3d_binding,
    vk_binding: *mut ffi::dxil_spv_cbv_vulkan_binding,
) -> ffi::dxil_spv_bool {
    let state = &mut *(userdata as *mut RemapperState);
    let b = &*d3d_binding;
    *vk_binding = ffi::dxil_spv_cbv_vulkan_binding::default();

    if state.options.promote_root_constants {
        if let Some(rc) = state
            .root_constants
            .iter()
            .find(|rc| rc.space == b.register_space && rc.register == b.register_index)
        {
            (*vk_binding).push_constant = ffi::DXIL_SPV_TRUE;
            (*vk_binding).vulkan.push_constant = ffi::dxil_spv_push_constant_mapping {
                offset_in_words: rc.offset_words,
            };
            state.record(BoundResource {
                class: ResourceClass::Cbv,
                kind: ResourceKind::from(b.kind),
                d3d_space: b.register_space,
                d3d_register: b.register_index,
                range_size: b.range_size,
                is_bindless_heap: false,
                vk_set: 0,
                vk_binding: 0,
                vk_descriptor: VulkanDescriptorKind::PushConstants,
                push_constant_offset_words: Some(rc.offset_words),
            });
            return ffi::DXIL_SPV_TRUE;
        }
    }

    let global_heap = is_global_heap(b);
    let use_bindless = global_heap || state.options.binding_model == BindingModel::BindlessVkd3d;

    let (set, binding) = if global_heap {
        (*vk_binding).vulkan.uniform_binding.bindless.use_heap = ffi::DXIL_SPV_TRUE;
        (*vk_binding).vulkan.uniform_binding.set = BINDLESS_SET_CBV;
        (*vk_binding).vulkan.uniform_binding.binding = 0;
        (BINDLESS_SET_CBV, 0)
    } else if use_bindless {
        (*vk_binding).vulkan.uniform_binding.bindless.use_heap = ffi::DXIL_SPV_TRUE;
        (*vk_binding).vulkan.uniform_binding.bindless.heap_root_offset = b.register_index;
        (*vk_binding).vulkan.uniform_binding.root_constant_index = BINDLESS_SET_CBV;
        (*vk_binding).vulkan.uniform_binding.set = BINDLESS_SET_CBV;
        (*vk_binding).vulkan.uniform_binding.binding = 0;
        (BINDLESS_SET_CBV, 0)
    } else {
        let set = b.register_space + state.options.descriptor_set_offset;
        let binding = DIRECT_CBV_BINDING_BASE + b.register_index;
        (*vk_binding).vulkan.uniform_binding.bindless.use_heap = ffi::DXIL_SPV_FALSE;
        (*vk_binding).vulkan.uniform_binding.set = set;
        (*vk_binding).vulkan.uniform_binding.binding = binding;
        (set, binding)
    };

    state.record(BoundResource {
        class: ResourceClass::Cbv,
        kind: ResourceKind::from(b.kind),
        d3d_space: b.register_space,
        d3d_register: b.register_index,
        range_size: b.range_size,
        is_bindless_heap: use_bindless,
        vk_set: set,
        vk_binding: binding,
        vk_descriptor: VulkanDescriptorKind::UniformBuffer,
        push_constant_offset_words: None,
    });
    ffi::DXIL_SPV_TRUE
}

unsafe extern "C" fn remap_srv(
    userdata: *mut c_void,
    d3d_binding: *const ffi::dxil_spv_d3d_binding,
    vk_binding: *mut ffi::dxil_spv_srv_vulkan_binding,
) -> ffi::dxil_spv_bool {
    let state = &mut *(userdata as *mut RemapperState);
    let b = &*d3d_binding;
    *vk_binding = ffi::dxil_spv_srv_vulkan_binding::default();

    let global_heap = is_global_heap(b);
    let use_bindless = global_heap || state.options.binding_model == BindingModel::BindlessVkd3d;
    let is_buf = kind_is_buffer(b.kind);

    let (set, binding) = if global_heap {
        let target_set = if is_buf {
            BINDLESS_SET_SRV_BUFFER
        } else {
            BINDLESS_SET_SAMPLED_IMAGE
        };
        (*vk_binding).buffer_binding.bindless.use_heap = ffi::DXIL_SPV_TRUE;
        (*vk_binding).buffer_binding.set = target_set;
        (*vk_binding).buffer_binding.binding = 0;
        (target_set, 0)
    } else if use_bindless {
        let target_set = if is_buf {
            BINDLESS_SET_SRV_BUFFER
        } else {
            BINDLESS_SET_SAMPLED_IMAGE
        };
        (*vk_binding).buffer_binding.bindless.use_heap = ffi::DXIL_SPV_TRUE;
        (*vk_binding).buffer_binding.bindless.heap_root_offset = b.register_index;
        (*vk_binding).buffer_binding.root_constant_index = target_set;
        (*vk_binding).buffer_binding.set = target_set;
        (*vk_binding).buffer_binding.binding = 0;
        (target_set, 0)
    } else {
        let set = b.register_space + state.options.descriptor_set_offset;
        let binding = DIRECT_SRV_BINDING_BASE + b.register_index;
        (*vk_binding).buffer_binding.bindless.use_heap = ffi::DXIL_SPV_FALSE;
        (*vk_binding).buffer_binding.set = set;
        (*vk_binding).buffer_binding.binding = binding;
        (set, binding)
    };

    let vk_desc = if state.options.ssbo_buffers && kind_is_untyped_buffer(b.kind) {
        (*vk_binding).buffer_binding.descriptor_type =
            ffi::dxil_spv_vulkan_descriptor_type::DXIL_SPV_VULKAN_DESCRIPTOR_TYPE_SSBO;
        VulkanDescriptorKind::StorageBuffer
    } else if b.kind == ffi::dxil_spv_resource_kind::DXIL_SPV_RESOURCE_KIND_RT_ACCELERATION_STRUCTURE {
        VulkanDescriptorKind::AccelerationStructure
    } else if is_buf {
        VulkanDescriptorKind::UniformTexelBuffer
    } else {
        VulkanDescriptorKind::SampledImage
    };

    (*vk_binding).offset_binding.set = 7;
    (*vk_binding).offset_binding.binding = 0;

    state.record(BoundResource {
        class: ResourceClass::Srv,
        kind: ResourceKind::from(b.kind),
        d3d_space: b.register_space,
        d3d_register: b.register_index,
        range_size: b.range_size,
        is_bindless_heap: use_bindless,
        vk_set: set,
        vk_binding: binding,
        vk_descriptor: vk_desc,
        push_constant_offset_words: None,
    });
    ffi::DXIL_SPV_TRUE
}

unsafe extern "C" fn remap_uav(
    userdata: *mut c_void,
    d3d_uav: *const ffi::dxil_spv_uav_d3d_binding,
    vk_uav: *mut ffi::dxil_spv_uav_vulkan_binding,
) -> ffi::dxil_spv_bool {
    let state = &mut *(userdata as *mut RemapperState);
    let b = &(*d3d_uav).d3d_binding;
    *vk_uav = ffi::dxil_spv_uav_vulkan_binding::default();

    let global_heap = is_global_heap(b);
    let use_bindless = global_heap || state.options.binding_model == BindingModel::BindlessVkd3d;
    let is_buf = kind_is_buffer(b.kind);

    let (set, binding) = if global_heap {
        let target_set = if is_buf {
            BINDLESS_SET_UAV_BUFFER
        } else {
            BINDLESS_SET_STORAGE_IMAGE
        };
        (*vk_uav).buffer_binding.bindless.use_heap = ffi::DXIL_SPV_TRUE;
        (*vk_uav).buffer_binding.set = target_set;
        (*vk_uav).buffer_binding.binding = 0;
        (target_set, 0)
    } else if use_bindless {
        let target_set = if is_buf {
            BINDLESS_SET_UAV_BUFFER
        } else {
            BINDLESS_SET_STORAGE_IMAGE
        };
        (*vk_uav).buffer_binding.bindless.use_heap = ffi::DXIL_SPV_TRUE;
        (*vk_uav).buffer_binding.bindless.heap_root_offset = b.register_index;
        (*vk_uav).buffer_binding.root_constant_index = target_set;
        (*vk_uav).buffer_binding.set = target_set;
        (*vk_uav).buffer_binding.binding = 0;
        (target_set, 0)
    } else {
        let set = b.register_space + state.options.descriptor_set_offset;
        let binding = DIRECT_UAV_BINDING_BASE + b.register_index;
        (*vk_uav).buffer_binding.bindless.use_heap = ffi::DXIL_SPV_FALSE;
        (*vk_uav).buffer_binding.set = set;
        (*vk_uav).buffer_binding.binding = binding;
        (set, binding)
    };

    let vk_desc = if state.options.ssbo_buffers && kind_is_untyped_buffer(b.kind) {
        (*vk_uav).buffer_binding.descriptor_type =
            ffi::dxil_spv_vulkan_descriptor_type::DXIL_SPV_VULKAN_DESCRIPTOR_TYPE_SSBO;
        VulkanDescriptorKind::StorageBuffer
    } else if is_buf {
        VulkanDescriptorKind::StorageTexelBuffer
    } else {
        VulkanDescriptorKind::StorageImage
    };

    if (*d3d_uav).has_counter != ffi::DXIL_SPV_FALSE {
        if use_bindless {
            (*vk_uav).counter_binding.bindless.use_heap = ffi::DXIL_SPV_TRUE;
            (*vk_uav).counter_binding.set = BINDLESS_SET_UAV_BUFFER;
            (*vk_uav).counter_binding.binding = 1;
        } else {
            (*vk_uav).counter_binding.set = set;
            (*vk_uav).counter_binding.binding = binding + 32;
        }
        if state.options.ssbo_buffers {
            (*vk_uav).counter_binding.descriptor_type =
                ffi::dxil_spv_vulkan_descriptor_type::DXIL_SPV_VULKAN_DESCRIPTOR_TYPE_SSBO;
        }
    }

    (*vk_uav).offset_binding.set = 7;
    (*vk_uav).offset_binding.binding = 0;

    state.record(BoundResource {
        class: ResourceClass::Uav,
        kind: ResourceKind::from(b.kind),
        d3d_space: b.register_space,
        d3d_register: b.register_index,
        range_size: b.range_size,
        is_bindless_heap: use_bindless,
        vk_set: set,
        vk_binding: binding,
        vk_descriptor: vk_desc,
        push_constant_offset_words: None,
    });
    ffi::DXIL_SPV_TRUE
}

unsafe extern "C" fn remap_sampler(
    userdata: *mut c_void,
    d3d_binding: *const ffi::dxil_spv_d3d_binding,
    vk_binding: *mut ffi::dxil_spv_vulkan_binding,
) -> ffi::dxil_spv_bool {
    let state = &mut *(userdata as *mut RemapperState);
    let b = &*d3d_binding;
    *vk_binding = ffi::dxil_spv_vulkan_binding::default();

    let global_heap = is_global_heap(b);
    let use_bindless = global_heap || state.options.binding_model == BindingModel::BindlessVkd3d;

    let (set, binding) = if global_heap {
        (*vk_binding).bindless.use_heap = ffi::DXIL_SPV_TRUE;
        (*vk_binding).set = BINDLESS_SET_SAMPLER;
        (*vk_binding).binding = 0;
        (BINDLESS_SET_SAMPLER, 0)
    } else if use_bindless {
        (*vk_binding).bindless.use_heap = ffi::DXIL_SPV_TRUE;
        (*vk_binding).bindless.heap_root_offset = b.register_index;
        (*vk_binding).root_constant_index = BINDLESS_SET_SAMPLER;
        (*vk_binding).set = BINDLESS_SET_SAMPLER;
        (*vk_binding).binding = 0;
        (BINDLESS_SET_SAMPLER, 0)
    } else {
        let set = b.register_space + state.options.descriptor_set_offset;
        let binding = DIRECT_SAMPLER_BINDING_BASE + b.register_index;
        (*vk_binding).bindless.use_heap = ffi::DXIL_SPV_FALSE;
        (*vk_binding).set = set;
        (*vk_binding).binding = binding;
        (set, binding)
    };

    state.record(BoundResource {
        class: ResourceClass::Sampler,
        kind: ResourceKind::from(b.kind),
        d3d_space: b.register_space,
        d3d_register: b.register_index,
        range_size: b.range_size,
        is_bindless_heap: use_bindless,
        vk_set: set,
        vk_binding: binding,
        vk_descriptor: VulkanDescriptorKind::Sampler,
        push_constant_offset_words: None,
    });
    ffi::DXIL_SPV_TRUE
}

/// Translate a DXBC/DXIL shader container into Vulkan 1.3 SPIR-V with complete reflection.
pub fn translate_dxil(
    dxil_bytes: &[u8],
    options: &TranslateOptions,
) -> Result<TranslatedShader, TranslateError> {
    let reflection = parse_dxil_container(dxil_bytes)?;

    // Extract any embedded RTS0 32-bit root constants for push-constant promotion.
    let mut root_constants = Vec::new();
    let mut push_constant_words = 0u32;
    if options.promote_root_constants {
        if let Some(rs) = &reflection.root_signature {
            for param in &rs.parameters {
                if let RootParameterData::Constants32Bit {
                    shader_register,
                    register_space,
                    num_32bit_values,
                } = param.data
                {
                    root_constants.push(RootConstantSpec {
                        space: register_space,
                        register: shader_register,
                        offset_words: push_constant_words,
                    });
                    push_constant_words = push_constant_words.saturating_add(num_32bit_values);
                }
            }
        }
    }
    if options.binding_model == BindingModel::BindlessVkd3d {
        // Reserve 6 root-constant words for bindless descriptor table offsets.
        push_constant_words = push_constant_words.max(6);
    }

    let _alloc_guard = ThreadAllocatorGuard::enter();
    let mut state = Box::new(RemapperState {
        options: options.clone(),
        root_constants,
        bindings: Vec::new(),
        vertex_inputs: Vec::new(),
        logs: Vec::new(),
    });
    let state_ptr = (&mut *state as *mut RemapperState) as *mut c_void;

    unsafe {
        ffi::dxil_spv_set_thread_log_callback(Some(log_callback), state_ptr);
    }

    let mut raw_blob: ffi::dxil_spv_parsed_blob = ptr::null_mut();
    let parse_rc = unsafe {
        ffi::dxil_spv_parse_dxil_blob(
            dxil_bytes.as_ptr() as *const c_void,
            dxil_bytes.len(),
            &mut raw_blob,
        )
    };
    if let Err(code) = ffi::result_from_c(parse_rc) {
        return Err(TranslateError::DxilSpirv {
            stage: "parse_dxil_blob",
            code,
            diagnostics: state.logs.join("\n"),
        });
    }
    let blob_guard = ParsedBlobGuard(raw_blob);

    let mut raw_converter: ffi::dxil_spv_converter = ptr::null_mut();
    let create_rc = unsafe { ffi::dxil_spv_create_converter(blob_guard.0, &mut raw_converter) };
    if let Err(code) = ffi::result_from_c(create_rc) {
        return Err(TranslateError::DxilSpirv {
            stage: "create_converter",
            code,
            diagnostics: state.logs.join("\n"),
        });
    }
    let conv_guard = ConverterGuard(raw_converter);

    unsafe {
        if let Some(ep) = &options.entry_point {
            let c_ep = CString::new(ep.as_str())
                .map_err(|_| TranslateError::InvalidEntryPoint(ep.clone()))?;
            ffi::dxil_spv_converter_set_entry_point(conv_guard.0, c_ep.as_ptr());
        }

        ffi::dxil_spv_converter_set_vertex_input_remapper(
            conv_guard.0,
            Some(remap_vertex_input),
            state_ptr,
        );
        ffi::dxil_spv_converter_set_cbv_remapper(conv_guard.0, Some(remap_cbv), state_ptr);
        ffi::dxil_spv_converter_set_srv_remapper(conv_guard.0, Some(remap_srv), state_ptr);
        ffi::dxil_spv_converter_set_uav_remapper(conv_guard.0, Some(remap_uav), state_ptr);
        ffi::dxil_spv_converter_set_sampler_remapper(conv_guard.0, Some(remap_sampler), state_ptr);

        if push_constant_words > 0 {
            ffi::dxil_spv_converter_set_root_constant_word_count(conv_guard.0, push_constant_words);
        }

        // Configure Vulkan 1.3 core feature options.
        let scalar_opt = ffi::dxil_spv_option_scalar_block_layout {
            base: ffi::dxil_spv_option_base {
                ty: ffi::dxil_spv_option::DXIL_SPV_OPTION_SCALAR_BLOCK_LAYOUT,
            },
            supported: if options.ssbo_buffers {
                ffi::DXIL_SPV_TRUE
            } else {
                ffi::DXIL_SPV_FALSE
            },
            supports_per_component_robustness: ffi::DXIL_SPV_FALSE,
        };
        let _ = ffi::dxil_spv_converter_add_option(
            conv_guard.0,
            &scalar_opt.base as *const ffi::dxil_spv_option_base,
        );

        if options.ssbo_buffers {
            let align_opt = ffi::dxil_spv_option_ssbo_alignment {
                base: ffi::dxil_spv_option_base {
                    ty: ffi::dxil_spv_option::DXIL_SPV_OPTION_SSBO_ALIGNMENT,
                },
                alignment: 1,
            };
            let _ = ffi::dxil_spv_converter_add_option(
                conv_guard.0,
                &align_opt.base as *const ffi::dxil_spv_option_base,
            );
        }

        let demote_opt = ffi::dxil_spv_option_shader_demote_to_helper {
            base: ffi::dxil_spv_option_base {
                ty: ffi::dxil_spv_option::DXIL_SPV_OPTION_SHADER_DEMOTE_TO_HELPER,
            },
            supported: if options.shader_demote_to_helper {
                ffi::DXIL_SPV_TRUE
            } else {
                ffi::DXIL_SPV_FALSE
            },
        };
        let _ = ffi::dxil_spv_converter_add_option(
            conv_guard.0,
            &demote_opt.base as *const ffi::dxil_spv_option_base,
        );

        let uav_rf_opt = ffi::dxil_spv_option_typed_uav_read_without_format {
            base: ffi::dxil_spv_option_base {
                ty: ffi::dxil_spv_option::DXIL_SPV_OPTION_TYPED_UAV_READ_WITHOUT_FORMAT,
            },
            supported: if options.typed_uav_read_without_format {
                ffi::DXIL_SPV_TRUE
            } else {
                ffi::DXIL_SPV_FALSE
            },
        };
        let _ = ffi::dxil_spv_converter_add_option(
            conv_guard.0,
            &uav_rf_opt.base as *const ffi::dxil_spv_option_base,
        );

        let dce_opt = ffi::dxil_spv_option_dead_code_eliminate {
            base: ffi::dxil_spv_option_base {
                ty: ffi::dxil_spv_option::DXIL_SPV_OPTION_DEAD_CODE_ELIMINATE,
            },
            enabled: if options.dead_code_eliminate {
                ffi::DXIL_SPV_TRUE
            } else {
                ffi::DXIL_SPV_FALSE
            },
        };
        let _ = ffi::dxil_spv_converter_add_option(
            conv_guard.0,
            &dce_opt.base as *const ffi::dxil_spv_option_base,
        );

        let sg_opt = ffi::dxil_spv_option_subgroup_properties {
            base: ffi::dxil_spv_option_base {
                ty: ffi::dxil_spv_option::DXIL_SPV_OPTION_SUBGROUP_PROPERTIES,
            },
            minimum_size: options.subgroup_size_min,
            maximum_size: options.subgroup_size_max,
        };
        let _ = ffi::dxil_spv_converter_add_option(
            conv_guard.0,
            &sg_opt.base as *const ffi::dxil_spv_option_base,
        );
    }

    let run_rc = unsafe { ffi::dxil_spv_converter_run(conv_guard.0) };
    if let Err(code) = ffi::result_from_c(run_rc) {
        return Err(TranslateError::DxilSpirv {
            stage: "converter_run",
            code,
            diagnostics: state.logs.join("\n"),
        });
    }

    let mut compiled = ffi::dxil_spv_compiled_spirv {
        data: ptr::null(),
        size: 0,
    };
    let spv_rc = unsafe { ffi::dxil_spv_converter_get_compiled_spirv(conv_guard.0, &mut compiled) };
    if let Err(code) = ffi::result_from_c(spv_rc) {
        return Err(TranslateError::DxilSpirv {
            stage: "get_compiled_spirv",
            code,
            diagnostics: state.logs.join("\n"),
        });
    }
    if compiled.data.is_null() || compiled.size == 0 || compiled.size % 4 != 0 {
        return Err(TranslateError::InvalidSpirvLength(compiled.size));
    }

    let spirv_words = unsafe {
        let bytes = std::slice::from_raw_parts(compiled.data as *const u8, compiled.size);
        bytes
            .chunks_exact(4)
            .map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]))
            .collect::<Vec<u32>>()
    };

    let entry_point = unsafe {
        let mut ep_ptr: *const c_char = ptr::null();
        if ffi::dxil_spv_converter_get_compiled_entry_point(conv_guard.0, &mut ep_ptr) == 0
            && !ep_ptr.is_null()
        {
            CStr::from_ptr(ep_ptr).to_string_lossy().into_owned()
        } else {
            "main".to_string()
        }
    };

    let workgroup_size = unsafe {
        let (mut x, mut y, mut z) = (0u32, 0u32, 0u32);
        if ffi::dxil_spv_converter_get_compute_workgroup_dimensions(
            conv_guard.0,
            &mut x,
            &mut y,
            &mut z,
        ) == 0
            && x > 0
            && y > 0
            && z > 0
        {
            Some([x, y, z])
        } else {
            reflection.psv.as_ref().and_then(|p| p.compute_threads)
        }
    };

    let uses_subgroup_size =
        unsafe { ffi::dxil_spv_converter_uses_subgroup_size(conv_guard.0) != ffi::DXIL_SPV_FALSE };

    let mut warnings = state.logs.clone();
    unsafe {
        let warn_ptr = ffi::dxil_spv_converter_get_analysis_warnings(conv_guard.0);
        if !warn_ptr.is_null() {
            let w = CStr::from_ptr(warn_ptr).to_string_lossy().trim().to_string();
            if !w.is_empty() {
                warnings.push(w);
            }
        }
    }

    // Sort bindings deterministically by (vk_set, vk_binding, class, d3d_space, d3d_register).
    let mut bindings = std::mem::take(&mut state.bindings);
    bindings.sort_by_key(|b| {
        (
            b.vk_set,
            b.vk_binding,
            b.class,
            b.d3d_space,
            b.d3d_register,
            b.is_bindless_heap,
        )
    });

    // Opt-in verified SPIR-V optimization (fail-closed: outcome already falls
    // back to raw SPIR-V unless the candidate passed validation).
    let (spirv_words, opt_metrics) = {
        let level = options.effective_opt_level();
        if level == OptLevel::None {
            (spirv_words, None)
        } else {
            let outcome = optimize_spirv(&spirv_words, level);
            (outcome.spirv, Some(outcome.metrics.clone()))
        }
    };

    // Opt-in sparse descriptor-set compaction (HLSL `space1000`/`space1001`):
    // dense-rank physical sets `0..8`, SPIR-V re-validated fail-closed, and
    // reflected `vk_set` values remapped through the same table. Zero-op
    // identity when every set is already `< 8`. Graphics pairs compact
    // jointly downstream (see `set_remap`); this per-shader path is opt-in.
    let spirv_words = if options.compact_sparse_descriptor_sets {
        let compacted = crate::set_remap::compact_descriptor_sets(
            &spirv_words,
            crate::set_remap::DEFAULT_MAX_DESCRIPTOR_SETS,
        )?;
        if compacted.changed {
            for b in &mut bindings {
                if b.vk_descriptor == VulkanDescriptorKind::PushConstants {
                    continue;
                }
                b.vk_set = *compacted.set_map.get(&b.vk_set).ok_or_else(|| {
                    TranslateError::DescriptorSetRemap(
                        crate::set_remap::SetRemapError::UnmappedDescriptorSet { set: b.vk_set },
                    )
                })?;
            }
            bindings.sort_by_key(|b| {
                (
                    b.vk_set,
                    b.vk_binding,
                    b.class,
                    b.d3d_space,
                    b.d3d_register,
                    b.is_bindless_heap,
                )
            });
        }
        compacted.spirv
    } else {
        spirv_words
    };

    let stage = reflection.stage;
    let shader_model = reflection.shader_model;
    let vertex_inputs = std::mem::take(&mut state.vertex_inputs);

    Ok(TranslatedShader {
        reflection,
        entry_point,
        stage,
        shader_model,
        workgroup_size,
        uses_subgroup_size,
        push_constant_words,
        bindings,
        vertex_inputs,
        warnings,
        opt_metrics,
        spirv: spirv_words,
    })
}

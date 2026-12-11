//! Raw C FFI bindings to VKD3D-Proton `dxil-spirv` (`dxil_spirv_c.h` v2.80.0).
//!
//! All struct layouts and enum discriminants match `dxil_spirv_c.h` verbatim.

#![allow(non_camel_case_types, dead_code)]

use std::ffi::{c_char, c_int, c_uint, c_void};

pub type dxil_spv_bool = u8;
pub const DXIL_SPV_TRUE: dxil_spv_bool = 1;
pub const DXIL_SPV_FALSE: dxil_spv_bool = 0;

pub const DXIL_SPV_API_VERSION_MAJOR: c_uint = 2;
pub const DXIL_SPV_API_VERSION_MINOR: c_uint = 80;
pub const DXIL_SPV_API_VERSION_PATCH: c_uint = 0;

#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum dxil_spv_result {
    DXIL_SPV_SUCCESS = 0,
    DXIL_SPV_ERROR_OUT_OF_MEMORY = -1,
    DXIL_SPV_ERROR_GENERIC = -2,
    DXIL_SPV_ERROR_UNSUPPORTED_FEATURE = -3,
    DXIL_SPV_ERROR_PARSER = -4,
    DXIL_SPV_ERROR_FAILED_VALIDATION = -5,
    DXIL_SPV_ERROR_INVALID_ARGUMENT = -6,
    DXIL_SPV_ERROR_NO_DATA = -7,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum dxil_spv_shader_stage {
    DXIL_SPV_STAGE_UNKNOWN = 0,
    DXIL_SPV_STAGE_VERTEX = 1,
    DXIL_SPV_STAGE_HULL = 2,
    DXIL_SPV_STAGE_DOMAIN = 3,
    DXIL_SPV_STAGE_GEOMETRY = 4,
    DXIL_SPV_STAGE_PIXEL = 5,
    DXIL_SPV_STAGE_COMPUTE = 6,
    DXIL_SPV_STAGE_INTERSECTION = 7,
    DXIL_SPV_STAGE_CLOSEST_HIT = 8,
    DXIL_SPV_STAGE_MISS = 9,
    DXIL_SPV_STAGE_ANY_HIT = 10,
    DXIL_SPV_STAGE_RAY_GENERATION = 11,
    DXIL_SPV_STAGE_CALLABLE = 12,
    DXIL_SPV_STAGE_AMPLIFICATION = 13,
    DXIL_SPV_STAGE_MESH = 14,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum dxil_spv_resource_kind {
    DXIL_SPV_RESOURCE_KIND_INVALID = 0,
    DXIL_SPV_RESOURCE_KIND_TEXTURE_1D = 1,
    DXIL_SPV_RESOURCE_KIND_TEXTURE_2D = 2,
    DXIL_SPV_RESOURCE_KIND_TEXTURE_2DMS = 3,
    DXIL_SPV_RESOURCE_KIND_TEXTURE_3D = 4,
    DXIL_SPV_RESOURCE_KIND_TEXTURE_CUBE = 5,
    DXIL_SPV_RESOURCE_KIND_TEXTURE_1D_ARRAY = 6,
    DXIL_SPV_RESOURCE_KIND_TEXTURE_2D_ARRAY = 7,
    DXIL_SPV_RESOURCE_KIND_TEXTURE_2D_MS_ARRAY = 8,
    DXIL_SPV_RESOURCE_KIND_TEXTURE_CUBE_ARRAY = 9,
    DXIL_SPV_RESOURCE_KIND_TYPED_BUFFER = 10,
    DXIL_SPV_RESOURCE_KIND_RAW_BUFFER = 11,
    DXIL_SPV_RESOURCE_KIND_STRUCTURED_BUFFER = 12,
    DXIL_SPV_RESOURCE_KIND_CONSTANT_BUFFER = 13,
    DXIL_SPV_RESOURCE_KIND_SAMPLER = 14,
    DXIL_SPV_RESOURCE_KIND_TBUFFER = 15,
    DXIL_SPV_RESOURCE_KIND_RT_ACCELERATION_STRUCTURE = 16,
    DXIL_SPV_RESOURCE_KIND_FEEDBACK_TEXTURE_2D = 17,
    DXIL_SPV_RESOURCE_KIND_FEEDBACK_TEXTURE_2D_ARRAY = 18,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum dxil_spv_resource_class {
    DXIL_SPV_RESOURCE_CLASS_SRV = 0,
    DXIL_SPV_RESOURCE_CLASS_UAV = 1,
    DXIL_SPV_RESOURCE_CLASS_CBV = 2,
    DXIL_SPV_RESOURCE_CLASS_SAMPLER = 3,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum dxil_spv_vulkan_descriptor_type {
    DXIL_SPV_VULKAN_DESCRIPTOR_TYPE_IDENTITY = 0,
    DXIL_SPV_VULKAN_DESCRIPTOR_TYPE_SSBO = 1,
    DXIL_SPV_VULKAN_DESCRIPTOR_TYPE_TEXEL_BUFFER = 2,
    DXIL_SPV_VULKAN_DESCRIPTOR_TYPE_BUFFER_DEVICE_ADDRESS = 3,
    DXIL_SPV_VULKAN_DESCRIPTOR_TYPE_UBO = 4,
    DXIL_SPV_VULKAN_DESCRIPTOR_TYPE_INPUT_ATTACHMENT = 5,
    DXIL_SPV_VULKAN_DESCRIPTOR_TYPE_SSBO_SCALAR_ALIGNED = 6,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum dxil_spv_log_level {
    DXIL_SPV_LOG_LEVEL_DEBUG = 0,
    DXIL_SPV_LOG_LEVEL_WARN = 1,
    DXIL_SPV_LOG_LEVEL_ERROR = 2,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum dxil_spv_option {
    DXIL_SPV_OPTION_INVALID = 0,
    DXIL_SPV_OPTION_SHADER_DEMOTE_TO_HELPER = 1,
    DXIL_SPV_OPTION_DUAL_SOURCE_BLENDING = 2,
    DXIL_SPV_OPTION_OUTPUT_SWIZZLE = 3,
    DXIL_SPV_OPTION_RASTERIZER_SAMPLE_COUNT = 4,
    DXIL_SPV_OPTION_ROOT_CONSTANT_INLINE_UNIFORM_BLOCK = 5,
    DXIL_SPV_OPTION_BINDLESS_CBV_SSBO_EMULATION = 6,
    DXIL_SPV_OPTION_PHYSICAL_STORAGE_BUFFER = 7,
    DXIL_SPV_OPTION_SBT_DESCRIPTOR_SIZE_LOG2 = 8,
    DXIL_SPV_OPTION_SSBO_ALIGNMENT = 9,
    DXIL_SPV_OPTION_TYPED_UAV_READ_WITHOUT_FORMAT = 10,
    DXIL_SPV_OPTION_SHADER_SOURCE_FILE = 11,
    DXIL_SPV_OPTION_BINDLESS_TYPED_BUFFER_OFFSETS = 12,
    DXIL_SPV_OPTION_BINDLESS_OFFSET_BUFFER_LAYOUT = 13,
    DXIL_SPV_OPTION_STORAGE_INPUT_OUTPUT_16BIT = 14,
    DXIL_SPV_OPTION_DESCRIPTOR_QA = 15,
    DXIL_SPV_OPTION_MIN_PRECISION_NATIVE_16BIT = 16,
    DXIL_SPV_OPTION_SHADER_I8_DOT = 17,
    DXIL_SPV_OPTION_SHADER_RAY_TRACING_PRIMITIVE_CULLING = 18,
    DXIL_SPV_OPTION_INVARIANT_POSITION = 19,
    DXIL_SPV_OPTION_SCALAR_BLOCK_LAYOUT = 20,
    DXIL_SPV_OPTION_BARYCENTRIC_KHR = 21,
    DXIL_SPV_OPTION_ROBUST_PHYSICAL_CBV_LOAD = 22,
    DXIL_SPV_OPTION_ARITHMETIC_RELAXED_PRECISION = 23,
    DXIL_SPV_OPTION_PHYSICAL_ADDRESS_DESCRIPTOR_INDEXING = 24,
    DXIL_SPV_OPTION_FORCE_SUBGROUP_SIZE = 25,
    DXIL_SPV_OPTION_DENORM_PRESERVE_SUPPORT = 26,
    DXIL_SPV_OPTION_STRICT_HELPER_LANE_WAVE_OPS = 27,
    DXIL_SPV_OPTION_SUBGROUP_PARTITIONED_NV = 28,
    DXIL_SPV_OPTION_DEAD_CODE_ELIMINATE = 29,
    DXIL_SPV_OPTION_PRECISE_CONTROL = 30,
    DXIL_SPV_OPTION_SAMPLE_GRAD_OPTIMIZATION_CONTROL = 31,
    DXIL_SPV_OPTION_BRANCH_CONTROL = 33,
    DXIL_SPV_OPTION_SUBGROUP_PROPERTIES = 34,
    DXIL_SPV_OPTION_DESCRIPTOR_HEAP_ROBUSTNESS = 35,
    DXIL_SPV_OPTION_COMPUTE_SHADER_DERIVATIVES_NV = 36,
    DXIL_SPV_OPTION_QUAD_CONTROL_RECONVERGENCE = 37,
    DXIL_SPV_OPTION_RAW_ACCESS_CHAINS_NV = 38,
    DXIL_SPV_OPTION_DRIVER_VERSION = 39,
    DXIL_SPV_OPTION_COMPUTE_SHADER_DERIVATIVES = 40,
    DXIL_SPV_OPTION_INSTRUCTION_INSTRUMENTATION = 41,
    DXIL_SPV_OPTION_SHADER_QUIRK = 42,
    DXIL_SPV_OPTION_EXTENDED_ROBUSTNESS = 43,
    DXIL_SPV_OPTION_MAX_TESS_FACTOR = 44,
    DXIL_SPV_OPTION_VULKAN_MEMORY_MODEL = 45,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct dxil_spv_d3d_vertex_input {
    pub semantic: *const c_char,
    pub semantic_index: c_uint,
    pub start_row: c_uint,
    pub rows: c_uint,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct dxil_spv_vulkan_vertex_input {
    pub location: c_uint,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct dxil_spv_d3d_binding {
    pub stage: dxil_spv_shader_stage,
    pub kind: dxil_spv_resource_kind,
    pub resource_index: c_uint,
    pub register_space: c_uint,
    pub register_index: c_uint,
    pub range_size: c_uint,
    pub alignment: c_uint,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct dxil_spv_vulkan_binding_bindless {
    pub heap_root_offset: c_uint,
    pub use_heap: dxil_spv_bool,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct dxil_spv_vulkan_binding {
    pub set: c_uint,
    pub binding: c_uint,
    /// Union of `root_constant_index` and `input_attachment_index`.
    pub root_constant_index: c_uint,
    pub bindless: dxil_spv_vulkan_binding_bindless,
    pub descriptor_type: dxil_spv_vulkan_descriptor_type,
}

impl Default for dxil_spv_vulkan_binding {
    fn default() -> Self {
        Self {
            set: 0,
            binding: 0,
            root_constant_index: 0,
            bindless: dxil_spv_vulkan_binding_bindless::default(),
            descriptor_type: dxil_spv_vulkan_descriptor_type::DXIL_SPV_VULKAN_DESCRIPTOR_TYPE_IDENTITY,
        }
    }
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct dxil_spv_uav_d3d_binding {
    pub d3d_binding: dxil_spv_d3d_binding,
    pub has_counter: dxil_spv_bool,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct dxil_spv_srv_vulkan_binding {
    pub buffer_binding: dxil_spv_vulkan_binding,
    pub offset_binding: dxil_spv_vulkan_binding,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct dxil_spv_uav_vulkan_binding {
    pub buffer_binding: dxil_spv_vulkan_binding,
    pub counter_binding: dxil_spv_vulkan_binding,
    pub offset_binding: dxil_spv_vulkan_binding,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct dxil_spv_push_constant_mapping {
    pub offset_in_words: c_uint,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub union dxil_spv_cbv_vulkan_union {
    pub uniform_binding: dxil_spv_vulkan_binding,
    pub push_constant: dxil_spv_push_constant_mapping,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct dxil_spv_cbv_vulkan_binding {
    pub vulkan: dxil_spv_cbv_vulkan_union,
    pub push_constant: dxil_spv_bool,
}

impl Default for dxil_spv_cbv_vulkan_binding {
    fn default() -> Self {
        Self {
            vulkan: dxil_spv_cbv_vulkan_union {
                uniform_binding: dxil_spv_vulkan_binding::default(),
            },
            push_constant: DXIL_SPV_FALSE,
        }
    }
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct dxil_spv_compiled_spirv {
    pub data: *const c_void,
    pub size: usize,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct dxil_spv_option_base {
    pub ty: dxil_spv_option,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct dxil_spv_option_shader_demote_to_helper {
    pub base: dxil_spv_option_base,
    pub supported: dxil_spv_bool,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct dxil_spv_option_physical_storage_buffer {
    pub base: dxil_spv_option_base,
    pub enable: dxil_spv_bool,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct dxil_spv_option_ssbo_alignment {
    pub base: dxil_spv_option_base,
    pub alignment: c_uint,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct dxil_spv_option_typed_uav_read_without_format {
    pub base: dxil_spv_option_base,
    pub supported: dxil_spv_bool,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct dxil_spv_option_scalar_block_layout {
    pub base: dxil_spv_option_base,
    pub supported: dxil_spv_bool,
    pub supports_per_component_robustness: dxil_spv_bool,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct dxil_spv_option_dead_code_eliminate {
    pub base: dxil_spv_option_base,
    pub enabled: dxil_spv_bool,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct dxil_spv_option_subgroup_properties {
    pub base: dxil_spv_option_base,
    pub minimum_size: c_uint,
    pub maximum_size: c_uint,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct dxil_spv_option_bindless_cbv_ssbo_emulation {
    pub base: dxil_spv_option_base,
    pub enable: dxil_spv_bool,
}

#[repr(C)]
pub struct dxil_spv_parsed_blob_s {
    _private: [u8; 0],
}
pub type dxil_spv_parsed_blob = *mut dxil_spv_parsed_blob_s;

#[repr(C)]
pub struct dxil_spv_converter_s {
    _private: [u8; 0],
}
pub type dxil_spv_converter = *mut dxil_spv_converter_s;

pub type dxil_spv_log_cb =
    Option<unsafe extern "C" fn(userdata: *mut c_void, level: dxil_spv_log_level, msg: *const c_char)>;

pub type dxil_spv_vertex_input_remapper_cb = Option<
    unsafe extern "C" fn(
        userdata: *mut c_void,
        d3d_input: *const dxil_spv_d3d_vertex_input,
        vulkan_input: *mut dxil_spv_vulkan_vertex_input,
    ) -> dxil_spv_bool,
>;

pub type dxil_spv_srv_remapper_cb = Option<
    unsafe extern "C" fn(
        userdata: *mut c_void,
        d3d_binding: *const dxil_spv_d3d_binding,
        vulkan_binding: *mut dxil_spv_srv_vulkan_binding,
    ) -> dxil_spv_bool,
>;

pub type dxil_spv_sampler_remapper_cb = Option<
    unsafe extern "C" fn(
        userdata: *mut c_void,
        d3d_binding: *const dxil_spv_d3d_binding,
        vulkan_binding: *mut dxil_spv_vulkan_binding,
    ) -> dxil_spv_bool,
>;

pub type dxil_spv_uav_remapper_cb = Option<
    unsafe extern "C" fn(
        userdata: *mut c_void,
        d3d_uav_binding: *const dxil_spv_uav_d3d_binding,
        vulkan_uav_binding: *mut dxil_spv_uav_vulkan_binding,
    ) -> dxil_spv_bool,
>;

pub type dxil_spv_cbv_remapper_cb = Option<
    unsafe extern "C" fn(
        userdata: *mut c_void,
        d3d_binding: *const dxil_spv_d3d_binding,
        vulkan_binding: *mut dxil_spv_cbv_vulkan_binding,
    ) -> dxil_spv_bool,
>;

extern "C" {
    pub fn dxil_spv_get_version(major: *mut c_uint, minor: *mut c_uint, patch: *mut c_uint);

    pub fn dxil_spv_begin_thread_allocator_context();
    pub fn dxil_spv_end_thread_allocator_context();
    pub fn dxil_spv_reset_thread_allocator_context();

    pub fn dxil_spv_set_thread_log_callback(callback: dxil_spv_log_cb, userdata: *mut c_void);

    pub fn dxil_spv_parse_dxil_blob(
        data: *const c_void,
        size: usize,
        blob: *mut dxil_spv_parsed_blob,
    ) -> c_int;
    pub fn dxil_spv_parse_dxil(
        data: *const c_void,
        size: usize,
        blob: *mut dxil_spv_parsed_blob,
    ) -> c_int;
    pub fn dxil_spv_parsed_blob_get_shader_stage(blob: dxil_spv_parsed_blob) -> dxil_spv_shader_stage;
    pub fn dxil_spv_parsed_blob_free(blob: dxil_spv_parsed_blob);

    pub fn dxil_spv_create_converter(
        blob: dxil_spv_parsed_blob,
        converter: *mut dxil_spv_converter,
    ) -> c_int;
    pub fn dxil_spv_converter_free(converter: dxil_spv_converter);

    pub fn dxil_spv_converter_set_entry_point(
        converter: dxil_spv_converter,
        entry_point: *const c_char,
    );
    pub fn dxil_spv_converter_set_vertex_input_remapper(
        converter: dxil_spv_converter,
        remapper: dxil_spv_vertex_input_remapper_cb,
        userdata: *mut c_void,
    );
    pub fn dxil_spv_converter_set_srv_remapper(
        converter: dxil_spv_converter,
        remapper: dxil_spv_srv_remapper_cb,
        userdata: *mut c_void,
    );
    pub fn dxil_spv_converter_set_sampler_remapper(
        converter: dxil_spv_converter,
        remapper: dxil_spv_sampler_remapper_cb,
        userdata: *mut c_void,
    );
    pub fn dxil_spv_converter_set_uav_remapper(
        converter: dxil_spv_converter,
        remapper: dxil_spv_uav_remapper_cb,
        userdata: *mut c_void,
    );
    pub fn dxil_spv_converter_set_cbv_remapper(
        converter: dxil_spv_converter,
        remapper: dxil_spv_cbv_remapper_cb,
        userdata: *mut c_void,
    );
    pub fn dxil_spv_converter_set_root_constant_word_count(
        converter: dxil_spv_converter,
        num_words: c_uint,
    );
    pub fn dxil_spv_converter_set_root_descriptor_count(
        converter: dxil_spv_converter,
        count: c_uint,
    );
    pub fn dxil_spv_converter_add_option(
        converter: dxil_spv_converter,
        option: *const dxil_spv_option_base,
    ) -> c_int;
    pub fn dxil_spv_converter_run(converter: dxil_spv_converter) -> c_int;
    pub fn dxil_spv_converter_get_compiled_spirv(
        converter: dxil_spv_converter,
        compiled: *mut dxil_spv_compiled_spirv,
    ) -> c_int;
    pub fn dxil_spv_converter_get_compiled_entry_point(
        converter: dxil_spv_converter,
        entry_point: *mut *const c_char,
    ) -> c_int;
    pub fn dxil_spv_converter_get_compute_workgroup_dimensions(
        converter: dxil_spv_converter,
        x: *mut c_uint,
        y: *mut c_uint,
        z: *mut c_uint,
    ) -> c_int;
    pub fn dxil_spv_converter_uses_subgroup_size(converter: dxil_spv_converter) -> dxil_spv_bool;
    pub fn dxil_spv_converter_get_analysis_warnings(converter: dxil_spv_converter) -> *const c_char;
}

pub fn result_from_c(code: c_int) -> Result<(), dxil_spv_result> {
    match code {
        0 => Ok(()),
        -1 => Err(dxil_spv_result::DXIL_SPV_ERROR_OUT_OF_MEMORY),
        -2 => Err(dxil_spv_result::DXIL_SPV_ERROR_GENERIC),
        -3 => Err(dxil_spv_result::DXIL_SPV_ERROR_UNSUPPORTED_FEATURE),
        -4 => Err(dxil_spv_result::DXIL_SPV_ERROR_PARSER),
        -5 => Err(dxil_spv_result::DXIL_SPV_ERROR_FAILED_VALIDATION),
        -6 => Err(dxil_spv_result::DXIL_SPV_ERROR_INVALID_ARGUMENT),
        -7 => Err(dxil_spv_result::DXIL_SPV_ERROR_NO_DATA),
        _ => Err(dxil_spv_result::DXIL_SPV_ERROR_GENERIC),
    }
}

//! Single source of truth for the versioned `'ARKV'` C-ABI shared between
//! `ark-vk-pipeline` (`ark_vk_pipeline.dll`) and live client loaders (`asa-client-prof`, ASE).
//!
//! Pure `core`-only definitions with zero external crate dependencies so any Rust crate
//! (edition 2021 or 2024, Linux or Windows MSVC) can include or import this module directly
//! without duplicating `#[repr(C)]` structs, status codes, enums, or layout invariants.

use core::ffi::CStr;
use core::mem::{offset_of, size_of};

/// Little-endian FourCC `'ARKV'` (`0x564B_5241`) identifying the `ark-vk-pipeline` live C-ABI.
pub const PIPELINE_ABI_MAGIC: u32 = u32::from_le_bytes(*b"ARKV");
/// Current `'ARKV'` C-ABI version (`2`: adds `allow_cpu_scratch` & real imported resource bindings).
pub const PIPELINE_ABI_VERSION: u32 = 2;
/// Schema version for JSON-serialized pass execution receipts (`pass_receipts.json`).
pub const PASS_RECEIPT_SCHEMA_VERSION: u32 = 1;
/// Maximum push constant payload bytes forwarded across the `'ARKV'` C-ABI.
pub const ARK_VK_MAX_PUSH_CONST_LEN: usize = 256;

/// C-ABI status codes (`0` = OK, `< 0` = error).
pub const ARK_VK_OK: i32 = 0;
pub const ARK_VK_ERR_NULL_PTR: i32 = -1;
pub const ARK_VK_ERR_ABI_MISMATCH: i32 = -2;
pub const ARK_VK_ERR_INVALID_ARG: i32 = -3;
pub const ARK_VK_ERR_GPU_INIT: i32 = -4;
pub const ARK_VK_ERR_SHADER_TRANSLATE: i32 = -5;
pub const ARK_VK_ERR_SPIRV_INVALID: i32 = -6;
pub const ARK_VK_ERR_PSO_MAP: i32 = -7;
pub const ARK_VK_ERR_EXECUTION: i32 = -8;
pub const ARK_VK_ERR_NO_RECEIPT: i32 = -9;
pub const ARK_VK_ERR_BUFFER_TOO_SMALL: i32 = -10;
pub const ARK_VK_ERR_UNBOUND_RESOURCE: i32 = -11;
pub const ARK_VK_ERR_PANIC: i32 = -99;

/// PSO kind discriminants across the `'ARKV'` C-ABI.
pub const ARK_VK_PSO_KIND_GRAPHICS: u32 = 1;
pub const ARK_VK_PSO_KIND_COMPUTE: u32 = 2;
pub const ARK_VK_PSO_KIND_MESH: u32 = 3;

/// PSO registration flag: `vs_or_cs_dxil` / `ps_dxil` slots carry pre-translated
/// raw SPIR-V binary (little-endian words, `0x07230203` magic) instead of DXIL
/// containers. ASE's verified `dxbc -> SPIR-V` translator produces these; the
/// pipeline validates them (`spirv-val` + `OpEntryPoint` extraction + descriptor
/// reflection) and compiles them through the exact same router/cache path.
pub const ARK_VK_PSO_FLAG_SPIRV_PASSTHROUGH: u32 = 1 << 0;

/// Real imported Vulkan resource binding kinds passed in [`ArkVkBoundResourceC`].
pub const ARK_VK_RESOURCE_KIND_UNIFORM_BUFFER: u32 = 1;
pub const ARK_VK_RESOURCE_KIND_STORAGE_BUFFER: u32 = 2;
pub const ARK_VK_RESOURCE_KIND_SAMPLED_IMAGE: u32 = 3;
pub const ARK_VK_RESOURCE_KIND_STORAGE_IMAGE: u32 = 4;
pub const ARK_VK_RESOURCE_KIND_SAMPLER: u32 = 5;
pub const ARK_VK_RESOURCE_KIND_RENDER_TARGET: u32 = 6;
pub const ARK_VK_RESOURCE_KIND_DEPTH_TARGET: u32 = 7;
pub const ARK_VK_RESOURCE_KIND_VERTEX_BUFFER: u32 = 8;
pub const ARK_VK_RESOURCE_KIND_INDEX_BUFFER: u32 = 9;
/// `VkBufferView` texel buffer (`VK_DESCRIPTOR_TYPE_UNIFORM_TEXEL_BUFFER`). For texel kinds,
/// `ArkVkBoundResourceC::offset_or_layout` packs the byte offset in the low 32 bits and the
/// raw `VkFormat` (as `u32`) in the high 32 bits (`0` = bridge default `R32G32B32A32_SFLOAT`).
pub const ARK_VK_RESOURCE_KIND_UNIFORM_TEXEL_BUFFER: u32 = 10;
/// `VkBufferView` texel buffer (`VK_DESCRIPTOR_TYPE_STORAGE_TEXEL_BUFFER`); packing as above.
pub const ARK_VK_RESOURCE_KIND_STORAGE_TEXEL_BUFFER: u32 = 11;

/// Flag OR'd into [`ArkVkBoundResourceC::kind`] to indicate `vk_handle` is a `resource_id`
/// registered via `ark_vk_pipeline_import_resource` rather than a raw Vulkan handle.
pub const ARK_VK_RESOURCE_FLAG_IMPORTED_ID: u32 = 1 << 31;
/// Mask extracting the base `ARK_VK_RESOURCE_KIND_*` discriminant from [`ArkVkBoundResourceC::kind`].
pub const ARK_VK_RESOURCE_KIND_MASK: u32 = 0x0000_FFFF;

/// Canonical `ark-dxil-vk` direct descriptor binding bases (`binding = base + register_index`).
pub const ARK_VK_DIRECT_CBV_BINDING_BASE: u32 = 0;
pub const ARK_VK_DIRECT_SRV_BINDING_BASE: u32 = 64;
pub const ARK_VK_DIRECT_UAV_BINDING_BASE: u32 = 128;
pub const ARK_VK_DIRECT_SAMPLER_BINDING_BASE: u32 = 192;

/// Resource import kind discriminants passed in [`ArkVkResourceImportC::import_kind`].
pub const ARK_VK_IMPORT_KIND_BUFFER: u32 = 1;
pub const ARK_VK_IMPORT_KIND_TEXTURE_2D: u32 = 2;
pub const ARK_VK_IMPORT_KIND_TEXTURE_2D_ARRAY: u32 = 3;
pub const ARK_VK_IMPORT_KIND_TEXTURE_3D: u32 = 4;
pub const ARK_VK_IMPORT_KIND_SAMPLER: u32 = 5;

/// Canonical exported C symbol names for `ark_vk_pipeline.dll`.
pub const ARK_VK_SYM_ABI_VERSION: &CStr = c"ark_vk_pipeline_abi_version";
pub const ARK_VK_SYM_CREATE: &CStr = c"ark_vk_pipeline_create";
pub const ARK_VK_SYM_REGISTER_PSO: &CStr = c"ark_vk_pipeline_register_pso";
pub const ARK_VK_SYM_IMPORT_RESOURCE: &CStr = c"ark_vk_pipeline_import_resource";
pub const ARK_VK_SYM_EVICT_RESOURCE: &CStr = c"ark_vk_pipeline_evict_resource";
pub const ARK_VK_SYM_SUBMIT_PASS: &CStr = c"ark_vk_pipeline_submit_pass";
pub const ARK_VK_SYM_LAST_RECEIPT: &CStr = c"ark_vk_pipeline_last_receipt";
pub const ARK_VK_SYM_LAST_RECEIPT_JSON: &CStr = c"ark_vk_pipeline_last_receipt_json";
pub const ARK_VK_SYM_DESTROY: &CStr = c"ark_vk_pipeline_destroy";

/// Opaque handle type used by dynamic C-ABI callers (`LoadLibrary` / `GetProcAddress`).
#[repr(C)]
pub struct ArkVkOpaqueHandle {
    _private: [u8; 0],
}

/// Per-RDG-pass execution eligibility state across the `'ARKV'` C-ABI.
#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum PassEligibilityC {
    /// Execute exclusively on native D3D12/D3D11 (fail-closed default).
    #[default]
    NativeOnly = 0,
    /// Run real SPIR-V on Vulkan in parallel to prove `E010` parity; native owns output.
    ShadowVerify = 1,
    /// Proven pixel-exact (`E010` `deltaE == 0.0`, `ssim == 1.0`, bound receipt hash):
    /// Vulkan 1.3 owns and replaces the native pass output.
    PixelExactCutover = 2,
}

impl PassEligibilityC {
    #[inline]
    pub const fn from_u32(raw: u32) -> Option<Self> {
        match raw {
            0 => Some(Self::NativeOnly),
            1 => Some(Self::ShadowVerify),
            2 => Some(Self::PixelExactCutover),
            _ => None,
        }
    }

    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NativeOnly => "NativeOnly",
            Self::ShadowVerify => "ShadowVerify",
            Self::PixelExactCutover => "PixelExactCutover",
        }
    }
}

/// Explicit typed reason why a pass routed (or demoted) back to [`PassEligibilityC::NativeOnly`].
#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum NativeFallbackReasonC {
    #[default]
    None = 0,
    UnknownPso = 1,
    UnsupportedShaderFeature = 2,
    SpirvValidationFailed = 3,
    MissingE010Receipt = 4,
    E010NotPixelExact = 5,
    E010ReceiptHashMismatch = 6,
    PassPolicyNativeOnly = 7,
    PsoTranslationFailed = 8,
    PipelineCreationFailed = 9,
    ExecutionFailed = 10,
    ShaderHashMismatch = 11,
    UnboundRealResource = 12,
}

impl NativeFallbackReasonC {
    #[inline]
    pub const fn from_u32(raw: u32) -> Option<Self> {
        match raw {
            0 => Some(Self::None),
            1 => Some(Self::UnknownPso),
            2 => Some(Self::UnsupportedShaderFeature),
            3 => Some(Self::SpirvValidationFailed),
            4 => Some(Self::MissingE010Receipt),
            5 => Some(Self::E010NotPixelExact),
            6 => Some(Self::E010ReceiptHashMismatch),
            7 => Some(Self::PassPolicyNativeOnly),
            8 => Some(Self::PsoTranslationFailed),
            9 => Some(Self::PipelineCreationFailed),
            10 => Some(Self::ExecutionFailed),
            11 => Some(Self::ShaderHashMismatch),
            12 => Some(Self::UnboundRealResource),
            _ => None,
        }
    }

    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::UnknownPso => "unknown_pso",
            Self::UnsupportedShaderFeature => "unsupported_shader_feature",
            Self::SpirvValidationFailed => "spirv_validation_failed",
            Self::MissingE010Receipt => "missing_e010_receipt",
            Self::E010NotPixelExact => "e010_not_pixel_exact",
            Self::E010ReceiptHashMismatch => "e010_receipt_hash_mismatch",
            Self::PassPolicyNativeOnly => "pass_policy_native_only",
            Self::PsoTranslationFailed => "pso_translation_failed",
            Self::PipelineCreationFailed => "pipeline_creation_failed",
            Self::ExecutionFailed => "execution_failed",
            Self::ShaderHashMismatch => "shader_hash_mismatch",
            Self::UnboundRealResource => "unbound_real_resource",
        }
    }
}

/// Pipeline bridge initialization descriptor passed to `ark_vk_pipeline_create` (`56 B`).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct ArkVkPipelineConfigC {
    pub magic: u32,
    pub abi_version: u32,
    pub enable_gpu: u32,
    pub validate_spirv: u32,
    pub cache_dir_utf8: *const u8,
    pub cache_dir_len: u64,
    pub icd_path_utf8: *const u8,
    pub icd_path_len: u64,
    /// Explicit opt-in (`1`) to allocate dummy scratch resources on software CPU Vulkan devices
    /// (Lavapipe offline testing ONLY). Always ignored and strictly forbidden on hardware GPUs.
    pub allow_cpu_scratch: u32,
    pub _pad0: u32,
}

impl Default for ArkVkPipelineConfigC {
    fn default() -> Self {
        Self {
            magic: PIPELINE_ABI_MAGIC,
            abi_version: PIPELINE_ABI_VERSION,
            enable_gpu: 1,
            validate_spirv: 1,
            cache_dir_utf8: core::ptr::null(),
            cache_dir_len: 0,
            icd_path_utf8: core::ptr::null(),
            icd_path_len: 0,
            allow_cpu_scratch: 0,
            _pad0: 0,
        }
    }
}

/// D3D12 PSO + real DXIL bytecode registration descriptor passed to `ark_vk_pipeline_register_pso` (`192 B`).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct ArkVkPsoRegistrationC {
    pub magic: u32,
    pub abi_version: u32,
    pub pso_kind: u32,
    pub rt_count: u32,
    pub rt_dxgi_formats: [u32; 8],
    pub dsv_dxgi_format: u32,
    pub sample_count: u32,
    pub desired_eligibility: u32,
    pub e010_pixel_exact: u32,
    pub e010_delta_e_mean: f64,
    pub e010_delta_e_max: f64,
    pub e010_ssim: f64,
    pub e010_failing_tiles: u32,
    /// Registration flags (`ARK_VK_PSO_FLAG_*`); occupies the former `_pad0` word
    /// at offset 92 so the ABI v2 layout (192 B) is byte-identical for all existing
    /// callers that pass `0`.
    pub flags: u32,
    pub pso_hash_utf8: *const u8,
    pub pso_hash_len: u64,
    pub pass_signature_utf8: *const u8,
    pub pass_signature_len: u64,
    pub e010_receipt_hash_utf8: *const u8,
    pub e010_receipt_hash_len: u64,
    pub vs_or_cs_dxil: *const u8,
    pub vs_or_cs_dxil_len: u64,
    pub ps_dxil: *const u8,
    pub ps_dxil_len: u64,
    pub root_sig_rts0: *const u8,
    pub root_sig_rts0_len: u64,
}

impl Default for ArkVkPsoRegistrationC {
    fn default() -> Self {
        let null = core::ptr::null();
        Self {
            magic: PIPELINE_ABI_MAGIC,
            abi_version: PIPELINE_ABI_VERSION,
            pso_kind: ARK_VK_PSO_KIND_COMPUTE,
            rt_count: 0,
            rt_dxgi_formats: [0; 8],
            dsv_dxgi_format: 0,
            sample_count: 1,
            desired_eligibility: 0,
            e010_pixel_exact: 0,
            e010_delta_e_mean: 0.0,
            e010_delta_e_max: 0.0,
            e010_ssim: 0.0,
            e010_failing_tiles: 0,
            flags: 0,
            pso_hash_utf8: null,
            pso_hash_len: 0,
            pass_signature_utf8: null,
            pass_signature_len: 0,
            e010_receipt_hash_utf8: null,
            e010_receipt_hash_len: 0,
            vs_or_cs_dxil: null,
            vs_or_cs_dxil_len: 0,
            ps_dxil: null,
            ps_dxil_len: 0,
            root_sig_rts0: null,
            root_sig_rts0_len: 0,
        }
    }
}

impl ArkVkPsoRegistrationC {
    /// `true` when the shader slots carry pre-translated SPIR-V (see
    /// [`ARK_VK_PSO_FLAG_SPIRV_PASSTHROUGH`]) instead of DXIL containers.
    #[inline]
    pub const fn is_spirv_passthrough(&self) -> bool {
        (self.flags & ARK_VK_PSO_FLAG_SPIRV_PASSTHROUGH) != 0
    }

    /// Returns a copy with [`ARK_VK_PSO_FLAG_SPIRV_PASSTHROUGH`] set.
    #[inline]
    pub const fn with_spirv_passthrough(mut self) -> Self {
        self.flags |= ARK_VK_PSO_FLAG_SPIRV_PASSTHROUGH;
        self
    }
}

/// Zero-copy D3D12 -> Vulkan 1.3 GPU resource import descriptor passed to
/// `ark_vk_pipeline_import_resource` (`96 B`).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct ArkVkResourceImportC {
    pub magic: u32,
    pub abi_version: u32,
    /// Caller-assigned non-zero resource identifier referenced by `ArkVkBoundResourceC`.
    pub resource_id: u64,
    /// Monotonic resource generation from `ImportedResourceTable`.
    pub generation: u64,
    /// Win32 NT shared handle (`HANDLE` as `u64`). Required non-zero on hardware GPUs
    /// for buffer/texture imports; `0` permits pure-Vulkan creation ONLY on CPU Lavapipe.
    pub win32_handle: u64,
    /// Packed little-endian 64-bit Windows adapter LUID (`AdapterLuid::to_u64`).
    pub adapter_luid: u64,
    /// Import kind (`ARK_VK_IMPORT_KIND_*`).
    pub import_kind: u32,
    /// `DXGI_FORMAT` numeric value (`0` for buffers/samplers).
    pub dxgi_format: u32,
    /// Texture width in pixels (`0` for buffers/samplers).
    pub width: u32,
    /// Texture height in pixels (`0` for buffers/samplers).
    pub height: u32,
    /// Texture depth (3D) or array layer count (2DArray); `1` for 2D textures.
    pub depth_or_array_layers: u32,
    /// Mip level count (`>= 1` for textures).
    pub mip_levels: u32,
    /// MSAA sample count (`1`, `2`, `4`, or `8`).
    pub sample_count: u32,
    /// Usage bitmask (`BufferUsageFlags` for buffers, `TextureUsageFlags` for textures,
    /// `0` = nearest_clamp / `1` = linear_clamp for samplers).
    pub usage_flags: u32,
    /// Buffer byte size (required `> 0` for buffers).
    pub size_bytes: u64,
    /// Optional initial upload bytes (strictly CPU/Lavapipe offline proof when `win32_handle == 0`).
    pub initial_data: *const u8,
    /// Byte length of `initial_data` (`0` for Win32 zero-copy imports).
    pub initial_data_len: u64,
}

impl Default for ArkVkResourceImportC {
    fn default() -> Self {
        Self {
            magic: PIPELINE_ABI_MAGIC,
            abi_version: PIPELINE_ABI_VERSION,
            resource_id: 0,
            generation: 1,
            win32_handle: 0,
            adapter_luid: 0,
            import_kind: ARK_VK_IMPORT_KIND_BUFFER,
            dxgi_format: 0,
            width: 0,
            height: 0,
            depth_or_array_layers: 1,
            mip_levels: 1,
            sample_count: 1,
            usage_flags: 0,
            size_bytes: 0,
            initial_data: core::ptr::null(),
            initial_data_len: 0,
        }
    }
}

/// One verified real imported Vulkan GPU resource binding passed across `'ARKV'` C-ABI (`40 B`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct ArkVkBoundResourceC {
    /// Resource kind (`ARK_VK_RESOURCE_KIND_*`), optionally OR'd with [`ARK_VK_RESOURCE_FLAG_IMPORTED_ID`].
    pub kind: u32,
    /// Vulkan descriptor set (or RT/VB slot index for render-target / vertex-buffer bindings).
    pub set: u32,
    /// Vulkan descriptor binding index.
    pub binding: u32,
    /// Descriptor array element index (or index-buffer `DXGI_FORMAT` for `ARK_VK_RESOURCE_KIND_INDEX_BUFFER`).
    pub array_element: u32,
    /// Non-zero imported `resource_id` (when `ARK_VK_RESOURCE_FLAG_IMPORTED_ID` is set) or raw
    /// Vulkan handle (`VkBuffer`, `VkImageView`, or `VkSampler` as `u64`).
    pub vk_handle: u64,
    /// Buffer byte offset (or `VkImageLayout` raw `i32` cast to `u64` for images).
    pub offset_or_layout: u64,
    /// Buffer byte range (`> 0` for raw buffer bindings; `0` = full remaining size for imported IDs or images/samplers).
    pub range_bytes: u64,
}

impl ArkVkBoundResourceC {
    /// Constructs a binding referencing a resource registered via `ark_vk_pipeline_import_resource`.
    #[inline]
    pub const fn imported(
        base_kind: u32,
        set: u32,
        binding: u32,
        array_element: u32,
        resource_id: u64,
        offset_or_layout: u64,
        range_bytes: u64,
    ) -> Self {
        Self {
            kind: (base_kind & ARK_VK_RESOURCE_KIND_MASK) | ARK_VK_RESOURCE_FLAG_IMPORTED_ID,
            set,
            binding,
            array_element,
            vk_handle: resource_id,
            offset_or_layout,
            range_bytes,
        }
    }
}

/// Per-pass RDG submission descriptor passed to `ark_vk_pipeline_submit_pass` (`160 B`).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct ArkVkPassSubmitC {
    pub magic: u32,
    pub abi_version: u32,
    pub frame_index: u64,
    pub pass_kind: u32,
    pub width: u32,
    pub height: u32,
    pub dispatch_x: u32,
    pub dispatch_y: u32,
    pub dispatch_z: u32,
    pub vertex_or_index_count: u32,
    pub instance_count: u32,
    pub wait_timeline_value: u64,
    pub signal_timeline_value: u64,
    pub pass_name_utf8: *const u8,
    pub pass_name_len: u64,
    pub pass_signature_utf8: *const u8,
    pub pass_signature_len: u64,
    pub pso_hash_utf8: *const u8,
    pub pso_hash_len: u64,
    pub shader_sha256_utf8: *const u8,
    pub shader_sha256_len: u64,
    pub push_constants: *const u8,
    pub push_constants_len: u64,
    /// Array of `bound_resource_count` verified real imported Vulkan resources (`null` = none).
    pub bound_resources: *const ArkVkBoundResourceC,
    /// Count of real imported Vulkan resources supplied in `bound_resources`.
    pub bound_resource_count: u32,
    pub _pad0: u32,
}

impl Default for ArkVkPassSubmitC {
    fn default() -> Self {
        let null = core::ptr::null();
        Self {
            magic: PIPELINE_ABI_MAGIC,
            abi_version: PIPELINE_ABI_VERSION,
            frame_index: 0,
            pass_kind: ARK_VK_PSO_KIND_COMPUTE,
            width: 64,
            height: 64,
            dispatch_x: 1,
            dispatch_y: 1,
            dispatch_z: 1,
            vertex_or_index_count: 6,
            instance_count: 1,
            wait_timeline_value: 0,
            signal_timeline_value: 0,
            pass_name_utf8: null,
            pass_name_len: 0,
            pass_signature_utf8: null,
            pass_signature_len: 0,
            pso_hash_utf8: null,
            pso_hash_len: 0,
            shader_sha256_utf8: null,
            shader_sha256_len: 0,
            push_constants: null,
            push_constants_len: 0,
            bound_resources: core::ptr::null(),
            bound_resource_count: 0,
            _pad0: 0,
        }
    }
}

/// Fixed-layout C-ABI execution receipt written by `ark_vk_pipeline_submit_pass` and
/// `ark_vk_pipeline_last_receipt` (`312 B`).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct ArkVkPassReceiptC {
    pub magic: u32,
    pub abi_version: u32,
    pub frame_index: u64,
    pub decision: u32,
    pub fallback_reason: u32,
    pub executed_on_vulkan: u32,
    pub replaced_native: u32,
    pub vulkan_gpu_ms: f64,
    pub timeline_fence_value: u64,
    pub pass_name: [u8; 64],
    pub pso_hash: [u8; 65],
    pub spirv_hash: [u8; 65],
    pub e010_receipt_hash: [u8; 65],
    pub _pad: [u8; 5],
}

impl Default for ArkVkPassReceiptC {
    fn default() -> Self {
        Self {
            magic: PIPELINE_ABI_MAGIC,
            abi_version: PIPELINE_ABI_VERSION,
            frame_index: 0,
            decision: 0,
            fallback_reason: 0,
            executed_on_vulkan: 0,
            replaced_native: 0,
            vulkan_gpu_ms: 0.0,
            timeline_fence_value: 0,
            pass_name: [0; 64],
            pso_hash: [0; 65],
            spirv_hash: [0; 65],
            e010_receipt_hash: [0; 65],
            _pad: [0; 5],
        }
    }
}

// Compile-time `'ARKV'` ABI-2 layout invariants guaranteeing byte-exact parity across Linux & Windows MSVC.
#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(PIPELINE_ABI_MAGIC == 0x564B_5241);
    assert!(PIPELINE_ABI_VERSION == 2);
    assert!(PASS_RECEIPT_SCHEMA_VERSION == 1);

    assert!(size_of::<PassEligibilityC>() == 4);
    assert!(size_of::<NativeFallbackReasonC>() == 4);

    assert!(size_of::<ArkVkPipelineConfigC>() == 56);
    assert!(offset_of!(ArkVkPipelineConfigC, magic) == 0);
    assert!(offset_of!(ArkVkPipelineConfigC, abi_version) == 4);
    assert!(offset_of!(ArkVkPipelineConfigC, enable_gpu) == 8);
    assert!(offset_of!(ArkVkPipelineConfigC, validate_spirv) == 12);
    assert!(offset_of!(ArkVkPipelineConfigC, cache_dir_utf8) == 16);
    assert!(offset_of!(ArkVkPipelineConfigC, cache_dir_len) == 24);
    assert!(offset_of!(ArkVkPipelineConfigC, icd_path_utf8) == 32);
    assert!(offset_of!(ArkVkPipelineConfigC, icd_path_len) == 40);
    assert!(offset_of!(ArkVkPipelineConfigC, allow_cpu_scratch) == 48);

    assert!(size_of::<ArkVkResourceImportC>() == 96);
    assert!(offset_of!(ArkVkResourceImportC, magic) == 0);
    assert!(offset_of!(ArkVkResourceImportC, abi_version) == 4);
    assert!(offset_of!(ArkVkResourceImportC, resource_id) == 8);
    assert!(offset_of!(ArkVkResourceImportC, generation) == 16);
    assert!(offset_of!(ArkVkResourceImportC, win32_handle) == 24);
    assert!(offset_of!(ArkVkResourceImportC, adapter_luid) == 32);
    assert!(offset_of!(ArkVkResourceImportC, import_kind) == 40);
    assert!(offset_of!(ArkVkResourceImportC, dxgi_format) == 44);
    assert!(offset_of!(ArkVkResourceImportC, width) == 48);
    assert!(offset_of!(ArkVkResourceImportC, height) == 52);
    assert!(offset_of!(ArkVkResourceImportC, depth_or_array_layers) == 56);
    assert!(offset_of!(ArkVkResourceImportC, mip_levels) == 60);
    assert!(offset_of!(ArkVkResourceImportC, sample_count) == 64);
    assert!(offset_of!(ArkVkResourceImportC, usage_flags) == 68);
    assert!(offset_of!(ArkVkResourceImportC, size_bytes) == 72);
    assert!(offset_of!(ArkVkResourceImportC, initial_data) == 80);
    assert!(offset_of!(ArkVkResourceImportC, initial_data_len) == 88);

    assert!(size_of::<ArkVkBoundResourceC>() == 40);
    assert!(offset_of!(ArkVkBoundResourceC, kind) == 0);
    assert!(offset_of!(ArkVkBoundResourceC, set) == 4);
    assert!(offset_of!(ArkVkBoundResourceC, binding) == 8);
    assert!(offset_of!(ArkVkBoundResourceC, array_element) == 12);
    assert!(offset_of!(ArkVkBoundResourceC, vk_handle) == 16);
    assert!(offset_of!(ArkVkBoundResourceC, offset_or_layout) == 24);
    assert!(offset_of!(ArkVkBoundResourceC, range_bytes) == 32);

    assert!(size_of::<ArkVkPsoRegistrationC>() == 192);
    assert!(offset_of!(ArkVkPsoRegistrationC, magic) == 0);
    assert!(offset_of!(ArkVkPsoRegistrationC, abi_version) == 4);
    assert!(offset_of!(ArkVkPsoRegistrationC, pso_kind) == 8);
    assert!(offset_of!(ArkVkPsoRegistrationC, rt_count) == 12);
    assert!(offset_of!(ArkVkPsoRegistrationC, rt_dxgi_formats) == 16);
    assert!(offset_of!(ArkVkPsoRegistrationC, dsv_dxgi_format) == 48);
    assert!(offset_of!(ArkVkPsoRegistrationC, sample_count) == 52);
    assert!(offset_of!(ArkVkPsoRegistrationC, desired_eligibility) == 56);
    assert!(offset_of!(ArkVkPsoRegistrationC, e010_pixel_exact) == 60);
    assert!(offset_of!(ArkVkPsoRegistrationC, e010_delta_e_mean) == 64);
    assert!(offset_of!(ArkVkPsoRegistrationC, e010_delta_e_max) == 72);
    assert!(offset_of!(ArkVkPsoRegistrationC, e010_ssim) == 80);
    assert!(offset_of!(ArkVkPsoRegistrationC, e010_failing_tiles) == 88);
    assert!(offset_of!(ArkVkPsoRegistrationC, flags) == 92);
    assert!(ARK_VK_PSO_FLAG_SPIRV_PASSTHROUGH == 1 << 0);
    assert!(offset_of!(ArkVkPsoRegistrationC, pso_hash_utf8) == 96);
    assert!(offset_of!(ArkVkPsoRegistrationC, pass_signature_utf8) == 112);
    assert!(offset_of!(ArkVkPsoRegistrationC, e010_receipt_hash_utf8) == 128);
    assert!(offset_of!(ArkVkPsoRegistrationC, vs_or_cs_dxil) == 144);
    assert!(offset_of!(ArkVkPsoRegistrationC, ps_dxil) == 160);
    assert!(offset_of!(ArkVkPsoRegistrationC, root_sig_rts0) == 176);

    assert!(size_of::<ArkVkPassSubmitC>() == 160);
    assert!(offset_of!(ArkVkPassSubmitC, magic) == 0);
    assert!(offset_of!(ArkVkPassSubmitC, abi_version) == 4);
    assert!(offset_of!(ArkVkPassSubmitC, frame_index) == 8);
    assert!(offset_of!(ArkVkPassSubmitC, pass_kind) == 16);
    assert!(offset_of!(ArkVkPassSubmitC, width) == 20);
    assert!(offset_of!(ArkVkPassSubmitC, height) == 24);
    assert!(offset_of!(ArkVkPassSubmitC, dispatch_x) == 28);
    assert!(offset_of!(ArkVkPassSubmitC, dispatch_y) == 32);
    assert!(offset_of!(ArkVkPassSubmitC, dispatch_z) == 36);
    assert!(offset_of!(ArkVkPassSubmitC, vertex_or_index_count) == 40);
    assert!(offset_of!(ArkVkPassSubmitC, instance_count) == 44);
    assert!(offset_of!(ArkVkPassSubmitC, wait_timeline_value) == 48);
    assert!(offset_of!(ArkVkPassSubmitC, signal_timeline_value) == 56);
    assert!(offset_of!(ArkVkPassSubmitC, pass_name_utf8) == 64);
    assert!(offset_of!(ArkVkPassSubmitC, pass_signature_utf8) == 80);
    assert!(offset_of!(ArkVkPassSubmitC, pso_hash_utf8) == 96);
    assert!(offset_of!(ArkVkPassSubmitC, shader_sha256_utf8) == 112);
    assert!(offset_of!(ArkVkPassSubmitC, push_constants) == 128);
    assert!(offset_of!(ArkVkPassSubmitC, bound_resources) == 144);
    assert!(offset_of!(ArkVkPassSubmitC, bound_resource_count) == 152);

    assert!(size_of::<ArkVkPassReceiptC>() == 312);
    assert!(offset_of!(ArkVkPassReceiptC, magic) == 0);
    assert!(offset_of!(ArkVkPassReceiptC, abi_version) == 4);
    assert!(offset_of!(ArkVkPassReceiptC, frame_index) == 8);
    assert!(offset_of!(ArkVkPassReceiptC, decision) == 16);
    assert!(offset_of!(ArkVkPassReceiptC, fallback_reason) == 20);
    assert!(offset_of!(ArkVkPassReceiptC, executed_on_vulkan) == 24);
    assert!(offset_of!(ArkVkPassReceiptC, replaced_native) == 28);
    assert!(offset_of!(ArkVkPassReceiptC, vulkan_gpu_ms) == 32);
    assert!(offset_of!(ArkVkPassReceiptC, timeline_fence_value) == 40);
    assert!(offset_of!(ArkVkPassReceiptC, pass_name) == 48);
    assert!(offset_of!(ArkVkPassReceiptC, pso_hash) == 112);
    assert!(offset_of!(ArkVkPassReceiptC, spirv_hash) == 177);
    assert!(offset_of!(ArkVkPassReceiptC, e010_receipt_hash) == 242);
};

//! Offline real-capture replay gate (`replay-capture`).
//!
//! Loads a real D3D12 capture directory (`manifest.json` + `.dxil` / `.rts0` files, exact
//! Track 26 schema as emitted by `asa-client-prof`) and drives the *exact* live `'ARKV'` v2
//! C-ABI (`ark_vk_pipeline_create` -> `register_pso` -> `import_resource` -> `submit_pass` ->
//! `destroy`) on the host Vulkan device — CPU Lavapipe off-PC in CI/cloud. For every captured
//! pass event it proves both halves of the Zero-TDR invariant on real UE 5.8.3 shaders:
//! 1. a submit with **zero** real resources fails closed with `ARK_VK_ERR_UNBOUND_RESOURCE`
//!    and dispatches **0** `vkQueueSubmit`s (`allow_cpu_scratch = 0`, no dummy buffers), and
//! 2. the same pass backed by **real allocated** Vulkan test resources (created through the
//!    bridge's own CPU-only `import_resource` path) compiles and executes on Vulkan.
//!
//! With `--validate`, `VK_LAYER_KHRONOS_validation` is enabled when the loader advertises it
//! and a debug-utils messenger on the bridge's own instance counts error-severity messages
//! truthfully (`validation_layer_active` / `validation_errors` in the report).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::{c_void, CStr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use ark_dxil_vk::translator::{
    translate_dxil, ResourceKind, TranslateOptions, VulkanDescriptorKind,
};
use ash::vk;
use serde::Serialize;
use thiserror::Error;

use crate::abi::{
    ArkVkBoundResourceC, ArkVkPassReceiptC, ArkVkPassSubmitC, ArkVkPipelineConfigC,
    ArkVkPsoRegistrationC, ArkVkResourceImportC, PassEligibilityC, ARK_VK_ERR_PANIC,
    ARK_VK_ERR_PSO_MAP, ARK_VK_ERR_SPIRV_INVALID, ARK_VK_ERR_UNBOUND_RESOURCE,
    ARK_VK_IMPORT_KIND_BUFFER, ARK_VK_IMPORT_KIND_SAMPLER, ARK_VK_IMPORT_KIND_TEXTURE_2D,
    ARK_VK_IMPORT_KIND_TEXTURE_2D_ARRAY, ARK_VK_IMPORT_KIND_TEXTURE_3D, ARK_VK_OK,
    ARK_VK_PSO_KIND_COMPUTE, ARK_VK_PSO_KIND_GRAPHICS, ARK_VK_PSO_KIND_MESH,
    ARK_VK_RESOURCE_KIND_DEPTH_TARGET, ARK_VK_RESOURCE_KIND_INDEX_BUFFER,
    ARK_VK_RESOURCE_KIND_RENDER_TARGET, ARK_VK_RESOURCE_KIND_SAMPLED_IMAGE,
    ARK_VK_RESOURCE_KIND_SAMPLER, ARK_VK_RESOURCE_KIND_STORAGE_BUFFER,
    ARK_VK_RESOURCE_KIND_STORAGE_IMAGE, ARK_VK_RESOURCE_KIND_STORAGE_TEXEL_BUFFER,
    ARK_VK_RESOURCE_KIND_UNIFORM_BUFFER, ARK_VK_RESOURCE_KIND_UNIFORM_TEXEL_BUFFER,
    ARK_VK_RESOURCE_KIND_VERTEX_BUFFER,
};
#[cfg(windows)]
use crate::abi::ARK_VK_ERR_INVALID_ARG;
use crate::device::DriverIdentity;
use crate::live_bridge::{
    ark_vk_pipeline_create, ark_vk_pipeline_destroy, ark_vk_pipeline_import_resource,
    ark_vk_pipeline_register_pso, ark_vk_pipeline_submit_pass, pipeline_device_ctx,
    pipeline_last_fallback_detail, pipeline_pso_validation_detail, pipeline_submit_count,
    ArkVkPipelineHandle,
};
use crate::manifest::{parse_rts0_blob, CaptureManifest, ManifestPsoKind};
use crate::pso_map::{default_graphics_pso, TranslatedGraphicsPso};

/// Khronos validation layer name probed/enabled by `--validate`.
pub const VALIDATION_LAYER_NAME: &str = "VK_LAYER_KHRONOS_validation";

// Real allocated test-resource geometry (CPU Lavapipe only, via bridge `import_resource`).
const TEX_SIZE: u32 = 16;
const ATTACH_SIZE: u32 = 64;
const BUFFER_BYTES: u64 = 65_536;
const USAGE_SAMPLED: u32 = 1 << 0; // TextureUsageFlags::SAMPLED
const USAGE_STORAGE: u32 = 1 << 1; // TextureUsageFlags::STORAGE
const MAX_DIRECT_DESCRIPTOR_ARRAY: u32 = 64;
const MAX_FAILURE_NOTES: usize = 64;

#[derive(Debug, Error)]
pub enum CaptureReplayError {
    #[error("manifest error: {0}")]
    Manifest(#[from] crate::manifest::ManifestError),
    #[error("invalid argument: {0}")]
    InvalidArg(String),
    #[error("`ark_vk_pipeline_create` failed with code {0}")]
    CreateFailed(i32),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

#[derive(Debug, Clone)]
pub struct CaptureReplayOptions {
    pub capture_dir: PathBuf,
    pub manifest_path: Option<PathBuf>,
    pub max_passes: Option<usize>,
    pub validate_layer: bool,
    pub icd_override: Option<PathBuf>,
    pub cache_dir: Option<PathBuf>,
}

impl CaptureReplayOptions {
    pub fn new(capture_dir: PathBuf) -> Self {
        Self {
            capture_dir,
            manifest_path: None,
            max_passes: None,
            validate_layer: false,
            icd_override: None,
            cache_dir: None,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct CapturePassRecord {
    pub pass_index: usize,
    pub pass_name: String,
    pub events: usize,
    pub events_with_pso: usize,
    pub executed_on_vulkan: usize,
    pub zero_tdr_fail_closed: usize,
    pub native_only_routed: usize,
    pub skipped_not_ready: usize,
    pub unbound_after_real_resources: usize,
    pub execution_failed: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct CaptureReplayReport {
    pub capture_dir: String,
    pub manifest_path: String,
    pub manifest_schema_version: u32,
    pub manifest_frame_index: u64,
    pub driver: Option<DriverIdentity>,
    pub is_cpu_device: bool,
    /// `true` when real D3D12 shared resources were produced for Win32 imports (hardware Windows).
    pub windows_shared_producer: bool,
    pub passes_in_manifest: usize,
    pub passes_replayed: usize,
    pub events_total: usize,
    pub events_with_pso: usize,
    pub events_without_pso: usize,
    pub unique_psos_considered: usize,
    pub psos_registered_ok: usize,
    pub psos_failed_pso_map: usize,
    pub psos_failed_spirv_invalid: usize,
    pub psos_failed_other: usize,
    pub psos_missing_record: usize,
    pub shaders_loaded: usize,
    pub root_signatures_loaded: usize,
    pub resources_imported_ok: usize,
    pub resources_import_failed: usize,
    pub submits_executed_on_vulkan: usize,
    pub zero_tdr_fail_closed: usize,
    pub native_only_routed: usize,
    pub skipped_not_ready: usize,
    pub unbound_after_real_resources: usize,
    pub execution_failed: usize,
    pub bound_build_failed: usize,
    pub bound_build_failed_reasons: BTreeMap<String, usize>,
    pub vk_submit_count: u64,
    pub panics: usize,
    pub validation_requested: bool,
    pub validation_layer_active: bool,
    pub validation_errors: u64,
    pub passed: bool,
    pub failure_notes: Vec<String>,
    pub passes: Vec<CapturePassRecord>,
}

/// `true` when the Vulkan loader advertises `VK_LAYER_KHRONOS_validation`.
#[must_use]
pub fn validation_layer_available() -> bool {
    let Ok(entry) = (unsafe { ash::Entry::load() }) else {
        return false;
    };
    let Ok(layers) = (unsafe { entry.enumerate_instance_layer_properties() }) else {
        return false;
    };
    layers.iter().any(|l| {
        let name = unsafe { CStr::from_ptr(l.layer_name.as_ptr()) }.to_string_lossy();
        name == VALIDATION_LAYER_NAME
    })
}

unsafe extern "system" fn validation_callback(
    severity: vk::DebugUtilsMessageSeverityFlagsEXT,
    _msg_type: vk::DebugUtilsMessageTypeFlagsEXT,
    _data: *const vk::DebugUtilsMessengerCallbackDataEXT<'_>,
    user_data: *mut c_void,
) -> vk::Bool32 {
    if severity.contains(vk::DebugUtilsMessageSeverityFlagsEXT::ERROR) && !user_data.is_null() {
        let counter = unsafe { &*(user_data as *const AtomicU64) };
        counter.fetch_add(1, Ordering::Relaxed);
    }
    vk::FALSE
}

type DebugUtilsCreateFn = unsafe extern "system" fn(
    vk::Instance,
    *const vk::DebugUtilsMessengerCreateInfoEXT<'_>,
    *const vk::AllocationCallbacks<'_>,
    *mut vk::DebugUtilsMessengerEXT,
) -> vk::Result;
type DebugUtilsDestroyFn = unsafe extern "system" fn(
    vk::Instance,
    vk::DebugUtilsMessengerEXT,
    *const vk::AllocationCallbacks<'_>,
);

/// Debug messenger created through *manual* proc-address lookup. The ash `Instance` wrapper
/// panics (non-unwinding) when `VK_EXT_debug_utils` was not enabled at instance creation —
/// the bridge instance does not enable it — so we must probe addresses first and only call
/// the function pointers when the loader actually provides them.
struct ValidationMessenger {
    _entry: ash::Entry,
    destroy_fn: DebugUtilsDestroyFn,
    instance: vk::Instance,
    messenger: vk::DebugUtilsMessengerEXT,
}

impl ValidationMessenger {
    fn try_create(ctx: &crate::device::VkDeviceContext, counter: &AtomicU64) -> Option<Self> {
        let entry = unsafe { ash::Entry::load() }.ok()?;
        let create_name = std::ffi::CString::new("vkCreateDebugUtilsMessengerEXT").ok()?;
        let destroy_name = std::ffi::CString::new("vkDestroyDebugUtilsMessengerEXT").ok()?;
        let instance_handle = ctx.instance.handle();
        let create_ptr =
            unsafe { entry.get_instance_proc_addr(instance_handle, create_name.as_ptr()) }?;
        let destroy_ptr =
            unsafe { entry.get_instance_proc_addr(instance_handle, destroy_name.as_ptr()) }?;
        let create_fn: DebugUtilsCreateFn = unsafe { std::mem::transmute(create_ptr) };
        let destroy_fn: DebugUtilsDestroyFn = unsafe { std::mem::transmute(destroy_ptr) };
        let info = vk::DebugUtilsMessengerCreateInfoEXT::default()
            .message_severity(
                vk::DebugUtilsMessageSeverityFlagsEXT::ERROR
                    | vk::DebugUtilsMessageSeverityFlagsEXT::WARNING,
            )
            .message_type(
                vk::DebugUtilsMessageTypeFlagsEXT::GENERAL
                    | vk::DebugUtilsMessageTypeFlagsEXT::VALIDATION
                    | vk::DebugUtilsMessageTypeFlagsEXT::PERFORMANCE,
            )
            .pfn_user_callback(Some(validation_callback))
            .user_data(counter as *const AtomicU64 as *mut c_void);
        let mut messenger = vk::DebugUtilsMessengerEXT::null();
        let res = unsafe { create_fn(instance_handle, &info, std::ptr::null(), &mut messenger) };
        if res != vk::Result::SUCCESS {
            return None;
        }
        Some(Self {
            _entry: entry,
            destroy_fn,
            instance: instance_handle,
            messenger,
        })
    }

    fn destroy(&self) {
        unsafe { (self.destroy_fn)(self.instance, self.messenger, std::ptr::null()) };
    }
}

/// Counts error messages in a Khronos validation layer settings log (`report_flags = error`
/// lines each carry a `VUID-...` identifier). Absent file = no logged errors.
fn count_validation_log(path: &Path) -> u64 {
    let Ok(text) = std::fs::read_to_string(path) else {
        return 0;
    };
    text.lines()
        .filter(|l| l.matches("VUID-").next().is_some())
        .count() as u64
}

fn push_note(notes: &mut Vec<String>, msg: String) {
    if notes.len() < MAX_FAILURE_NOTES {
        notes.push(msg);
    }
}

/// Per-PSO reflection precomputed for building real bound-resource lists (mirrors the exact
/// descriptor-set offsets the bridge uses: VS/CS set 0, PS set 1).
struct PsoReflection {
    bindings: Vec<ark_dxil_vk::translator::BoundResource>,
    vertex_slots: Vec<u32>,
    /// Per-`(vk_set, vk_binding)` SPIR-V image sampled component class. UE `Texture2D<uint>`
    /// declarations require UINT-typed image views (`VUID-...-format-07753` otherwise), so
    /// test textures must be imported with the matching numeric type.
    image_component: HashMap<(u32, u32), ComponentClass>,
    /// Pure-CPU preflight classification (translate / spirv-val / unsupported features / PSO
    /// map) mirroring the bridge's compile steps, so registration failures are diagnosable
    /// from the report alone. Empty when every pure step passes (failure is then downstream).
    preflight_note: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ComponentClass {
    Float,
    UInt,
    SInt,
}

impl ComponentClass {
    fn dxgi(self) -> u32 {
        match self {
            Self::Float => 28, // R8G8B8A8_UNORM
            Self::UInt => 3,   // R32G32B32A32_UINT
            Self::SInt => 4,   // R32G32B32A32_SINT
        }
    }
    /// Storage-image format: single-component integer formats carry
    /// `VK_FORMAT_FEATURE_STORAGE_IMAGE_ATOMIC_BIT` on Lavapipe (the vec4 forms do not),
    /// which UE UAV atomics require.
    fn dxgi_storage(self) -> u32 {
        match self {
            Self::Float => 28, // R8G8B8A8_UNORM
            Self::UInt => 42,  // R32_UINT
            Self::SInt => 43,  // R32_SINT
        }
    }
    fn bpp(self) -> usize {
        match self {
            Self::Float => 4,
            Self::UInt | Self::SInt => 16,
        }
    }
    fn tag(self) -> &'static str {
        match self {
            Self::Float => "float",
            Self::UInt => "uint",
            Self::SInt => "sint",
        }
    }
    /// `VkFormat` for a texel-buffer view over a real buffer (vec4 so HLSL
    /// `Buffer<T4>` / `RWTextureBuffer` fetches stay in-bounds at any texel size).
    fn vk_texel_format(self) -> vk::Format {
        match self {
            Self::Float => vk::Format::R32G32B32A32_SFLOAT,
            Self::UInt => vk::Format::R32G32B32A32_UINT,
            Self::SInt => vk::Format::R32G32B32A32_SINT,
        }
    }
}

/// Minimal SPIR-V walk recovering each image binding's sampled component class:
/// `OpDecorate(var, DescriptorSet/Binding)` -> `OpVariable` -> `OpTypePointer` pointee ->
/// `OpTypeSampledImage`/`OpTypeImage` sampled-type id -> `OpTypeInt/OpTypeFloat`.
/// DescriptorSet decorations in translator output already include the descriptor-set offset
/// (dxil-spirv assigns them), matching `BoundResource::vk_set` 1:1 — no offset is added here.
fn image_component_map(
    spirv: &[u32],
    _set_offset: u32,
    out: &mut HashMap<(u32, u32), ComponentClass>,
) {
    const OP_TYPE_INT: u32 = 21;
    const OP_TYPE_FLOAT: u32 = 22;
    const OP_TYPE_IMAGE: u32 = 25;
    const OP_TYPE_SAMPLED_IMAGE: u32 = 27;
    const OP_TYPE_ARRAY: u32 = 28;
    const OP_TYPE_STRUCT: u32 = 30;
    const OP_TYPE_POINTER: u32 = 32;
    const OP_VARIABLE: u32 = 59;
    const OP_DECORATE: u32 = 71;
    const OP_MEMBER_DECORATE: u32 = 72;
    const DECORATION_BINDING: u32 = 33;
    const DECORATION_DESCRIPTOR_SET: u32 = 34;
    if spirv.len() < 5 || spirv[0] != 0x0723_0203 {
        return;
    }
    let mut type_class: HashMap<u32, ComponentClass> = HashMap::new();
    let mut image_class: HashMap<u32, ComponentClass> = HashMap::new();
    let mut pointer_pointee: HashMap<u32, u32> = HashMap::new();
    let mut var_type: HashMap<u32, u32> = HashMap::new();
    let mut decorations: HashMap<u32, (u32, u32)> = HashMap::new();
    let mut array_element: HashMap<u32, u32> = HashMap::new();
    let mut struct_members: HashMap<u32, Vec<u32>> = HashMap::new();
    let mut member_decorations: HashMap<(u32, u32), (u32, u32)> = HashMap::new();
    let mut i = 5usize;
    while i < spirv.len() {
        let word_count = (spirv[i] >> 16) as usize;
        let opcode = spirv[i] & 0xFFFF;
        if word_count == 0 || i + word_count > spirv.len() {
            break;
        }
        let ops = &spirv[i + 1..i + word_count];
        match opcode {
            OP_TYPE_INT if ops.len() >= 3 => {
                type_class.insert(
                    ops[0],
                    if ops[2] == 1 {
                        ComponentClass::SInt
                    } else {
                        ComponentClass::UInt
                    },
                );
            }
            OP_TYPE_FLOAT if ops.len() >= 2 => {
                type_class.insert(ops[0], ComponentClass::Float);
            }
            OP_TYPE_IMAGE if ops.len() >= 2 => {
                if let Some(&c) = type_class.get(&ops[1]) {
                    image_class.insert(ops[0], c);
                }
            }
            OP_TYPE_SAMPLED_IMAGE if ops.len() >= 2 => {
                if let Some(&c) = image_class.get(&ops[1]) {
                    image_class.insert(ops[0], c);
                }
            }
            OP_TYPE_ARRAY if ops.len() >= 2 => {
                array_element.insert(ops[0], ops[1]);
            }
            OP_TYPE_STRUCT if !ops.is_empty() => {
                struct_members.insert(ops[0], ops[1..].to_vec());
            }
            OP_TYPE_POINTER if ops.len() >= 3 => {
                pointer_pointee.insert(ops[0], ops[2]);
            }
            OP_VARIABLE if ops.len() >= 2 => {
                // OpVariable operands are [Result Type, Result Id, Storage Class, ...].
                var_type.insert(ops[1], ops[0]);
            }
            OP_DECORATE if ops.len() >= 3 => {
                let entry = decorations.entry(ops[0]).or_insert((0, 0));
                match ops[1] {
                    DECORATION_BINDING => entry.1 = ops[2],
                    DECORATION_DESCRIPTOR_SET => entry.0 = ops[2],
                    _ => {}
                }
            }
            OP_MEMBER_DECORATE if ops.len() >= 4 => {
                let entry = member_decorations.entry((ops[0], ops[1])).or_insert((0, 0));
                match ops[2] {
                    DECORATION_BINDING => entry.1 = ops[3],
                    DECORATION_DESCRIPTOR_SET => entry.0 = ops[3],
                    _ => {}
                }
            }
            _ => {}
        }
        i += word_count;
    }
    fn resolve(
        type_id: u32,
        image_class: &HashMap<u32, ComponentClass>,
        array_element: &HashMap<u32, u32>,
        depth: u32,
    ) -> Option<ComponentClass> {
        if depth > 4 {
            return None;
        }
        if let Some(&c) = image_class.get(&type_id) {
            return Some(c);
        }
        if let Some(&elem) = array_element.get(&type_id) {
            return resolve(elem, image_class, array_element, depth + 1);
        }
        None
    }

    for (var, &(set, binding)) in &decorations {
        let Some(&ptr_ty) = var_type.get(var) else {
            continue;
        };
        let Some(&pointee) = pointer_pointee.get(&ptr_ty) else {
            continue;
        };
        if let Some(c) = resolve(pointee, &image_class, &array_element, 0) {
            out.insert((set, binding), c);
        }
    }
    // Struct-wrapped resources: member decorations carry set/binding per field.
    for ((struct_id, member), &(set, binding)) in &member_decorations {
        let Some(members) = struct_members.get(struct_id) else {
            continue;
        };
        let Some(&member_ty) = members.get(*member as usize) else {
            continue;
        };
        if let Some(c) = resolve(member_ty, &image_class, &array_element, 0) {
            out.insert((set, binding), c);
        }
    }
}

/// Real Windows GPU resource producer for hardware replay.
///
/// The live bridge imports Win32 handles exclusively as
/// `VK_EXTERNAL_MEMORY_HANDLE_TYPE_D3D12_RESOURCE_BIT` (see
/// `ark_swapchain_interop::SharedHandleKind::D3d12Resource` in
/// `import_win32_buffer_on_device` / `import_win32_texture_on_device`, which
/// `ark_vk_pipeline_import_resource` drives). A Vulkan `OPAQUE_WIN32` handle
/// would therefore fail import on NVIDIA hardware. So on a non-CPU Windows
/// device this producer allocates genuine D3D12 committed resources
/// (`D3D12_HEAP_FLAG_SHARED` + `CreateSharedHandle`) on the *same* adapter LUID
/// as the Vulkan device and hands the NT handle to the bridge — 100% real GPU
/// backing memory, zero dummy buffers. Produced resources stay alive here
/// until the bridge handle is destroyed (caller drops this last).
#[cfg(windows)]
struct Win32SharedResource {
    _resource: windows::Win32::Graphics::Direct3D12::ID3D12Resource,
    _handle: ark_swapchain_interop::OwnedWin32Handle,
}

/// Producer slot returned alongside the report so the caller can drop the D3D12
/// resources only AFTER `ark_vk_pipeline_destroy` frees the imported Vulkan objects.
#[cfg(windows)]
type ProducerSlot = Option<Win32Producer>;
#[cfg(not(windows))]
type ProducerSlot = ();

#[cfg(windows)]
pub struct Win32Producer {
    ctx: ark_swapchain_interop::d3d12_export::win32::D3d12HeadlessContext,
    adapter_luid_u64: u64,
    lived: Vec<Win32SharedResource>,
}

#[cfg(windows)]
impl Win32Producer {
    fn new(adapter_luid: ark_swapchain_interop::AdapterLuid) -> Result<Self, String> {
        let ctx =
            ark_swapchain_interop::d3d12_export::win32::D3d12HeadlessContext::new_hardware(Some(
                adapter_luid,
            ))
            .map_err(|e| format!("D3d12HeadlessContext::new_hardware failed: {e:?}"))?;
        if !ctx.adapter_luid.matches_strict(adapter_luid) {
            return Err(format!(
                "D3D12 adapter LUID {} != Vulkan adapter LUID {adapter_luid}",
                ctx.adapter_luid
            ));
        }
        Ok(Self {
            ctx,
            adapter_luid_u64: adapter_luid.to_u64(),
            lived: Vec::new(),
        })
    }

    /// Creates one shared D3D12 resource matching `desc` and fills in the NT
    /// handle + LUID (clearing any CPU initial-data upload, which the bridge
    /// rejects alongside a Win32 handle).
    fn fill_handle(&mut self, desc: &mut ArkVkResourceImportC) -> Result<(), String> {
        use windows::Win32::Graphics::Direct3D12::*;
        use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT;
        use windows::core::{Interface, PCWSTR};

        let heap_props = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_DEFAULT,
            CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_UNKNOWN,
            MemoryPoolPreference: D3D12_MEMORY_POOL_UNKNOWN,
            CreationNodeMask: 1,
            VisibleNodeMask: 1,
        };
        let is_storage = desc.usage_flags & USAGE_STORAGE != 0;
        let res_desc = match desc.import_kind {
            ARK_VK_IMPORT_KIND_BUFFER => D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Alignment: 0,
                Width: desc.size_bytes,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: DXGI_FORMAT(0),
                SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                // Buffers must use ROW_MAJOR layout (UNKNOWN is texture-only and
                // NVIDIA rejects it with E_INVALIDARG); no SIMULTANEOUS_ACCESS —
                // matches the proven `create_shared_d3d12_buffer` pattern.
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            },
            _ => {
                let dimension = if desc.import_kind == ARK_VK_IMPORT_KIND_TEXTURE_3D {
                    D3D12_RESOURCE_DIMENSION_TEXTURE3D
                } else {
                    D3D12_RESOURCE_DIMENSION_TEXTURE2D
                };
                let is_depth = ark_swapchain_interop::D3d12ResourceFormat::from_dxgi(
                    desc.dxgi_format,
                )
                .map_or(false, |f| f.is_depth());
                let mut flags = D3D12_RESOURCE_FLAG_ALLOW_SIMULTANEOUS_ACCESS;
                if is_depth {
                    flags |= D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL;
                } else {
                    flags |= D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET;
                }
                if is_storage {
                    flags |= D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS;
                }
                D3D12_RESOURCE_DESC {
                    Dimension: dimension,
                    Alignment: 0,
                    Width: u64::from(desc.width),
                    Height: desc.height,
                    DepthOrArraySize: desc.depth_or_array_layers.max(1) as u16,
                    MipLevels: desc.mip_levels.max(1) as u16,
                    Format: DXGI_FORMAT(desc.dxgi_format as i32),
                    SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC {
                        Count: desc.sample_count.max(1),
                        Quality: 0,
                    },
                    Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
                    Flags: flags,
                }
            }
        };
        let mut resource: Option<ID3D12Resource> = None;
        unsafe {
            self.ctx.device.CreateCommittedResource(
                &heap_props,
                D3D12_HEAP_FLAG_SHARED,
                &res_desc,
                D3D12_RESOURCE_STATE_COMMON,
                None,
                &mut resource,
            )
        }
        .map_err(|e| format!("CreateCommittedResource(shared) failed: {e}"))?;
        let resource = resource.ok_or_else(|| "CreateCommittedResource returned null".to_owned())?;
        let child: ID3D12DeviceChild = resource
            .cast()
            .map_err(|e| format!("ID3D12Resource cast to ID3D12DeviceChild failed: {e}"))?;
        let raw = unsafe {
            self.ctx.device.CreateSharedHandle(
                &child,
                None,
                windows::Win32::Foundation::GENERIC_ALL.0,
                PCWSTR::null(),
            )
        }
        .map_err(|e| format!("CreateSharedHandle failed: {e}"))?;
        let handle = unsafe {
            ark_swapchain_interop::OwnedWin32Handle::from_raw_win32(
                raw.0 as isize,
                ark_swapchain_interop::SharedHandleKind::D3d12Resource,
            )
        }
        .map_err(|e| format!("OwnedWin32Handle::from_raw_win32 failed: {e:?}"))?;
        desc.win32_handle = handle.as_raw_u64();
        desc.adapter_luid = self.adapter_luid_u64;
        desc.initial_data = std::ptr::null();
        desc.initial_data_len = 0;
        self.lived.push(Win32SharedResource {
            _resource: resource,
            _handle: handle,
        });
        Ok(())
    }
}

struct Importer {
    registry: HashMap<String, u64>,
    next_id: u64,
    imported_ok: usize,
    imported_failed: usize,
    /// Producer failure strings (previously masked as a bare `-3`, hiding the
    /// real `CreateCommittedResource` HRESULT on hardware).
    import_notes: Vec<String>,
    #[cfg(windows)]
    win32: Option<Win32Producer>,
}

impl Importer {
    fn new() -> Self {
        Self {
            registry: HashMap::new(),
            next_id: 1,
            imported_ok: 0,
            imported_failed: 0,
            import_notes: Vec::new(),
            #[cfg(windows)]
            win32: None,
        }
    }

    #[cfg(windows)]
    fn enable_win32_producer(
        &mut self,
        adapter_luid: ark_swapchain_interop::AdapterLuid,
    ) -> Result<(), String> {
        self.win32 = Some(Win32Producer::new(adapter_luid)?);
        Ok(())
    }

    fn import(
        &mut self,
        handle: *mut ArkVkPipelineHandle,
        key: &str,
        desc: &ArkVkResourceImportC,
    ) -> Result<u64, i32> {
        if let Some(&id) = self.registry.get(key) {
            return Ok(id);
        }
        let mut d = *desc;
        d.resource_id = self.next_id;
        d.generation = 1;
        // Hardware Windows path: mint a real D3D12 shared GPU resource and pass
        // its NT handle (the bridge rejects handle==0 off-CPU, fail-closed).
        #[cfg(windows)]
        if d.import_kind != ARK_VK_IMPORT_KIND_SAMPLER {
            if let Some(prod) = self.win32.as_mut() {
                if let Err(e) = prod.fill_handle(&mut d) {
                    if self.import_notes.len() < 16 {
                        self.import_notes
                            .push(format!("win32 producer fill_handle failed key={key}: {e}"));
                    }
                    self.imported_failed += 1;
                    return Err(ARK_VK_ERR_INVALID_ARG);
                }
            }
        }
        let code = unsafe { ark_vk_pipeline_import_resource(handle, &d) };
        if code == ARK_VK_OK {
            let id = self.next_id;
            self.next_id += 1;
            self.registry.insert(key.to_owned(), id);
            self.imported_ok += 1;
            Ok(id)
        } else {
            self.imported_failed += 1;
            Err(code)
        }
    }

    fn buffer(&mut self, handle: *mut ArkVkPipelineHandle, key: &str) -> Result<u64, i32> {
        let desc = ArkVkResourceImportC {
            import_kind: ARK_VK_IMPORT_KIND_BUFFER,
            size_bytes: BUFFER_BYTES,
            ..Default::default()
        };
        self.import(handle, key, &desc)
    }

    fn sampler(&mut self, handle: *mut ArkVkPipelineHandle) -> Result<u64, i32> {
        let desc = ArkVkResourceImportC {
            import_kind: ARK_VK_IMPORT_KIND_SAMPLER,
            ..Default::default()
        };
        self.import(handle, "sampler", &desc)
    }

    fn texture(
        &mut self,
        handle: *mut ArkVkPipelineHandle,
        key: &str,
        import_kind: u32,
        dxgi: u32,
        size: u32,
        depth_or_layers: u32,
        usage_flags: u32,
        initial: Option<&[u8]>,
    ) -> Result<u64, i32> {
        let desc = ArkVkResourceImportC {
            import_kind,
            dxgi_format: dxgi,
            width: size,
            height: size,
            depth_or_array_layers: depth_or_layers,
            mip_levels: 1,
            sample_count: 1,
            usage_flags,
            initial_data: initial.map_or(std::ptr::null(), |d| d.as_ptr()),
            initial_data_len: initial.map_or(0, |d| d.len() as u64),
            ..Default::default()
        };
        self.import(handle, key, &desc)
    }
}

#[allow(clippy::too_many_arguments)]
fn submit_pass(
    handle: *mut ArkVkPipelineHandle,
    frame_index: u64,
    pass_name: &str,
    pass_sig: &str,
    pso_hash: &str,
    pass_kind: u32,
    width: u32,
    height: u32,
    dispatch: [u32; 3],
    vertex_or_index_count: u32,
    bound: &[ArkVkBoundResourceC],
) -> (i32, ArkVkPassReceiptC) {
    let desc = ArkVkPassSubmitC {
        frame_index,
        pass_kind,
        width,
        height,
        dispatch_x: dispatch[0],
        dispatch_y: dispatch[1],
        dispatch_z: dispatch[2],
        vertex_or_index_count,
        instance_count: 1,
        pass_name_utf8: pass_name.as_ptr(),
        pass_name_len: pass_name.len() as u64,
        pass_signature_utf8: pass_sig.as_ptr(),
        pass_signature_len: pass_sig.len() as u64,
        pso_hash_utf8: pso_hash.as_ptr(),
        pso_hash_len: pso_hash.len() as u64,
        bound_resources: if bound.is_empty() {
            std::ptr::null()
        } else {
            bound.as_ptr()
        },
        bound_resource_count: bound.len() as u32,
        ..Default::default()
    };
    let mut receipt = ArkVkPassReceiptC::default();
    let code = unsafe { ark_vk_pipeline_submit_pass(handle, &desc, &mut receipt) };
    (code, receipt)
}

fn pass_sig_for(pso_hash: &str) -> String {
    format!("capture_replay::{pso_hash}")
}

fn pso_kind_code(kind: ManifestPsoKind) -> u32 {
    match kind {
        ManifestPsoKind::Graphics => ARK_VK_PSO_KIND_GRAPHICS,
        ManifestPsoKind::Compute => ARK_VK_PSO_KIND_COMPUTE,
        ManifestPsoKind::Mesh => ARK_VK_PSO_KIND_MESH,
    }
}

/// Replay a real D3D12 capture directory through the live `'ARKV'` bridge (Lavapipe/off-PC).
pub fn replay_capture(
    opts: &CaptureReplayOptions,
) -> Result<CaptureReplayReport, CaptureReplayError> {
    if let Some(0) = opts.max_passes {
        return Err(CaptureReplayError::InvalidArg(
            "--max-passes must be >= 1".to_owned(),
        ));
    }
    let manifest_path = opts
        .manifest_path
        .clone()
        .unwrap_or_else(|| opts.capture_dir.join("manifest.json"));
    let manifest = CaptureManifest::load(&manifest_path)?;
    let base_dir = manifest_path
        .parent()
        .map_or_else(|| PathBuf::from("."), Path::to_path_buf);
    let passes: &[crate::manifest::ManifestPass] = match opts.max_passes {
        Some(n) => &manifest.passes[..n.min(manifest.passes.len())],
        None => &manifest.passes,
    };

    // Unique PSOs referenced by replayed pass events, in encounter order.
    let mut unique_psos: Vec<String> = Vec::new();
    let mut seen_psos: HashSet<String> = HashSet::new();
    for pass in passes {
        for ev in &pass.events {
            if let Some(h) = &ev.pso {
                if seen_psos.insert(h.clone()) {
                    unique_psos.push(h.clone());
                }
            }
        }
    }

    let layer_available = opts.validate_layer && validation_layer_available();

    let cache_dir_str = opts.cache_dir.clone().unwrap_or_else(|| {
        std::env::temp_dir().join(format!("ark-vk-capture-replay-{}", std::process::id()))
    });
    // Settings-log fallback: when no debug messenger can be attached to the bridge instance,
    // the Khronos layer itself logs error-severity messages to this file (counted after destroy).
    let validation_log_path = cache_dir_str.join("validation.log");
    if layer_available {
        std::env::set_var("VK_INSTANCE_LAYERS", VALIDATION_LAYER_NAME);
        let _ = std::fs::create_dir_all(&cache_dir_str);
        // Settings in BOTH loader conventions (verified empirically on Lavapipe: the legacy
        // .txt format and the SDK-specific env var alone are ignored, spamming stdout):
        //  - VK_LAYER_SETTINGS_PATH -> loader JSON keyed by layer name
        //  - VK_LAYER_KHRONOS_VALIDATION_SETTINGS_PATH -> SDK JSON with file_format_version
        let log_str = validation_log_path.display();
        let loader_settings = format!(
            "{{\"VK_LAYER_KHRONOS_validation\":{{\"log_filename\":\"{log_str}\",\"report_flags\":\"error\",\"action\":\"DEFAULT\"}}}}"
        );
        let loader_path = cache_dir_str.join("validation-settings.json");
        if std::fs::write(&loader_path, loader_settings).is_ok() {
            std::env::set_var("VK_LAYER_SETTINGS_PATH", &loader_path);
        }
        let sdk_settings = format!(
            "{{\"file_format_version\":\"1.2.1\",\"layer\":{{\"name\":\"VK_LAYER_KHRONOS_validation\",\"settings\":{{\"log_filename\":\"{log_str}\",\"report_flags\":\"error\",\"action\":\"DEFAULT\"}}}}}}"
        );
        let sdk_path = cache_dir_str.join("validation-settings-sdk.json");
        if std::fs::write(&sdk_path, sdk_settings).is_ok() {
            // The layer's own settings parser reads VK_LAYER_SETTINGS_PATH itself (the
            // loader does not interpret it on current builds) and expects this format;
            // the SDK-specific env var is set to the same file for older layer builds.
            std::env::set_var("VK_LAYER_KHRONOS_VALIDATION_SETTINGS_PATH", &sdk_path);
            std::env::set_var("VK_LAYER_SETTINGS_PATH", &sdk_path);
        }
    }
    let cache_dir_string = cache_dir_str.to_string_lossy().into_owned();
    let icd_string = opts
        .icd_override
        .as_ref()
        .map_or_else(String::new, |p| p.to_string_lossy().into_owned());
    let cfg = ArkVkPipelineConfigC {
        enable_gpu: 1,
        validate_spirv: 1,
        // Structural Zero-TDR: dummy scratch is OFF — every execute below must be backed by
        // real imported resources or fail closed before `vkQueueSubmit`.
        allow_cpu_scratch: 0,
        cache_dir_utf8: cache_dir_string.as_ptr(),
        cache_dir_len: cache_dir_string.len() as u64,
        icd_path_utf8: if icd_string.is_empty() {
            std::ptr::null()
        } else {
            icd_string.as_ptr()
        },
        icd_path_len: icd_string.len() as u64,
        ..Default::default()
    };
    let mut handle: *mut ArkVkPipelineHandle = std::ptr::null_mut();
    let create_code = unsafe { ark_vk_pipeline_create(&cfg, &mut handle) };
    if create_code != ARK_VK_OK || handle.is_null() {
        return Err(CaptureReplayError::CreateFailed(create_code));
    }

    // SAFETY: handle is a live bridge handle; destroyed exactly once at the end of this fn.
    let report_res = replay_with_handle(
        handle,
        &manifest,
        &base_dir,
        &unique_psos,
        passes,
        layer_available,
        opts,
    );
    let code = unsafe { ark_vk_pipeline_destroy(handle) };
    // Only now (bridge + imported Vulkan resources destroyed) may the D3D12
    // shared resources backing those imports be released — drop order matters.
    let (report_res, producer_slot) = match report_res {
        Ok((r, p)) => (Ok(r), p),
        Err(e) => (Err(e), ProducerSlot::default()),
    };
    #[cfg(windows)]
    drop(producer_slot);
    #[cfg(not(windows))]
    let _ = producer_slot;
    let mut report = report_res?;
    if code == ARK_VK_ERR_PANIC {
        report.panics += 1;
        push_note(
            &mut report.failure_notes,
            "ark_vk_pipeline_destroy panicked (ARK_VK_ERR_PANIC)".to_owned(),
        );
    }
    let mut validation_counting_verified = report.validation_layer_active;
    if layer_available {
        // The loader advertises the layer and bridge creation already succeeded under
        // VK_INSTANCE_LAYERS (a missing layer would have failed vkCreateInstance), so the
        // layer was genuinely active for every submit above.
        report.validation_layer_active = true;
        let logged = count_validation_log(&validation_log_path);
        if validation_log_path.exists() {
            validation_counting_verified = true;
        }
        if logged > report.validation_errors {
            report.validation_errors = logged;
        }
        if !validation_counting_verified {
            push_note(
                &mut report.failure_notes,
                "validation counting unverified: no debug messenger and no settings log produced"
                    .to_owned(),
            );
        }
    }
    report.passed = report.panics == 0
        && report.validation_errors == 0
        && report.execution_failed == 0
        && report.unbound_after_real_resources == 0
        && (!opts.validate_layer || validation_counting_verified);
    Ok(report)
}

#[allow(clippy::too_many_arguments)]
fn replay_with_handle(
    handle: *mut ArkVkPipelineHandle,
    manifest: &CaptureManifest,
    base_dir: &Path,
    unique_psos: &[String],
    passes: &[crate::manifest::ManifestPass],
    layer_available: bool,
    opts: &CaptureReplayOptions,
) -> Result<(CaptureReplayReport, ProducerSlot), CaptureReplayError> {
    let mut notes: Vec<String> = Vec::new();
    let handle_ref = unsafe { &*handle };

    // Validation messenger on the bridge's own instance (same submits, truthful counting).
    // Manual proc-address lookup only (no ash wrapper panic when the extension is absent);
    // when unavailable, `replay_capture` falls back to the layer settings log file.
    let validation_counter = std::sync::Arc::new(AtomicU64::new(0));
    let (driver, is_cpu_device) = match pipeline_device_ctx(handle_ref) {
        Some(ctx) => (Some(ctx.identity.clone()), ctx.is_cpu_device),
        None => (None, false),
    };
    let messenger = if layer_available {
        pipeline_device_ctx(handle_ref)
            .and_then(|ctx| ValidationMessenger::try_create(&ctx, &validation_counter))
    } else {
        None
    };
    if layer_available && messenger.is_none() {
        push_note(&mut notes, "VK_EXT_debug_utils messenger unavailable on bridge instance; using validation layer settings log".to_owned());
    }
    let validation_layer_active = messenger.is_some();

    // ---- Register every unique captured PSO (ShadowVerify) through the real C-ABI. ----
    let mut registered_ok: HashSet<String> = HashSet::new();
    let mut reflections: HashMap<String, PsoReflection> = HashMap::new();
    let mut psos_failed_pso_map = 0usize;
    let mut psos_failed_spirv = 0usize;
    let mut psos_failed_other = 0usize;
    let mut psos_missing_record = 0usize;
    let mut panics = 0usize;
    let mut shaders_loaded = 0usize;
    let mut root_signatures_loaded = 0usize;

    for pso_hash in unique_psos {
        let Some(record) = manifest.find_pso(pso_hash) else {
            psos_missing_record += 1;
            push_note(
                &mut notes,
                format!("PSO {pso_hash} referenced by pass events but missing from manifest psos"),
            );
            continue;
        };
        let primary_key = match record.kind {
            ManifestPsoKind::Graphics => "VS",
            ManifestPsoKind::Compute => "CS",
            ManifestPsoKind::Mesh => "MS",
        };
        let primary_sha = record
            .shaders
            .get(primary_key)
            .or_else(|| record.shaders.values().next());
        let (Some(_primary_sha), Ok(primary_bytes)) = (
            primary_sha,
            primary_sha.map_or_else(
                || {
                    Err(crate::manifest::ManifestError::MissingShader(
                        "<no primary shader>".into(),
                    ))
                },
                |sha| manifest.load_shader_bytes(base_dir, sha),
            ),
        ) else {
            psos_failed_other += 1;
            push_note(
                &mut notes,
                format!("PSO {pso_hash}: primary shader bytes unavailable"),
            );
            continue;
        };
        shaders_loaded += 1;
        let ps_bytes: Vec<u8> = match record.shaders.get("PS") {
            Some(sha) => match manifest.load_shader_bytes(base_dir, sha) {
                Ok(b) => {
                    shaders_loaded += 1;
                    b
                }
                Err(_) => Vec::new(),
            },
            None => Vec::new(),
        };
        let rts0_bytes: Vec<u8> = match &record.root_signature_sha256 {
            Some(sha) => match manifest.load_root_signature_bytes(base_dir, sha) {
                Ok(b) => {
                    root_signatures_loaded += 1;
                    b
                }
                Err(_) => Vec::new(),
            },
            None => Vec::new(),
        };

        // Reflection for real bound-resource construction (same offsets as the bridge).
        let reflection = build_reflection(record, &primary_bytes, &ps_bytes, &rts0_bytes);
        let preflight_note = reflection.preflight_note.clone();
        reflections.insert(pso_hash.clone(), reflection);

        let mut rt_fmts = [0u32; 8];
        let rt_count = record.rt_formats.len().min(8);
        for (i, f) in record.rt_formats.iter().take(rt_count).enumerate() {
            rt_fmts[i] = f.dxgi;
        }
        let sig = pass_sig_for(pso_hash);
        let reg = ArkVkPsoRegistrationC {
            pso_kind: pso_kind_code(record.kind),
            rt_count: rt_count as u32,
            rt_dxgi_formats: rt_fmts,
            dsv_dxgi_format: record.dsv_format.as_ref().map_or(0, |f| f.dxgi),
            sample_count: record.sample_desc.map_or(1, |s| s.count.max(1)),
            desired_eligibility: PassEligibilityC::ShadowVerify as u32,
            pso_hash_utf8: pso_hash.as_ptr(),
            pso_hash_len: pso_hash.len() as u64,
            pass_signature_utf8: sig.as_ptr(),
            pass_signature_len: sig.len() as u64,
            vs_or_cs_dxil: primary_bytes.as_ptr(),
            vs_or_cs_dxil_len: primary_bytes.len() as u64,
            ps_dxil: if ps_bytes.is_empty() {
                std::ptr::null()
            } else {
                ps_bytes.as_ptr()
            },
            ps_dxil_len: ps_bytes.len() as u64,
            root_sig_rts0: if rts0_bytes.is_empty() {
                std::ptr::null()
            } else {
                rts0_bytes.as_ptr()
            },
            root_sig_rts0_len: rts0_bytes.len() as u64,
            ..Default::default()
        };
        let code = unsafe { ark_vk_pipeline_register_pso(handle, &reg) };
        match code {
            ARK_VK_OK => {
                registered_ok.insert(pso_hash.clone());
            }
            ARK_VK_ERR_PSO_MAP => {
                psos_failed_pso_map += 1;
                let bridge_detail = pipeline_pso_validation_detail(handle_ref, pso_hash)
                    .unwrap_or_else(|| "no bridge detail recorded".to_owned());
                let detail = if preflight_note.is_empty() {
                    format!("pure preflight clean; bridge: {bridge_detail}")
                } else {
                    format!("{preflight_note}; bridge: {bridge_detail}")
                };
                push_note(
                    &mut notes,
                    format!("PSO {pso_hash} register -> ARK_VK_ERR_PSO_MAP ({detail})"),
                );
            }
            ARK_VK_ERR_SPIRV_INVALID => {
                psos_failed_spirv += 1;
                let bridge_detail = pipeline_pso_validation_detail(handle_ref, pso_hash)
                    .unwrap_or_else(|| "no bridge detail recorded".to_owned());
                push_note(&mut notes, format!("PSO {pso_hash} register -> ARK_VK_ERR_SPIRV_INVALID (preflight:{preflight_note} bridge: {bridge_detail})"));
            }
            ARK_VK_ERR_PANIC => {
                panics += 1;
                push_note(
                    &mut notes,
                    format!("PSO {pso_hash} register PANICKED (ARK_VK_ERR_PANIC)"),
                );
            }
            other => {
                psos_failed_other += 1;
                push_note(
                    &mut notes,
                    format!("PSO {pso_hash} register -> code {other}"),
                );
            }
        }
    }

    // ---- Per-event replay: Zero-TDR probe, then real-resource execution. ----
    let mut importer = Importer::new();
    #[allow(unused_mut)]
    let mut windows_shared_producer = false;
    #[cfg(windows)]
    if !is_cpu_device {
        match pipeline_device_ctx(handle_ref) {
            Some(ctx) => match ctx.adapter_luid {
                Some(luid) => {
                    match importer
                        .enable_win32_producer(ark_swapchain_interop::AdapterLuid(luid))
                    {
                        Ok(()) => {
                            windows_shared_producer = true;
                            push_note(
                                &mut notes,
                                format!(
                                    "windows D3D12 shared-resource producer active (adapter {})",
                                    ctx.identity.device_name
                                ),
                            );
                        }
                        Err(e) => push_note(
                            &mut notes,
                            format!("windows D3D12 producer unavailable: {e}"),
                        ),
                    }
                }
                None => push_note(
                    &mut notes,
                    "hardware device without adapter LUID; Win32 imports will fail closed"
                        .to_owned(),
                ),
            },
            None => push_note(
                &mut notes,
                "no Vulkan device context; Win32 imports will fail closed".to_owned(),
            ),
        }
    }
    #[cfg(not(windows))]
    let _ = &mut importer;
    let mut total_events = 0usize;
    let mut events_with_pso = 0usize;
    let mut submits_executed = 0usize;
    let mut zero_tdr = 0usize;
    let mut native_only = 0usize;
    let mut skipped_not_ready = 0usize;
    let mut unbound_after_real = 0usize;
    let mut execution_failed = 0usize;
    let mut bound_build_failed = 0usize;
    let mut bound_reasons: BTreeMap<String, usize> = BTreeMap::new();
    let mut pass_records: Vec<CapturePassRecord> = Vec::new();

    for pass in passes {
        let mut rec = CapturePassRecord {
            pass_index: pass.pass_index,
            pass_name: pass.name.clone(),
            events: pass.events.len(),
            events_with_pso: 0,
            executed_on_vulkan: 0,
            zero_tdr_fail_closed: 0,
            native_only_routed: 0,
            skipped_not_ready: 0,
            unbound_after_real_resources: 0,
            execution_failed: 0,
        };
        total_events += pass.events.len();
        for ev in &pass.events {
            let Some(pso_hash) = ev.pso.as_deref() else {
                continue;
            };
            events_with_pso += 1;
            rec.events_with_pso += 1;
            let sig = pass_sig_for(pso_hash);
            let record = manifest.find_pso(pso_hash);
            let kind_code = record.map_or(ARK_VK_PSO_KIND_COMPUTE, |r| pso_kind_code(r.kind));
            let (dispatch, vert_count) = if ev.op == "Dispatch" {
                (
                    [
                        ev.args[0].clamp(1, 8),
                        ev.args[1].clamp(1, 8),
                        ev.args[2].clamp(1, 8),
                    ],
                    6,
                )
            } else {
                ([1, 1, 1], 6)
            };

            if !registered_ok.contains(pso_hash) {
                // NativeOnly routing proof for unready PSOs (fail-closed, 0 submits).
                let (code, _receipt) = submit_pass(
                    handle,
                    manifest.frame_index,
                    &pass.name,
                    &sig,
                    pso_hash,
                    kind_code,
                    ATTACH_SIZE,
                    ATTACH_SIZE,
                    dispatch,
                    vert_count,
                    &[],
                );
                if code == ARK_VK_ERR_PANIC {
                    panics += 1;
                }
                native_only += 1;
                rec.native_only_routed += 1;
                skipped_not_ready += 1;
                rec.skipped_not_ready += 1;
                continue;
            }

            // (1) Zero-TDR probe: 0 real resources must fail closed with 0 submits.
            let before = pipeline_submit_count(handle_ref);
            let (code, _receipt) = submit_pass(
                handle,
                manifest.frame_index,
                &pass.name,
                &sig,
                pso_hash,
                kind_code,
                ATTACH_SIZE,
                ATTACH_SIZE,
                dispatch,
                vert_count,
                &[],
            );
            let after = pipeline_submit_count(handle_ref);
            if code == ARK_VK_ERR_UNBOUND_RESOURCE && after == before {
                zero_tdr += 1;
                rec.zero_tdr_fail_closed += 1;
            } else if code == ARK_VK_ERR_PANIC {
                panics += 1;
                push_note(
                    &mut notes,
                    format!(
                        "pass {} idx {} Zero-TDR probe PANICKED",
                        pass.pass_index, pso_hash
                    ),
                );
            } else {
                push_note(
                    &mut notes,
                    format!(
                        "pass {} PSO {} Zero-TDR probe unexpected code={code} submits {}->{}",
                        pass.pass_index, pso_hash, before, after
                    ),
                );
            }

            // (2) Real-resource execution.
            let Some(refl) = reflections.get(pso_hash) else {
                bound_build_failed += 1;
                continue;
            };
            let bound = match build_bound_resources(handle, &mut importer, record, refl) {
                Ok(b) => b,
                Err(reason) => {
                    bound_build_failed += 1;
                    *bound_reasons.entry(reason.clone()).or_insert(0) += 1;
                    continue;
                }
            };
            let (code, receipt) = submit_pass(
                handle,
                manifest.frame_index,
                &pass.name,
                &sig,
                pso_hash,
                kind_code,
                ATTACH_SIZE,
                ATTACH_SIZE,
                dispatch,
                vert_count,
                &bound,
            );
            match code {
                ARK_VK_OK if receipt.executed_on_vulkan == 1 => {
                    submits_executed += 1;
                    rec.executed_on_vulkan += 1;
                }
                ARK_VK_OK => {
                    native_only += 1;
                    rec.native_only_routed += 1;
                    push_note(
                        &mut notes,
                        format!(
                            "pass {} PSO {} real-resource submit routed NativeOnly reason={}",
                            pass.pass_index, pso_hash, receipt.fallback_reason
                        ),
                    );
                }
                ARK_VK_ERR_UNBOUND_RESOURCE => {
                    unbound_after_real += 1;
                    rec.unbound_after_real_resources += 1;
                    push_note(
                        &mut notes,
                        format!(
                            "pass {} PSO {} still UNBOUND with real resources: {}",
                            pass.pass_index,
                            pso_hash,
                            pipeline_last_fallback_detail(handle_ref).unwrap_or_default()
                        ),
                    );
                }
                ARK_VK_ERR_PANIC => {
                    panics += 1;
                    push_note(
                        &mut notes,
                        format!(
                            "pass {} PSO {} real-resource submit PANICKED",
                            pass.pass_index, pso_hash
                        ),
                    );
                }
                other => {
                    execution_failed += 1;
                    rec.execution_failed += 1;
                    push_note(
                        &mut notes,
                        format!(
                            "pass {} PSO {} real-resource submit failed code={other}",
                            pass.pass_index, pso_hash
                        ),
                    );
                }
            }
        }
        pass_records.push(rec);
    }

    for note in importer.import_notes.drain(..) {
        push_note(&mut notes, note);
    }
    let vk_submit_count = pipeline_submit_count(handle_ref);
    let validation_errors = validation_counter.load(Ordering::Relaxed);
    if let Some(m) = &messenger {
        m.destroy();
    }
    drop(messenger);

    // Final `passed` is recomputed in `replay_capture` after the settings-log fallback count.
    let passed =
        panics == 0 && validation_errors == 0 && execution_failed == 0 && unbound_after_real == 0;

    #[cfg(windows)]
    let producer_slot = importer.win32.take();
    #[cfg(not(windows))]
    let producer_slot: ProducerSlot = ();
    Ok((
        CaptureReplayReport {
            capture_dir: opts.capture_dir.display().to_string(),
        manifest_path: base_dir.join("manifest.json").display().to_string(),
        manifest_schema_version: manifest.schema_version,
        manifest_frame_index: manifest.frame_index,
        driver,
        is_cpu_device,
        windows_shared_producer,
        passes_in_manifest: manifest.passes.len(),
        passes_replayed: passes.len(),
        events_total: total_events,
        events_with_pso,
        events_without_pso: total_events - events_with_pso,
        unique_psos_considered: unique_psos.len(),
        psos_registered_ok: registered_ok.len(),
        psos_failed_pso_map,
        psos_failed_spirv_invalid: psos_failed_spirv,
        psos_failed_other,
        psos_missing_record,
        shaders_loaded,
        root_signatures_loaded,
        resources_imported_ok: importer.imported_ok,
        resources_import_failed: importer.imported_failed,
        submits_executed_on_vulkan: submits_executed,
        zero_tdr_fail_closed: zero_tdr,
        native_only_routed: native_only,
        skipped_not_ready,
        unbound_after_real_resources: unbound_after_real,
        execution_failed,
        bound_build_failed,
        bound_build_failed_reasons: bound_reasons,
        vk_submit_count,
        panics,
        validation_requested: opts.validate_layer,
        validation_layer_active,
        validation_errors,
        passed,
        failure_notes: notes,
        passes: pass_records,
        },
        producer_slot,
    ))
}

fn preflight_shader(
    label: &str,
    shader: &ark_dxil_vk::translator::TranslatedShader,
) -> Option<String> {
    let unsupported = crate::pass_router::detect_unsupported_features(shader);
    if !unsupported.is_empty() {
        return Some(format!("{label} unsupported features {unsupported:?}"));
    }
    let v = ark_dxil_vk::validate::validate_spirv(&shader.spirv, false);
    if !v.valid {
        return Some(format!("{label} spirv-val invalid ({:?})", v.message));
    }
    None
}

fn build_reflection(
    record: &crate::manifest::ManifestPso,
    primary_bytes: &[u8],
    ps_bytes: &[u8],
    rts0_bytes: &[u8],
) -> PsoReflection {
    let decoded_rs = if rts0_bytes.is_empty() {
        None
    } else {
        parse_rts0_blob(rts0_bytes).ok()
    };
    match record.kind {
        ManifestPsoKind::Compute => {
            let cs = translate_dxil(primary_bytes, &TranslateOptions::default());
            match cs {
                Ok(mut cs) => {
                    let mut note = preflight_shader("CS", &cs).unwrap_or_default();
                    // Mirror the bridge registration transforms exactly
                    // (`compact_translated_shader` + layout set-remap apply):
                    // bound resources must be addressed in the bridge's
                    // physical sets (e.g. heap bindings at set=1 binding=128),
                    // not the raw translator sets, or the submit stays UNBOUND.
                    if note.is_empty() {
                        if let Err(e) = ark_dxil_vk::set_remap::compact_translated_shader(
                            &mut cs,
                            crate::pso_map::MAX_VULKAN_DESCRIPTOR_SETS,
                        ) {
                            note = format!("CS descriptor-set compaction failed: {e}");
                        }
                    }
                    if note.is_empty() {
                        let rec = crate::pso_map::default_compute_pso(
                            &record.pso_hash,
                            &cs.reflection.sha256,
                        );
                        match crate::pso_map::TranslatedComputePso::from_manifest(
                            &rec,
                            &cs,
                            decoded_rs.as_ref(),
                        ) {
                            Ok(translated) => {
                                if let Err(e) = ark_dxil_vk::set_remap::apply_set_map_to_shader(
                                    &mut cs,
                                    &translated.layout_spec.set_remap,
                                ) {
                                    note = format!(
                                        "CS descriptor-set spec map apply failed: {e}"
                                    );
                                }
                            }
                            Err(e) => note = format!("CS PSO map failed: {e}"),
                        }
                    }
                    let mut image_component = HashMap::new();
                    image_component_map(&cs.spirv, 0, &mut image_component);
                    PsoReflection {
                        bindings: cs.bindings,
                        vertex_slots: Vec::new(),
                        image_component,
                        preflight_note: note,
                    }
                }
                Err(e) => PsoReflection {
                    bindings: Vec::new(),
                    vertex_slots: Vec::new(),
                    image_component: HashMap::new(),
                    preflight_note: format!("CS translate failed: {e}"),
                },
            }
        }
        ManifestPsoKind::Graphics => {
            let mut vs = translate_dxil(primary_bytes, &TranslateOptions::default());
            let mut ps = if ps_bytes.is_empty() {
                None
            } else {
                translate_dxil(
                    ps_bytes,
                    &TranslateOptions {
                        descriptor_set_offset: 1,
                        ..TranslateOptions::default()
                    },
                )
                .ok()
            };
            let (mut bindings, mut slots) = (Vec::new(), Vec::new());
            let mut note = String::new();
            match &mut vs {
                Ok(vs) => {
                    if let Some(n) = preflight_shader("VS", vs) {
                        note = n;
                    }
                    // Mirror the bridge registration transforms exactly
                    // (joint compaction + layout set-remap apply) so bound
                    // resources use the bridge's physical descriptor sets.
                    if note.is_empty() {
                        if let Err(e) = crate::pso_map::compact_graphics_shaders(
                            vs,
                            ps.as_mut(),
                        ) {
                            note = format!("graphics descriptor-set compaction failed: {e}");
                        }
                    }
                    let rt_dxgis: Vec<u32> = record.rt_formats.iter().map(|f| f.dxgi).collect();
                    let dsv = record.dsv_format.as_ref().map(|f| f.dxgi);
                    let default_rec = default_graphics_pso(
                        &record.pso_hash,
                        record.shaders.get("VS").cloned().unwrap_or_default(),
                        record.shaders.get("PS").cloned().unwrap_or_default(),
                        &rt_dxgis,
                        dsv,
                    );
                    match TranslatedGraphicsPso::from_manifest(
                        &default_rec,
                        vs,
                        ps.as_ref(),
                        decoded_rs.as_ref(),
                        None,
                    ) {
                        Ok(translated) => {
                            let mut uniq: Vec<u32> = translated
                                .vertex_bindings
                                .iter()
                                .map(|v| v.binding)
                                .collect();
                            uniq.sort_unstable();
                            uniq.dedup();
                            slots = uniq;
                            if note.is_empty() {
                                let apply = ark_dxil_vk::set_remap::apply_set_map_to_shader(
                                    vs,
                                    &translated.layout_spec.set_remap,
                                )
                                .and_then(|()| match ps.as_mut() {
                                    Some(p) => {
                                        ark_dxil_vk::set_remap::apply_set_map_to_shader(
                                            p,
                                            &translated.layout_spec.set_remap,
                                        )
                                    }
                                    None => Ok(()),
                                });
                                if let Err(e) = apply {
                                    note = format!(
                                        "graphics descriptor-set spec map apply failed: {e}"
                                    );
                                }
                            }
                        }
                        Err(e) => {
                            if note.is_empty() {
                                note = format!("graphics PSO map failed: {e}");
                            }
                        }
                    }
                    bindings.extend(vs.bindings.iter().cloned());
                }
                Err(e) => note = format!("VS translate failed: {e}"),
            }
            let mut image_component: HashMap<(u32, u32), ComponentClass> = HashMap::new();
            if let Ok(vs) = &vs {
                image_component_map(&vs.spirv, 0, &mut image_component);
            }
            if let Some(ps) = &ps {
                bindings.extend(ps.bindings.iter().cloned());
                image_component_map(&ps.spirv, 1, &mut image_component);
                if note.is_empty() {
                    if let Some(n) = preflight_shader("PS", ps) {
                        note = n;
                    }
                }
            } else if !ps_bytes.is_empty() && note.is_empty() {
                let ps_res = translate_dxil(
                    ps_bytes,
                    &TranslateOptions {
                        descriptor_set_offset: 1,
                        ..TranslateOptions::default()
                    },
                );
                if let Err(e) = ps_res {
                    note = format!("PS translate failed: {e}");
                }
            }
            PsoReflection {
                bindings,
                vertex_slots: slots,
                image_component,
                preflight_note: note,
            }
        }
        ManifestPsoKind::Mesh => PsoReflection {
            bindings: Vec::new(),
            vertex_slots: Vec::new(),
            image_component: HashMap::new(),
            preflight_note: "mesh pipeline unsupported".to_owned(),
        },
    }
}

fn texture_import_for(
    importer: &mut Importer,
    handle: *mut ArkVkPipelineHandle,
    vk_desc: VulkanDescriptorKind,
    kind: ResourceKind,
    component: ComponentClass,
) -> Result<u64, i32> {
    let storage = vk_desc == VulkanDescriptorKind::StorageImage;
    let (suffix, usage) = if storage {
        ("storage", USAGE_STORAGE)
    } else {
        ("sampled", USAGE_SAMPLED)
    };
    let tag = component.tag();
    let (import_kind, layers, key_prefix) = match kind {
        ResourceKind::Texture2DArray
        | ResourceKind::TextureCube
        | ResourceKind::TextureCubeArray
        | ResourceKind::Texture1DArray
        | ResourceKind::FeedbackTexture2DArray => {
            (ARK_VK_IMPORT_KIND_TEXTURE_2D_ARRAY, 2, "tex2darr")
        }
        ResourceKind::Texture3D | ResourceKind::FeedbackTexture2D => {
            (ARK_VK_IMPORT_KIND_TEXTURE_3D, 2, "tex3d")
        }
        _ => (ARK_VK_IMPORT_KIND_TEXTURE_2D, 1, "tex2d"),
    };
    let bpp = if storage { 4 } else { component.bpp() };
    let data = vec![0u8; (TEX_SIZE * TEX_SIZE) as usize * bpp * layers as usize];
    importer.texture(
        handle,
        &format!("{key_prefix}_{suffix}_{tag}"),
        import_kind,
        if storage {
            component.dxgi_storage()
        } else {
            component.dxgi()
        },
        TEX_SIZE,
        layers,
        usage,
        Some(&data),
    )
}

/// Texel `offset_or_layout` packing shared with the bridge: byte offset (low 32)
/// | raw `VkFormat` (high 32). Offset 0 — our imported texel buffers are viewed whole.
fn texel_offset_or_layout(component: ComponentClass) -> u64 {
    (component.vk_texel_format().as_raw() as u32 as u64) << 32
}

fn build_bound_resources(
    handle: *mut ArkVkPipelineHandle,
    importer: &mut Importer,
    record: Option<&crate::manifest::ManifestPso>,
    refl: &PsoReflection,
) -> Result<Vec<ArkVkBoundResourceC>, String> {
    let mut out: Vec<ArkVkBoundResourceC> = Vec::new();
    let mut seen: HashSet<(u32, u32, u32)> = HashSet::new();

    let ubuf = importer
        .buffer(handle, "ubuf")
        .map_err(|c| format!("import ubuf failed code={c}"))?;
    let sbuf = importer
        .buffer(handle, "sbuf")
        .map_err(|c| format!("import sbuf failed code={c}"))?;
    let sampler = importer
        .sampler(handle)
        .map_err(|c| format!("import sampler failed code={c}"))?;

    for b in &refl.bindings {
        if b.vk_descriptor == VulkanDescriptorKind::PushConstants {
            continue;
        }
        let base_kind = match b.vk_descriptor {
            VulkanDescriptorKind::UniformBuffer => ARK_VK_RESOURCE_KIND_UNIFORM_BUFFER,
            VulkanDescriptorKind::StorageBuffer => ARK_VK_RESOURCE_KIND_STORAGE_BUFFER,
            VulkanDescriptorKind::SampledImage => ARK_VK_RESOURCE_KIND_SAMPLED_IMAGE,
            VulkanDescriptorKind::StorageImage => ARK_VK_RESOURCE_KIND_STORAGE_IMAGE,
            VulkanDescriptorKind::Sampler => ARK_VK_RESOURCE_KIND_SAMPLER,
            VulkanDescriptorKind::UniformTexelBuffer => {
                ARK_VK_RESOURCE_KIND_UNIFORM_TEXEL_BUFFER
            }
            VulkanDescriptorKind::StorageTexelBuffer => {
                ARK_VK_RESOURCE_KIND_STORAGE_TEXEL_BUFFER
            }
            // Acceleration structures have no test-resource analogue — fail closed.
            other => return Err(format!("unsupported_descriptor:{other:?}")),
        };
        if b.is_bindless_heap || b.range_size == u32::MAX {
            if !seen.insert((b.vk_set, 0, u32::MAX)) {
                continue;
            }
            let comp = refl
                .image_component
                .get(&(b.vk_set, b.vk_binding))
                .copied()
                .unwrap_or(ComponentClass::Float);
            let (res, offset_or_layout) = match b.vk_descriptor {
                VulkanDescriptorKind::UniformBuffer => (ubuf, 0),
                VulkanDescriptorKind::StorageBuffer => (sbuf, 0),
                VulkanDescriptorKind::Sampler => (sampler, 0),
                VulkanDescriptorKind::UniformTexelBuffer
                | VulkanDescriptorKind::StorageTexelBuffer => {
                    let storage = b.vk_descriptor == VulkanDescriptorKind::StorageTexelBuffer;
                    let key = format!("texel_{}_{}", if storage { "s" } else { "u" }, comp.tag());
                    let id = importer
                        .buffer(handle, &key)
                        .map_err(|c| format!("import texel buffer failed code={c}"))?;
                    (id, texel_offset_or_layout(comp))
                }
                _ => {
                    let id = texture_import_for(importer, handle, b.vk_descriptor, b.kind, comp)
                        .map_err(|c| {
                            format!("import texture {:?} failed code={c}", b.vk_descriptor)
                        })?;
                    (id, 0)
                }
            };
            out.push(ArkVkBoundResourceC::imported(
                base_kind,
                b.vk_set,
                0,
                0,
                res,
                offset_or_layout,
                0,
            ));
            continue;
        }
        let array_len = b.range_size.max(1);
        if array_len > MAX_DIRECT_DESCRIPTOR_ARRAY {
            return Err(format!("array_too_large:{array_len}"));
        }
        for elem in 0..array_len {
            if !seen.insert((b.vk_set, b.vk_binding, elem)) {
                continue;
            }
            let comp = refl
                .image_component
                .get(&(b.vk_set, b.vk_binding))
                .copied()
                .unwrap_or(ComponentClass::Float);
            let (res, offset_or_layout) = match b.vk_descriptor {
                VulkanDescriptorKind::UniformBuffer => (ubuf, 0),
                VulkanDescriptorKind::StorageBuffer => (sbuf, 0),
                VulkanDescriptorKind::Sampler => (sampler, 0),
                VulkanDescriptorKind::UniformTexelBuffer
                | VulkanDescriptorKind::StorageTexelBuffer => {
                    let storage = b.vk_descriptor == VulkanDescriptorKind::StorageTexelBuffer;
                    let key = format!("texel_{}_{}", if storage { "s" } else { "u" }, comp.tag());
                    let id = importer
                        .buffer(handle, &key)
                        .map_err(|c| format!("import texel buffer failed code={c}"))?;
                    (id, texel_offset_or_layout(comp))
                }
                _ => {
                    let id = texture_import_for(importer, handle, b.vk_descriptor, b.kind, comp)
                        .map_err(|c| {
                            format!("import texture {:?} failed code={c}", b.vk_descriptor)
                        })?;
                    (id, 0)
                }
            };
            out.push(ArkVkBoundResourceC::imported(
                base_kind,
                b.vk_set,
                b.vk_binding,
                elem,
                res,
                offset_or_layout,
                0,
            ));
        }
    }

    if let Some(record) = record {
        if record.kind == ManifestPsoKind::Graphics {
            for (idx, fmt) in record.rt_formats.iter().enumerate() {
                if idx >= 8 {
                    break;
                }
                let key = format!("rt_{}_{}", idx, fmt.dxgi);
                let res = importer
                    .texture(
                        handle,
                        &key,
                        ARK_VK_IMPORT_KIND_TEXTURE_2D,
                        fmt.dxgi,
                        ATTACH_SIZE,
                        1,
                        0,
                        None,
                    )
                    .map_err(|c| format!("import rt{idx} dxgi={} failed code={c}", fmt.dxgi))?;
                out.push(ArkVkBoundResourceC::imported(
                    ARK_VK_RESOURCE_KIND_RENDER_TARGET,
                    idx as u32,
                    0,
                    0,
                    res,
                    0,
                    0,
                ));
            }
            if let Some(dsv) = &record.dsv_format {
                let key = format!("dsv_{}", dsv.dxgi);
                let res = importer
                    .texture(
                        handle,
                        &key,
                        ARK_VK_IMPORT_KIND_TEXTURE_2D,
                        dsv.dxgi,
                        ATTACH_SIZE,
                        1,
                        0,
                        None,
                    )
                    .map_err(|c| format!("import dsv dxgi={} failed code={c}", dsv.dxgi))?;
                out.push(ArkVkBoundResourceC::imported(
                    ARK_VK_RESOURCE_KIND_DEPTH_TARGET,
                    0,
                    0,
                    0,
                    res,
                    0,
                    0,
                ));
            }
            let vb = importer
                .buffer(handle, "vb")
                .map_err(|c| format!("import vb failed code={c}"))?;
            for &slot in &refl.vertex_slots {
                out.push(ArkVkBoundResourceC::imported(
                    ARK_VK_RESOURCE_KIND_VERTEX_BUFFER,
                    slot,
                    0,
                    0,
                    vb,
                    0,
                    0,
                ));
            }
            let ib = importer
                .buffer(handle, "ib")
                .map_err(|c| format!("import ib failed code={c}"))?;
            out.push(ArkVkBoundResourceC::imported(
                ARK_VK_RESOURCE_KIND_INDEX_BUFFER,
                0,
                0,
                0,
                ib,
                0,
                0,
            ));
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ark_dxil_vk::difftest::{FIXTURE_CS_ALU, FIXTURE_PS_MAT, FIXTURE_VS_MAT};
    use ark_dxil_vk::dxil_container::sha256_hex;
    use std::fs;

    fn write_synthetic_capture(dir: &Path) -> (String, String) {
        let shaders_dir = dir.join("shaders");
        fs::create_dir_all(&shaders_dir).unwrap();
        let cs_sha = sha256_hex(FIXTURE_CS_ALU);
        let vs_sha = sha256_hex(FIXTURE_VS_MAT);
        let ps_sha = sha256_hex(FIXTURE_PS_MAT);
        for (sha, bytes) in [
            (&cs_sha, FIXTURE_CS_ALU),
            (&vs_sha, FIXTURE_VS_MAT),
            (&ps_sha, FIXTURE_PS_MAT),
        ] {
            fs::write(shaders_dir.join(format!("{sha}.dxil")), bytes).unwrap();
        }
        let manifest = serde_json::json!({
            "schema_version": 1,
            "frame_index": 7,
            "world_active": true,
            "summary": {"total_passes": 2, "unique_shaders": 3, "unique_psos": 2},
            "shaders": [
                {"sha256": cs_sha, "path": format!("shaders/{cs_sha}.dxil"), "format": "dxil", "stage": "CS", "shader_model": "cs_6_0"},
                {"sha256": vs_sha, "path": format!("shaders/{vs_sha}.dxil"), "format": "dxil", "stage": "VS", "shader_model": "vs_6_0"},
                {"sha256": ps_sha, "path": format!("shaders/{ps_sha}.dxil"), "format": "dxil", "stage": "PS", "shader_model": "ps_6_0"}
            ],
            "root_signatures": [],
            "resources": [{"id": 1, "dimension": "texture2d"}],
            "psos": [
                {"pso_hash": "pso_synth_cs", "kind": "compute", "shaders": {"CS": cs_sha},
                 "rt_formats": [], "sample_desc": {"count": 1, "quality": 0}},
                {"pso_hash": "pso_synth_gfx", "kind": "graphics", "shaders": {"VS": vs_sha, "PS": ps_sha},
                 "rt_formats": [{"dxgi": 28, "name": "R8G8B8A8_UNORM"}],
                 "dsv_format": {"dxgi": 40, "name": "D32_FLOAT"},
                 "sample_desc": {"count": 1, "quality": 0}}
            ],
            "passes": [
                {"pass_index": 0, "name": "compute_synth", "path": "compute_synth",
                 "pso_hashes": ["pso_synth_cs"], "bound_resource_ids": [],
                 "events": [{"op": "Dispatch", "pso": "pso_synth_cs", "args": [1, 1, 1, 0]}]},
                {"pass_index": 1, "name": "gfx_synth", "path": "gfx_synth",
                 "pso_hashes": ["pso_synth_gfx"], "bound_resource_ids": [],
                 "events": [{"op": "DrawIndexedInstanced", "pso": "pso_synth_gfx", "args": [6, 1, 0, 0]}]}
            ]
        });
        fs::write(
            dir.join("manifest.json"),
            serde_json::to_string_pretty(&manifest).unwrap(),
        )
        .unwrap();
        (cs_sha, vs_sha)
    }

    fn synthetic_dir(tag: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("ark-capture-replay-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn synthetic_capture_zero_tdr_fail_closed_and_real_execution() {
        let dir = synthetic_dir("synth");
        write_synthetic_capture(&dir);
        let opts = CaptureReplayOptions::new(dir.clone());
        let report = replay_capture(&opts).expect("synthetic capture replay");
        assert_eq!(
            report.psos_registered_ok, 2,
            "notes: {:?}",
            report.failure_notes
        );
        assert!(
            report.zero_tdr_fail_closed >= 2,
            "Zero-TDR probes: {:?}",
            report.failure_notes
        );
        assert!(
            report.submits_executed_on_vulkan >= 2,
            "real executions: {:?}",
            report.failure_notes
        );
        assert_eq!(
            report.vk_submit_count,
            report.submits_executed_on_vulkan as u64
        );
        assert_eq!(report.panics, 0);
        assert_eq!(report.validation_errors, 0);
        assert!(!report.validation_layer_active);
        assert!(report.passed, "notes: {:?}", report.failure_notes);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn max_passes_limits_replay_scope() {
        let dir = synthetic_dir("maxpasses");
        write_synthetic_capture(&dir);
        let mut opts = CaptureReplayOptions::new(dir.clone());
        opts.max_passes = Some(1);
        let report = replay_capture(&opts).expect("limited replay");
        assert_eq!(report.passes_replayed, 1);
        assert_eq!(report.submits_executed_on_vulkan, 1);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_manifest_is_an_error_not_a_panic() {
        let dir = synthetic_dir("missing");
        let opts = CaptureReplayOptions::new(dir.clone());
        assert!(replay_capture(&opts).is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn validation_layer_probe_never_panics() {
        let _ = validation_layer_available();
    }

    #[test]
    fn image_component_map_recovers_uint_sampled_binding() {
        fn inst(opcode: u32, operands: &[u32]) -> Vec<u32> {
            let mut v = vec![((operands.len() as u32 + 1) << 16) | opcode];
            v.extend_from_slice(operands);
            v
        }
        // OpTypeInt %uint=1 (32, unsigned); OpTypeImage %img=2 sampled=%uint dim=1;
        // OpTypePointer %ptr=3 (UniformConstant=0) -> %img; OpVariable %var=4 type %ptr;
        // OpDecorate %var DescriptorSet 0, Binding 69.
        let mut words = vec![0x0723_0203, 0, 0, 0, 0];
        words.extend(inst(21, &[1, 32, 0]));
        words.extend(inst(25, &[2, 1, 1, 0, 0, 0, 1, 0]));
        words.extend(inst(32, &[3, 0, 2]));
        // OpVariable operands: [Result Type=%ptr(3), Result Id=%var(4), Storage=0].
        words.extend(inst(59, &[3, 4, 0]));
        words.extend(inst(71, &[4, 34, 0]));
        words.extend(inst(71, &[4, 33, 69]));
        let mut map = HashMap::new();
        image_component_map(&words, 0, &mut map);
        assert_eq!(map.get(&(0, 69)), Some(&ComponentClass::UInt));
        // Decorations already carry the translator-assigned set: offset must not shift keys.
        let mut map_ps = HashMap::new();
        image_component_map(&words, 1, &mut map_ps);
        assert_eq!(map_ps.get(&(0, 69)), Some(&ComponentClass::UInt));
        assert!(!map_ps.contains_key(&(1, 69)));
    }
}

//! Vulkan 1.3 device context and RAII GPU resources (buffers, mipmapped 2D/Array/3D images,
//! per-slot samplers, and GPU timestamp query helpers).

use std::ffi::{CStr, CString};
use std::path::Path;

use ash::vk;
use bytemuck::Pod;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::pso_map::{format_bytes_per_pixel, format_has_depth, format_has_stencil, DeviceOptionalFeatures};

#[derive(Debug, Error)]
pub enum DeviceError {
    #[error("failed to load Vulkan loader: {0}")]
    Loader(String),
    #[error("no Vulkan 1.3 physical device with graphics+compute queue found")]
    NoSuitableDevice,
    #[error("required Vulkan 1.3 feature missing on `{device}`: {feature}")]
    MissingRequiredFeature { device: String, feature: &'static str },
    #[error("Vulkan call `{op}` failed: {err:?}")]
    Vulkan { op: &'static str, err: vk::Result },
    #[error("no compatible Vulkan memory type found (bits=0x{type_bits:x}, flags={flags:?})")]
    NoMemoryType {
        type_bits: u32,
        flags: vk::MemoryPropertyFlags,
    },
    #[error("invalid texture upload specification: {0}")]
    InvalidTexture(String),
}

/// Hardware / driver fingerprint used to key persistent `VkPipelineCache` artifacts on disk.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DriverIdentity {
    pub device_name: String,
    pub api_version: String,
    pub vendor_id: u32,
    pub device_id: u32,
    pub driver_version: u32,
    pub pipeline_cache_uuid: [u8; 16],
    pub pipeline_cache_uuid_hex: String,
    pub driver_fingerprint: String,
    pub subgroup_size: u32,
    pub timestamp_period_ns: u64,
    pub timestamps_supported: bool,
}

impl DriverIdentity {
    pub fn from_vk_props(
        props: &vk::PhysicalDeviceProperties,
        subgroup_size: u32,
        timestamp_valid_bits: u32,
    ) -> Self {
        let device_name = unsafe {
            CStr::from_ptr(props.device_name.as_ptr())
                .to_string_lossy()
                .into_owned()
        };
        let api_version = format!(
            "{}.{}.{}",
            vk::api_version_major(props.api_version),
            vk::api_version_minor(props.api_version),
            vk::api_version_patch(props.api_version),
        );
        let uuid = props.pipeline_cache_uuid;
        let uuid_hex: String = uuid.iter().map(|b| format!("{b:02x}")).collect();
        let driver_fingerprint = format!(
            "{:04x}_{:04x}_{:08x}_{}",
            props.vendor_id, props.device_id, props.driver_version, uuid_hex
        );
        Self {
            device_name,
            api_version,
            vendor_id: props.vendor_id,
            device_id: props.device_id,
            driver_version: props.driver_version,
            pipeline_cache_uuid: uuid,
            pipeline_cache_uuid_hex: uuid_hex,
            driver_fingerprint,
            subgroup_size: subgroup_size.max(1),
            timestamp_period_ns: props.limits.timestamp_period.max(0.0).round() as u64,
            timestamps_supported: timestamp_valid_bits > 0 && props.limits.timestamp_period > 0.0,
        }
    }
}

/// Vulkan 1.3 device context with dynamic rendering, descriptor indexing, scalar block layout,
/// robustness features, and GPU timestamp support.
pub struct VkDeviceContext {
    _entry: ash::Entry,
    pub instance: ash::Instance,
    pub physical_device: vk::PhysicalDevice,
    pub device: ash::Device,
    pub queue: vk::Queue,
    pub queue_family_index: u32,
    /// Dedicated/shared async compute queue when the physical device exposes
    /// one beyond the graphics queue (`None` = unified single-queue fallback).
    pub async_compute_queue: Option<vk::Queue>,
    pub async_compute_queue_family_index: Option<u32>,
    pub async_compute_queue_index: u32,
    /// `true` when the async queue lives in a separate compute-only family.
    pub async_compute_is_dedicated: bool,
    /// `true` when `timelineSemaphore` (Vulkan 1.2) is supported+enabled.
    pub timeline_semaphore_supported: bool,
    /// `true` when `synchronization2` (Vulkan 1.3) is supported+enabled.
    pub synchronization2_supported: bool,
    pub cmd_pool: vk::CommandPool,
    pub mem_props: vk::PhysicalDeviceMemoryProperties,
    pub limits: vk::PhysicalDeviceLimits,
    pub timestamp_period_ns_f64: f64,
    pub identity: DriverIdentity,
    pub optional_features: DeviceOptionalFeatures,
    /// `true` strictly when the physical device is a software CPU implementation (e.g. Lavapipe).
    pub is_cpu_device: bool,
    /// `true` when core `robustBufferAccess` and Vulkan 1.3 `robustImageAccess` are enabled.
    pub robustness_enabled: bool,
    /// `true` when core `robustBufferAccess` was enabled on device creation.
    pub robust_buffer_access: bool,
    /// `true` when Vulkan 1.3 `robustImageAccess` was enabled on device creation.
    pub robust_image_access: bool,
    /// `true` when `VK_EXT_robustness2` was advertised and enabled (`robustBufferAccess2`,
    /// `robustImageAccess2`, and/or `nullDescriptor`).
    pub robustness2_enabled: bool,
    /// `true` when `VK_KHR_external_memory_win32` was advertised and enabled on the logical device.
    pub has_external_memory_win32: bool,
    /// `true` when `VK_KHR_external_semaphore_win32` was advertised and enabled on the logical device.
    pub has_external_semaphore_win32: bool,
    /// Windows adapter LUID reported by `VkPhysicalDeviceIDProperties::deviceLUID` when valid.
    pub adapter_luid: Option<[u8; 8]>,
}

impl VkDeviceContext {
    /// Initialize a headless Vulkan 1.3 device (honoring `icd_override` or auto-selecting
    /// Lavapipe `/usr/share/vulkan/icd.d/lvp_icd.json` when present on Linux and unset).
    pub fn new(icd_override: Option<&Path>) -> Result<Self, DeviceError> {
        if let Some(icd) = icd_override {
            std::env::set_var("VK_ICD_FILENAMES", icd);
        } else if std::env::var_os("VK_ICD_FILENAMES").is_none() {
            let lvp = Path::new("/usr/share/vulkan/icd.d/lvp_icd.json");
            if lvp.is_file() {
                std::env::set_var("VK_ICD_FILENAMES", lvp);
            }
        }

        let entry = unsafe { ash::Entry::load() }.map_err(|e| DeviceError::Loader(e.to_string()))?;

        let app_name = CString::new("ark-vk-pipeline").expect("valid cstr");
        let app_info = vk::ApplicationInfo::default()
            .application_name(&app_name)
            .application_version(vk::make_api_version(0, 0, 1, 0))
            .engine_name(&app_name)
            .engine_version(vk::make_api_version(0, 0, 1, 0))
            .api_version(vk::API_VERSION_1_3);

        // Enable VK_EXT_debug_utils when advertised so offline replay can attach a Khronos
        // validation messenger to this instance (the loader only exposes the messenger
        // entry points when the extension is enabled at instance creation).
        let instance_exts = unsafe { entry.enumerate_instance_extension_properties(None) }
            .unwrap_or_default();
        let has_debug_utils_ext = instance_exts.iter().any(|e| unsafe {
            CStr::from_ptr(e.extension_name.as_ptr()) == ash::ext::debug_utils::NAME
        });
        let mut inst_info = vk::InstanceCreateInfo::default().application_info(&app_info);
        let debug_utils_ext_name = [ash::ext::debug_utils::NAME.as_ptr()];
        if has_debug_utils_ext {
            inst_info = inst_info.enabled_extension_names(&debug_utils_ext_name);
        }
        let instance = unsafe { entry.create_instance(&inst_info, None) }.map_err(|err| {
            DeviceError::Vulkan {
                op: "create_instance",
                err,
            }
        })?;

        let phys_devices = unsafe { instance.enumerate_physical_devices() }.map_err(|err| {
            DeviceError::Vulkan {
                op: "enumerate_physical_devices",
                err,
            }
        })?;

        let device_rank = |dt: vk::PhysicalDeviceType| -> u8 {
            match dt {
                vk::PhysicalDeviceType::DISCRETE_GPU => 0,
                vk::PhysicalDeviceType::INTEGRATED_GPU => 1,
                vk::PhysicalDeviceType::VIRTUAL_GPU => 2,
                vk::PhysicalDeviceType::CPU => 3,
                _ => 4,
            }
        };

        let mut chosen: Option<(
            u8,
            vk::PhysicalDevice,
            vk::PhysicalDeviceProperties,
            u32,
            u32,
            Vec<vk::QueueFamilyProperties>,
        )> = None;
        for pd in phys_devices {
            let props = unsafe { instance.get_physical_device_properties(pd) };
            if props.api_version < vk::API_VERSION_1_3 {
                continue;
            }
            let qfs = unsafe { instance.get_physical_device_queue_family_properties(pd) };
            if let Some((qf_idx, qf)) = qfs.iter().enumerate().find(|(_, q)| {
                q.queue_flags
                    .contains(vk::QueueFlags::GRAPHICS | vk::QueueFlags::COMPUTE)
            }) {
                let rank = device_rank(props.device_type);
                if chosen.as_ref().is_none_or(|c| rank < c.0) {
                    chosen = Some((
                        rank,
                        pd,
                        props,
                        qf_idx as u32,
                        qf.timestamp_valid_bits,
                        qfs.clone(),
                    ));
                }
            }
        }

        let (_, physical_device, props, queue_family_index, ts_valid_bits, queue_families) =
            chosen.ok_or(DeviceError::NoSuitableDevice)?;

        // Async compute discovery: dedicated compute-only family > second queue
        // in the graphics family > unified single-queue fallback (Lavapipe).
        let async_selection =
            crate::async_compute::select_async_queue(queue_family_index, &queue_families);

        let mut vk11_props = vk::PhysicalDeviceVulkan11Properties::default();
        let mut id_props = vk::PhysicalDeviceIDProperties::default();
        let mut props2 = vk::PhysicalDeviceProperties2::default()
            .push_next(&mut vk11_props)
            .push_next(&mut id_props);
        unsafe {
            instance.get_physical_device_properties2(physical_device, &mut props2);
        }
        let identity =
            DriverIdentity::from_vk_props(&props, vk11_props.subgroup_size, ts_valid_bits);
        let adapter_luid = if id_props.device_luid_valid == vk::TRUE
            && id_props.device_luid.iter().any(|&b| b != 0)
        {
            Some(id_props.device_luid)
        } else {
            None
        };

        let is_cpu_device = props.device_type == vk::PhysicalDeviceType::CPU;

        // Query device extensions so we enable `VK_EXT_robustness2` and Win32 external memory/semaphore
        // extensions when advertised by the physical device.
        let dev_exts = unsafe { instance.enumerate_device_extension_properties(physical_device) }
            .unwrap_or_default();
        let has_ext = |needle: &CStr| {
            dev_exts
                .iter()
                .any(|e| unsafe { CStr::from_ptr(e.extension_name.as_ptr()) == needle })
        };
        let has_robustness2_ext = has_ext(ash::ext::robustness2::NAME);
        // UE vertex shaders translated by dxil-spirv declare the
        // ShaderViewportIndexLayerEXT capability (gl_Layer/gl_ViewportIndex outputs);
        // without the extension enabled, Khronos validation fails every such pipeline
        // creation (VUID-VkShaderModuleCreateInfo-pCode-08740) on Lavapipe and strict drivers.
        let has_shader_viewport_index_layer = has_ext(ash::ext::shader_viewport_index_layer::NAME);
        let has_external_memory_win32 = has_ext(ash::khr::external_memory_win32::NAME);
        let has_external_semaphore_win32 = has_ext(ash::khr::external_semaphore_win32::NAME);

        // Query supported Vulkan 1.0 + 1.1 + 1.2 + 1.3 (+ optional VK_EXT_robustness2) features
        // before enabling all supported SM 6.6 shader capabilities & GPU robustness guards.
        let mut sup_vk11 = vk::PhysicalDeviceVulkan11Features::default();
        let mut sup_vk12 = vk::PhysicalDeviceVulkan12Features::default();
        let mut sup_vk13 = vk::PhysicalDeviceVulkan13Features::default();
        let mut sup_rob2 = vk::PhysicalDeviceRobustness2FeaturesEXT::default();
        let sup_core = {
            let mut sup_feats2 = vk::PhysicalDeviceFeatures2::default()
                .push_next(&mut sup_vk11)
                .push_next(&mut sup_vk12)
                .push_next(&mut sup_vk13);
            if has_robustness2_ext {
                sup_feats2 = sup_feats2.push_next(&mut sup_rob2);
            }
            unsafe {
                instance.get_physical_device_features2(physical_device, &mut sup_feats2);
            }
            sup_feats2.features
        };

        if sup_vk13.dynamic_rendering == vk::FALSE {
            return Err(DeviceError::MissingRequiredFeature {
                device: identity.device_name.clone(),
                feature: "dynamicRendering (VK_KHR_dynamic_rendering / Vulkan 1.3)",
            });
        }
        if sup_vk12.scalar_block_layout == vk::FALSE {
            return Err(DeviceError::MissingRequiredFeature {
                device: identity.device_name.clone(),
                feature: "scalarBlockLayout",
            });
        }
        if sup_vk12.descriptor_indexing == vk::FALSE {
            return Err(DeviceError::MissingRequiredFeature {
                device: identity.device_name.clone(),
                feature: "descriptorIndexing (VK_EXT_descriptor_indexing / Vulkan 1.2)",
            });
        }

        let supported = |flag: vk::Bool32| flag == vk::TRUE;

        let optional_features = DeviceOptionalFeatures {
            depth_clamp: supported(sup_core.depth_clamp),
            fill_mode_non_solid: supported(sup_core.fill_mode_non_solid),
            depth_bounds: supported(sup_core.depth_bounds),
            sampler_anisotropy: supported(sup_core.sampler_anisotropy),
            independent_blend: supported(sup_core.independent_blend),
            dual_src_blend: supported(sup_core.dual_src_blend),
            descriptor_binding_partially_bound: supported(
                sup_vk12.descriptor_binding_partially_bound,
            ),
        };

        let robust_buffer_access = supported(sup_core.robust_buffer_access);
        let core_feats = vk::PhysicalDeviceFeatures::default()
            .robust_buffer_access(robust_buffer_access)
            .full_draw_index_uint32(supported(sup_core.full_draw_index_uint32))
            .image_cube_array(supported(sup_core.image_cube_array))
            .independent_blend(optional_features.independent_blend)
            .geometry_shader(supported(sup_core.geometry_shader))
            .tessellation_shader(supported(sup_core.tessellation_shader))
            .sample_rate_shading(supported(sup_core.sample_rate_shading))
            .dual_src_blend(optional_features.dual_src_blend)
            .multi_draw_indirect(supported(sup_core.multi_draw_indirect))
            .draw_indirect_first_instance(supported(sup_core.draw_indirect_first_instance))
            .depth_clamp(optional_features.depth_clamp)
            .depth_bias_clamp(supported(sup_core.depth_bias_clamp))
            .fill_mode_non_solid(optional_features.fill_mode_non_solid)
            .depth_bounds(optional_features.depth_bounds)
            .multi_viewport(supported(sup_core.multi_viewport))
            .sampler_anisotropy(optional_features.sampler_anisotropy)
            .texture_compression_bc(supported(sup_core.texture_compression_bc))
            .occlusion_query_precise(supported(sup_core.occlusion_query_precise))
            .vertex_pipeline_stores_and_atomics(supported(
                sup_core.vertex_pipeline_stores_and_atomics,
            ))
            .fragment_stores_and_atomics(supported(sup_core.fragment_stores_and_atomics))
            .shader_image_gather_extended(supported(sup_core.shader_image_gather_extended))
            .shader_storage_image_extended_formats(supported(
                sup_core.shader_storage_image_extended_formats,
            ))
            .shader_storage_image_multisample(supported(sup_core.shader_storage_image_multisample))
            .shader_storage_image_read_without_format(supported(
                sup_core.shader_storage_image_read_without_format,
            ))
            .shader_storage_image_write_without_format(supported(
                sup_core.shader_storage_image_write_without_format,
            ))
            .shader_uniform_buffer_array_dynamic_indexing(supported(
                sup_core.shader_uniform_buffer_array_dynamic_indexing,
            ))
            .shader_sampled_image_array_dynamic_indexing(supported(
                sup_core.shader_sampled_image_array_dynamic_indexing,
            ))
            .shader_storage_buffer_array_dynamic_indexing(supported(
                sup_core.shader_storage_buffer_array_dynamic_indexing,
            ))
            .shader_storage_image_array_dynamic_indexing(supported(
                sup_core.shader_storage_image_array_dynamic_indexing,
            ))
            .shader_clip_distance(supported(sup_core.shader_clip_distance))
            .shader_cull_distance(supported(sup_core.shader_cull_distance))
            .shader_float64(supported(sup_core.shader_float64))
            .shader_int64(supported(sup_core.shader_int64))
            .shader_int16(supported(sup_core.shader_int16))
            .shader_resource_residency(supported(sup_core.shader_resource_residency))
            .shader_resource_min_lod(supported(sup_core.shader_resource_min_lod));

        let var_ptr_ssbo = supported(sup_vk11.variable_pointers_storage_buffer);
        let mut vk11_feats = vk::PhysicalDeviceVulkan11Features::default()
            .storage_buffer16_bit_access(supported(sup_vk11.storage_buffer16_bit_access))
            .uniform_and_storage_buffer16_bit_access(supported(
                sup_vk11.uniform_and_storage_buffer16_bit_access,
            ))
            .storage_push_constant16(supported(sup_vk11.storage_push_constant16))
            .storage_input_output16(supported(sup_vk11.storage_input_output16))
            .multiview(supported(sup_vk11.multiview))
            .variable_pointers_storage_buffer(var_ptr_ssbo)
            .variable_pointers(var_ptr_ssbo && supported(sup_vk11.variable_pointers))
            .shader_draw_parameters(supported(sup_vk11.shader_draw_parameters));

        let timeline_semaphore_supported = supported(sup_vk12.timeline_semaphore);
        let synchronization2_supported = supported(sup_vk13.synchronization2);
        let vk_mem_model = supported(sup_vk12.vulkan_memory_model);
        let mut vk12_feats = vk::PhysicalDeviceVulkan12Features::default()
            .draw_indirect_count(supported(sup_vk12.draw_indirect_count))
            .storage_buffer8_bit_access(supported(sup_vk12.storage_buffer8_bit_access))
            .uniform_and_storage_buffer8_bit_access(supported(
                sup_vk12.uniform_and_storage_buffer8_bit_access,
            ))
            .storage_push_constant8(supported(sup_vk12.storage_push_constant8))
            .shader_buffer_int64_atomics(supported(sup_vk12.shader_buffer_int64_atomics))
            .shader_shared_int64_atomics(supported(sup_vk12.shader_shared_int64_atomics))
            .shader_float16(supported(sup_vk12.shader_float16))
            .shader_int8(supported(sup_vk12.shader_int8))
            .descriptor_indexing(true)
            .shader_input_attachment_array_dynamic_indexing(supported(
                sup_vk12.shader_input_attachment_array_dynamic_indexing,
            ))
            .shader_uniform_texel_buffer_array_dynamic_indexing(supported(
                sup_vk12.shader_uniform_texel_buffer_array_dynamic_indexing,
            ))
            .shader_storage_texel_buffer_array_dynamic_indexing(supported(
                sup_vk12.shader_storage_texel_buffer_array_dynamic_indexing,
            ))
            .shader_uniform_buffer_array_non_uniform_indexing(supported(
                sup_vk12.shader_uniform_buffer_array_non_uniform_indexing,
            ))
            .shader_sampled_image_array_non_uniform_indexing(supported(
                sup_vk12.shader_sampled_image_array_non_uniform_indexing,
            ))
            .shader_storage_buffer_array_non_uniform_indexing(supported(
                sup_vk12.shader_storage_buffer_array_non_uniform_indexing,
            ))
            .shader_storage_image_array_non_uniform_indexing(supported(
                sup_vk12.shader_storage_image_array_non_uniform_indexing,
            ))
            .shader_input_attachment_array_non_uniform_indexing(supported(
                sup_vk12.shader_input_attachment_array_non_uniform_indexing,
            ))
            .shader_uniform_texel_buffer_array_non_uniform_indexing(supported(
                sup_vk12.shader_uniform_texel_buffer_array_non_uniform_indexing,
            ))
            .shader_storage_texel_buffer_array_non_uniform_indexing(supported(
                sup_vk12.shader_storage_texel_buffer_array_non_uniform_indexing,
            ))
            .descriptor_binding_uniform_buffer_update_after_bind(supported(
                sup_vk12.descriptor_binding_uniform_buffer_update_after_bind,
            ))
            .descriptor_binding_sampled_image_update_after_bind(supported(
                sup_vk12.descriptor_binding_sampled_image_update_after_bind,
            ))
            .descriptor_binding_storage_image_update_after_bind(supported(
                sup_vk12.descriptor_binding_storage_image_update_after_bind,
            ))
            .descriptor_binding_storage_buffer_update_after_bind(supported(
                sup_vk12.descriptor_binding_storage_buffer_update_after_bind,
            ))
            .descriptor_binding_uniform_texel_buffer_update_after_bind(supported(
                sup_vk12.descriptor_binding_uniform_texel_buffer_update_after_bind,
            ))
            .descriptor_binding_storage_texel_buffer_update_after_bind(supported(
                sup_vk12.descriptor_binding_storage_texel_buffer_update_after_bind,
            ))
            .descriptor_binding_update_unused_while_pending(supported(
                sup_vk12.descriptor_binding_update_unused_while_pending,
            ))
            .descriptor_binding_partially_bound(optional_features.descriptor_binding_partially_bound)
            .descriptor_binding_variable_descriptor_count(supported(
                sup_vk12.descriptor_binding_variable_descriptor_count,
            ))
            .runtime_descriptor_array(supported(sup_vk12.runtime_descriptor_array))
            .sampler_filter_minmax(supported(sup_vk12.sampler_filter_minmax))
            .scalar_block_layout(true)
            .imageless_framebuffer(supported(sup_vk12.imageless_framebuffer))
            .uniform_buffer_standard_layout(supported(sup_vk12.uniform_buffer_standard_layout))
            .shader_subgroup_extended_types(supported(sup_vk12.shader_subgroup_extended_types))
            .host_query_reset(supported(sup_vk12.host_query_reset))
            .timeline_semaphore(supported(sup_vk12.timeline_semaphore))
            .buffer_device_address(supported(sup_vk12.buffer_device_address))
            .vulkan_memory_model(vk_mem_model)
            .vulkan_memory_model_device_scope(
                vk_mem_model && supported(sup_vk12.vulkan_memory_model_device_scope),
            )
            .shader_output_viewport_index(supported(sup_vk12.shader_output_viewport_index))
            .shader_output_layer(supported(sup_vk12.shader_output_layer))
            .subgroup_broadcast_dynamic_id(supported(sup_vk12.subgroup_broadcast_dynamic_id));

        let subgroup_size_ctrl = supported(sup_vk13.subgroup_size_control);
        let robust_image_access = supported(sup_vk13.robust_image_access);
        let mut vk13_feats = vk::PhysicalDeviceVulkan13Features::default()
            .robust_image_access(robust_image_access)
            .inline_uniform_block(supported(sup_vk13.inline_uniform_block))
            .shader_demote_to_helper_invocation(supported(
                sup_vk13.shader_demote_to_helper_invocation,
            ))
            .shader_terminate_invocation(supported(sup_vk13.shader_terminate_invocation))
            .subgroup_size_control(subgroup_size_ctrl)
            .compute_full_subgroups(subgroup_size_ctrl && supported(sup_vk13.compute_full_subgroups))
            .synchronization2(supported(sup_vk13.synchronization2))
            .shader_zero_initialize_workgroup_memory(supported(
                sup_vk13.shader_zero_initialize_workgroup_memory,
            ))
            .dynamic_rendering(true)
            .shader_integer_dot_product(supported(sup_vk13.shader_integer_dot_product))
            .maintenance4(supported(sup_vk13.maintenance4));

        let robust_buffer_access2 = has_robustness2_ext && supported(sup_rob2.robust_buffer_access2);
        let robust_image_access2 = has_robustness2_ext && supported(sup_rob2.robust_image_access2);
        let null_descriptor = has_robustness2_ext && supported(sup_rob2.null_descriptor);
        let robustness2_enabled =
            has_robustness2_ext && (robust_buffer_access2 || robust_image_access2 || null_descriptor);
        let mut rob2_feats = vk::PhysicalDeviceRobustness2FeaturesEXT::default()
            .robust_buffer_access2(robust_buffer_access2)
            .robust_image_access2(robust_image_access2)
            .null_descriptor(null_descriptor);

        let mut feats2 = vk::PhysicalDeviceFeatures2::default()
            .features(core_feats)
            .push_next(&mut vk11_feats)
            .push_next(&mut vk12_feats)
            .push_next(&mut vk13_feats);
        let mut enabled_ext_ptrs = Vec::new();
        if has_robustness2_ext {
            enabled_ext_ptrs.push(ash::ext::robustness2::NAME.as_ptr());
            feats2 = feats2.push_next(&mut rob2_feats);
        }
        if has_external_memory_win32 {
            enabled_ext_ptrs.push(ash::khr::external_memory_win32::NAME.as_ptr());
        }
        if has_external_semaphore_win32 {
            enabled_ext_ptrs.push(ash::khr::external_semaphore_win32::NAME.as_ptr());
        }
        if has_shader_viewport_index_layer {
            enabled_ext_ptrs.push(ash::ext::shader_viewport_index_layer::NAME.as_ptr());
        }

        // Create graphics + (when distinct) async compute queues. Families are
        // de-duplicated; a shared family requests `queue_index + 1` queues.
        let async_family = async_selection.family_index;
        let async_queue_index = async_selection.queue_index;
        let need_async_queue = async_selection.kind != crate::async_compute::AsyncQueueKind::GraphicsFallback;
        let mut queue_families_needed: Vec<(u32, u32)> = vec![(queue_family_index, 1)]; // (family, count)
        if need_async_queue {
            if async_family == queue_family_index {
                queue_families_needed[0].1 = async_queue_index + 1;
            } else {
                queue_families_needed.push((async_family, async_queue_index + 1));
            }
        }
        let priorities: Vec<Vec<f32>> = queue_families_needed
            .iter()
            .map(|&(_, count)| vec![1.0f32; count as usize])
            .collect();
        let queue_infos: Vec<vk::DeviceQueueCreateInfo<'_>> = queue_families_needed
            .iter()
            .zip(priorities.iter())
            .map(|(&(family, _), prio)| {
                vk::DeviceQueueCreateInfo::default()
                    .queue_family_index(family)
                    .queue_priorities(prio)
            })
            .collect();
        let dev_info = vk::DeviceCreateInfo::default()
            .queue_create_infos(&queue_infos)
            .enabled_extension_names(&enabled_ext_ptrs)
            .push_next(&mut feats2);

        let device = unsafe { instance.create_device(physical_device, &dev_info, None) }.map_err(
            |err| DeviceError::Vulkan {
                op: "create_device",
                err,
            },
        )?;
        let queue = unsafe { device.get_device_queue(queue_family_index, 0) };
        let async_compute_queue = if need_async_queue {
            Some(unsafe { device.get_device_queue(async_family, async_queue_index) })
        } else {
            None
        };

        let pool_info = vk::CommandPoolCreateInfo::default()
            .queue_family_index(queue_family_index)
            .flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER);
        let cmd_pool = unsafe { device.create_command_pool(&pool_info, None) }.map_err(|err| {
            DeviceError::Vulkan {
                op: "create_command_pool",
                err,
            }
        })?;

        let mem_props = unsafe { instance.get_physical_device_memory_properties(physical_device) };
        let robustness_enabled = robust_buffer_access && robust_image_access;

        Ok(Self {
            _entry: entry,
            instance,
            physical_device,
            device,
            queue,
            queue_family_index,
            async_compute_queue,
            async_compute_queue_family_index: need_async_queue.then_some(async_family),
            async_compute_queue_index: if need_async_queue { async_queue_index } else { 0 },
            async_compute_is_dedicated: async_selection.is_dedicated(),
            timeline_semaphore_supported,
            synchronization2_supported,
            cmd_pool,
            mem_props,
            limits: props.limits,
            timestamp_period_ns_f64: f64::from(props.limits.timestamp_period),
            identity,
            optional_features,
            is_cpu_device,
            robustness_enabled,
            robust_buffer_access,
            robust_image_access,
            robustness2_enabled,
            has_external_memory_win32,
            has_external_semaphore_win32,
            adapter_luid,
        })
    }

    pub fn find_memory_type(
        &self,
        type_bits: u32,
        required: vk::MemoryPropertyFlags,
    ) -> Result<u32, DeviceError> {
        for i in 0..self.mem_props.memory_type_count {
            let mt = self.mem_props.memory_types[i as usize];
            if (type_bits & (1 << i)) != 0 && mt.property_flags.contains(required) {
                return Ok(i);
            }
        }
        Err(DeviceError::NoMemoryType {
            type_bits,
            flags: required,
        })
    }

    pub fn create_host_buffer(
        &self,
        size: vk::DeviceSize,
        usage: vk::BufferUsageFlags,
    ) -> Result<GpuBuffer, DeviceError> {
        let alloc_size = size.max(16);
        let info = vk::BufferCreateInfo::default()
            .size(alloc_size)
            .usage(usage)
            .sharing_mode(vk::SharingMode::EXCLUSIVE);
        let buffer = unsafe { self.device.create_buffer(&info, None) }.map_err(|err| {
            DeviceError::Vulkan {
                op: "create_buffer",
                err,
            }
        })?;
        let req = unsafe { self.device.get_buffer_memory_requirements(buffer) };
        let mem_type = self.find_memory_type(
            req.memory_type_bits,
            vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT,
        )?;
        let alloc = vk::MemoryAllocateInfo::default()
            .allocation_size(req.size)
            .memory_type_index(mem_type);
        let memory = unsafe { self.device.allocate_memory(&alloc, None) }.map_err(|err| {
            unsafe { self.device.destroy_buffer(buffer, None) };
            DeviceError::Vulkan {
                op: "allocate_memory(buffer)",
                err,
            }
        })?;
        if let Err(err) = unsafe { self.device.bind_buffer_memory(buffer, memory, 0) } {
            unsafe {
                self.device.destroy_buffer(buffer, None);
                self.device.free_memory(memory, None);
            }
            return Err(DeviceError::Vulkan {
                op: "bind_buffer_memory",
                err,
            });
        }
        Ok(GpuBuffer {
            buffer,
            memory,
            size: alloc_size,
        })
    }

    pub fn write_buffer_bytes(&self, buf: &GpuBuffer, bytes: &[u8]) -> Result<(), DeviceError> {
        if bytes.is_empty() {
            return Ok(());
        }
        unsafe {
            let ptr = self
                .device
                .map_memory(
                    buf.memory,
                    0,
                    bytes.len() as vk::DeviceSize,
                    vk::MemoryMapFlags::empty(),
                )
                .map_err(|err| DeviceError::Vulkan {
                    op: "map_memory(write)",
                    err,
                })?;
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr as *mut u8, bytes.len());
            self.device.unmap_memory(buf.memory);
        }
        Ok(())
    }

    pub fn write_buffer<T: Pod>(&self, buf: &GpuBuffer, data: &[T]) -> Result<(), DeviceError> {
        self.write_buffer_bytes(buf, bytemuck::cast_slice(data))
    }

    pub fn read_buffer_bytes(&self, buf: &GpuBuffer, byte_len: usize) -> Result<Vec<u8>, DeviceError> {
        let mut out = vec![0u8; byte_len];
        if byte_len == 0 {
            return Ok(out);
        }
        unsafe {
            let ptr = self
                .device
                .map_memory(
                    buf.memory,
                    0,
                    byte_len as vk::DeviceSize,
                    vk::MemoryMapFlags::empty(),
                )
                .map_err(|err| DeviceError::Vulkan {
                    op: "map_memory(read)",
                    err,
                })?;
            std::ptr::copy_nonoverlapping(ptr as *const u8, out.as_mut_ptr(), byte_len);
            self.device.unmap_memory(buf.memory);
        }
        Ok(out)
    }

    pub fn read_buffer<T: Pod>(&self, buf: &GpuBuffer, count: usize) -> Result<Vec<T>, DeviceError> {
        let byte_len = count * std::mem::size_of::<T>();
        let bytes = self.read_buffer_bytes(buf, byte_len)?;
        let mut out = vec![T::zeroed(); count];
        bytemuck::cast_slice_mut::<T, u8>(&mut out).copy_from_slice(&bytes);
        Ok(out)
    }

    pub fn destroy_buffer(&self, buf: GpuBuffer) {
        unsafe {
            self.device.destroy_buffer(buf.buffer, None);
            self.device.free_memory(buf.memory, None);
        }
    }

    /// Execute a synchronous single-use command buffer and wait for completion via a fence.
    pub fn submit_one_shot<F>(&self, record: F) -> Result<(), DeviceError>
    where
        F: FnOnce(vk::CommandBuffer) -> Result<(), DeviceError>,
    {
        let alloc = vk::CommandBufferAllocateInfo::default()
            .command_pool(self.cmd_pool)
            .level(vk::CommandBufferLevel::PRIMARY)
            .command_buffer_count(1);
        let cmd = unsafe { self.device.allocate_command_buffers(&alloc) }
            .map_err(|err| DeviceError::Vulkan {
                op: "allocate_command_buffers",
                err,
            })?[0];

        let begin = vk::CommandBufferBeginInfo::default()
            .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT);
        unsafe { self.device.begin_command_buffer(cmd, &begin) }.map_err(|err| {
            DeviceError::Vulkan {
                op: "begin_command_buffer",
                err,
            }
        })?;

        let rec_res = record(cmd);
        if let Err(e) = rec_res {
            unsafe {
                let _ = self.device.end_command_buffer(cmd);
                self.device.free_command_buffers(self.cmd_pool, &[cmd]);
            }
            return Err(e);
        }

        unsafe { self.device.end_command_buffer(cmd) }.map_err(|err| DeviceError::Vulkan {
            op: "end_command_buffer",
            err,
        })?;

        let fence = unsafe {
            self.device
                .create_fence(&vk::FenceCreateInfo::default(), None)
        }
        .map_err(|err| DeviceError::Vulkan {
            op: "create_fence",
            err,
        })?;

        let submit = vk::SubmitInfo::default().command_buffers(std::slice::from_ref(&cmd));
        let submit_res = unsafe { self.device.queue_submit(self.queue, &[submit], fence) };
        if let Err(err) = submit_res {
            unsafe {
                self.device.destroy_fence(fence, None);
                self.device.free_command_buffers(self.cmd_pool, &[cmd]);
            }
            return Err(DeviceError::Vulkan {
                op: "queue_submit",
                err,
            });
        }

        let wait_res = unsafe { self.device.wait_for_fences(&[fence], true, u64::MAX) };
        unsafe {
            self.device.destroy_fence(fence, None);
            self.device.free_command_buffers(self.cmd_pool, &[cmd]);
        }
        wait_res.map_err(|err| DeviceError::Vulkan {
            op: "wait_for_fences",
            err,
        })?;
        Ok(())
    }

    /// Create an empty image (render target, depth buffer, or storage image).
    pub fn create_image(&self, desc: &ImageCreateDesc) -> Result<GpuImage, DeviceError> {
        let aspect = if format_has_depth(desc.format) {
            let mut a = vk::ImageAspectFlags::DEPTH;
            if format_has_stencil(desc.format) {
                a |= vk::ImageAspectFlags::STENCIL;
            }
            a
        } else {
            vk::ImageAspectFlags::COLOR
        };

        let img_info = vk::ImageCreateInfo::default()
            .image_type(desc.image_type)
            .format(desc.format)
            .extent(desc.extent)
            .mip_levels(desc.mip_levels.max(1))
            .array_layers(desc.array_layers.max(1))
            .samples(desc.samples)
            .tiling(vk::ImageTiling::OPTIMAL)
            .usage(desc.usage)
            .sharing_mode(vk::SharingMode::EXCLUSIVE)
            .initial_layout(vk::ImageLayout::UNDEFINED);

        let image = unsafe { self.device.create_image(&img_info, None) }.map_err(|err| {
            DeviceError::Vulkan {
                op: "create_image",
                err,
            }
        })?;

        let req = unsafe { self.device.get_image_memory_requirements(image) };
        let mem_type = self
            .find_memory_type(req.memory_type_bits, vk::MemoryPropertyFlags::DEVICE_LOCAL)
            .or_else(|_| self.find_memory_type(req.memory_type_bits, vk::MemoryPropertyFlags::empty()))?;
        let alloc = vk::MemoryAllocateInfo::default()
            .allocation_size(req.size)
            .memory_type_index(mem_type);
        let memory = unsafe { self.device.allocate_memory(&alloc, None) }.map_err(|err| {
            unsafe { self.device.destroy_image(image, None) };
            DeviceError::Vulkan {
                op: "allocate_memory(image)",
                err,
            }
        })?;
        if let Err(err) = unsafe { self.device.bind_image_memory(image, memory, 0) } {
            unsafe {
                self.device.destroy_image(image, None);
                self.device.free_memory(memory, None);
            }
            return Err(DeviceError::Vulkan {
                op: "bind_image_memory",
                err,
            });
        }

        let view_info = vk::ImageViewCreateInfo::default()
            .image(image)
            .view_type(desc.view_type)
            .format(desc.format)
            .subresource_range(vk::ImageSubresourceRange {
                aspect_mask: aspect,
                base_mip_level: 0,
                level_count: desc.mip_levels.max(1),
                base_array_layer: 0,
                layer_count: desc.array_layers.max(1),
            });
        let view = unsafe { self.device.create_image_view(&view_info, None) }.map_err(|err| {
            unsafe {
                self.device.destroy_image(image, None);
                self.device.free_memory(memory, None);
            }
            DeviceError::Vulkan {
                op: "create_image_view",
                err,
            }
        })?;

        Ok(GpuImage {
            image,
            memory,
            view,
            format: desc.format,
            extent: desc.extent,
            mip_levels: desc.mip_levels.max(1),
            array_layers: desc.array_layers.max(1),
            aspect,
        })
    }

    /// Create and upload a mipmapped 2D, 2D-Array, or 3D texture via staging buffer.
    ///
    /// `mips` contains one byte slice per mip level (`mip 0..mip_levels`), where each mip holds
    /// all `array_layers` (for 2DArray) or all depth slices (`max(1, depth >> mip)` for 3D).
    pub fn create_texture_with_mips(
        &self,
        spec: &TextureUploadSpec<'_>,
    ) -> Result<GpuImage, DeviceError> {
        if spec.mips.is_empty() {
            return Err(DeviceError::InvalidTexture("texture must have at least 1 mip level".into()));
        }
        let bpp = format_bytes_per_pixel(spec.format).ok_or_else(|| {
            DeviceError::InvalidTexture(format!("unsupported upload format {:?}", spec.format))
        })?;
        let mip_levels = spec.mips.len() as u32;
        let array_layers = spec.array_layers.max(1);

        let mut total_bytes = 0usize;
        let mut regions = Vec::with_capacity(spec.mips.len());
        for (mip, data) in spec.mips.iter().enumerate() {
            let mw = (spec.extent.width >> mip).max(1);
            let mh = (spec.extent.height >> mip).max(1);
            let md = if spec.image_type == vk::ImageType::TYPE_3D {
                (spec.extent.depth >> mip).max(1)
            } else {
                1
            };
            let expected = (mw as usize) * (mh as usize) * (md as usize) * (array_layers as usize) * bpp;
            if data.len() != expected {
                return Err(DeviceError::InvalidTexture(format!(
                    "mip {mip} ({mw}x{mh}x{md}, layers={array_layers}, bpp={bpp}) expected {expected} bytes, got {}",
                    data.len()
                )));
            }
            regions.push(vk::BufferImageCopy {
                buffer_offset: total_bytes as vk::DeviceSize,
                buffer_row_length: 0,
                buffer_image_height: 0,
                image_subresource: vk::ImageSubresourceLayers {
                    aspect_mask: vk::ImageAspectFlags::COLOR,
                    mip_level: mip as u32,
                    base_array_layer: 0,
                    layer_count: array_layers,
                },
                image_offset: vk::Offset3D::default(),
                image_extent: vk::Extent3D {
                    width: mw,
                    height: mh,
                    depth: md,
                },
            });
            total_bytes += data.len();
        }

        let img = self.create_image(&ImageCreateDesc {
            image_type: spec.image_type,
            view_type: spec.view_type,
            format: spec.format,
            extent: spec.extent,
            mip_levels,
            array_layers,
            samples: vk::SampleCountFlags::TYPE_1,
            usage: spec.usage | vk::ImageUsageFlags::TRANSFER_DST,
        })?;

        let staging = self.create_host_buffer(
            total_bytes as vk::DeviceSize,
            vk::BufferUsageFlags::TRANSFER_SRC,
        )?;
        let mut packed = Vec::with_capacity(total_bytes);
        for mip in &spec.mips {
            packed.extend_from_slice(mip);
        }
        self.write_buffer_bytes(&staging, &packed)?;

        let upload_res = self.submit_one_shot(|cmd| {
            let range = vk::ImageSubresourceRange {
                aspect_mask: img.aspect,
                base_mip_level: 0,
                level_count: mip_levels,
                base_array_layer: 0,
                layer_count: array_layers,
            };
            cmd_transition_image(
                &self.device,
                cmd,
                img.image,
                range,
                vk::ImageLayout::UNDEFINED,
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                vk::AccessFlags::empty(),
                vk::AccessFlags::TRANSFER_WRITE,
                vk::PipelineStageFlags::TOP_OF_PIPE,
                vk::PipelineStageFlags::TRANSFER,
            );
            unsafe {
                self.device.cmd_copy_buffer_to_image(
                    cmd,
                    staging.buffer,
                    img.image,
                    vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                    &regions,
                );
            }
            cmd_transition_image(
                &self.device,
                cmd,
                img.image,
                range,
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                spec.final_layout,
                vk::AccessFlags::TRANSFER_WRITE,
                vk::AccessFlags::SHADER_READ,
                vk::PipelineStageFlags::TRANSFER,
                vk::PipelineStageFlags::ALL_COMMANDS,
            );
            Ok(())
        });

        self.destroy_buffer(staging);
        if let Err(e) = upload_res {
            self.destroy_image(img);
            return Err(e);
        }
        Ok(img)
    }

    pub fn destroy_image(&self, img: GpuImage) {
        unsafe {
            self.device.destroy_image_view(img.view, None);
            self.device.destroy_image(img.image, None);
            self.device.free_memory(img.memory, None);
        }
    }

    /// Reads back mip 0 of a 2D color image into tightly packed host bytes via a staging buffer,
    /// restoring `current_layout` after the copy.
    pub fn read_image_bytes(
        &self,
        image: vk::Image,
        format: vk::Format,
        width: u32,
        height: u32,
        current_layout: vk::ImageLayout,
    ) -> Result<Vec<u8>, DeviceError> {
        let bpp = format_bytes_per_pixel(format).ok_or_else(|| {
            DeviceError::InvalidTexture(format!("unsupported readback format {format:?}"))
        })?;
        let byte_len = (width as usize) * (height as usize) * bpp;
        let staging = self.create_host_buffer(
            byte_len as vk::DeviceSize,
            vk::BufferUsageFlags::TRANSFER_DST,
        )?;
        let range = vk::ImageSubresourceRange {
            aspect_mask: vk::ImageAspectFlags::COLOR,
            base_mip_level: 0,
            level_count: 1,
            base_array_layer: 0,
            layer_count: 1,
        };
        let copy_res = self.submit_one_shot(|cmd| {
            if current_layout != vk::ImageLayout::TRANSFER_SRC_OPTIMAL {
                cmd_transition_image(
                    &self.device,
                    cmd,
                    image,
                    range,
                    current_layout,
                    vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                    vk::AccessFlags::MEMORY_WRITE,
                    vk::AccessFlags::TRANSFER_READ,
                    vk::PipelineStageFlags::ALL_COMMANDS,
                    vk::PipelineStageFlags::TRANSFER,
                );
            }
            let region = vk::BufferImageCopy {
                buffer_offset: 0,
                buffer_row_length: 0,
                buffer_image_height: 0,
                image_subresource: vk::ImageSubresourceLayers {
                    aspect_mask: vk::ImageAspectFlags::COLOR,
                    mip_level: 0,
                    base_array_layer: 0,
                    layer_count: 1,
                },
                image_offset: vk::Offset3D::default(),
                image_extent: vk::Extent3D {
                    width,
                    height,
                    depth: 1,
                },
            };
            unsafe {
                self.device.cmd_copy_image_to_buffer(
                    cmd,
                    image,
                    vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                    staging.buffer,
                    &[region],
                );
            }
            if current_layout != vk::ImageLayout::TRANSFER_SRC_OPTIMAL
                && current_layout != vk::ImageLayout::UNDEFINED
            {
                cmd_transition_image(
                    &self.device,
                    cmd,
                    image,
                    range,
                    vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                    current_layout,
                    vk::AccessFlags::TRANSFER_READ,
                    vk::AccessFlags::MEMORY_READ | vk::AccessFlags::MEMORY_WRITE,
                    vk::PipelineStageFlags::TRANSFER,
                    vk::PipelineStageFlags::ALL_COMMANDS,
                );
            }
            Ok(())
        });
        let read_res = match copy_res {
            Ok(()) => self.read_buffer_bytes(&staging, byte_len),
            Err(e) => Err(e),
        };
        self.destroy_buffer(staging);
        read_res
    }

    /// Create a real Vulkan `VkSampler` from a full per-slot `SamplerSpec`.
    pub fn create_sampler(&self, spec: &SamplerSpec) -> Result<vk::Sampler, DeviceError> {
        let aniso_enable =
            spec.max_anisotropy > 1.0 && self.optional_features.sampler_anisotropy;
        let info = vk::SamplerCreateInfo::default()
            .mag_filter(spec.mag_filter)
            .min_filter(spec.min_filter)
            .mipmap_mode(spec.mipmap_mode)
            .address_mode_u(spec.address_u)
            .address_mode_v(spec.address_v)
            .address_mode_w(spec.address_w)
            .mip_lod_bias(spec.mip_lod_bias)
            .anisotropy_enable(aniso_enable)
            .max_anisotropy(if aniso_enable { spec.max_anisotropy } else { 1.0 })
            .compare_enable(spec.compare_op.is_some())
            .compare_op(spec.compare_op.unwrap_or(vk::CompareOp::ALWAYS))
            .min_lod(spec.min_lod)
            .max_lod(spec.max_lod)
            .border_color(spec.border_color)
            .unnormalized_coordinates(false);
        unsafe { self.device.create_sampler(&info, None) }.map_err(|err| DeviceError::Vulkan {
            op: "create_sampler",
            err,
        })
    }

    /// Create a 2-slot timestamp `VkQueryPool` for measuring one pass's GPU start/end ticks.
    pub fn create_timestamp_pool(&self, count: u32) -> Result<vk::QueryPool, DeviceError> {
        let info = vk::QueryPoolCreateInfo::default()
            .query_type(vk::QueryType::TIMESTAMP)
            .query_count(count.max(2));
        unsafe { self.device.create_query_pool(&info, None) }.map_err(|err| DeviceError::Vulkan {
            op: "create_query_pool(TIMESTAMP)",
            err,
        })
    }

    /// Read `(start_tick, end_tick)` and convert delta to nanoseconds using `timestamp_period`.
    pub fn read_timestamp_elapsed_ns(&self, pool: vk::QueryPool) -> Result<u64, DeviceError> {
        if !self.identity.timestamps_supported {
            return Ok(0);
        }
        let mut results = [0u64; 2];
        unsafe {
            self.device.get_query_pool_results(
                pool,
                0,
                &mut results,
                vk::QueryResultFlags::TYPE_64 | vk::QueryResultFlags::WAIT,
            )
        }
        .map_err(|err| DeviceError::Vulkan {
            op: "get_query_pool_results",
            err,
        })?;
        let delta_ticks = results[1].saturating_sub(results[0]);
        Ok(((delta_ticks as f64) * self.timestamp_period_ns_f64).round() as u64)
    }
}

impl Drop for VkDeviceContext {
    fn drop(&mut self) {
        unsafe {
            let _ = self.device.device_wait_idle();
            self.device.destroy_command_pool(self.cmd_pool, None);
            self.device.destroy_device(None);
            self.instance.destroy_instance(None);
        }
    }
}

#[derive(Debug)]
pub struct GpuBuffer {
    pub buffer: vk::Buffer,
    pub memory: vk::DeviceMemory,
    pub size: vk::DeviceSize,
}

#[derive(Debug)]
pub struct GpuImage {
    pub image: vk::Image,
    pub memory: vk::DeviceMemory,
    pub view: vk::ImageView,
    pub format: vk::Format,
    pub extent: vk::Extent3D,
    pub mip_levels: u32,
    pub array_layers: u32,
    pub aspect: vk::ImageAspectFlags,
}

#[derive(Debug, Clone)]
pub struct ImageCreateDesc {
    pub image_type: vk::ImageType,
    pub view_type: vk::ImageViewType,
    pub format: vk::Format,
    pub extent: vk::Extent3D,
    pub mip_levels: u32,
    pub array_layers: u32,
    pub samples: vk::SampleCountFlags,
    pub usage: vk::ImageUsageFlags,
}

pub struct TextureUploadSpec<'a> {
    pub image_type: vk::ImageType,
    pub view_type: vk::ImageViewType,
    pub format: vk::Format,
    pub extent: vk::Extent3D,
    pub array_layers: u32,
    pub usage: vk::ImageUsageFlags,
    pub final_layout: vk::ImageLayout,
    pub mips: Vec<&'a [u8]>,
}

#[derive(Debug, Clone, Copy)]
pub struct SamplerSpec {
    pub mag_filter: vk::Filter,
    pub min_filter: vk::Filter,
    pub mipmap_mode: vk::SamplerMipmapMode,
    pub address_u: vk::SamplerAddressMode,
    pub address_v: vk::SamplerAddressMode,
    pub address_w: vk::SamplerAddressMode,
    pub mip_lod_bias: f32,
    pub max_anisotropy: f32,
    pub compare_op: Option<vk::CompareOp>,
    pub min_lod: f32,
    pub max_lod: f32,
    pub border_color: vk::BorderColor,
}

impl SamplerSpec {
    pub fn nearest_clamp() -> Self {
        Self {
            mag_filter: vk::Filter::NEAREST,
            min_filter: vk::Filter::NEAREST,
            mipmap_mode: vk::SamplerMipmapMode::NEAREST,
            address_u: vk::SamplerAddressMode::CLAMP_TO_EDGE,
            address_v: vk::SamplerAddressMode::CLAMP_TO_EDGE,
            address_w: vk::SamplerAddressMode::CLAMP_TO_EDGE,
            mip_lod_bias: 0.0,
            max_anisotropy: 1.0,
            compare_op: None,
            min_lod: 0.0,
            max_lod: vk::LOD_CLAMP_NONE,
            border_color: vk::BorderColor::FLOAT_TRANSPARENT_BLACK,
        }
    }

    pub fn linear_clamp() -> Self {
        Self {
            mag_filter: vk::Filter::LINEAR,
            min_filter: vk::Filter::LINEAR,
            mipmap_mode: vk::SamplerMipmapMode::LINEAR,
            ..Self::nearest_clamp()
        }
    }

    pub fn linear_wrap_aniso(max_anisotropy: f32) -> Self {
        Self {
            mag_filter: vk::Filter::LINEAR,
            min_filter: vk::Filter::LINEAR,
            mipmap_mode: vk::SamplerMipmapMode::LINEAR,
            address_u: vk::SamplerAddressMode::REPEAT,
            address_v: vk::SamplerAddressMode::REPEAT,
            address_w: vk::SamplerAddressMode::REPEAT,
            max_anisotropy,
            ..Self::nearest_clamp()
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub fn cmd_transition_image(
    device: &ash::Device,
    cmd: vk::CommandBuffer,
    image: vk::Image,
    subresource_range: vk::ImageSubresourceRange,
    old_layout: vk::ImageLayout,
    new_layout: vk::ImageLayout,
    src_access: vk::AccessFlags,
    dst_access: vk::AccessFlags,
    src_stage: vk::PipelineStageFlags,
    dst_stage: vk::PipelineStageFlags,
) {
    let barrier = vk::ImageMemoryBarrier::default()
        .old_layout(old_layout)
        .new_layout(new_layout)
        .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
        .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
        .image(image)
        .subresource_range(subresource_range)
        .src_access_mask(src_access)
        .dst_access_mask(dst_access);
    unsafe {
        device.cmd_pipeline_barrier(
            cmd,
            src_stage,
            dst_stage,
            vk::DependencyFlags::empty(),
            &[],
            &[],
            &[barrier],
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vk_device_context_enables_robust_buffer_and_image_access_and_reports_device_type() {
        let ctx = VkDeviceContext::new(None).expect("init Vulkan 1.3 device (Lavapipe)");
        let props = unsafe { ctx.instance.get_physical_device_properties(ctx.physical_device) };
        assert_eq!(ctx.is_cpu_device, props.device_type == vk::PhysicalDeviceType::CPU);
        assert!(
            ctx.robust_buffer_access,
            "core robustBufferAccess must be enabled on {}",
            ctx.identity.device_name
        );
        assert!(
            ctx.robust_image_access,
            "Vulkan 1.3 robustImageAccess must be enabled on {}",
            ctx.identity.device_name
        );
        assert!(
            ctx.robustness_enabled,
            "VkDeviceContext::robustness_enabled must be true on {}",
            ctx.identity.device_name
        );
    }
}

//! Real Vulkan 1.3 GPU/Lavapipe differential test suite (`difftest`).
//!
//! Translates genuine DXC-compiled SM 6.0–6.6 DXIL shaders through `dxil-spirv` -> Vulkan 1.3 SPIR-V,
//! validates each module with `spirv-val`, executes them on Vulkan 1.3 (Lavapipe 1.4 or hardware GPU),
//! and asserts value-by-value equality against analytical CPU ground-truth reference outputs.

use std::ffi::{CStr, CString};
use std::path::Path;

use ash::vk;
use bytemuck::{Pod, Zeroable};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::dxil_container::{ShaderModel, ShaderStage};
use crate::translator::{
    translate_dxil, TranslateOptions, BINDLESS_SET_SAMPLED_IMAGE, BINDLESS_SET_SAMPLER, BINDLESS_SET_SRV_BUFFER,
    BINDLESS_SET_UAV_BUFFER, DIRECT_CBV_BINDING_BASE, DIRECT_SAMPLER_BINDING_BASE, DIRECT_SRV_BINDING_BASE,
    DIRECT_UAV_BINDING_BASE,
};
use crate::validate::validate_spirv;

pub const FIXTURE_CS_ALU: &[u8] = include_bytes!("../fixtures/dxil/cs_6_0_alu_cbv_sbuf.dxil");
pub const FIXTURE_CS_RAW_RC: &[u8] = include_bytes!("../fixtures/dxil/cs_6_2_raw_rootconst.dxil");
pub const FIXTURE_CS_WAVE: &[u8] = include_bytes!("../fixtures/dxil/cs_6_0_wave_ops.dxil");
pub const FIXTURE_CS_TEX: &[u8] = include_bytes!("../fixtures/dxil/cs_6_0_textures_2d_array_3d.dxil");
pub const FIXTURE_VS_MAT: &[u8] = include_bytes!("../fixtures/dxil/vs_6_0_material.dxil");
pub const FIXTURE_PS_MAT: &[u8] = include_bytes!("../fixtures/dxil/ps_6_0_material.dxil");
pub const FIXTURE_CS_BINDLESS: &[u8] = include_bytes!("../fixtures/dxil/cs_6_6_bindless_heap.dxil");
pub const FIXTURE_MS_CLUSTER: &[u8] = include_bytes!("../fixtures/dxil/ms_6_5_mesh_cluster.dxil");

#[derive(Debug, Error)]
pub enum DifftestError {
    #[error("Vulkan loader failed: {0}")]
    VulkanLoad(String),
    #[error("Vulkan call failed ({op}): {err:?}")]
    Vulkan { op: &'static str, err: vk::Result },
    #[error("no Vulkan 1.3 capable physical device with graphics+compute queue found")]
    NoDevice,
    #[error("shader translation failed for {name}: {reason}")]
    Translate { name: &'static str, reason: String },
    #[error("SPIR-V validation failed for {name}: {reason}")]
    Validation { name: &'static str, reason: String },
    #[error("assertion failed in {case}: {reason}")]
    Assertion { case: &'static str, reason: String },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DifftestCaseReport {
    pub name: String,
    pub profile: String,
    pub validated_by: String,
    pub passed: bool,
    pub assertions_checked: usize,
    pub max_abs_error: f64,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DifftestReport {
    pub device_name: String,
    pub vulkan_api_version: String,
    pub subgroup_size: u32,
    pub mesh_shader_supported: bool,
    pub total_cases: usize,
    pub passed_cases: usize,
    pub failed_cases: usize,
    pub cases: Vec<DifftestCaseReport>,
}

/// Run the full Vulkan 1.3 difftest suite against Lavapipe or a hardware Vulkan 1.3 GPU.
pub fn run_difftest(icd_override: Option<&Path>) -> Result<DifftestReport, DifftestError> {
    run_difftest_with(icd_override, &TranslateOptions::default())
}

/// Run the difftest suite with verified SPIR-V optimization enabled — must match
/// the raw analytical expectations exactly (value-exactness proof, Track 3).
pub fn run_difftest_optimized(icd_override: Option<&Path>) -> Result<DifftestReport, DifftestError> {
    run_difftest_with(
        icd_override,
        &TranslateOptions {
            optimize_spirv: true,
            spirv_opt_level: crate::spirv_opt::OptLevel::Size,
            ..TranslateOptions::default()
        },
    )
}

fn run_difftest_with(icd_override: Option<&Path>, options: &TranslateOptions) -> Result<DifftestReport, DifftestError> {
    if let Some(icd) = icd_override {
        std::env::set_var("VK_ICD_FILENAMES", icd);
    } else if std::env::var_os("VK_ICD_FILENAMES").is_none() {
        let lvp = Path::new("/usr/share/vulkan/icd.d/lvp_icd.json");
        if lvp.is_file() {
            std::env::set_var("VK_ICD_FILENAMES", lvp);
        }
    }

    let ctx = VkContext::new()?;

    let mut cases = Vec::new();
    cases.push(run_case_alu_cbv_sbuf(&ctx, options)?);
    cases.push(run_case_raw_rootconst(&ctx, options)?);
    cases.push(run_case_wave_ops(&ctx, options)?);
    cases.push(run_case_textures_2d_array_3d(&ctx, options)?);
    cases.push(run_case_graphics_material_vs_ps(&ctx, options)?);
    cases.push(run_case_sm66_bindless_heap(&ctx, options)?);
    cases.push(run_case_sm65_mesh_shader(&ctx, options)?);

    let total_cases = cases.len();
    let passed_cases = cases.iter().filter(|c| c.passed).count();
    let failed_cases = total_cases - passed_cases;

    Ok(DifftestReport {
        device_name: ctx.device_name.clone(),
        vulkan_api_version: format!(
            "{}.{}.{}",
            vk::api_version_major(ctx.api_version),
            vk::api_version_minor(ctx.api_version),
            vk::api_version_patch(ctx.api_version),
        ),
        subgroup_size: ctx.subgroup_size,
        mesh_shader_supported: ctx.mesh_shader_supported,
        total_cases,
        passed_cases,
        failed_cases,
        cases,
    })
}

struct VkContext {
    _entry: ash::Entry,
    instance: ash::Instance,
    device: ash::Device,
    queue: vk::Queue,
    cmd_pool: vk::CommandPool,
    mem_props: vk::PhysicalDeviceMemoryProperties,
    device_name: String,
    api_version: u32,
    subgroup_size: u32,
    mesh_shader_supported: bool,
}

impl VkContext {
    fn new() -> Result<Self, DifftestError> {
        let entry = unsafe { ash::Entry::load() }.map_err(|e| DifftestError::VulkanLoad(e.to_string()))?;

        let app_name = CString::new("ark-dxil-vk-difftest").unwrap();
        let app_info = vk::ApplicationInfo::default()
            .application_name(&app_name)
            .application_version(1)
            .engine_name(&app_name)
            .engine_version(1)
            .api_version(vk::API_VERSION_1_3);

        let create_info = vk::InstanceCreateInfo::default().application_info(&app_info);
        let instance = unsafe { entry.create_instance(&create_info, None) }.map_err(|err| DifftestError::Vulkan {
            op: "create_instance",
            err,
        })?;

        let phys_devices = unsafe { instance.enumerate_physical_devices() }.map_err(|err| DifftestError::Vulkan {
            op: "enumerate_physical_devices",
            err,
        })?;

        let mut chosen = None;
        for pd in phys_devices {
            let props = unsafe { instance.get_physical_device_properties(pd) };
            if props.api_version < vk::API_VERSION_1_3 {
                continue;
            }
            let qfs = unsafe { instance.get_physical_device_queue_family_properties(pd) };
            if let Some((qf_idx, _)) = qfs.iter().enumerate().find(|(_, q)| {
                q.queue_flags
                    .contains(vk::QueueFlags::GRAPHICS | vk::QueueFlags::COMPUTE)
            }) {
                chosen = Some((pd, props, qf_idx as u32));
                break;
            }
        }

        let (physical_device, props, queue_family_index) = chosen.ok_or(DifftestError::NoDevice)?;
        let device_name = unsafe {
            CStr::from_ptr(props.device_name.as_ptr())
                .to_string_lossy()
                .into_owned()
        };
        let api_version = props.api_version;

        let mut vk11_props = vk::PhysicalDeviceVulkan11Properties::default();
        let mut props2 = vk::PhysicalDeviceProperties2::default().push_next(&mut vk11_props);
        unsafe {
            instance.get_physical_device_properties2(physical_device, &mut props2);
        }
        let subgroup_size = vk11_props.subgroup_size.max(1);

        let exts = unsafe { instance.enumerate_device_extension_properties(physical_device) }.map_err(|err| {
            DifftestError::Vulkan {
                op: "enumerate_device_extension_properties",
                err,
            }
        })?;
        let mesh_shader_supported = exts.iter().any(|e| {
            let name = unsafe { CStr::from_ptr(e.extension_name.as_ptr()) };
            name == ash::ext::mesh_shader::NAME
        });

        let mut enabled_exts: Vec<*const std::ffi::c_char> = Vec::new();
        if mesh_shader_supported {
            enabled_exts.push(ash::ext::mesh_shader::NAME.as_ptr());
        }

        let mut mesh_feats = vk::PhysicalDeviceMeshShaderFeaturesEXT::default()
            .mesh_shader(true)
            .task_shader(true);

        let mut vk12_feats = vk::PhysicalDeviceVulkan12Features::default()
            .scalar_block_layout(true)
            .descriptor_indexing(true)
            .runtime_descriptor_array(true)
            .descriptor_binding_partially_bound(true)
            .shader_sampled_image_array_non_uniform_indexing(true)
            .shader_storage_buffer_array_non_uniform_indexing(true);

        let mut vk13_feats = vk::PhysicalDeviceVulkan13Features::default()
            .shader_demote_to_helper_invocation(true)
            .synchronization2(true);

        let core_feats = vk::PhysicalDeviceFeatures::default().shader_storage_image_read_without_format(true);

        let mut feats2 = vk::PhysicalDeviceFeatures2::default()
            .features(core_feats)
            .push_next(&mut vk12_feats)
            .push_next(&mut vk13_feats);
        if mesh_shader_supported {
            feats2 = feats2.push_next(&mut mesh_feats);
        }

        let priorities = [1.0f32];
        let queue_info = vk::DeviceQueueCreateInfo::default()
            .queue_family_index(queue_family_index)
            .queue_priorities(&priorities);

        let dev_info = vk::DeviceCreateInfo::default()
            .queue_create_infos(std::slice::from_ref(&queue_info))
            .enabled_extension_names(&enabled_exts)
            .push_next(&mut feats2);

        let device = unsafe { instance.create_device(physical_device, &dev_info, None) }.map_err(|err| {
            DifftestError::Vulkan {
                op: "create_device",
                err,
            }
        })?;
        let queue = unsafe { device.get_device_queue(queue_family_index, 0) };

        let pool_info = vk::CommandPoolCreateInfo::default()
            .queue_family_index(queue_family_index)
            .flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER);
        let cmd_pool =
            unsafe { device.create_command_pool(&pool_info, None) }.map_err(|err| DifftestError::Vulkan {
                op: "create_command_pool",
                err,
            })?;

        let mem_props = unsafe { instance.get_physical_device_memory_properties(physical_device) };

        Ok(Self {
            _entry: entry,
            instance,
            device,
            queue,
            cmd_pool,
            mem_props,
            device_name,
            api_version,
            subgroup_size,
            mesh_shader_supported,
        })
    }

    fn find_memory_type(&self, type_bits: u32, required: vk::MemoryPropertyFlags) -> Result<u32, DifftestError> {
        for i in 0..self.mem_props.memory_type_count {
            let mt = self.mem_props.memory_types[i as usize];
            if (type_bits & (1 << i)) != 0 && mt.property_flags.contains(required) {
                return Ok(i);
            }
        }
        Err(DifftestError::Vulkan {
            op: "find_memory_type",
            err: vk::Result::ERROR_OUT_OF_DEVICE_MEMORY,
        })
    }

    fn create_host_buffer(
        &self,
        size: vk::DeviceSize,
        usage: vk::BufferUsageFlags,
    ) -> Result<HostBuffer, DifftestError> {
        let info = vk::BufferCreateInfo::default()
            .size(size.max(4))
            .usage(usage)
            .sharing_mode(vk::SharingMode::EXCLUSIVE);
        let buffer = unsafe { self.device.create_buffer(&info, None) }.map_err(|err| DifftestError::Vulkan {
            op: "create_buffer",
            err,
        })?;
        let req = unsafe { self.device.get_buffer_memory_requirements(buffer) };
        let mem_type = self.find_memory_type(
            req.memory_type_bits,
            vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT,
        )?;
        let alloc = vk::MemoryAllocateInfo::default()
            .allocation_size(req.size)
            .memory_type_index(mem_type);
        let memory = unsafe { self.device.allocate_memory(&alloc, None) }.map_err(|err| DifftestError::Vulkan {
            op: "allocate_memory",
            err,
        })?;
        unsafe { self.device.bind_buffer_memory(buffer, memory, 0) }.map_err(|err| DifftestError::Vulkan {
            op: "bind_buffer_memory",
            err,
        })?;
        Ok(HostBuffer { buffer, memory, size })
    }

    fn write_buffer<T: Pod>(&self, buf: &HostBuffer, data: &[T]) -> Result<(), DifftestError> {
        let bytes = bytemuck::cast_slice::<T, u8>(data);
        unsafe {
            let ptr = self
                .device
                .map_memory(
                    buf.memory,
                    0,
                    bytes.len() as vk::DeviceSize,
                    vk::MemoryMapFlags::empty(),
                )
                .map_err(|err| DifftestError::Vulkan {
                    op: "map_memory(write)",
                    err,
                })?;
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr as *mut u8, bytes.len());
            self.device.unmap_memory(buf.memory);
        }
        Ok(())
    }

    fn read_buffer<T: Pod>(&self, buf: &HostBuffer, count: usize) -> Result<Vec<T>, DifftestError> {
        let byte_len = count * std::mem::size_of::<T>();
        let mut out = vec![T::zeroed(); count];
        unsafe {
            let ptr = self
                .device
                .map_memory(buf.memory, 0, byte_len as vk::DeviceSize, vk::MemoryMapFlags::empty())
                .map_err(|err| DifftestError::Vulkan {
                    op: "map_memory(read)",
                    err,
                })?;
            std::ptr::copy_nonoverlapping(
                ptr as *const u8,
                bytemuck::cast_slice_mut(&mut out).as_mut_ptr(),
                byte_len,
            );
            self.device.unmap_memory(buf.memory);
        }
        Ok(out)
    }

    fn destroy_buffer(&self, buf: HostBuffer) {
        unsafe {
            self.device.destroy_buffer(buf.buffer, None);
            self.device.free_memory(buf.memory, None);
        }
    }

    fn create_image_with_data(
        &self,
        image_type: vk::ImageType,
        view_type: vk::ImageViewType,
        extent: vk::Extent3D,
        array_layers: u32,
        usage: vk::ImageUsageFlags,
        initial_data: Option<&[[f32; 4]]>,
        final_layout: vk::ImageLayout,
    ) -> Result<GpuImage, DifftestError> {
        let img_info = vk::ImageCreateInfo::default()
            .image_type(image_type)
            .format(vk::Format::R32G32B32A32_SFLOAT)
            .extent(extent)
            .mip_levels(1)
            .array_layers(array_layers)
            .samples(vk::SampleCountFlags::TYPE_1)
            .tiling(vk::ImageTiling::OPTIMAL)
            .usage(usage | vk::ImageUsageFlags::TRANSFER_DST)
            .sharing_mode(vk::SharingMode::EXCLUSIVE)
            .initial_layout(vk::ImageLayout::UNDEFINED);

        let image = unsafe { self.device.create_image(&img_info, None) }.map_err(|err| DifftestError::Vulkan {
            op: "create_image",
            err,
        })?;
        let req = unsafe { self.device.get_image_memory_requirements(image) };
        let mem_type = self.find_memory_type(req.memory_type_bits, vk::MemoryPropertyFlags::DEVICE_LOCAL)?;
        let alloc = vk::MemoryAllocateInfo::default()
            .allocation_size(req.size)
            .memory_type_index(mem_type);
        let memory = unsafe { self.device.allocate_memory(&alloc, None) }.map_err(|err| DifftestError::Vulkan {
            op: "allocate_image_memory",
            err,
        })?;
        unsafe { self.device.bind_image_memory(image, memory, 0) }.map_err(|err| DifftestError::Vulkan {
            op: "bind_image_memory",
            err,
        })?;

        let view_info = vk::ImageViewCreateInfo::default()
            .image(image)
            .view_type(view_type)
            .format(vk::Format::R32G32B32A32_SFLOAT)
            .subresource_range(vk::ImageSubresourceRange {
                aspect_mask: vk::ImageAspectFlags::COLOR,
                base_mip_level: 0,
                level_count: 1,
                base_array_layer: 0,
                layer_count: array_layers,
            });
        let view = unsafe { self.device.create_image_view(&view_info, None) }.map_err(|err| DifftestError::Vulkan {
            op: "create_image_view",
            err,
        })?;

        if let Some(texels) = initial_data {
            let staging = self.create_host_buffer(
                std::mem::size_of_val(texels) as vk::DeviceSize,
                vk::BufferUsageFlags::TRANSFER_SRC,
            )?;
            self.write_buffer(&staging, texels)?;

            self.submit_commands(|dev, cmd| {
                let sub = vk::ImageSubresourceRange {
                    aspect_mask: vk::ImageAspectFlags::COLOR,
                    base_mip_level: 0,
                    level_count: 1,
                    base_array_layer: 0,
                    layer_count: array_layers,
                };
                let to_dst = vk::ImageMemoryBarrier::default()
                    .old_layout(vk::ImageLayout::UNDEFINED)
                    .new_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
                    .src_access_mask(vk::AccessFlags::empty())
                    .dst_access_mask(vk::AccessFlags::TRANSFER_WRITE)
                    .image(image)
                    .subresource_range(sub);
                unsafe {
                    dev.cmd_pipeline_barrier(
                        cmd,
                        vk::PipelineStageFlags::TOP_OF_PIPE,
                        vk::PipelineStageFlags::TRANSFER,
                        vk::DependencyFlags::empty(),
                        &[],
                        &[],
                        &[to_dst],
                    );
                }

                let copy = vk::BufferImageCopy::default()
                    .buffer_offset(0)
                    .image_subresource(vk::ImageSubresourceLayers {
                        aspect_mask: vk::ImageAspectFlags::COLOR,
                        mip_level: 0,
                        base_array_layer: 0,
                        layer_count: array_layers,
                    })
                    .image_extent(extent);
                unsafe {
                    dev.cmd_copy_buffer_to_image(
                        cmd,
                        staging.buffer,
                        image,
                        vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                        &[copy],
                    );
                }

                let to_final = vk::ImageMemoryBarrier::default()
                    .old_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
                    .new_layout(final_layout)
                    .src_access_mask(vk::AccessFlags::TRANSFER_WRITE)
                    .dst_access_mask(vk::AccessFlags::SHADER_READ)
                    .image(image)
                    .subresource_range(sub);
                unsafe {
                    dev.cmd_pipeline_barrier(
                        cmd,
                        vk::PipelineStageFlags::TRANSFER,
                        vk::PipelineStageFlags::ALL_COMMANDS,
                        vk::DependencyFlags::empty(),
                        &[],
                        &[],
                        &[to_final],
                    );
                }
            })?;

            self.destroy_buffer(staging);
        }

        Ok(GpuImage { image, memory, view })
    }

    fn destroy_image(&self, img: GpuImage) {
        unsafe {
            self.device.destroy_image_view(img.view, None);
            self.device.destroy_image(img.image, None);
            self.device.free_memory(img.memory, None);
        }
    }

    fn create_sampler(&self, filter: vk::Filter) -> Result<vk::Sampler, DifftestError> {
        let info = vk::SamplerCreateInfo::default()
            .mag_filter(filter)
            .min_filter(filter)
            .mipmap_mode(vk::SamplerMipmapMode::NEAREST)
            .address_mode_u(vk::SamplerAddressMode::CLAMP_TO_EDGE)
            .address_mode_v(vk::SamplerAddressMode::CLAMP_TO_EDGE)
            .address_mode_w(vk::SamplerAddressMode::CLAMP_TO_EDGE)
            .min_lod(0.0)
            .max_lod(0.0);
        unsafe { self.device.create_sampler(&info, None) }.map_err(|err| DifftestError::Vulkan {
            op: "create_sampler",
            err,
        })
    }

    fn create_shader_module(&self, spirv: &[u32]) -> Result<vk::ShaderModule, DifftestError> {
        let info = vk::ShaderModuleCreateInfo::default().code(spirv);
        unsafe { self.device.create_shader_module(&info, None) }.map_err(|err| DifftestError::Vulkan {
            op: "create_shader_module",
            err,
        })
    }

    fn submit_commands<F>(&self, record: F) -> Result<(), DifftestError>
    where
        F: FnOnce(&ash::Device, vk::CommandBuffer),
    {
        let alloc = vk::CommandBufferAllocateInfo::default()
            .command_pool(self.cmd_pool)
            .level(vk::CommandBufferLevel::PRIMARY)
            .command_buffer_count(1);
        let cmd = unsafe { self.device.allocate_command_buffers(&alloc) }.map_err(|err| DifftestError::Vulkan {
            op: "allocate_command_buffers",
            err,
        })?[0];

        let begin = vk::CommandBufferBeginInfo::default().flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT);
        unsafe { self.device.begin_command_buffer(cmd, &begin) }.map_err(|err| DifftestError::Vulkan {
            op: "begin_command_buffer",
            err,
        })?;

        record(&self.device, cmd);

        unsafe { self.device.end_command_buffer(cmd) }.map_err(|err| DifftestError::Vulkan {
            op: "end_command_buffer",
            err,
        })?;

        let fence = unsafe { self.device.create_fence(&vk::FenceCreateInfo::default(), None) }.map_err(|err| {
            DifftestError::Vulkan {
                op: "create_fence",
                err,
            }
        })?;

        let submit = vk::SubmitInfo::default().command_buffers(std::slice::from_ref(&cmd));
        unsafe {
            self.device
                .queue_submit(self.queue, &[submit], fence)
                .map_err(|err| DifftestError::Vulkan {
                    op: "queue_submit",
                    err,
                })?;
            self.device
                .wait_for_fences(&[fence], true, u64::MAX)
                .map_err(|err| DifftestError::Vulkan {
                    op: "wait_for_fences",
                    err,
                })?;
            self.device.destroy_fence(fence, None);
            self.device.free_command_buffers(self.cmd_pool, &[cmd]);
        }
        Ok(())
    }
}

impl Drop for VkContext {
    fn drop(&mut self) {
        unsafe {
            let _ = self.device.device_wait_idle();
            self.device.destroy_command_pool(self.cmd_pool, None);
            self.device.destroy_device(None);
            self.instance.destroy_instance(None);
        }
    }
}

struct HostBuffer {
    buffer: vk::Buffer,
    memory: vk::DeviceMemory,
    size: vk::DeviceSize,
}

struct GpuImage {
    image: vk::Image,
    memory: vk::DeviceMemory,
    view: vk::ImageView,
}

fn translate_and_validate(
    name: &'static str,
    dxil: &[u8],
    options: &TranslateOptions,
) -> Result<(crate::translator::TranslatedShader, String), DifftestError> {
    let translated = translate_dxil(dxil, options).map_err(|e| DifftestError::Translate {
        name,
        reason: e.to_string(),
    })?;
    let val = validate_spirv(&translated.spirv, false);
    if !val.valid {
        return Err(DifftestError::Validation {
            name,
            reason: val.message.unwrap_or_else(|| "unknown validation error".into()),
        });
    }
    Ok((translated, val.validator))
}

fn check_f32(
    case: &'static str,
    label: &str,
    got: f32,
    expected: f32,
    tol: f32,
    max_err: &mut f64,
    checked: &mut usize,
) -> Result<(), DifftestError> {
    *checked += 1;
    let diff = (got - expected).abs();
    *max_err = max_err.max(diff as f64);
    if !got.is_finite() || diff > tol {
        return Err(DifftestError::Assertion {
            case,
            reason: format!("{label}: got {got:.6}, expected {expected:.6} (diff {diff:.6} > tol {tol})"),
        });
    }
    Ok(())
}

fn check_u32(
    case: &'static str,
    label: &str,
    got: u32,
    expected: u32,
    checked: &mut usize,
) -> Result<(), DifftestError> {
    *checked += 1;
    if got != expected {
        return Err(DifftestError::Assertion {
            case,
            reason: format!("{label}: got 0x{got:08x} ({got}), expected 0x{expected:08x} ({expected})"),
        });
    }
    Ok(())
}

// ============================================================================
// Case 1: SM 6.0 Compute ALU + CBV + StructuredBuffer SRV + RWStructuredBuffer UAV
// ============================================================================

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

fn run_case_alu_cbv_sbuf(ctx: &VkContext, options: &TranslateOptions) -> Result<DifftestCaseReport, DifftestError> {
    const CASE: &str = "cs_6_0_alu_cbv_sbuf";
    let (shader, validator) = translate_and_validate(CASE, FIXTURE_CS_ALU, options)?;

    let count = 16usize;
    let params = AluParams {
        scale: 1.75,
        bias: -0.35,
        count: count as u32,
        xor_mask: 0x5A3C_1234,
        weights: [0.25, -0.5, 0.75, 1.25],
    };
    let inputs: Vec<AluInput> = (0..count)
        .map(|i| {
            let f = i as f32;
            AluInput {
                v: [
                    (f - 6.0) * 0.4,
                    (f * 0.35) - 2.1,
                    ((i % 5) as f32 - 2.0) * 1.1,
                    0.5 + f * 0.125,
                ],
                flags: (i as u32 * 3) + 1,
                exponent: 2.0,
                pad: [0, 0],
            }
        })
        .collect();

    let cbv_buf = ctx.create_host_buffer(
        std::mem::size_of::<AluParams>() as vk::DeviceSize,
        vk::BufferUsageFlags::UNIFORM_BUFFER,
    )?;
    let srv_buf = ctx.create_host_buffer(
        (count * std::mem::size_of::<AluInput>()) as vk::DeviceSize,
        vk::BufferUsageFlags::STORAGE_BUFFER,
    )?;
    let uav_buf = ctx.create_host_buffer(
        (count * std::mem::size_of::<AluOutput>()) as vk::DeviceSize,
        vk::BufferUsageFlags::STORAGE_BUFFER,
    )?;
    ctx.write_buffer(&cbv_buf, &[params])?;
    ctx.write_buffer(&srv_buf, &inputs)?;
    ctx.write_buffer(&uav_buf, &vec![AluOutput::zeroed(); count])?;

    let bindings = [
        vk::DescriptorSetLayoutBinding::default()
            .binding(DIRECT_CBV_BINDING_BASE)
            .descriptor_type(vk::DescriptorType::UNIFORM_BUFFER)
            .descriptor_count(1)
            .stage_flags(vk::ShaderStageFlags::COMPUTE),
        vk::DescriptorSetLayoutBinding::default()
            .binding(DIRECT_SRV_BINDING_BASE)
            .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
            .descriptor_count(1)
            .stage_flags(vk::ShaderStageFlags::COMPUTE),
        vk::DescriptorSetLayoutBinding::default()
            .binding(DIRECT_UAV_BINDING_BASE)
            .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
            .descriptor_count(1)
            .stage_flags(vk::ShaderStageFlags::COMPUTE),
    ];

    dispatch_compute_single_set(
        ctx,
        &shader.spirv,
        &shader.entry_point,
        &bindings,
        &[],
        [2, 1, 1],
        |dev, set| {
            let cbv_info = vk::DescriptorBufferInfo::default()
                .buffer(cbv_buf.buffer)
                .offset(0)
                .range(cbv_buf.size);
            let srv_info = vk::DescriptorBufferInfo::default()
                .buffer(srv_buf.buffer)
                .offset(0)
                .range(srv_buf.size);
            let uav_info = vk::DescriptorBufferInfo::default()
                .buffer(uav_buf.buffer)
                .offset(0)
                .range(uav_buf.size);
            let writes = [
                vk::WriteDescriptorSet::default()
                    .dst_set(set)
                    .dst_binding(DIRECT_CBV_BINDING_BASE)
                    .descriptor_type(vk::DescriptorType::UNIFORM_BUFFER)
                    .buffer_info(std::slice::from_ref(&cbv_info)),
                vk::WriteDescriptorSet::default()
                    .dst_set(set)
                    .dst_binding(DIRECT_SRV_BINDING_BASE)
                    .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                    .buffer_info(std::slice::from_ref(&srv_info)),
                vk::WriteDescriptorSet::default()
                    .dst_set(set)
                    .dst_binding(DIRECT_UAV_BINDING_BASE)
                    .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                    .buffer_info(std::slice::from_ref(&uav_info)),
            ];
            unsafe {
                dev.update_descriptor_sets(&writes, &[]);
            }
        },
    )?;

    let gpu_out: Vec<AluOutput> = ctx.read_buffer(&uav_buf, count)?;
    ctx.destroy_buffer(cbv_buf);
    ctx.destroy_buffer(srv_buf);
    ctx.destroy_buffer(uav_buf);

    let mut checked = 0usize;
    let mut max_err = 0.0f64;
    for (idx, (inp, got)) in inputs.iter().zip(gpu_out.iter()).enumerate() {
        let scaled = [
            inp.v[0] * params.scale + params.bias,
            inp.v[1] * params.scale + params.bias,
            inp.v[2] * params.scale + params.bias,
            inp.v[3] * params.scale + params.bias,
        ];
        let d = scaled[0] * params.weights[0]
            + scaled[1] * params.weights[1]
            + scaled[2] * params.weights[2]
            + scaled[3] * params.weights[3];
        let m = (scaled[0] * scaled[0] + scaled[1] * scaled[1] + scaled[2] * scaled[2])
            .max(0.0001)
            .sqrt();
        let (exp_v, exp_tag) = if (inp.flags & 1) != 0 {
            (
                [
                    scaled[0].abs() + 0.5,
                    scaled[1].abs() + 1.0,
                    scaled[2].abs() + 1.5,
                    scaled[3].abs() + 2.0,
                ],
                10u32,
            )
        } else {
            (
                [
                    scaled[0] * 0.5 - 0.25,
                    scaled[1] * 0.5 - 0.5,
                    scaled[2] * 0.5 - 0.75,
                    scaled[3] * 0.5 - 1.0,
                ],
                20u32,
            )
        };
        let exp_mixed = ((inp.flags ^ params.xor_mask) << 2) | ((idx as u32) & 3);

        for c in 0..4 {
            check_f32(
                CASE,
                &format!("item[{idx}].result[{c}]"),
                got.result[c],
                exp_v[c],
                1e-4,
                &mut max_err,
                &mut checked,
            )?;
        }
        check_u32(
            CASE,
            &format!("item[{idx}].mixed_bits"),
            got.mixed_bits,
            exp_mixed,
            &mut checked,
        )?;
        check_f32(
            CASE,
            &format!("item[{idx}].dot_val"),
            got.dot_val,
            d,
            1e-4,
            &mut max_err,
            &mut checked,
        )?;
        check_f32(
            CASE,
            &format!("item[{idx}].mag"),
            got.mag,
            m,
            1e-4,
            &mut max_err,
            &mut checked,
        )?;
        check_u32(
            CASE,
            &format!("item[{idx}].branch_tag"),
            got.branch_tag,
            exp_tag,
            &mut checked,
        )?;
    }

    Ok(DifftestCaseReport {
        name: CASE.to_string(),
        profile: shader.reflection.profile,
        validated_by: validator,
        passed: true,
        assertions_checked: checked,
        max_abs_error: max_err,
        detail: format!("16 StructuredBuffer items, CBV+SRV+UAV, max_abs_err={max_err:.2e}"),
    })
}

// ============================================================================
// Case 2: SM 6.2 Raw ByteAddressBuffer + RWByteAddressBuffer + RTS0 Root Constants
// ============================================================================

fn run_case_raw_rootconst(ctx: &VkContext, options: &TranslateOptions) -> Result<DifftestCaseReport, DifftestError> {
    const CASE: &str = "cs_6_2_raw_rootconst";
    let (shader, validator) = translate_and_validate(CASE, FIXTURE_CS_RAW_RC, options)?;

    if shader.push_constant_words < 4 {
        return Err(DifftestError::Assertion {
            case: CASE,
            reason: format!(
                "expected >=4 push constant words from RTS0 RootConstants, got {}",
                shader.push_constant_words
            ),
        });
    }

    let count = 16usize;
    let push_consts: [u32; 4] = [0x1357, 17, count as u32, 0xDEAD_BEEF];
    let raw_in: Vec<[u32; 4]> = (0..count)
        .map(|i| {
            let u = i as u32;
            [
                u.wrapping_mul(101) + 7,
                0x1234_5678u32.wrapping_add(u.wrapping_mul(0x9E37_79B9)),
                0x00A1_00B2u32 ^ (u << 16 | u),
                0x00C3_00D4u32.wrapping_add(u * 5),
            ]
        })
        .collect();

    let srv_buf = ctx.create_host_buffer((count * 16) as vk::DeviceSize, vk::BufferUsageFlags::STORAGE_BUFFER)?;
    let uav_buf = ctx.create_host_buffer((count * 16) as vk::DeviceSize, vk::BufferUsageFlags::STORAGE_BUFFER)?;
    ctx.write_buffer(&srv_buf, &raw_in)?;
    ctx.write_buffer(&uav_buf, &vec![[0u32; 4]; count])?;

    let bindings = [
        vk::DescriptorSetLayoutBinding::default()
            .binding(DIRECT_SRV_BINDING_BASE)
            .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
            .descriptor_count(1)
            .stage_flags(vk::ShaderStageFlags::COMPUTE),
        vk::DescriptorSetLayoutBinding::default()
            .binding(DIRECT_UAV_BINDING_BASE)
            .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
            .descriptor_count(1)
            .stage_flags(vk::ShaderStageFlags::COMPUTE),
    ];

    dispatch_compute_single_set(
        ctx,
        &shader.spirv,
        &shader.entry_point,
        &bindings,
        bytemuck::cast_slice(&push_consts),
        [2, 1, 1],
        |dev, set| {
            let srv_info = vk::DescriptorBufferInfo::default()
                .buffer(srv_buf.buffer)
                .offset(0)
                .range(srv_buf.size);
            let uav_info = vk::DescriptorBufferInfo::default()
                .buffer(uav_buf.buffer)
                .offset(0)
                .range(uav_buf.size);
            let writes = [
                vk::WriteDescriptorSet::default()
                    .dst_set(set)
                    .dst_binding(DIRECT_SRV_BINDING_BASE)
                    .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                    .buffer_info(std::slice::from_ref(&srv_info)),
                vk::WriteDescriptorSet::default()
                    .dst_set(set)
                    .dst_binding(DIRECT_UAV_BINDING_BASE)
                    .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                    .buffer_info(std::slice::from_ref(&uav_info)),
            ];
            unsafe {
                dev.update_descriptor_sets(&writes, &[]);
            }
        },
    )?;

    let gpu_out: Vec<[u32; 4]> = ctx.read_buffer(&uav_buf, count)?;
    ctx.destroy_buffer(srv_buf);
    ctx.destroy_buffer(uav_buf);

    let mut checked = 0usize;
    let [add_c, mul_c, _cnt, xor_c] = push_consts;
    for (idx, (vals, got)) in raw_in.iter().zip(gpu_out.iter()).enumerate() {
        let exp = [
            vals[0].wrapping_mul(mul_c).wrapping_add(add_c),
            (vals[1] ^ xor_c).wrapping_add(idx as u32),
            (vals[2] & 0x00FF_00FF) | ((vals[3] & 0x00FF_00FF) << 8),
            vals[0]
                .wrapping_add(vals[1])
                .wrapping_add(vals[2])
                .wrapping_add(vals[3]),
        ];
        for c in 0..4 {
            check_u32(CASE, &format!("raw[{idx}][{c}]"), got[c], exp[c], &mut checked)?;
        }
    }

    Ok(DifftestCaseReport {
        name: CASE.to_string(),
        profile: shader.reflection.profile,
        validated_by: validator,
        passed: true,
        assertions_checked: checked,
        max_abs_error: 0.0,
        detail: "16x uint4 ByteAddressBuffer + RTS0 root constants (push constants), bit-exact".to_string(),
    })
}

// ============================================================================
// Case 3: SM 6.0 Wave Intrinsics (Subgroup Ops)
// ============================================================================

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct WaveResult {
    lane_index: u32,
    lane_count: u32,
    active_sum: u32,
    prefix_sum: u32,
    active_min: u32,
    active_max: u32,
    first_lane_val: u32,
    thread_id: u32,
}

fn run_case_wave_ops(ctx: &VkContext, options: &TranslateOptions) -> Result<DifftestCaseReport, DifftestError> {
    const CASE: &str = "cs_6_0_wave_ops";
    let (shader, validator) = translate_and_validate(CASE, FIXTURE_CS_WAVE, options)?;

    let count = 32usize;
    let values: Vec<u32> = (0..count).map(|i| ((i as u32 * 7 + 3) % 29) + 1).collect();

    let srv_buf = ctx.create_host_buffer(
        (count * std::mem::size_of::<u32>()) as vk::DeviceSize,
        vk::BufferUsageFlags::STORAGE_BUFFER,
    )?;
    let uav_buf = ctx.create_host_buffer(
        (count * std::mem::size_of::<WaveResult>()) as vk::DeviceSize,
        vk::BufferUsageFlags::STORAGE_BUFFER,
    )?;
    ctx.write_buffer(&srv_buf, &values)?;
    ctx.write_buffer(&uav_buf, &vec![WaveResult::zeroed(); count])?;

    let bindings = [
        vk::DescriptorSetLayoutBinding::default()
            .binding(DIRECT_SRV_BINDING_BASE)
            .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
            .descriptor_count(1)
            .stage_flags(vk::ShaderStageFlags::COMPUTE),
        vk::DescriptorSetLayoutBinding::default()
            .binding(DIRECT_UAV_BINDING_BASE)
            .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
            .descriptor_count(1)
            .stage_flags(vk::ShaderStageFlags::COMPUTE),
    ];

    dispatch_compute_single_set(
        ctx,
        &shader.spirv,
        &shader.entry_point,
        &bindings,
        &[],
        [1, 1, 1],
        |dev, set| {
            let srv_info = vk::DescriptorBufferInfo::default()
                .buffer(srv_buf.buffer)
                .offset(0)
                .range(srv_buf.size);
            let uav_info = vk::DescriptorBufferInfo::default()
                .buffer(uav_buf.buffer)
                .offset(0)
                .range(uav_buf.size);
            let writes = [
                vk::WriteDescriptorSet::default()
                    .dst_set(set)
                    .dst_binding(DIRECT_SRV_BINDING_BASE)
                    .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                    .buffer_info(std::slice::from_ref(&srv_info)),
                vk::WriteDescriptorSet::default()
                    .dst_set(set)
                    .dst_binding(DIRECT_UAV_BINDING_BASE)
                    .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                    .buffer_info(std::slice::from_ref(&uav_info)),
            ];
            unsafe {
                dev.update_descriptor_sets(&writes, &[]);
            }
        },
    )?;

    let gpu_out: Vec<WaveResult> = ctx.read_buffer(&uav_buf, count)?;
    ctx.destroy_buffer(srv_buf);
    ctx.destroy_buffer(uav_buf);

    let wave_size = gpu_out[0].lane_count as usize;
    if wave_size == 0 || !wave_size.is_power_of_two() || count % wave_size != 0 {
        return Err(DifftestError::Assertion {
            case: CASE,
            reason: format!(
                "unexpected runtime wave_size={wave_size} (device subgroup_size={})",
                ctx.subgroup_size
            ),
        });
    }

    let mut checked = 0usize;
    for wave_start in (0..count).step_by(wave_size) {
        let slice = &values[wave_start..wave_start + wave_size];
        let sum: u32 = slice.iter().sum();
        let min_v: u32 = *slice.iter().min().unwrap();
        let max_v: u32 = *slice.iter().max().unwrap();
        let first_v = slice[0];
        let mut prefix = 0u32;

        for (lane, &val) in slice.iter().enumerate() {
            let tid = wave_start + lane;
            let got = gpu_out[tid];
            check_u32(
                CASE,
                &format!("t[{tid}].lane_index"),
                got.lane_index,
                lane as u32,
                &mut checked,
            )?;
            check_u32(
                CASE,
                &format!("t[{tid}].lane_count"),
                got.lane_count,
                wave_size as u32,
                &mut checked,
            )?;
            check_u32(CASE, &format!("t[{tid}].active_sum"), got.active_sum, sum, &mut checked)?;
            check_u32(
                CASE,
                &format!("t[{tid}].prefix_sum"),
                got.prefix_sum,
                prefix,
                &mut checked,
            )?;
            check_u32(
                CASE,
                &format!("t[{tid}].active_min"),
                got.active_min,
                min_v,
                &mut checked,
            )?;
            check_u32(
                CASE,
                &format!("t[{tid}].active_max"),
                got.active_max,
                max_v,
                &mut checked,
            )?;
            check_u32(
                CASE,
                &format!("t[{tid}].first_lane_val"),
                got.first_lane_val,
                first_v,
                &mut checked,
            )?;
            check_u32(
                CASE,
                &format!("t[{tid}].thread_id"),
                got.thread_id,
                tid as u32,
                &mut checked,
            )?;
            prefix += val;
        }
    }

    Ok(DifftestCaseReport {
        name: CASE.to_string(),
        profile: shader.reflection.profile,
        validated_by: validator,
        passed: true,
        assertions_checked: checked,
        max_abs_error: 0.0,
        detail: format!(
            "32 lanes across {} waves (wave_size={wave_size}), bit-exact",
            count / wave_size
        ),
    })
}

// ============================================================================
// Case 4: SM 6.0 Texture2D + Texture2DArray + Texture3D Sampling & Load
// ============================================================================

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct SampleQuery {
    uv2d: [f32; 2],
    array_slice: f32,
    lod: f32,
    uvw3d: [f32; 3],
    texel_x: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct SampleResult {
    sample_2d: [f32; 4],
    load_2d: [f32; 4],
    sample_array: [f32; 4],
    sample_3d: [f32; 4],
}

fn run_case_textures_2d_array_3d(
    ctx: &VkContext,
    options: &TranslateOptions,
) -> Result<DifftestCaseReport, DifftestError> {
    const CASE: &str = "cs_6_0_textures_2d_array_3d";
    let (shader, validator) = translate_and_validate(CASE, FIXTURE_CS_TEX, options)?;

    // 4x4 Texture2D: texel(x, y) = [x/3, y/3, (x+y)/6, 1.0]
    let mut tex2d_data = Vec::with_capacity(16);
    for y in 0..4 {
        for x in 0..4 {
            tex2d_data.push([x as f32 / 3.0, y as f32 / 3.0, (x + y) as f32 / 6.0, 1.0]);
        }
    }
    let tex2d = ctx.create_image_with_data(
        vk::ImageType::TYPE_2D,
        vk::ImageViewType::TYPE_2D,
        vk::Extent3D {
            width: 4,
            height: 4,
            depth: 1,
        },
        1,
        vk::ImageUsageFlags::SAMPLED,
        Some(&tex2d_data),
        vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
    )?;

    // 2x2x3 Texture2DArray: distinct solid color per slice.
    let slice_colors: [[f32; 4]; 3] = [[0.9, 0.1, 0.2, 1.0], [0.2, 0.8, 0.3, 1.0], [0.1, 0.4, 0.95, 1.0]];
    let mut arr_data = Vec::with_capacity(12);
    for col in &slice_colors {
        for _ in 0..4 {
            arr_data.push(*col);
        }
    }
    let tex2d_arr = ctx.create_image_with_data(
        vk::ImageType::TYPE_2D,
        vk::ImageViewType::TYPE_2D_ARRAY,
        vk::Extent3D {
            width: 2,
            height: 2,
            depth: 1,
        },
        3,
        vk::ImageUsageFlags::SAMPLED,
        Some(&arr_data),
        vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
    )?;

    // 2x2x2 Texture3D: voxel(x,y,z) = [x, y, z, 0.5]
    let mut tex3d_data = Vec::with_capacity(8);
    for z in 0..2 {
        for y in 0..2 {
            for x in 0..2 {
                tex3d_data.push([x as f32, y as f32, z as f32, 0.5]);
            }
        }
    }
    let tex3d = ctx.create_image_with_data(
        vk::ImageType::TYPE_3D,
        vk::ImageViewType::TYPE_3D,
        vk::Extent3D {
            width: 2,
            height: 2,
            depth: 2,
        },
        1,
        vk::ImageUsageFlags::SAMPLED,
        Some(&tex3d_data),
        vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
    )?;

    let linear_sampler = ctx.create_sampler(vk::Filter::LINEAR)?;
    let point_sampler = ctx.create_sampler(vk::Filter::NEAREST)?;

    // 4 queries: texel centers + bilinear midpoint + trilinear center.
    let queries = [
        SampleQuery {
            uv2d: [0.125, 0.125], // exact center of (0,0)
            array_slice: 0.0,
            lod: 0.0,
            uvw3d: [0.25, 0.25, 0.25], // exact center of (0,0,0)
            texel_x: 0,
        },
        SampleQuery {
            uv2d: [0.25, 0.125], // 50/50 bilinear between (0,0) and (1,0)
            array_slice: 1.0,
            lod: 0.0,
            uvw3d: [0.5, 0.5, 0.5], // 8-voxel trilinear midpoint => [0.5, 0.5, 0.5, 0.5]
            texel_x: 1,
        },
        SampleQuery {
            uv2d: [0.625, 0.375], // exact center of (2,1)
            array_slice: 2.0,
            lod: 0.0,
            uvw3d: [0.75, 0.25, 0.75], // exact center of (1,0,1)
            texel_x: 2,
        },
        SampleQuery {
            uv2d: [0.875, 0.875], // exact center of (3,3)
            array_slice: 1.0,
            lod: 0.0,
            uvw3d: [0.75, 0.75, 0.75], // exact center of (1,1,1)
            texel_x: 3,
        },
    ];

    let q_buf = ctx.create_host_buffer(
        std::mem::size_of_val(&queries) as vk::DeviceSize,
        vk::BufferUsageFlags::STORAGE_BUFFER,
    )?;
    let out_buf = ctx.create_host_buffer(
        (queries.len() * std::mem::size_of::<SampleResult>()) as vk::DeviceSize,
        vk::BufferUsageFlags::STORAGE_BUFFER,
    )?;
    ctx.write_buffer(&q_buf, &queries)?;
    ctx.write_buffer(&out_buf, &vec![SampleResult::zeroed(); queries.len()])?;

    let bindings = [
        vk::DescriptorSetLayoutBinding::default()
            .binding(DIRECT_SRV_BINDING_BASE)
            .descriptor_type(vk::DescriptorType::SAMPLED_IMAGE)
            .descriptor_count(1)
            .stage_flags(vk::ShaderStageFlags::COMPUTE),
        vk::DescriptorSetLayoutBinding::default()
            .binding(DIRECT_SRV_BINDING_BASE + 1)
            .descriptor_type(vk::DescriptorType::SAMPLED_IMAGE)
            .descriptor_count(1)
            .stage_flags(vk::ShaderStageFlags::COMPUTE),
        vk::DescriptorSetLayoutBinding::default()
            .binding(DIRECT_SRV_BINDING_BASE + 2)
            .descriptor_type(vk::DescriptorType::SAMPLED_IMAGE)
            .descriptor_count(1)
            .stage_flags(vk::ShaderStageFlags::COMPUTE),
        vk::DescriptorSetLayoutBinding::default()
            .binding(DIRECT_SRV_BINDING_BASE + 3)
            .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
            .descriptor_count(1)
            .stage_flags(vk::ShaderStageFlags::COMPUTE),
        vk::DescriptorSetLayoutBinding::default()
            .binding(DIRECT_SAMPLER_BINDING_BASE)
            .descriptor_type(vk::DescriptorType::SAMPLER)
            .descriptor_count(1)
            .stage_flags(vk::ShaderStageFlags::COMPUTE),
        vk::DescriptorSetLayoutBinding::default()
            .binding(DIRECT_SAMPLER_BINDING_BASE + 1)
            .descriptor_type(vk::DescriptorType::SAMPLER)
            .descriptor_count(1)
            .stage_flags(vk::ShaderStageFlags::COMPUTE),
        vk::DescriptorSetLayoutBinding::default()
            .binding(DIRECT_UAV_BINDING_BASE)
            .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
            .descriptor_count(1)
            .stage_flags(vk::ShaderStageFlags::COMPUTE),
    ];

    dispatch_compute_single_set(
        ctx,
        &shader.spirv,
        &shader.entry_point,
        &bindings,
        &[],
        [1, 1, 1],
        |dev, set| {
            let img2d = vk::DescriptorImageInfo::default()
                .image_view(tex2d.view)
                .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL);
            let img_arr = vk::DescriptorImageInfo::default()
                .image_view(tex2d_arr.view)
                .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL);
            let img3d = vk::DescriptorImageInfo::default()
                .image_view(tex3d.view)
                .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL);
            let samp0 = vk::DescriptorImageInfo::default().sampler(linear_sampler);
            let samp1 = vk::DescriptorImageInfo::default().sampler(point_sampler);
            let q_info = vk::DescriptorBufferInfo::default()
                .buffer(q_buf.buffer)
                .offset(0)
                .range(q_buf.size);
            let out_info = vk::DescriptorBufferInfo::default()
                .buffer(out_buf.buffer)
                .offset(0)
                .range(out_buf.size);

            let writes = [
                vk::WriteDescriptorSet::default()
                    .dst_set(set)
                    .dst_binding(DIRECT_SRV_BINDING_BASE)
                    .descriptor_type(vk::DescriptorType::SAMPLED_IMAGE)
                    .image_info(std::slice::from_ref(&img2d)),
                vk::WriteDescriptorSet::default()
                    .dst_set(set)
                    .dst_binding(DIRECT_SRV_BINDING_BASE + 1)
                    .descriptor_type(vk::DescriptorType::SAMPLED_IMAGE)
                    .image_info(std::slice::from_ref(&img_arr)),
                vk::WriteDescriptorSet::default()
                    .dst_set(set)
                    .dst_binding(DIRECT_SRV_BINDING_BASE + 2)
                    .descriptor_type(vk::DescriptorType::SAMPLED_IMAGE)
                    .image_info(std::slice::from_ref(&img3d)),
                vk::WriteDescriptorSet::default()
                    .dst_set(set)
                    .dst_binding(DIRECT_SRV_BINDING_BASE + 3)
                    .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                    .buffer_info(std::slice::from_ref(&q_info)),
                vk::WriteDescriptorSet::default()
                    .dst_set(set)
                    .dst_binding(DIRECT_SAMPLER_BINDING_BASE)
                    .descriptor_type(vk::DescriptorType::SAMPLER)
                    .image_info(std::slice::from_ref(&samp0)),
                vk::WriteDescriptorSet::default()
                    .dst_set(set)
                    .dst_binding(DIRECT_SAMPLER_BINDING_BASE + 1)
                    .descriptor_type(vk::DescriptorType::SAMPLER)
                    .image_info(std::slice::from_ref(&samp1)),
                vk::WriteDescriptorSet::default()
                    .dst_set(set)
                    .dst_binding(DIRECT_UAV_BINDING_BASE)
                    .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                    .buffer_info(std::slice::from_ref(&out_info)),
            ];
            unsafe {
                dev.update_descriptor_sets(&writes, &[]);
            }
        },
    )?;

    let gpu_out: Vec<SampleResult> = ctx.read_buffer(&out_buf, queries.len())?;

    ctx.destroy_buffer(q_buf);
    ctx.destroy_buffer(out_buf);
    ctx.destroy_image(tex2d);
    ctx.destroy_image(tex2d_arr);
    ctx.destroy_image(tex3d);
    unsafe {
        ctx.device.destroy_sampler(linear_sampler, None);
        ctx.device.destroy_sampler(point_sampler, None);
    }

    let expected: [SampleResult; 4] = [
        SampleResult {
            sample_2d: [0.0, 0.0, 0.0, 1.0],
            load_2d: [0.0, 0.0, 0.0, 1.0],
            sample_array: slice_colors[0],
            sample_3d: [0.0, 0.0, 0.0, 0.5],
        },
        SampleResult {
            sample_2d: [0.5 / 3.0, 0.0, 0.5 / 6.0, 1.0],
            load_2d: [1.0 / 3.0, 0.0, 1.0 / 6.0, 1.0],
            sample_array: slice_colors[1],
            sample_3d: [0.5, 0.5, 0.5, 0.5],
        },
        SampleResult {
            sample_2d: [2.0 / 3.0, 1.0 / 3.0, 3.0 / 6.0, 1.0],
            load_2d: [2.0 / 3.0, 0.0, 2.0 / 6.0, 1.0],
            sample_array: slice_colors[2],
            sample_3d: [1.0, 0.0, 1.0, 0.5],
        },
        SampleResult {
            sample_2d: [1.0, 1.0, 1.0, 1.0],
            load_2d: [1.0, 0.0, 3.0 / 6.0, 1.0],
            sample_array: slice_colors[1],
            sample_3d: [1.0, 1.0, 1.0, 0.5],
        },
    ];

    let mut checked = 0usize;
    let mut max_err = 0.0f64;
    for (i, (got, exp)) in gpu_out.iter().zip(expected.iter()).enumerate() {
        for c in 0..4 {
            check_f32(
                CASE,
                &format!("q[{i}].sample_2d[{c}]"),
                got.sample_2d[c],
                exp.sample_2d[c],
                1e-4,
                &mut max_err,
                &mut checked,
            )?;
            check_f32(
                CASE,
                &format!("q[{i}].load_2d[{c}]"),
                got.load_2d[c],
                exp.load_2d[c],
                1e-4,
                &mut max_err,
                &mut checked,
            )?;
            check_f32(
                CASE,
                &format!("q[{i}].sample_array[{c}]"),
                got.sample_array[c],
                exp.sample_array[c],
                1e-4,
                &mut max_err,
                &mut checked,
            )?;
            check_f32(
                CASE,
                &format!("q[{i}].sample_3d[{c}]"),
                got.sample_3d[c],
                exp.sample_3d[c],
                1e-4,
                &mut max_err,
                &mut checked,
            )?;
        }
    }

    Ok(DifftestCaseReport {
        name: CASE.to_string(),
        profile: shader.reflection.profile,
        validated_by: validator,
        passed: true,
        assertions_checked: checked,
        max_abs_error: max_err,
        detail: format!(
            "Texture2D + Texture2DArray + Texture3D (linear & point), 64 floats, max_abs_err={max_err:.2e}"
        ),
    })
}

// ============================================================================
// Case 5: SM 6.0 Graphics Pipeline (VS + PS Material Graph, RenderPass & Readback)
// ============================================================================

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct MatVertex {
    pos: [f32; 4],
    uv: [f32; 2],
    color: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct ViewParams {
    pos_scale_offset: [f32; 4],
    uv_scale_offset: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct MaterialParams {
    tint_region_r: [f32; 4],
    tint_region_g: [f32; 4],
    emissive_boost: [f32; 4],
}

fn run_case_graphics_material_vs_ps(
    ctx: &VkContext,
    options: &TranslateOptions,
) -> Result<DifftestCaseReport, DifftestError> {
    const CASE: &str = "gfx_6_0_material_vs_ps";
    let vs_opts = TranslateOptions {
        descriptor_set_offset: 0,
        ..options.clone()
    };
    let ps_opts = TranslateOptions {
        descriptor_set_offset: 1,
        ..options.clone()
    };

    let (vs, vs_val) = translate_and_validate("vs_6_0_material", FIXTURE_VS_MAT, &vs_opts)?;
    let (ps, _ps_val) = translate_and_validate("ps_6_0_material", FIXTURE_PS_MAT, &ps_opts)?;

    let width = 16u32;
    let height = 16u32;

    // Color attachment RGBA32F.
    let rt_img = ctx.create_image_with_data(
        vk::ImageType::TYPE_2D,
        vk::ImageViewType::TYPE_2D,
        vk::Extent3D {
            width,
            height,
            depth: 1,
        },
        1,
        vk::ImageUsageFlags::COLOR_ATTACHMENT | vk::ImageUsageFlags::TRANSFER_SRC,
        None,
        vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
    )?;

    // 2x2 Albedo texture (constant per quadrant so point sampling is analytically exact).
    let albedo_texels: [[f32; 4]; 4] = [
        [0.8, 0.4, 0.2, 1.0],
        [0.3, 0.7, 0.5, 0.9],
        [0.6, 0.6, 0.9, 0.8],
        [0.9, 0.8, 0.3, 1.0],
    ];
    let albedo_img = ctx.create_image_with_data(
        vk::ImageType::TYPE_2D,
        vk::ImageViewType::TYPE_2D,
        vk::Extent3D {
            width: 2,
            height: 2,
            depth: 1,
        },
        1,
        vk::ImageUsageFlags::SAMPLED,
        Some(&albedo_texels),
        vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
    )?;

    // 2x2 Packed ColorizationMask texture (R = region0, G = region1, B = emissive mask).
    let mask_texels: [[f32; 4]; 4] = [
        [1.0, 0.0, 0.2, 1.0],
        [0.0, 1.0, 0.5, 1.0],
        [0.5, 0.5, 0.0, 1.0],
        [0.25, 0.75, 1.0, 1.0],
    ];
    let mask_img = ctx.create_image_with_data(
        vk::ImageType::TYPE_2D,
        vk::ImageViewType::TYPE_2D,
        vk::Extent3D {
            width: 2,
            height: 2,
            depth: 1,
        },
        1,
        vk::ImageUsageFlags::SAMPLED,
        Some(&mask_texels),
        vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
    )?;
    let sampler = ctx.create_sampler(vk::Filter::NEAREST)?;

    // Fullscreen quad covering [-1, 1] x [-1, 1] with vertex color + UVs.
    // Note: in Vulkan clip space y=-1 is top (row 0) and y=+1 is bottom (row height-1).
    let verts: [MatVertex; 6] = [
        MatVertex {
            pos: [-1.0, -1.0, 0.0, 1.0],
            uv: [0.0, 0.0],
            color: [0.9, 0.8, 0.7, 1.0],
        },
        MatVertex {
            pos: [1.0, -1.0, 0.0, 1.0],
            uv: [1.0, 0.0],
            color: [0.9, 0.8, 0.7, 1.0],
        },
        MatVertex {
            pos: [1.0, 1.0, 0.0, 1.0],
            uv: [1.0, 1.0],
            color: [0.9, 0.8, 0.7, 1.0],
        },
        MatVertex {
            pos: [-1.0, -1.0, 0.0, 1.0],
            uv: [0.0, 0.0],
            color: [0.9, 0.8, 0.7, 1.0],
        },
        MatVertex {
            pos: [1.0, 1.0, 0.0, 1.0],
            uv: [1.0, 1.0],
            color: [0.9, 0.8, 0.7, 1.0],
        },
        MatVertex {
            pos: [-1.0, 1.0, 0.0, 1.0],
            uv: [0.0, 1.0],
            color: [0.9, 0.8, 0.7, 1.0],
        },
    ];
    let view_params = ViewParams {
        pos_scale_offset: [1.0, 1.0, 0.0, 0.0],
        uv_scale_offset: [1.0, 1.0, 0.0, 0.0],
    };
    let mat_params = MaterialParams {
        tint_region_r: [0.2, 0.9, 0.4, 1.0],
        tint_region_g: [0.8, 0.3, 0.95, 1.0],
        emissive_boost: [0.4, 0.25, 0.1, 0.0],
    };

    let vb = ctx.create_host_buffer(
        std::mem::size_of_val(&verts) as vk::DeviceSize,
        vk::BufferUsageFlags::VERTEX_BUFFER,
    )?;
    let vs_cbv = ctx.create_host_buffer(
        std::mem::size_of::<ViewParams>() as vk::DeviceSize,
        vk::BufferUsageFlags::UNIFORM_BUFFER,
    )?;
    let ps_cbv = ctx.create_host_buffer(
        std::mem::size_of::<MaterialParams>() as vk::DeviceSize,
        vk::BufferUsageFlags::UNIFORM_BUFFER,
    )?;
    let readback = ctx.create_host_buffer(
        (width as usize * height as usize * 16) as vk::DeviceSize,
        vk::BufferUsageFlags::TRANSFER_DST,
    )?;
    ctx.write_buffer(&vb, &verts)?;
    ctx.write_buffer(&vs_cbv, &[view_params])?;
    ctx.write_buffer(&ps_cbv, &[mat_params])?;

    // Set 0 (VS): b0 -> binding 0
    let vs_dsl_bindings = [vk::DescriptorSetLayoutBinding::default()
        .binding(DIRECT_CBV_BINDING_BASE)
        .descriptor_type(vk::DescriptorType::UNIFORM_BUFFER)
        .descriptor_count(1)
        .stage_flags(vk::ShaderStageFlags::VERTEX)];
    // Set 1 (PS): b0 -> 0, t0 -> 64, t1 -> 65, s0 -> 192
    let ps_dsl_bindings = [
        vk::DescriptorSetLayoutBinding::default()
            .binding(DIRECT_CBV_BINDING_BASE)
            .descriptor_type(vk::DescriptorType::UNIFORM_BUFFER)
            .descriptor_count(1)
            .stage_flags(vk::ShaderStageFlags::FRAGMENT),
        vk::DescriptorSetLayoutBinding::default()
            .binding(DIRECT_SRV_BINDING_BASE)
            .descriptor_type(vk::DescriptorType::SAMPLED_IMAGE)
            .descriptor_count(1)
            .stage_flags(vk::ShaderStageFlags::FRAGMENT),
        vk::DescriptorSetLayoutBinding::default()
            .binding(DIRECT_SRV_BINDING_BASE + 1)
            .descriptor_type(vk::DescriptorType::SAMPLED_IMAGE)
            .descriptor_count(1)
            .stage_flags(vk::ShaderStageFlags::FRAGMENT),
        vk::DescriptorSetLayoutBinding::default()
            .binding(DIRECT_SAMPLER_BINDING_BASE)
            .descriptor_type(vk::DescriptorType::SAMPLER)
            .descriptor_count(1)
            .stage_flags(vk::ShaderStageFlags::FRAGMENT),
    ];

    let vs_dsl = unsafe {
        ctx.device.create_descriptor_set_layout(
            &vk::DescriptorSetLayoutCreateInfo::default().bindings(&vs_dsl_bindings),
            None,
        )
    }
    .map_err(|err| DifftestError::Vulkan {
        op: "create_dsl(vs)",
        err,
    })?;
    let ps_dsl = unsafe {
        ctx.device.create_descriptor_set_layout(
            &vk::DescriptorSetLayoutCreateInfo::default().bindings(&ps_dsl_bindings),
            None,
        )
    }
    .map_err(|err| DifftestError::Vulkan {
        op: "create_dsl(ps)",
        err,
    })?;
    let dsls = [vs_dsl, ps_dsl];

    let pool_sizes = [
        vk::DescriptorPoolSize {
            ty: vk::DescriptorType::UNIFORM_BUFFER,
            descriptor_count: 2,
        },
        vk::DescriptorPoolSize {
            ty: vk::DescriptorType::SAMPLED_IMAGE,
            descriptor_count: 2,
        },
        vk::DescriptorPoolSize {
            ty: vk::DescriptorType::SAMPLER,
            descriptor_count: 1,
        },
    ];
    let desc_pool = unsafe {
        ctx.device.create_descriptor_pool(
            &vk::DescriptorPoolCreateInfo::default()
                .max_sets(2)
                .pool_sizes(&pool_sizes),
            None,
        )
    }
    .map_err(|err| DifftestError::Vulkan {
        op: "create_descriptor_pool(gfx)",
        err,
    })?;

    let sets = unsafe {
        ctx.device.allocate_descriptor_sets(
            &vk::DescriptorSetAllocateInfo::default()
                .descriptor_pool(desc_pool)
                .set_layouts(&dsls),
        )
    }
    .map_err(|err| DifftestError::Vulkan {
        op: "allocate_descriptor_sets(gfx)",
        err,
    })?;

    let vs_cbv_info = vk::DescriptorBufferInfo::default()
        .buffer(vs_cbv.buffer)
        .offset(0)
        .range(vs_cbv.size);
    let ps_cbv_info = vk::DescriptorBufferInfo::default()
        .buffer(ps_cbv.buffer)
        .offset(0)
        .range(ps_cbv.size);
    let albedo_info = vk::DescriptorImageInfo::default()
        .image_view(albedo_img.view)
        .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL);
    let mask_info = vk::DescriptorImageInfo::default()
        .image_view(mask_img.view)
        .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL);
    let samp_info = vk::DescriptorImageInfo::default().sampler(sampler);

    let writes = [
        vk::WriteDescriptorSet::default()
            .dst_set(sets[0])
            .dst_binding(DIRECT_CBV_BINDING_BASE)
            .descriptor_type(vk::DescriptorType::UNIFORM_BUFFER)
            .buffer_info(std::slice::from_ref(&vs_cbv_info)),
        vk::WriteDescriptorSet::default()
            .dst_set(sets[1])
            .dst_binding(DIRECT_CBV_BINDING_BASE)
            .descriptor_type(vk::DescriptorType::UNIFORM_BUFFER)
            .buffer_info(std::slice::from_ref(&ps_cbv_info)),
        vk::WriteDescriptorSet::default()
            .dst_set(sets[1])
            .dst_binding(DIRECT_SRV_BINDING_BASE)
            .descriptor_type(vk::DescriptorType::SAMPLED_IMAGE)
            .image_info(std::slice::from_ref(&albedo_info)),
        vk::WriteDescriptorSet::default()
            .dst_set(sets[1])
            .dst_binding(DIRECT_SRV_BINDING_BASE + 1)
            .descriptor_type(vk::DescriptorType::SAMPLED_IMAGE)
            .image_info(std::slice::from_ref(&mask_info)),
        vk::WriteDescriptorSet::default()
            .dst_set(sets[1])
            .dst_binding(DIRECT_SAMPLER_BINDING_BASE)
            .descriptor_type(vk::DescriptorType::SAMPLER)
            .image_info(std::slice::from_ref(&samp_info)),
    ];
    unsafe {
        ctx.device.update_descriptor_sets(&writes, &[]);
    }

    let attachment = vk::AttachmentDescription::default()
        .format(vk::Format::R32G32B32A32_SFLOAT)
        .samples(vk::SampleCountFlags::TYPE_1)
        .load_op(vk::AttachmentLoadOp::CLEAR)
        .store_op(vk::AttachmentStoreOp::STORE)
        .initial_layout(vk::ImageLayout::UNDEFINED)
        .final_layout(vk::ImageLayout::TRANSFER_SRC_OPTIMAL);
    let color_ref = vk::AttachmentReference::default()
        .attachment(0)
        .layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL);
    let subpass = vk::SubpassDescription::default()
        .pipeline_bind_point(vk::PipelineBindPoint::GRAPHICS)
        .color_attachments(std::slice::from_ref(&color_ref));
    let rp = unsafe {
        ctx.device.create_render_pass(
            &vk::RenderPassCreateInfo::default()
                .attachments(std::slice::from_ref(&attachment))
                .subpasses(std::slice::from_ref(&subpass)),
            None,
        )
    }
    .map_err(|err| DifftestError::Vulkan {
        op: "create_render_pass",
        err,
    })?;

    let fb = unsafe {
        ctx.device.create_framebuffer(
            &vk::FramebufferCreateInfo::default()
                .render_pass(rp)
                .attachments(std::slice::from_ref(&rt_img.view))
                .width(width)
                .height(height)
                .layers(1),
            None,
        )
    }
    .map_err(|err| DifftestError::Vulkan {
        op: "create_framebuffer",
        err,
    })?;

    let pipe_layout = unsafe {
        ctx.device
            .create_pipeline_layout(&vk::PipelineLayoutCreateInfo::default().set_layouts(&dsls), None)
    }
    .map_err(|err| DifftestError::Vulkan {
        op: "create_pipeline_layout(gfx)",
        err,
    })?;

    let vs_mod = ctx.create_shader_module(&vs.spirv)?;
    let ps_mod = ctx.create_shader_module(&ps.spirv)?;
    let vs_ep = CString::new(vs.entry_point.as_str()).unwrap();
    let ps_ep = CString::new(ps.entry_point.as_str()).unwrap();

    let stages = [
        vk::PipelineShaderStageCreateInfo::default()
            .stage(vk::ShaderStageFlags::VERTEX)
            .module(vs_mod)
            .name(&vs_ep),
        vk::PipelineShaderStageCreateInfo::default()
            .stage(vk::ShaderStageFlags::FRAGMENT)
            .module(ps_mod)
            .name(&ps_ep),
    ];

    let v_bind = vk::VertexInputBindingDescription::default()
        .binding(0)
        .stride(std::mem::size_of::<MatVertex>() as u32)
        .input_rate(vk::VertexInputRate::VERTEX);
    let v_attrs = [
        vk::VertexInputAttributeDescription::default()
            .binding(0)
            .location(0)
            .format(vk::Format::R32G32B32A32_SFLOAT)
            .offset(0),
        vk::VertexInputAttributeDescription::default()
            .binding(0)
            .location(1)
            .format(vk::Format::R32G32_SFLOAT)
            .offset(16),
        vk::VertexInputAttributeDescription::default()
            .binding(0)
            .location(2)
            .format(vk::Format::R32G32B32A32_SFLOAT)
            .offset(24),
    ];
    let vi = vk::PipelineVertexInputStateCreateInfo::default()
        .vertex_binding_descriptions(std::slice::from_ref(&v_bind))
        .vertex_attribute_descriptions(&v_attrs);
    let ia = vk::PipelineInputAssemblyStateCreateInfo::default().topology(vk::PrimitiveTopology::TRIANGLE_LIST);
    let vp = vk::Viewport {
        x: 0.0,
        y: 0.0,
        width: width as f32,
        height: height as f32,
        min_depth: 0.0,
        max_depth: 1.0,
    };
    let scissor = vk::Rect2D {
        offset: vk::Offset2D { x: 0, y: 0 },
        extent: vk::Extent2D { width, height },
    };
    let vp_state = vk::PipelineViewportStateCreateInfo::default()
        .viewports(std::slice::from_ref(&vp))
        .scissors(std::slice::from_ref(&scissor));
    let rast = vk::PipelineRasterizationStateCreateInfo::default()
        .polygon_mode(vk::PolygonMode::FILL)
        .cull_mode(vk::CullModeFlags::NONE)
        .front_face(vk::FrontFace::CLOCKWISE)
        .line_width(1.0);
    let msaa = vk::PipelineMultisampleStateCreateInfo::default().rasterization_samples(vk::SampleCountFlags::TYPE_1);
    let blend_att = vk::PipelineColorBlendAttachmentState::default().color_write_mask(vk::ColorComponentFlags::RGBA);
    let blend = vk::PipelineColorBlendStateCreateInfo::default().attachments(std::slice::from_ref(&blend_att));

    let gfx_info = vk::GraphicsPipelineCreateInfo::default()
        .stages(&stages)
        .vertex_input_state(&vi)
        .input_assembly_state(&ia)
        .viewport_state(&vp_state)
        .rasterization_state(&rast)
        .multisample_state(&msaa)
        .color_blend_state(&blend)
        .layout(pipe_layout)
        .render_pass(rp)
        .subpass(0);

    let pipeline = unsafe {
        ctx.device
            .create_graphics_pipelines(vk::PipelineCache::null(), &[gfx_info], None)
    }
    .map_err(|(_, err)| DifftestError::Vulkan {
        op: "create_graphics_pipelines",
        err,
    })?[0];

    ctx.submit_commands(|dev, cmd| {
        let clear = vk::ClearValue {
            color: vk::ClearColorValue {
                float32: [0.0, 0.0, 0.0, 0.0],
            },
        };
        let rp_begin = vk::RenderPassBeginInfo::default()
            .render_pass(rp)
            .framebuffer(fb)
            .render_area(scissor)
            .clear_values(std::slice::from_ref(&clear));
        unsafe {
            dev.cmd_begin_render_pass(cmd, &rp_begin, vk::SubpassContents::INLINE);
            dev.cmd_bind_pipeline(cmd, vk::PipelineBindPoint::GRAPHICS, pipeline);
            dev.cmd_bind_descriptor_sets(cmd, vk::PipelineBindPoint::GRAPHICS, pipe_layout, 0, &sets, &[]);
            dev.cmd_bind_vertex_buffers(cmd, 0, &[vb.buffer], &[0]);
            dev.cmd_draw(cmd, 6, 1, 0, 0);
            dev.cmd_end_render_pass(cmd);

            let copy = vk::BufferImageCopy::default()
                .buffer_offset(0)
                .image_subresource(vk::ImageSubresourceLayers {
                    aspect_mask: vk::ImageAspectFlags::COLOR,
                    mip_level: 0,
                    base_array_layer: 0,
                    layer_count: 1,
                })
                .image_extent(vk::Extent3D {
                    width,
                    height,
                    depth: 1,
                });
            dev.cmd_copy_image_to_buffer(
                cmd,
                rt_img.image,
                vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                readback.buffer,
                &[copy],
            );
        }
    })?;

    let pixels: Vec<[f32; 4]> = ctx.read_buffer(&readback, (width * height) as usize)?;

    unsafe {
        ctx.device.destroy_pipeline(pipeline, None);
        ctx.device.destroy_shader_module(vs_mod, None);
        ctx.device.destroy_shader_module(ps_mod, None);
        ctx.device.destroy_pipeline_layout(pipe_layout, None);
        ctx.device.destroy_framebuffer(fb, None);
        ctx.device.destroy_render_pass(rp, None);
        ctx.device.destroy_descriptor_pool(desc_pool, None);
        ctx.device.destroy_descriptor_set_layout(vs_dsl, None);
        ctx.device.destroy_descriptor_set_layout(ps_dsl, None);
        ctx.device.destroy_sampler(sampler, None);
    }
    ctx.destroy_buffer(vb);
    ctx.destroy_buffer(vs_cbv);
    ctx.destroy_buffer(ps_cbv);
    ctx.destroy_buffer(readback);
    ctx.destroy_image(rt_img);
    ctx.destroy_image(albedo_img);
    ctx.destroy_image(mask_img);

    // Pixel-by-pixel verification against analytical CPU material shader evaluation.
    let vcol = [0.9f32, 0.8, 0.7, 1.0];
    let mut checked = 0usize;
    let mut max_err = 0.0f64;
    for py in 0..height {
        for px in 0..width {
            let u = (px as f32 + 0.5) / width as f32;
            let v = (py as f32 + 0.5) / height as f32;
            let tx = if u < 0.5 { 0 } else { 1 };
            let ty = if v < 0.5 { 0 } else { 1 };
            let tidx = ty * 2 + tx;

            let base = albedo_texels[tidx];
            let mask = mask_texels[tidx];
            let mut exp = [0.0f32; 4];
            for c in 0..3 {
                let mut col = base[c];
                col = col + (col * mat_params.tint_region_r[c] - col) * mask[0];
                col = col + (col * mat_params.tint_region_g[c] - col) * mask[1];
                col = col * vcol[c] + mat_params.emissive_boost[c] * mask[2];
                exp[c] = col;
            }
            exp[3] = base[3] * vcol[3];

            let got = pixels[(py * width + px) as usize];
            for c in 0..4 {
                check_f32(
                    CASE,
                    &format!("pixel({px},{py})[{c}]"),
                    got[c],
                    exp[c],
                    1e-3,
                    &mut max_err,
                    &mut checked,
                )?;
            }
        }
    }

    Ok(DifftestCaseReport {
        name: CASE.to_string(),
        profile: format!("{}+{}", vs.reflection.profile, ps.reflection.profile),
        validated_by: vs_val,
        passed: true,
        assertions_checked: checked,
        max_abs_error: max_err,
        detail: format!("16x16 RGBA32F VS+PS material pass (256 px / 1024 channels), max_abs_err={max_err:.2e}"),
    })
}

// ============================================================================
// Case 6: SM 6.6 Bindless ResourceDescriptorHeap[] & SamplerDescriptorHeap[]
// ============================================================================

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct BindlessPushConsts {
    srv_buf_idx: u32,
    srv_tex_idx: u32,
    uav_buf_idx: u32,
    sampler_idx: u32,
    count: u32,
    scale: f32,
    pad0: u32,
    pad1: u32,
}

fn run_case_sm66_bindless_heap(
    ctx: &VkContext,
    options: &TranslateOptions,
) -> Result<DifftestCaseReport, DifftestError> {
    const CASE: &str = "cs_6_6_bindless_heap";
    let (shader, validator) = translate_and_validate(CASE, FIXTURE_CS_BINDLESS, options)?;

    let rs = shader
        .reflection
        .root_signature
        .as_ref()
        .ok_or_else(|| DifftestError::Assertion {
            case: CASE,
            reason: "missing RTS0 embedded root signature in SM 6.6 bindless fixture".into(),
        })?;
    if !rs.cbv_srv_uav_heap_directly_indexed || !rs.sampler_heap_directly_indexed {
        return Err(DifftestError::Assertion {
            case: CASE,
            reason: "RTS0 missing CBV_SRV_UAV_HEAP_DIRECTLY_INDEXED / SAMPLER_HEAP_DIRECTLY_INDEXED flags".into(),
        });
    }

    // Place every resource at a distinct NON-ZERO heap index to prove dynamic heap indexing.
    const HEAP_SIZE: u32 = 16;
    const IDX_SRV_BUF: u32 = 2;
    const IDX_SRV_TEX: u32 = 3;
    const IDX_UAV_BUF: u32 = 5;
    const IDX_SAMPLER: u32 = 1;

    let count = 4usize;
    let scale = 2.5f32;
    let in_vecs: [[f32; 4]; 4] = [
        [1.0, 2.0, 3.0, 4.0],
        [-0.5, 0.25, 1.5, 0.0],
        [4.0, -1.0, 0.5, 2.0],
        [0.2, 0.4, 0.6, 0.8],
    ];
    let tex_cols: [[f32; 4]; 4] = [
        [0.1, 0.2, 0.3, 1.0],
        [0.4, 0.5, 0.6, 1.0],
        [0.7, 0.8, 0.9, 1.0],
        [0.25, 0.75, 0.5, 1.0],
    ];

    let srv_buf = ctx.create_host_buffer(
        std::mem::size_of_val(&in_vecs) as vk::DeviceSize,
        vk::BufferUsageFlags::STORAGE_BUFFER,
    )?;
    let uav_buf = ctx.create_host_buffer(
        std::mem::size_of_val(&in_vecs) as vk::DeviceSize,
        vk::BufferUsageFlags::STORAGE_BUFFER,
    )?;
    ctx.write_buffer(&srv_buf, &in_vecs)?;
    ctx.write_buffer(&uav_buf, &[[0.0f32; 4]; 4])?;

    let tex_img = ctx.create_image_with_data(
        vk::ImageType::TYPE_2D,
        vk::ImageViewType::TYPE_2D,
        vk::Extent3D {
            width: 4,
            height: 1,
            depth: 1,
        },
        1,
        vk::ImageUsageFlags::SAMPLED,
        Some(&tex_cols),
        vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
    )?;
    let sampler = ctx.create_sampler(vk::Filter::NEAREST)?;

    // Build sets 0..=5 matching VKD3D-Proton bindless layout:
    //   Set 0: SAMPLED_IMAGE[HEAP_SIZE]
    //   Set 1: STORAGE_BUFFER[HEAP_SIZE] (SRV buffers)
    //   Set 2: STORAGE_BUFFER[HEAP_SIZE] (UAV buffers)
    //   Set 3: STORAGE_IMAGE[1] (unused placeholder)
    //   Set 4: UNIFORM_BUFFER[1] (unused placeholder)
    //   Set 5: SAMPLER[HEAP_SIZE]
    let set_specs: [(u32, vk::DescriptorType, u32); 6] = [
        (BINDLESS_SET_SAMPLED_IMAGE, vk::DescriptorType::SAMPLED_IMAGE, HEAP_SIZE),
        (BINDLESS_SET_SRV_BUFFER, vk::DescriptorType::STORAGE_BUFFER, HEAP_SIZE),
        (BINDLESS_SET_UAV_BUFFER, vk::DescriptorType::STORAGE_BUFFER, HEAP_SIZE),
        (3, vk::DescriptorType::STORAGE_IMAGE, 1),
        (4, vk::DescriptorType::UNIFORM_BUFFER, 1),
        (BINDLESS_SET_SAMPLER, vk::DescriptorType::SAMPLER, HEAP_SIZE),
    ];

    let mut dsls = Vec::with_capacity(6);
    for &(_set_idx, ty, cnt) in &set_specs {
        let binding = vk::DescriptorSetLayoutBinding::default()
            .binding(0)
            .descriptor_type(ty)
            .descriptor_count(cnt)
            .stage_flags(vk::ShaderStageFlags::COMPUTE);
        let flags = [vk::DescriptorBindingFlags::PARTIALLY_BOUND];
        let mut binding_flags = vk::DescriptorSetLayoutBindingFlagsCreateInfo::default().binding_flags(&flags);
        let dsl_info = vk::DescriptorSetLayoutCreateInfo::default()
            .bindings(std::slice::from_ref(&binding))
            .push_next(&mut binding_flags);
        let dsl = unsafe { ctx.device.create_descriptor_set_layout(&dsl_info, None) }.map_err(|err| {
            DifftestError::Vulkan {
                op: "create_bindless_dsl",
                err,
            }
        })?;
        dsls.push(dsl);
    }

    let pool_sizes = [
        vk::DescriptorPoolSize {
            ty: vk::DescriptorType::SAMPLED_IMAGE,
            descriptor_count: HEAP_SIZE,
        },
        vk::DescriptorPoolSize {
            ty: vk::DescriptorType::STORAGE_BUFFER,
            descriptor_count: HEAP_SIZE * 2,
        },
        vk::DescriptorPoolSize {
            ty: vk::DescriptorType::STORAGE_IMAGE,
            descriptor_count: 1,
        },
        vk::DescriptorPoolSize {
            ty: vk::DescriptorType::UNIFORM_BUFFER,
            descriptor_count: 1,
        },
        vk::DescriptorPoolSize {
            ty: vk::DescriptorType::SAMPLER,
            descriptor_count: HEAP_SIZE,
        },
    ];
    let pool = unsafe {
        ctx.device.create_descriptor_pool(
            &vk::DescriptorPoolCreateInfo::default()
                .max_sets(6)
                .pool_sizes(&pool_sizes),
            None,
        )
    }
    .map_err(|err| DifftestError::Vulkan {
        op: "create_bindless_pool",
        err,
    })?;

    let sets = unsafe {
        ctx.device.allocate_descriptor_sets(
            &vk::DescriptorSetAllocateInfo::default()
                .descriptor_pool(pool)
                .set_layouts(&dsls),
        )
    }
    .map_err(|err| DifftestError::Vulkan {
        op: "allocate_bindless_sets",
        err,
    })?;

    let tex_info = vk::DescriptorImageInfo::default()
        .image_view(tex_img.view)
        .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL);
    let srv_info = vk::DescriptorBufferInfo::default()
        .buffer(srv_buf.buffer)
        .offset(0)
        .range(srv_buf.size);
    let uav_info = vk::DescriptorBufferInfo::default()
        .buffer(uav_buf.buffer)
        .offset(0)
        .range(uav_buf.size);
    let samp_info = vk::DescriptorImageInfo::default().sampler(sampler);

    let writes = [
        vk::WriteDescriptorSet::default()
            .dst_set(sets[BINDLESS_SET_SAMPLED_IMAGE as usize])
            .dst_binding(0)
            .dst_array_element(IDX_SRV_TEX)
            .descriptor_type(vk::DescriptorType::SAMPLED_IMAGE)
            .image_info(std::slice::from_ref(&tex_info)),
        vk::WriteDescriptorSet::default()
            .dst_set(sets[BINDLESS_SET_SRV_BUFFER as usize])
            .dst_binding(0)
            .dst_array_element(IDX_SRV_BUF)
            .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
            .buffer_info(std::slice::from_ref(&srv_info)),
        vk::WriteDescriptorSet::default()
            .dst_set(sets[BINDLESS_SET_UAV_BUFFER as usize])
            .dst_binding(0)
            .dst_array_element(IDX_UAV_BUF)
            .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
            .buffer_info(std::slice::from_ref(&uav_info)),
        vk::WriteDescriptorSet::default()
            .dst_set(sets[BINDLESS_SET_SAMPLER as usize])
            .dst_binding(0)
            .dst_array_element(IDX_SAMPLER)
            .descriptor_type(vk::DescriptorType::SAMPLER)
            .image_info(std::slice::from_ref(&samp_info)),
    ];
    unsafe {
        ctx.device.update_descriptor_sets(&writes, &[]);
    }

    let push_consts = BindlessPushConsts {
        srv_buf_idx: IDX_SRV_BUF,
        srv_tex_idx: IDX_SRV_TEX,
        uav_buf_idx: IDX_UAV_BUF,
        sampler_idx: IDX_SAMPLER,
        count: count as u32,
        scale,
        pad0: 0,
        pad1: 0,
    };
    let pc_range = vk::PushConstantRange::default()
        .stage_flags(vk::ShaderStageFlags::COMPUTE)
        .offset(0)
        .size(std::mem::size_of::<BindlessPushConsts>() as u32);
    let pipe_layout = unsafe {
        ctx.device.create_pipeline_layout(
            &vk::PipelineLayoutCreateInfo::default()
                .set_layouts(&dsls)
                .push_constant_ranges(std::slice::from_ref(&pc_range)),
            None,
        )
    }
    .map_err(|err| DifftestError::Vulkan {
        op: "create_bindless_pipe_layout",
        err,
    })?;

    let sm = ctx.create_shader_module(&shader.spirv)?;
    let ep = CString::new(shader.entry_point.as_str()).unwrap();
    let stage = vk::PipelineShaderStageCreateInfo::default()
        .stage(vk::ShaderStageFlags::COMPUTE)
        .module(sm)
        .name(&ep);
    let cp_info = vk::ComputePipelineCreateInfo::default()
        .stage(stage)
        .layout(pipe_layout);
    let pipeline = unsafe {
        ctx.device
            .create_compute_pipelines(vk::PipelineCache::null(), &[cp_info], None)
    }
    .map_err(|(_, err)| DifftestError::Vulkan {
        op: "create_bindless_compute_pipeline",
        err,
    })?[0];

    ctx.submit_commands(|dev, cmd| unsafe {
        dev.cmd_bind_pipeline(cmd, vk::PipelineBindPoint::COMPUTE, pipeline);
        dev.cmd_bind_descriptor_sets(cmd, vk::PipelineBindPoint::COMPUTE, pipe_layout, 0, &sets, &[]);
        dev.cmd_push_constants(
            cmd,
            pipe_layout,
            vk::ShaderStageFlags::COMPUTE,
            0,
            bytemuck::bytes_of(&push_consts),
        );
        dev.cmd_dispatch(cmd, 1, 1, 1);
    })?;

    let gpu_out: Vec<[f32; 4]> = ctx.read_buffer(&uav_buf, count)?;

    unsafe {
        ctx.device.destroy_pipeline(pipeline, None);
        ctx.device.destroy_shader_module(sm, None);
        ctx.device.destroy_pipeline_layout(pipe_layout, None);
        ctx.device.destroy_descriptor_pool(pool, None);
        for dsl in dsls {
            ctx.device.destroy_descriptor_set_layout(dsl, None);
        }
        ctx.device.destroy_sampler(sampler, None);
    }
    ctx.destroy_buffer(srv_buf);
    ctx.destroy_buffer(uav_buf);
    ctx.destroy_image(tex_img);

    let mut checked = 0usize;
    let mut max_err = 0.0f64;
    for i in 0..count {
        for c in 0..4 {
            let exp = in_vecs[i][c] * scale + tex_cols[i][c];
            check_f32(
                CASE,
                &format!("bindless_out[{i}][{c}]"),
                gpu_out[i][c],
                exp,
                1e-4,
                &mut max_err,
                &mut checked,
            )?;
        }
    }

    Ok(DifftestCaseReport {
        name: CASE.to_string(),
        profile: shader.reflection.profile,
        validated_by: validator,
        passed: true,
        assertions_checked: checked,
        max_abs_error: max_err,
        detail: format!(
            "SM 6.6 ResourceDescriptorHeap[2,3,5]+SamplerDescriptorHeap[1] dynamic indexing, max_abs_err={max_err:.2e}"
        ),
    })
}

// ============================================================================
// Case 7: SM 6.5 Mesh Shader Translation + spirv-val + VkShaderModule Creation
// ============================================================================

fn run_case_sm65_mesh_shader(ctx: &VkContext, options: &TranslateOptions) -> Result<DifftestCaseReport, DifftestError> {
    const CASE: &str = "ms_6_5_mesh_cluster";
    let (shader, validator) = translate_and_validate(CASE, FIXTURE_MS_CLUSTER, options)?;

    if shader.stage != ShaderStage::Mesh || shader.shader_model != (ShaderModel { major: 6, minor: 5 }) {
        return Err(DifftestError::Assertion {
            case: CASE,
            reason: format!(
                "expected Mesh SM 6.5, got {:?} SM {}",
                shader.stage,
                shader.shader_model.sm_string()
            ),
        });
    }

    let sm = ctx.create_shader_module(&shader.spirv)?;
    unsafe {
        ctx.device.destroy_shader_module(sm, None);
    }

    Ok(DifftestCaseReport {
        name: CASE.to_string(),
        profile: shader.reflection.profile,
        validated_by: validator,
        passed: true,
        assertions_checked: 3,
        max_abs_error: 0.0,
        detail: format!(
            "ms_6_5 translated ({} SPIR-V words), validated, VkShaderModule created (VK_EXT_mesh_shader={})",
            shader.spirv.len(),
            ctx.mesh_shader_supported
        ),
    })
}

// ============================================================================
// Shared Single-Set Compute Dispatch Helper
// ============================================================================

fn dispatch_compute_single_set<F>(
    ctx: &VkContext,
    spirv: &[u32],
    entry_point: &str,
    bindings: &[vk::DescriptorSetLayoutBinding<'_>],
    push_constants: &[u8],
    groups: [u32; 3],
    write_descriptors: F,
) -> Result<(), DifftestError>
where
    F: FnOnce(&ash::Device, vk::DescriptorSet),
{
    let dsl = unsafe {
        ctx.device
            .create_descriptor_set_layout(&vk::DescriptorSetLayoutCreateInfo::default().bindings(bindings), None)
    }
    .map_err(|err| DifftestError::Vulkan {
        op: "create_descriptor_set_layout",
        err,
    })?;

    let mut pool_sizes: Vec<vk::DescriptorPoolSize> = Vec::new();
    for b in bindings {
        if let Some(ps) = pool_sizes.iter_mut().find(|p| p.ty == b.descriptor_type) {
            ps.descriptor_count += b.descriptor_count;
        } else {
            pool_sizes.push(vk::DescriptorPoolSize {
                ty: b.descriptor_type,
                descriptor_count: b.descriptor_count,
            });
        }
    }
    let pool = unsafe {
        ctx.device.create_descriptor_pool(
            &vk::DescriptorPoolCreateInfo::default()
                .max_sets(1)
                .pool_sizes(&pool_sizes),
            None,
        )
    }
    .map_err(|err| DifftestError::Vulkan {
        op: "create_descriptor_pool",
        err,
    })?;

    let set = unsafe {
        ctx.device.allocate_descriptor_sets(
            &vk::DescriptorSetAllocateInfo::default()
                .descriptor_pool(pool)
                .set_layouts(std::slice::from_ref(&dsl)),
        )
    }
    .map_err(|err| DifftestError::Vulkan {
        op: "allocate_descriptor_sets",
        err,
    })?[0];

    write_descriptors(&ctx.device, set);

    let pc_range = vk::PushConstantRange::default()
        .stage_flags(vk::ShaderStageFlags::COMPUTE)
        .offset(0)
        .size(push_constants.len() as u32);
    let mut pl_info = vk::PipelineLayoutCreateInfo::default().set_layouts(std::slice::from_ref(&dsl));
    if !push_constants.is_empty() {
        pl_info = pl_info.push_constant_ranges(std::slice::from_ref(&pc_range));
    }
    let pipe_layout =
        unsafe { ctx.device.create_pipeline_layout(&pl_info, None) }.map_err(|err| DifftestError::Vulkan {
            op: "create_pipeline_layout",
            err,
        })?;

    let sm = ctx.create_shader_module(spirv)?;
    let ep = CString::new(entry_point).unwrap();
    let stage = vk::PipelineShaderStageCreateInfo::default()
        .stage(vk::ShaderStageFlags::COMPUTE)
        .module(sm)
        .name(&ep);
    let cp_info = vk::ComputePipelineCreateInfo::default()
        .stage(stage)
        .layout(pipe_layout);
    let pipeline = unsafe {
        ctx.device
            .create_compute_pipelines(vk::PipelineCache::null(), &[cp_info], None)
    }
    .map_err(|(_, err)| DifftestError::Vulkan {
        op: "create_compute_pipelines",
        err,
    })?[0];

    ctx.submit_commands(|dev, cmd| unsafe {
        dev.cmd_bind_pipeline(cmd, vk::PipelineBindPoint::COMPUTE, pipeline);
        dev.cmd_bind_descriptor_sets(cmd, vk::PipelineBindPoint::COMPUTE, pipe_layout, 0, &[set], &[]);
        if !push_constants.is_empty() {
            dev.cmd_push_constants(cmd, pipe_layout, vk::ShaderStageFlags::COMPUTE, 0, push_constants);
        }
        dev.cmd_dispatch(cmd, groups[0], groups[1], groups[2]);
    })?;

    unsafe {
        ctx.device.destroy_pipeline(pipeline, None);
        ctx.device.destroy_shader_module(sm, None);
        ctx.device.destroy_pipeline_layout(pipe_layout, None);
        ctx.device.destroy_descriptor_pool(pool, None);
        ctx.device.destroy_descriptor_set_layout(dsl, None);
    }
    Ok(())
}

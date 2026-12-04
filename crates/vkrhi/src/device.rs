//! Instance, GPU, queue, memory and submission tracking.
use crate::{Result, err};
use ash::vk;
use gpu_allocator::vulkan::{Allocator, AllocatorCreateDesc};
use std::sync::Mutex;

pub struct Device {
    _entry: ash::Entry,
    pub instance: ash::Instance,
    pub physical: vk::PhysicalDevice,
    pub raw: ash::Device,
    pub queue: vk::Queue,
    pub queue_family: u32,
    pub(crate) allocator: Mutex<Option<Allocator>>,
    /// Counts submissions: work submitted as number N signals N on completion.
    pub(crate) timeline: vk::Semaphore,
    pub(crate) submitted: Mutex<u64>,
    pub name: String,
}

impl Device {
    pub fn new() -> Result<Device> {
        unsafe {
            let entry = ash::Entry::load().map_err(err)?;
            let app = vk::ApplicationInfo::default().api_version(vk::API_VERSION_1_3);
            let instance = entry.create_instance(&vk::InstanceCreateInfo::default().application_info(&app), None).map_err(err)?;
            let pds = instance.enumerate_physical_devices().map_err(err)?;
            let physical = *pds
                .iter()
                .find(|&&p| instance.get_physical_device_properties(p).device_type == vk::PhysicalDeviceType::DISCRETE_GPU)
                .or(pds.first())
                .ok_or("no Vulkan GPU")?;
            let props = instance.get_physical_device_properties(physical);
            let name = props.device_name_as_c_str().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
            let queue_family = instance
                .get_physical_device_queue_family_properties(physical)
                .iter()
                .position(|q| q.queue_flags.contains(vk::QueueFlags::GRAPHICS | vk::QueueFlags::COMPUTE))
                .ok_or("no graphics queue")? as u32;
            // D3D11 defines out-of-range buffer and image access (reads 0, writes
            // dropped) and unbound slots (read 0); Vulkan does with robustness and null
            // descriptors on.
            let features = vk::PhysicalDeviceFeatures::default()
                .robust_buffer_access(true)
                .geometry_shader(true)
                .sample_rate_shading(true)
                .image_cube_array(true)
                .independent_blend(true)
                .dual_src_blend(true)
                .depth_clamp(true)
                .depth_bias_clamp(true)
                .fill_mode_non_solid(true)
                .sampler_anisotropy(true)
                .texture_compression_bc(true)
                .shader_clip_distance(true)
                .shader_image_gather_extended(true)
                .shader_storage_image_read_without_format(true)
                .shader_storage_image_write_without_format(true)
                .fragment_stores_and_atomics(true)
                .vertex_pipeline_stores_and_atomics(true)
                .multi_viewport(true);
            let mut v11 = vk::PhysicalDeviceVulkan11Features::default().shader_draw_parameters(true);
            let mut v12 = vk::PhysicalDeviceVulkan12Features::default().timeline_semaphore(true);
            let mut v13 = vk::PhysicalDeviceVulkan13Features::default().dynamic_rendering(true).synchronization2(true).robust_image_access(true);
            let mut robust2 = vk::PhysicalDeviceRobustness2FeaturesEXT::default().robust_buffer_access2(true).robust_image_access2(true).null_descriptor(true);
            let exts = [ash::ext::robustness2::NAME.as_ptr(), ash::khr::swapchain::NAME.as_ptr()];
            let prio = [1.0];
            let q = [vk::DeviceQueueCreateInfo::default().queue_family_index(queue_family).queue_priorities(&prio)];
            let info = vk::DeviceCreateInfo::default()
                .queue_create_infos(&q)
                .enabled_features(&features)
                .enabled_extension_names(&exts)
                .push_next(&mut v11)
                .push_next(&mut v12)
                .push_next(&mut v13)
                .push_next(&mut robust2);
            let raw = instance.create_device(physical, &info, None).map_err(err)?;
            let queue = raw.get_device_queue(queue_family, 0);
            let allocator = Allocator::new(&AllocatorCreateDesc {
                instance: instance.clone(),
                device: raw.clone(),
                physical_device: physical,
                debug_settings: Default::default(),
                buffer_device_address: false,
                allocation_sizes: Default::default(),
            })
            .map_err(err)?;
            let mut ty = vk::SemaphoreTypeCreateInfo::default().semaphore_type(vk::SemaphoreType::TIMELINE).initial_value(0);
            let timeline = raw.create_semaphore(&vk::SemaphoreCreateInfo::default().push_next(&mut ty), None).map_err(err)?;
            Ok(Device {
                _entry: entry,
                instance,
                physical,
                raw,
                queue,
                queue_family,
                allocator: Mutex::new(Some(allocator)),
                timeline,
                submitted: Mutex::new(0),
                name,
            })
        }
    }

    /// The last submission the GPU has finished.
    pub fn completed(&self) -> u64 {
        unsafe { self.raw.get_semaphore_counter_value(self.timeline).unwrap_or(0) }
    }

    /// Blocks until submission `n` has finished. A lost device comes back as an error
    /// containing DEVICE_LOST.
    pub fn wait(&self, n: u64) -> Result<()> {
        let sems = [self.timeline];
        let vals = [n];
        unsafe { self.raw.wait_semaphores(&vk::SemaphoreWaitInfo::default().semaphores(&sems).values(&vals), u64::MAX).map_err(err) }
    }
}

impl Drop for Device {
    fn drop(&mut self) {
        unsafe {
            let _ = self.raw.device_wait_idle();
            self.allocator.lock().unwrap().take();
            self.raw.destroy_semaphore(self.timeline, None);
            self.raw.destroy_device(None);
            self.instance.destroy_instance(None);
        }
    }
}

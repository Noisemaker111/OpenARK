//! Raw `ash` Vulkan Win32 external memory (`VK_KHR_external_memory_win32`) and
//! external timeline/binary semaphore (`VK_KHR_external_semaphore_win32`) importer.
//!
//! Enforces:
//! - Strict physical-device adapter matching via `VkPhysicalDeviceIDProperties::deviceLUID`
//!   (fail-closed [`InteropError::LuidMismatch`] when no Vulkan GPU matches the D3D adapter).
//! - Explicit Win32 NT handle import for `D3D12_RESOURCE`, `D3D11_TEXTURE`, and `D3D12_FENCE`
//!   (note: per Vulkan spec, importing Win32 NT handles does **not** transfer Win32 `HANDLE`
//!   ownership; [`crate::OwnedWin32Handle`] remains responsible for `CloseHandle`).
//! - Epoch-tracked resize invalidation and deterministic teardown (`0` Vulkan object leaks).

use std::ffi::CStr;
use std::sync::atomic::{AtomicIsize, Ordering};

use ash::vk;

use crate::{
    validate_surface_dims, AdapterLuid, InteropError, InteropFormat, InteropResult,
    SharedHandleKind,
};

/// Required Vulkan device extension names for Win32 DX12/D3D11 interop.
pub const VK_EXT_EXTERNAL_MEMORY_WIN32: &str = "VK_KHR_external_memory_win32";
pub const VK_EXT_EXTERNAL_SEMAPHORE_WIN32: &str = "VK_KHR_external_semaphore_win32";

static LIVE_VK_IMPORTED_IMAGES: AtomicIsize = AtomicIsize::new(0);
static LIVE_VK_IMPORTED_SEMAPHORES: AtomicIsize = AtomicIsize::new(0);

/// Returns live imported Vulkan image count (for leak assertions in tests).
#[inline]
pub fn live_vk_image_count() -> isize {
    LIVE_VK_IMPORTED_IMAGES.load(Ordering::Acquire)
}

/// Returns live imported Vulkan semaphore count (for leak assertions in tests).
#[inline]
pub fn live_vk_semaphore_count() -> isize {
    LIVE_VK_IMPORTED_SEMAPHORES.load(Ordering::Acquire)
}

/// Pure, GPU-free representation of a Vulkan physical device candidate used for deterministic
/// LUID matching and extension verification in offline unit tests and live selection alike.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VkAdapterCandidate {
    pub index: usize,
    pub device_name: String,
    pub luid_valid: bool,
    pub luid: AdapterLuid,
    pub has_external_memory_win32: bool,
    pub has_external_semaphore_win32: bool,
    pub has_timeline_semaphore: bool,
}

/// Selects the unique Vulkan adapter whose `deviceLUID` strictly matches `expected_luid` and
/// supports Win32 external memory + semaphore + timeline semaphore extensions.
pub fn select_physical_device_by_luid<'a>(
    candidates: &'a [VkAdapterCandidate],
    expected_luid: AdapterLuid,
) -> InteropResult<&'a VkAdapterCandidate> {
    if expected_luid.is_zero() {
        return Err(InteropError::ZeroLuid);
    }

    let mut first_valid_luid: Option<AdapterLuid> = None;
    for c in candidates {
        if c.luid_valid && !c.luid.is_zero() && first_valid_luid.is_none() {
            first_valid_luid = Some(c.luid);
        }
        if c.luid_valid && expected_luid.matches_strict(c.luid) {
            if !c.has_external_memory_win32 {
                return Err(InteropError::MissingVulkanExtension(
                    VK_EXT_EXTERNAL_MEMORY_WIN32,
                ));
            }
            if !c.has_external_semaphore_win32 {
                return Err(InteropError::MissingVulkanExtension(
                    VK_EXT_EXTERNAL_SEMAPHORE_WIN32,
                ));
            }
            if !c.has_timeline_semaphore {
                return Err(InteropError::MissingVulkanExtension(
                    "VK_KHR_timeline_semaphore",
                ));
            }
            return Ok(c);
        }
    }

    Err(InteropError::LuidMismatch {
        expected: expected_luid,
        actual: first_valid_luid.unwrap_or(AdapterLuid::ZERO),
    })
}

/// Pure memory-type selector intersecting Vulkan image requirements with Win32 external handle
/// compatibility bits, preferring `DEVICE_LOCAL` when available.
pub fn pick_external_memory_type_index(
    mem_props: &vk::PhysicalDeviceMemoryProperties,
    image_type_bits: u32,
    handle_type_bits: u32,
    required_flags: vk::MemoryPropertyFlags,
) -> InteropResult<u32> {
    let compatible = image_type_bits & handle_type_bits;
    if compatible == 0 {
        return Err(InteropError::NoMatchingMemoryType);
    }

    let count = mem_props.memory_type_count.min(32);
    // First pass: prefer DEVICE_LOCAL + required_flags.
    for i in 0..count {
        if (compatible & (1u32 << i)) != 0 {
            let flags = mem_props.memory_types[i as usize].property_flags;
            if flags.contains(required_flags | vk::MemoryPropertyFlags::DEVICE_LOCAL) {
                return Ok(i);
            }
        }
    }
    // Second pass: any compatible type satisfying required_flags.
    for i in 0..count {
        if (compatible & (1u32 << i)) != 0 {
            let flags = mem_props.memory_types[i as usize].property_flags;
            if flags.contains(required_flags) {
                return Ok(i);
            }
        }
    }
    Err(InteropError::NoMatchingMemoryType)
}

/// Offline-verifiable epoch registry tracking imported images so resize invalidation tears down
/// every stale slot deterministically across backbuffer count changes (e.g. 2 <-> 3 buffers).
#[derive(Clone, Debug, Default)]
pub struct VkImportEpochTracker {
    active_epoch: u64,
    active_slots: Vec<VkImportedImageMeta>,
}

/// Pure metadata describing an imported Vulkan image slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VkImportedImageMeta {
    pub width: u32,
    pub height: u32,
    pub format: InteropFormat,
    pub handle_kind: SharedHandleKind,
    pub resize_epoch: u64,
    pub slot_index: u32,
}

impl VkImportEpochTracker {
    pub const fn new() -> Self {
        Self {
            active_epoch: 0,
            active_slots: Vec::new(),
        }
    }

    /// Invalidates all slots from older epochs, returning how many stale slots were dropped.
    pub fn invalidate_for_resize(&mut self, new_epoch: u64) -> usize {
        let dropped = self.active_slots.len();
        self.active_slots.clear();
        self.active_epoch = new_epoch;
        dropped
    }

    /// Registers a newly imported image for the active resize epoch.
    pub fn register_slot(&mut self, meta: VkImportedImageMeta) -> InteropResult<()> {
        validate_surface_dims(meta.width, meta.height)?;
        if meta.resize_epoch != self.active_epoch {
            return Err(InteropError::ResizeEpochStale {
                expected: self.active_epoch,
                actual: meta.resize_epoch,
            });
        }
        if meta.handle_kind.as_vk_memory_handle_type().is_none() {
            return Err(InteropError::NullHandle);
        }
        self.active_slots.push(meta);
        Ok(())
    }

    pub fn active_epoch(&self) -> u64 {
        self.active_epoch
    }

    pub fn active_slot_count(&self) -> usize {
        self.active_slots.len()
    }

    pub fn get_slot(&self, epoch: u64, slot_index: u32) -> InteropResult<&VkImportedImageMeta> {
        if epoch != self.active_epoch {
            return Err(InteropError::ResizeEpochStale {
                expected: self.active_epoch,
                actual: epoch,
            });
        }
        self.active_slots
            .iter()
            .find(|s| s.slot_index == slot_index)
            .ok_or(InteropError::InvalidBufferCount(slot_index))
    }
}

/// Live Vulkan external-memory imported image (`vk::Image` + `vk::DeviceMemory` + `vk::ImageView`).
/// Must be destroyed via [`VkInteropDevice::destroy_imported_image`] (or automatically via
/// [`VkImportedImageGuard`]).
pub struct VkImportedImage {
    pub image: vk::Image,
    pub memory: vk::DeviceMemory,
    pub view: vk::ImageView,
    pub meta: VkImportedImageMeta,
    destroyed: bool,
}

impl VkImportedImage {
    #[inline]
    pub const fn is_destroyed(&self) -> bool {
        self.destroyed
    }
}

/// Live Vulkan imported timeline/binary semaphore wrapping a D3D12 shared fence NT handle.
pub struct VkImportedSemaphore {
    pub semaphore: vk::Semaphore,
    pub is_timeline: bool,
    pub handle_kind: SharedHandleKind,
    destroyed: bool,
}

impl VkImportedSemaphore {
    #[inline]
    pub const fn is_destroyed(&self) -> bool {
        self.destroyed
    }
}

/// Standalone raw `ash` Vulkan 1.2 device configured specifically for Win32 D3D12/D3D11
/// external memory & external semaphore interop on a single LUID-matched GPU.
pub struct VkInteropDevice {
    _entry: ash::Entry,
    instance: ash::Instance,
    physical_device: vk::PhysicalDevice,
    device: ash::Device,
    queue: vk::Queue,
    queue_family_index: u32,
    command_pool: vk::CommandPool,
    ext_mem_win32: ash::khr::external_memory_win32::Device,
    ext_sem_win32: ash::khr::external_semaphore_win32::Device,
    mem_props: vk::PhysicalDeviceMemoryProperties,
    adapter_luid: AdapterLuid,
    device_name: String,
}

impl VkInteropDevice {
    /// Creates a Vulkan 1.2 instance & logical device on the exact physical device matching
    /// `expected_luid`. Fails closed with [`InteropError::LuidMismatch`] if no GPU matches.
    pub fn new_for_luid(expected_luid: AdapterLuid) -> InteropResult<Self> {
        if expected_luid.is_zero() {
            return Err(InteropError::ZeroLuid);
        }

        let entry = unsafe { ash::Entry::load() }.map_err(|_| InteropError::VulkanApi {
            api: "ash::Entry::load",
            code: vk::Result::ERROR_INITIALIZATION_FAILED.as_raw(),
        })?;

        let app_info = vk::ApplicationInfo::default()
            .application_name(c"ark-swapchain-interop")
            .application_version(vk::make_api_version(0, 1, 0, 0))
            .engine_name(c"ark-render")
            .engine_version(vk::make_api_version(0, 1, 0, 0))
            .api_version(vk::API_VERSION_1_2);

        let inst_info = vk::InstanceCreateInfo::default().application_info(&app_info);
        let instance =
            unsafe { entry.create_instance(&inst_info, None) }.map_err(|r| {
                InteropError::VulkanApi {
                    api: "vkCreateInstance",
                    code: r.as_raw(),
                }
            })?;

        let init_result = Self::init_on_instance(&instance, expected_luid);
        match init_result {
            Ok((
                physical_device,
                device,
                queue,
                queue_family_index,
                command_pool,
                ext_mem_win32,
                ext_sem_win32,
                mem_props,
                adapter_luid,
                device_name,
            )) => Ok(Self {
                _entry: entry,
                instance,
                physical_device,
                device,
                queue,
                queue_family_index,
                command_pool,
                ext_mem_win32,
                ext_sem_win32,
                mem_props,
                adapter_luid,
                device_name,
            }),
            Err(err) => {
                unsafe { instance.destroy_instance(None) };
                Err(err)
            }
        }
    }

    #[allow(clippy::type_complexity)]
    fn init_on_instance(
        instance: &ash::Instance,
        expected_luid: AdapterLuid,
    ) -> InteropResult<(
        vk::PhysicalDevice,
        ash::Device,
        vk::Queue,
        u32,
        vk::CommandPool,
        ash::khr::external_memory_win32::Device,
        ash::khr::external_semaphore_win32::Device,
        vk::PhysicalDeviceMemoryProperties,
        AdapterLuid,
        String,
    )> {
        let phys_devices = unsafe { instance.enumerate_physical_devices() }.map_err(|r| {
            InteropError::VulkanApi {
                api: "vkEnumeratePhysicalDevices",
                code: r.as_raw(),
            }
        })?;

        let mut candidates = Vec::with_capacity(phys_devices.len());
        for (index, &pd) in phys_devices.iter().enumerate() {
            let mut id_props = vk::PhysicalDeviceIDProperties::default();
            let mut props2 = vk::PhysicalDeviceProperties2::default().push_next(&mut id_props);
            unsafe { instance.get_physical_device_properties2(pd, &mut props2) };

            let mut vk12_feats = vk::PhysicalDeviceVulkan12Features::default();
            let mut feats2 = vk::PhysicalDeviceFeatures2::default().push_next(&mut vk12_feats);
            unsafe { instance.get_physical_device_features2(pd, &mut feats2) };

            let exts = unsafe { instance.enumerate_device_extension_properties(pd) }
                .unwrap_or_default();
            let has_ext = |needle: &CStr| {
                exts.iter().any(|e| {
                    let name = unsafe { CStr::from_ptr(e.extension_name.as_ptr()) };
                    name == needle
                })
            };

            let name = unsafe { CStr::from_ptr(props2.properties.device_name.as_ptr()) }
                .to_string_lossy()
                .into_owned();

            candidates.push(VkAdapterCandidate {
                index,
                device_name: name,
                luid_valid: id_props.device_luid_valid == vk::TRUE,
                luid: AdapterLuid(id_props.device_luid),
                has_external_memory_win32: has_ext(ash::khr::external_memory_win32::NAME),
                has_external_semaphore_win32: has_ext(ash::khr::external_semaphore_win32::NAME),
                has_timeline_semaphore: vk12_feats.timeline_semaphore == vk::TRUE,
            });
        }

        let selected = select_physical_device_by_luid(&candidates, expected_luid)?;
        let physical_device = phys_devices[selected.index];
        let device_name = selected.device_name.clone();
        let adapter_luid = selected.luid;

        let qf_props =
            unsafe { instance.get_physical_device_queue_family_properties(physical_device) };
        let queue_family_index = qf_props
            .iter()
            .enumerate()
            .find(|(_, q)| {
                q.queue_flags
                    .contains(vk::QueueFlags::GRAPHICS | vk::QueueFlags::TRANSFER)
            })
            .or_else(|| {
                qf_props
                    .iter()
                    .enumerate()
                    .find(|(_, q)| q.queue_flags.contains(vk::QueueFlags::TRANSFER))
            })
            .map(|(i, _)| i as u32)
            .ok_or(InteropError::DeviceRemoved)?;

        let priorities = [1.0f32];
        let queue_infos = [vk::DeviceQueueCreateInfo::default()
            .queue_family_index(queue_family_index)
            .queue_priorities(&priorities)];

        let ext_ptrs = [
            ash::khr::external_memory_win32::NAME.as_ptr(),
            ash::khr::external_semaphore_win32::NAME.as_ptr(),
        ];

        let mut vk12_enable = vk::PhysicalDeviceVulkan12Features::default().timeline_semaphore(true);
        let dev_info = vk::DeviceCreateInfo::default()
            .push_next(&mut vk12_enable)
            .queue_create_infos(&queue_infos)
            .enabled_extension_names(&ext_ptrs);

        let device = unsafe { instance.create_device(physical_device, &dev_info, None) }.map_err(
            |r| InteropError::VulkanApi {
                api: "vkCreateDevice",
                code: r.as_raw(),
            },
        )?;

        let queue = unsafe { device.get_device_queue(queue_family_index, 0) };
        let pool_info = vk::CommandPoolCreateInfo::default()
            .flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER)
            .queue_family_index(queue_family_index);
        let command_pool = unsafe { device.create_command_pool(&pool_info, None) }.map_err(|r| {
            unsafe { device.destroy_device(None) };
            InteropError::VulkanApi {
                api: "vkCreateCommandPool",
                code: r.as_raw(),
            }
        })?;

        let ext_mem_win32 = ash::khr::external_memory_win32::Device::new(instance, &device);
        let ext_sem_win32 = ash::khr::external_semaphore_win32::Device::new(instance, &device);
        let mem_props =
            unsafe { instance.get_physical_device_memory_properties(physical_device) };

        Ok((
            physical_device,
            device,
            queue,
            queue_family_index,
            command_pool,
            ext_mem_win32,
            ext_sem_win32,
            mem_props,
            adapter_luid,
            device_name,
        ))
    }

    #[inline]
    pub fn adapter_luid(&self) -> AdapterLuid {
        self.adapter_luid
    }

    #[inline]
    pub fn device_name(&self) -> &str {
        &self.device_name
    }

    #[inline]
    pub fn raw_device(&self) -> &ash::Device {
        &self.device
    }

    #[inline]
    pub fn physical_device(&self) -> vk::PhysicalDevice {
        self.physical_device
    }

    #[inline]
    pub fn queue_family_index(&self) -> u32 {
        self.queue_family_index
    }

    /// Waits for all queued GPU operations on this interop device to complete.
    pub fn wait_idle(&self) -> InteropResult<()> {
        unsafe { self.device.device_wait_idle() }.map_err(|r| InteropError::VulkanApi {
            api: "vkDeviceWaitIdle",
            code: r.as_raw(),
        })
    }

    /// Imports a D3D12 or D3D11 Win32 NT handle (`D3D12_RESOURCE` or `D3D11_TEXTURE`) as a
    /// Vulkan `vk::Image` + dedicated `vk::DeviceMemory` + `vk::ImageView`.
    ///
    /// # Safety
    /// `win32_handle` must be a valid Win32 NT handle exported from the same GPU adapter LUID.
    pub unsafe fn import_win32_image(
        &self,
        win32_handle: vk::HANDLE,
        meta: VkImportedImageMeta,
    ) -> InteropResult<VkImportedImage> {
        validate_surface_dims(meta.width, meta.height)?;
        if win32_handle == 0 || win32_handle == -1 {
            return Err(InteropError::NullHandle);
        }
        let handle_type = meta
            .handle_kind
            .as_vk_memory_handle_type()
            .ok_or(InteropError::NullHandle)?;

        let mut ext_img_info =
            vk::ExternalMemoryImageCreateInfo::default().handle_types(handle_type);
        let img_info = vk::ImageCreateInfo::default()
            .push_next(&mut ext_img_info)
            .image_type(vk::ImageType::TYPE_2D)
            .format(meta.format.as_vk())
            .extent(vk::Extent3D {
                width: meta.width,
                height: meta.height,
                depth: 1,
            })
            .mip_levels(1)
            .array_layers(1)
            .samples(vk::SampleCountFlags::TYPE_1)
            .tiling(vk::ImageTiling::OPTIMAL)
            .usage(
                vk::ImageUsageFlags::TRANSFER_SRC
                    | vk::ImageUsageFlags::TRANSFER_DST
                    | vk::ImageUsageFlags::SAMPLED
                    | vk::ImageUsageFlags::COLOR_ATTACHMENT,
            )
            .sharing_mode(vk::SharingMode::EXCLUSIVE)
            .initial_layout(vk::ImageLayout::UNDEFINED);

        let image = self
            .device
            .create_image(&img_info, None)
            .map_err(|r| InteropError::VulkanApi {
                api: "vkCreateImage(ExternalWin32)",
                code: r.as_raw(),
            })?;

        let mem_reqs = self.device.get_image_memory_requirements(image);
        let mut handle_props = vk::MemoryWin32HandlePropertiesKHR::default();
        self.ext_mem_win32
            .get_memory_win32_handle_properties(handle_type, win32_handle, &mut handle_props)
            .map_err(|r| {
                self.device.destroy_image(image, None);
                InteropError::VulkanApi {
                    api: "vkGetMemoryWin32HandlePropertiesKHR",
                    code: r.as_raw(),
                }
            })?;

        let mem_type_idx = match pick_external_memory_type_index(
            &self.mem_props,
            mem_reqs.memory_type_bits,
            handle_props.memory_type_bits,
            vk::MemoryPropertyFlags::empty(),
        ) {
            Ok(idx) => idx,
            Err(e) => {
                self.device.destroy_image(image, None);
                return Err(e);
            }
        };

        let mut dedicated = vk::MemoryDedicatedAllocateInfo::default().image(image);
        let mut import_info = vk::ImportMemoryWin32HandleInfoKHR::default()
            .handle_type(handle_type)
            .handle(win32_handle);
        let alloc_info = vk::MemoryAllocateInfo::default()
            .push_next(&mut dedicated)
            .push_next(&mut import_info)
            .allocation_size(mem_reqs.size)
            .memory_type_index(mem_type_idx);

        let memory = self
            .device
            .allocate_memory(&alloc_info, None)
            .map_err(|r| {
                self.device.destroy_image(image, None);
                InteropError::VulkanApi {
                    api: "vkAllocateMemory(ImportWin32Handle)",
                    code: r.as_raw(),
                }
            })?;

        if let Err(r) = self.device.bind_image_memory(image, memory, 0) {
            self.device.free_memory(memory, None);
            self.device.destroy_image(image, None);
            return Err(InteropError::VulkanApi {
                api: "vkBindImageMemory",
                code: r.as_raw(),
            });
        }

        let view_info = vk::ImageViewCreateInfo::default()
            .image(image)
            .view_type(vk::ImageViewType::TYPE_2D)
            .format(meta.format.as_vk())
            .subresource_range(vk::ImageSubresourceRange {
                aspect_mask: vk::ImageAspectFlags::COLOR,
                base_mip_level: 0,
                level_count: 1,
                base_array_layer: 0,
                layer_count: 1,
            });
        let view = self
            .device
            .create_image_view(&view_info, None)
            .map_err(|r| {
                self.device.free_memory(memory, None);
                self.device.destroy_image(image, None);
                InteropError::VulkanApi {
                    api: "vkCreateImageView",
                    code: r.as_raw(),
                }
            })?;

        LIVE_VK_IMPORTED_IMAGES.fetch_add(1, Ordering::AcqRel);
        Ok(VkImportedImage {
            image,
            memory,
            view,
            meta,
            destroyed: false,
        })
    }

    /// Destroys an imported Vulkan image, image view, and backing device memory cleanly.
    pub fn destroy_imported_image(&self, imported: &mut VkImportedImage) {
        if !imported.destroyed {
            unsafe {
                self.device.destroy_image_view(imported.view, None);
                self.device.destroy_image(imported.image, None);
                self.device.free_memory(imported.memory, None);
            }
            imported.destroyed = true;
            LIVE_VK_IMPORTED_IMAGES.fetch_sub(1, Ordering::AcqRel);
        }
    }

    /// Imports a D3D12 shared `ID3D12Fence` Win32 NT handle as a Vulkan timeline (or binary) semaphore.
    ///
    /// # Safety
    /// `win32_handle` must be a valid `ID3D12Fence` shared NT handle from the matching LUID adapter.
    pub unsafe fn import_d3d12_fence(
        &self,
        win32_handle: vk::HANDLE,
        is_timeline: bool,
        initial_value: u64,
    ) -> InteropResult<VkImportedSemaphore> {
        if win32_handle == 0 || win32_handle == -1 {
            return Err(InteropError::NullHandle);
        }

        let mut type_info = vk::SemaphoreTypeCreateInfo::default()
            .semaphore_type(if is_timeline {
                vk::SemaphoreType::TIMELINE
            } else {
                vk::SemaphoreType::BINARY
            })
            .initial_value(initial_value);
        let create_info = vk::SemaphoreCreateInfo::default().push_next(&mut type_info);

        let semaphore = self
            .device
            .create_semaphore(&create_info, None)
            .map_err(|r| InteropError::VulkanApi {
                api: "vkCreateSemaphore",
                code: r.as_raw(),
            })?;

        let import_info = vk::ImportSemaphoreWin32HandleInfoKHR::default()
            .semaphore(semaphore)
            .handle_type(vk::ExternalSemaphoreHandleTypeFlags::D3D12_FENCE)
            .handle(win32_handle);

        if let Err(r) = self
            .ext_sem_win32
            .import_semaphore_win32_handle(&import_info)
        {
            self.device.destroy_semaphore(semaphore, None);
            return Err(InteropError::VulkanApi {
                api: "vkImportSemaphoreWin32HandleKHR",
                code: r.as_raw(),
            });
        }

        LIVE_VK_IMPORTED_SEMAPHORES.fetch_add(1, Ordering::AcqRel);
        Ok(VkImportedSemaphore {
            semaphore,
            is_timeline,
            handle_kind: SharedHandleKind::D3d12Fence,
            destroyed: false,
        })
    }

    /// Waits on an imported Vulkan timeline semaphore until it reaches `value`.
    pub fn wait_timeline_semaphore(
        &self,
        sem: &VkImportedSemaphore,
        value: u64,
        timeout_ns: u64,
    ) -> InteropResult<()> {
        let sems = [sem.semaphore];
        let vals = [value];
        let wait_info = vk::SemaphoreWaitInfo::default()
            .semaphores(&sems)
            .values(&vals);
        unsafe { self.device.wait_semaphores(&wait_info, timeout_ns) }.map_err(|r| {
            InteropError::VulkanApi {
                api: "vkWaitSemaphores",
                code: r.as_raw(),
            }
        })
    }

    /// Signals an imported Vulkan timeline semaphore to `value` (visible back in D3D12!).
    pub fn signal_timeline_semaphore(
        &self,
        sem: &VkImportedSemaphore,
        value: u64,
    ) -> InteropResult<()> {
        let signal_info = vk::SemaphoreSignalInfo::default()
            .semaphore(sem.semaphore)
            .value(value);
        unsafe { self.device.signal_semaphore(&signal_info) }.map_err(|r| {
            InteropError::VulkanApi {
                api: "vkSignalSemaphore",
                code: r.as_raw(),
            }
        })
    }

    /// Destroys an imported Vulkan semaphore cleanly.
    pub fn destroy_imported_semaphore(&self, sem: &mut VkImportedSemaphore) {
        if !sem.destroyed {
            unsafe {
                self.device.destroy_semaphore(sem.semaphore, None);
            }
            sem.destroyed = true;
            LIVE_VK_IMPORTED_SEMAPHORES.fetch_sub(1, Ordering::AcqRel);
        }
    }

    /// Copies the contents of an imported Vulkan image into a tightly packed host RGBA8 buffer
    /// (used to verify exact pixel-for-pixel D3D12 -> Vulkan shared-handle transfers).
    pub fn readback_imported_image_rgba8(&self, imported: &VkImportedImage) -> InteropResult<Vec<u8>> {
        let width = imported.meta.width;
        let height = imported.meta.height;
        let bpp = imported.meta.format.bytes_per_pixel();
        let byte_size = u64::from(width) * u64::from(height) * u64::from(bpp);

        let buf_info = vk::BufferCreateInfo::default()
            .size(byte_size)
            .usage(vk::BufferUsageFlags::TRANSFER_DST)
            .sharing_mode(vk::SharingMode::EXCLUSIVE);
        let staging_buf = unsafe { self.device.create_buffer(&buf_info, None) }.map_err(|r| {
            InteropError::VulkanApi {
                api: "vkCreateBuffer(Staging)",
                code: r.as_raw(),
            }
        })?;

        let mem_reqs = unsafe { self.device.get_buffer_memory_requirements(staging_buf) };
        let mem_type = match pick_external_memory_type_index(
            &self.mem_props,
            mem_reqs.memory_type_bits,
            u32::MAX,
            vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT,
        ) {
            Ok(idx) => idx,
            Err(e) => {
                unsafe { self.device.destroy_buffer(staging_buf, None) };
                return Err(e);
            }
        };

        let alloc_info = vk::MemoryAllocateInfo::default()
            .allocation_size(mem_reqs.size)
            .memory_type_index(mem_type);
        let staging_mem = unsafe { self.device.allocate_memory(&alloc_info, None) }.map_err(|r| {
            unsafe { self.device.destroy_buffer(staging_buf, None) };
            InteropError::VulkanApi {
                api: "vkAllocateMemory(Staging)",
                code: r.as_raw(),
            }
        })?;

        if let Err(r) = unsafe { self.device.bind_buffer_memory(staging_buf, staging_mem, 0) } {
            unsafe {
                self.device.free_memory(staging_mem, None);
                self.device.destroy_buffer(staging_buf, None);
            }
            return Err(InteropError::VulkanApi {
                api: "vkBindBufferMemory(Staging)",
                code: r.as_raw(),
            });
        }

        let cmd_alloc = vk::CommandBufferAllocateInfo::default()
            .command_pool(self.command_pool)
            .level(vk::CommandBufferLevel::PRIMARY)
            .command_buffer_count(1);
        let cmd_bufs = unsafe { self.device.allocate_command_buffers(&cmd_alloc) }.map_err(|r| {
            unsafe {
                self.device.free_memory(staging_mem, None);
                self.device.destroy_buffer(staging_buf, None);
            }
            InteropError::VulkanApi {
                api: "vkAllocateCommandBuffers",
                code: r.as_raw(),
            }
        })?;
        let cmd = cmd_bufs[0];

        let run_result = (|| -> InteropResult<Vec<u8>> {
            let begin = vk::CommandBufferBeginInfo::default()
                .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT);
            unsafe { self.device.begin_command_buffer(cmd, &begin) }.map_err(|r| {
                InteropError::VulkanApi {
                    api: "vkBeginCommandBuffer",
                    code: r.as_raw(),
                }
            })?;

            let subresource = vk::ImageSubresourceRange {
                aspect_mask: vk::ImageAspectFlags::COLOR,
                base_mip_level: 0,
                level_count: 1,
                base_array_layer: 0,
                layer_count: 1,
            };

            // External D3D12 image transitioned to COMMON maps to Vulkan GENERAL (preserves pixels!).
            let to_src = vk::ImageMemoryBarrier::default()
                .src_access_mask(vk::AccessFlags::MEMORY_WRITE)
                .dst_access_mask(vk::AccessFlags::TRANSFER_READ)
                .old_layout(vk::ImageLayout::GENERAL)
                .new_layout(vk::ImageLayout::TRANSFER_SRC_OPTIMAL)
                .src_queue_family_index(vk::QUEUE_FAMILY_EXTERNAL)
                .dst_queue_family_index(self.queue_family_index)
                .image(imported.image)
                .subresource_range(subresource);

            unsafe {
                self.device.cmd_pipeline_barrier(
                    cmd,
                    vk::PipelineStageFlags::ALL_COMMANDS,
                    vk::PipelineStageFlags::TRANSFER,
                    vk::DependencyFlags::empty(),
                    &[],
                    &[],
                    &[to_src],
                );
            }

            let region = vk::BufferImageCopy::default()
                .buffer_offset(0)
                .buffer_row_length(0)
                .buffer_image_height(0)
                .image_subresource(vk::ImageSubresourceLayers {
                    aspect_mask: vk::ImageAspectFlags::COLOR,
                    mip_level: 0,
                    base_array_layer: 0,
                    layer_count: 1,
                })
                .image_offset(vk::Offset3D { x: 0, y: 0, z: 0 })
                .image_extent(vk::Extent3D {
                    width,
                    height,
                    depth: 1,
                });

            unsafe {
                self.device.cmd_copy_image_to_buffer(
                    cmd,
                    imported.image,
                    vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                    staging_buf,
                    &[region],
                );
            }

            let to_general = vk::ImageMemoryBarrier::default()
                .src_access_mask(vk::AccessFlags::TRANSFER_READ)
                .dst_access_mask(vk::AccessFlags::MEMORY_READ | vk::AccessFlags::MEMORY_WRITE)
                .old_layout(vk::ImageLayout::TRANSFER_SRC_OPTIMAL)
                .new_layout(vk::ImageLayout::GENERAL)
                .src_queue_family_index(self.queue_family_index)
                .dst_queue_family_index(vk::QUEUE_FAMILY_EXTERNAL)
                .image(imported.image)
                .subresource_range(subresource);

            unsafe {
                self.device.cmd_pipeline_barrier(
                    cmd,
                    vk::PipelineStageFlags::TRANSFER,
                    vk::PipelineStageFlags::ALL_COMMANDS,
                    vk::DependencyFlags::empty(),
                    &[],
                    &[],
                    &[to_general],
                );
                self.device.end_command_buffer(cmd).map_err(|r| {
                    InteropError::VulkanApi {
                        api: "vkEndCommandBuffer",
                        code: r.as_raw(),
                    }
                })?;
            }

            let cmds = [cmd];
            let submits = [vk::SubmitInfo::default().command_buffers(&cmds)];
            unsafe {
                self.device
                    .queue_submit(self.queue, &submits, vk::Fence::null())
                    .map_err(|r| InteropError::VulkanApi {
                        api: "vkQueueSubmit",
                        code: r.as_raw(),
                    })?;
                self.device
                    .queue_wait_idle(self.queue)
                    .map_err(|r| InteropError::VulkanApi {
                        api: "vkQueueWaitIdle",
                        code: r.as_raw(),
                    })?;
            }

            let mut out = vec![0u8; byte_size as usize];
            unsafe {
                let ptr = self
                    .device
                    .map_memory(staging_mem, 0, byte_size, vk::MemoryMapFlags::empty())
                    .map_err(|r| InteropError::VulkanApi {
                        api: "vkMapMemory",
                        code: r.as_raw(),
                    })?;
                core::ptr::copy_nonoverlapping(ptr as *const u8, out.as_mut_ptr(), out.len());
                self.device.unmap_memory(staging_mem);
            }
            Ok(out)
        })();

        unsafe {
            self.device.free_command_buffers(self.command_pool, &cmd_bufs);
            self.device.free_memory(staging_mem, None);
            self.device.destroy_buffer(staging_buf, None);
        }

        run_result
    }
}

impl Drop for VkInteropDevice {
    fn drop(&mut self) {
        unsafe {
            let _ = self.device.device_wait_idle();
            self.device.destroy_command_pool(self.command_pool, None);
            self.device.destroy_device(None);
            self.instance.destroy_instance(None);
        }
    }
}

/// Queries the Windows adapter LUID of an existing `vk::PhysicalDevice` on an external
/// `ash::Instance` (e.g. owned by `wgpu-hal`), returning `None` if invalid or zero.
///
/// # Safety
/// `instance` and `physical_device` must be valid live Vulkan handles.
pub unsafe fn query_physical_device_luid(
    instance: &ash::Instance,
    physical_device: vk::PhysicalDevice,
) -> Option<AdapterLuid> {
    let mut id_props = vk::PhysicalDeviceIDProperties::default();
    let mut props2 = vk::PhysicalDeviceProperties2::default().push_next(&mut id_props);
    unsafe { instance.get_physical_device_properties2(physical_device, &mut props2) };
    if id_props.device_luid_valid != vk::TRUE {
        return None;
    }
    let luid = AdapterLuid(id_props.device_luid);
    (!luid.is_zero()).then_some(luid)
}

/// Imports a D3D12/D3D11 Win32 NT handle onto an EXISTING `ash::Device` (such as `wgpu-hal`'s
/// Vulkan device), returning a tracked [`VkImportedImage`].
///
/// The caller must enable `VK_KHR_external_memory_win32` on `device` and destroy the returned
/// object via [`destroy_imported_image_on_device`] after draining the GPU (`vkDeviceWaitIdle`).
///
/// # Safety
/// `instance`, `physical_device`, `device`, and `win32_handle` must be valid handles on the
/// exact same adapter LUID.
pub unsafe fn import_win32_image_on_device(
    instance: &ash::Instance,
    physical_device: vk::PhysicalDevice,
    device: &ash::Device,
    win32_handle: vk::HANDLE,
    meta: VkImportedImageMeta,
) -> InteropResult<VkImportedImage> {
    validate_surface_dims(meta.width, meta.height)?;
    if win32_handle == 0 || win32_handle == -1 {
        return Err(InteropError::NullHandle);
    }
    let handle_type = meta
        .handle_kind
        .as_vk_memory_handle_type()
        .ok_or(InteropError::NullHandle)?;

    let ext_mem_win32 = ash::khr::external_memory_win32::Device::new(instance, device);
    let mem_props = unsafe { instance.get_physical_device_memory_properties(physical_device) };

    let mut ext_img_info =
        vk::ExternalMemoryImageCreateInfo::default().handle_types(handle_type);
    let img_info = vk::ImageCreateInfo::default()
        .push_next(&mut ext_img_info)
        .image_type(vk::ImageType::TYPE_2D)
        .format(meta.format.as_vk())
        .extent(vk::Extent3D {
            width: meta.width,
            height: meta.height,
            depth: 1,
        })
        .mip_levels(1)
        .array_layers(1)
        .samples(vk::SampleCountFlags::TYPE_1)
        .tiling(vk::ImageTiling::OPTIMAL)
        .usage(
            vk::ImageUsageFlags::TRANSFER_SRC
                | vk::ImageUsageFlags::TRANSFER_DST
                | vk::ImageUsageFlags::SAMPLED
                | vk::ImageUsageFlags::COLOR_ATTACHMENT,
        )
        .sharing_mode(vk::SharingMode::EXCLUSIVE)
        .initial_layout(vk::ImageLayout::UNDEFINED);

    let image = unsafe { device.create_image(&img_info, None) }.map_err(|r| {
        InteropError::VulkanApi {
            api: "vkCreateImage(ExternalWin32)",
            code: r.as_raw(),
        }
    })?;

    let mem_reqs = unsafe { device.get_image_memory_requirements(image) };
    let mut handle_props = vk::MemoryWin32HandlePropertiesKHR::default();
    unsafe {
        ext_mem_win32.get_memory_win32_handle_properties(
            handle_type,
            win32_handle,
            &mut handle_props,
        )
    }
    .map_err(|r| {
        unsafe { device.destroy_image(image, None) };
        InteropError::VulkanApi {
            api: "vkGetMemoryWin32HandlePropertiesKHR",
            code: r.as_raw(),
        }
    })?;

    let mem_type_idx = match pick_external_memory_type_index(
        &mem_props,
        mem_reqs.memory_type_bits,
        handle_props.memory_type_bits,
        vk::MemoryPropertyFlags::empty(),
    ) {
        Ok(idx) => idx,
        Err(e) => {
            unsafe { device.destroy_image(image, None) };
            return Err(e);
        }
    };

    let mut dedicated = vk::MemoryDedicatedAllocateInfo::default().image(image);
    let mut import_info = vk::ImportMemoryWin32HandleInfoKHR::default()
        .handle_type(handle_type)
        .handle(win32_handle);
    let alloc_info = vk::MemoryAllocateInfo::default()
        .push_next(&mut dedicated)
        .push_next(&mut import_info)
        .allocation_size(mem_reqs.size)
        .memory_type_index(mem_type_idx);

    let memory = unsafe { device.allocate_memory(&alloc_info, None) }.map_err(|r| {
        unsafe { device.destroy_image(image, None) };
        InteropError::VulkanApi {
            api: "vkAllocateMemory(ImportWin32Handle)",
            code: r.as_raw(),
        }
    })?;

    if let Err(r) = unsafe { device.bind_image_memory(image, memory, 0) } {
        unsafe {
            device.free_memory(memory, None);
            device.destroy_image(image, None);
        }
        return Err(InteropError::VulkanApi {
            api: "vkBindImageMemory",
            code: r.as_raw(),
        });
    }

    let view_info = vk::ImageViewCreateInfo::default()
        .image(image)
        .view_type(vk::ImageViewType::TYPE_2D)
        .format(meta.format.as_vk())
        .subresource_range(vk::ImageSubresourceRange {
            aspect_mask: vk::ImageAspectFlags::COLOR,
            base_mip_level: 0,
            level_count: 1,
            base_array_layer: 0,
            layer_count: 1,
        });
    let view = unsafe { device.create_image_view(&view_info, None) }.map_err(|r| {
        unsafe {
            device.free_memory(memory, None);
            device.destroy_image(image, None);
        }
        InteropError::VulkanApi {
            api: "vkCreateImageView",
            code: r.as_raw(),
        }
    })?;

    LIVE_VK_IMPORTED_IMAGES.fetch_add(1, Ordering::AcqRel);
    Ok(VkImportedImage {
        image,
        memory,
        view,
        meta,
        destroyed: false,
    })
}

/// Destroys a [`VkImportedImage`] created on an external `ash::Device`.
///
/// # Safety
/// No GPU commands referencing `imported` may still be in flight.
pub unsafe fn destroy_imported_image_on_device(
    device: &ash::Device,
    imported: &mut VkImportedImage,
) {
    if !imported.destroyed {
        unsafe {
            device.destroy_image_view(imported.view, None);
            device.destroy_image(imported.image, None);
            device.free_memory(imported.memory, None);
        }
        imported.destroyed = true;
        LIVE_VK_IMPORTED_IMAGES.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Imports a D3D12 shared `ID3D12Fence` Win32 NT handle onto an EXISTING `ash::Device`.
///
/// # Safety
/// `instance`, `device`, and `win32_handle` must be valid handles on the same adapter LUID, and
/// `device` must have `VK_KHR_external_semaphore_win32` + timeline semaphores enabled.
pub unsafe fn import_d3d12_fence_on_device(
    instance: &ash::Instance,
    device: &ash::Device,
    win32_handle: vk::HANDLE,
    is_timeline: bool,
    initial_value: u64,
) -> InteropResult<VkImportedSemaphore> {
    if win32_handle == 0 || win32_handle == -1 {
        return Err(InteropError::NullHandle);
    }

    let ext_sem_win32 = ash::khr::external_semaphore_win32::Device::new(instance, device);
    let mut type_info = vk::SemaphoreTypeCreateInfo::default()
        .semaphore_type(if is_timeline {
            vk::SemaphoreType::TIMELINE
        } else {
            vk::SemaphoreType::BINARY
        })
        .initial_value(initial_value);
    let create_info = vk::SemaphoreCreateInfo::default().push_next(&mut type_info);

    let semaphore = unsafe { device.create_semaphore(&create_info, None) }.map_err(|r| {
        InteropError::VulkanApi {
            api: "vkCreateSemaphore",
            code: r.as_raw(),
        }
    })?;

    let import_info = vk::ImportSemaphoreWin32HandleInfoKHR::default()
        .semaphore(semaphore)
        .handle_type(vk::ExternalSemaphoreHandleTypeFlags::D3D12_FENCE)
        .handle(win32_handle);

    if let Err(r) = unsafe { ext_sem_win32.import_semaphore_win32_handle(&import_info) } {
        unsafe { device.destroy_semaphore(semaphore, None) };
        return Err(InteropError::VulkanApi {
            api: "vkImportSemaphoreWin32HandleKHR",
            code: r.as_raw(),
        });
    }

    LIVE_VK_IMPORTED_SEMAPHORES.fetch_add(1, Ordering::AcqRel);
    Ok(VkImportedSemaphore {
        semaphore,
        is_timeline,
        handle_kind: SharedHandleKind::D3d12Fence,
        destroyed: false,
    })
}

/// Destroys a [`VkImportedSemaphore`] created on an external `ash::Device`.
///
/// # Safety
/// No GPU queue wait/signal referencing `sem` may still be in flight.
pub unsafe fn destroy_imported_semaphore_on_device(
    device: &ash::Device,
    sem: &mut VkImportedSemaphore,
) {
    if !sem.destroyed {
        unsafe {
            device.destroy_semaphore(sem.semaphore, None);
        }
        sem.destroyed = true;
        LIVE_VK_IMPORTED_SEMAPHORES.fetch_sub(1, Ordering::AcqRel);
    }
}

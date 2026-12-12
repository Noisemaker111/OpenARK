//! Vulkan device/queue creation and the initial offscreen render-target set
//! (HDR/depth/shadow/cloud half-res targets, samplers, timestamp query set).

use std::ffi::CStr;

use ark_swapchain_interop::vk_import::query_physical_device_luid;
use ark_swapchain_interop::AdapterLuid;

use super::super::{half_res_cloud_extent, TIMESTAMP_QUERY_COUNT, TIMESTAMP_READBACK_BYTES};
use super::{DeviceAndTargets, SHADOW_MAP_SIZE};

pub(in crate::live) fn create_device_and_targets(
    width: u32,
    height: u32,
    expected_luid: Option<AdapterLuid>,
) -> Result<DeviceAndTargets, String> {
    let mut descriptor = wgpu::InstanceDescriptor::new_without_display_handle();
    descriptor.backends = wgpu::Backends::VULKAN;
    let instance = wgpu::Instance::new(descriptor);

    let adapters = pollster::block_on(instance.enumerate_adapters(wgpu::Backends::VULKAN));
    // Always prefer DiscreteGpu. When no specific D3D12 LUID is required, allow Integrated/Virtual/Cpu
    // (e.g. Mesa Lavapipe Vulkan 1.4 on headless Linux cloud hosts) when off-Windows or explicitly
    // opted in via `ARK_VK_ALLOW_SOFTWARE=1`.
    let allow_non_discrete = expected_luid.is_none()
        && (cfg!(not(windows)) || std::env::var_os("ARK_VK_ALLOW_SOFTWARE").is_some_and(|v| v != "0" && !v.is_empty()));
    let mut best_rank: u8 = u8::MAX;
    let mut chosen: Option<(wgpu::Adapter, AdapterLuid, bool)> = None;

    for cand in adapters {
        let info = cand.get_info();
        let rank = match info.device_type {
            wgpu::DeviceType::DiscreteGpu => 0,
            wgpu::DeviceType::IntegratedGpu if allow_non_discrete => 1,
            wgpu::DeviceType::VirtualGpu if allow_non_discrete => 2,
            wgpu::DeviceType::Cpu if allow_non_discrete => 3,
            _ => continue,
        };
        let (cand_luid, has_win32_ext) = unsafe {
            cand.as_hal::<wgpu::hal::api::Vulkan>()
                .map(|hal_ad| {
                    let raw_inst = hal_ad.shared_instance().raw_instance();
                    let pd = hal_ad.raw_physical_device();
                    let luid = query_physical_device_luid(raw_inst, pd).unwrap_or(AdapterLuid::ZERO);
                    let exts = raw_inst.enumerate_device_extension_properties(pd).unwrap_or_default();
                    let has_ext =
                        |needle: &CStr| exts.iter().any(|e| CStr::from_ptr(e.extension_name.as_ptr()) == needle);
                    let ok = has_ext(ash::khr::external_memory_win32::NAME)
                        && has_ext(ash::khr::external_semaphore_win32::NAME);
                    (luid, ok)
                })
                .unwrap_or((AdapterLuid::ZERO, false))
        };
        if let Some(req) = expected_luid {
            if !req.matches_strict(cand_luid) {
                continue;
            }
            if !has_win32_ext {
                return Err(format!(
                    "Vulkan adapter {} matches {} but lacks VK_KHR_external_{{memory,semaphore}}_win32",
                    info.name, req
                ));
            }
            chosen = Some((cand, cand_luid, true));
            break;
        }
        if rank < best_rank {
            best_rank = rank;
            chosen = Some((cand, cand_luid, has_win32_ext));
            if rank == 0 {
                break;
            }
        }
    }

    let (adapter, adapter_luid, supports_win32_interop) = match chosen {
        Some(c) => c,
        None => {
            if let Some(req) = expected_luid {
                return Err(format!("no discrete Vulkan adapter matches D3D12 adapter {req}"));
            }
            return Err("live Vulkan requires a discrete adapter".into());
        }
    };
    let info = adapter.get_info();
    let adapter_features = adapter.features();
    let supports_bc = adapter_features.contains(wgpu::Features::TEXTURE_COMPRESSION_BC);
    // Timestamps are telemetry only: require the feature solely when the adapter exposes it so
    // adapters without `TIMESTAMP_QUERY` still render (all timings gracefully report 0.0).
    let timestamp_supported = adapter_features.contains(wgpu::Features::TIMESTAMP_QUERY);
    let mut required_features = if timestamp_supported {
        wgpu::Features::TIMESTAMP_QUERY
    } else {
        wgpu::Features::empty()
    };
    if supports_bc {
        required_features |= wgpu::Features::TEXTURE_COMPRESSION_BC;
    }
    let device_desc = wgpu::DeviceDescriptor {
        label: Some("ASA live Vulkan 2E"),
        required_features,
        ..Default::default()
    };

    // Always enable Win32 external memory + semaphore extensions when the discrete Vulkan GPU
    // supports them so Phase 2E cutover can import D3D12 Slate/backbuffer/fence handles on the
    // exact same wgpu::Device without recreating caches!
    let (device, queue) = if supports_win32_interop {
        let open = unsafe {
            let hal_ad = adapter
                .as_hal::<wgpu::hal::api::Vulkan>()
                .ok_or_else(|| "Vulkan HAL adapter unavailable".to_owned())?;
            hal_ad
                .open_with_callback(
                    required_features,
                    &device_desc.required_limits,
                    &device_desc.memory_hints,
                    Some(Box::new(|args| {
                        let ext_mem = ash::khr::external_memory_win32::NAME;
                        let ext_sem = ash::khr::external_semaphore_win32::NAME;
                        if !args.extensions.contains(&ext_mem) {
                            args.extensions.push(ext_mem);
                        }
                        if !args.extensions.contains(&ext_sem) {
                            args.extensions.push(ext_sem);
                        }
                    })),
                )
                .map_err(|e| format!("Vulkan HAL open_with_callback failed: {e}"))?
        };
        unsafe { adapter.create_device_from_hal(open, &device_desc) }
            .map_err(|e| format!("create_device_from_hal failed: {e}"))?
    } else {
        pollster::block_on(adapter.request_device(&device_desc)).map_err(|e| e.to_string())?
    };

    let extent = wgpu::Extent3d {
        width,
        height,
        depth_or_array_layers: 1,
    };
    let make_tex = |label, size, format, usage| {
        device.create_texture(&wgpu::TextureDescriptor {
            label: Some(label),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage,
            view_formats: &[],
        })
    };

    let hdr_format = wgpu::TextureFormat::Rgba16Float;
    let ldr_format = wgpu::TextureFormat::Rgba8UnormSrgb;
    let depth_format = wgpu::TextureFormat::Depth32Float;

    let hdr_color = make_tex(
        "live HDR color",
        extent,
        hdr_format,
        wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
    );
    let hdr_view = hdr_color.create_view(&Default::default());
    let target = make_tex(
        "live sRGB target",
        extent,
        ldr_format,
        wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
    );
    let depth_tex = make_tex(
        "live reversed Z",
        extent,
        depth_format,
        wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
    );
    let depth_view = depth_tex.create_view(&Default::default());
    let depth_copy_tex = make_tex(
        "live depth copy for water",
        extent,
        depth_format,
        wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::TEXTURE_BINDING,
    );
    let depth_copy_view = depth_copy_tex.create_view(&Default::default());
    // Pass 3B half-res raymarch target + matching half-res depth (filled by the 2x2 max depth
    // downsample pass each frame so the unmodified cloud shader occludes correctly at 1/2 res).
    let (cloud_half_w, cloud_half_h) = half_res_cloud_extent(width, height);
    let cloud_half_extent = wgpu::Extent3d {
        width: cloud_half_w,
        height: cloud_half_h,
        depth_or_array_layers: 1,
    };
    let cloud_half_tex = make_tex(
        "live volumetric clouds half-res",
        cloud_half_extent,
        hdr_format,
        wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
    );
    let cloud_half_view = cloud_half_tex.create_view(&Default::default());
    let cloud_half_depth_tex = make_tex(
        "live volumetric clouds half-res depth",
        cloud_half_extent,
        depth_format,
        wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
    );
    let cloud_half_depth_view = cloud_half_depth_tex.create_view(&Default::default());
    let shadow_tex = make_tex(
        "live sun shadow map far",
        wgpu::Extent3d {
            width: SHADOW_MAP_SIZE,
            height: SHADOW_MAP_SIZE,
            depth_or_array_layers: 1,
        },
        depth_format,
        wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
    );
    let shadow_view = shadow_tex.create_view(&Default::default());
    let shadow_near_tex = make_tex(
        "live sun shadow map near",
        wgpu::Extent3d {
            width: SHADOW_MAP_SIZE,
            height: SHADOW_MAP_SIZE,
            depth_or_array_layers: 1,
        },
        depth_format,
        wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
    );
    let shadow_near_view = shadow_near_tex.create_view(&Default::default());

    let linear_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
        label: Some("live linear repeat"),
        address_mode_u: wgpu::AddressMode::Repeat,
        address_mode_v: wgpu::AddressMode::Repeat,
        address_mode_w: wgpu::AddressMode::Repeat,
        mag_filter: wgpu::FilterMode::Linear,
        min_filter: wgpu::FilterMode::Linear,
        mipmap_filter: wgpu::MipmapFilterMode::Linear,
        anisotropy_clamp: 4,
        ..Default::default()
    });
    let clamp_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
        label: Some("live clamp linear"),
        mag_filter: wgpu::FilterMode::Linear,
        min_filter: wgpu::FilterMode::Linear,
        ..Default::default()
    });
    let shadow_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
        label: Some("live shadow pcf"),
        compare: Some(wgpu::CompareFunction::LessEqual),
        mag_filter: wgpu::FilterMode::Linear,
        min_filter: wgpu::FilterMode::Linear,
        ..Default::default()
    });

    let pitch = (width * 4).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
    let readback = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("live color and timestamps"),
        size: u64::from(pitch) * u64::from(height) + TIMESTAMP_READBACK_BYTES,
        usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let resolve = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("live timestamps"),
        size: TIMESTAMP_READBACK_BYTES,
        usage: wgpu::BufferUsages::QUERY_RESOLVE | wgpu::BufferUsages::COPY_SRC,
        mapped_at_creation: false,
    });
    let query = timestamp_supported.then(|| {
        device.create_query_set(&wgpu::QuerySetDescriptor {
            label: Some("live per-pass render durations"),
            ty: wgpu::QueryType::Timestamp,
            count: TIMESTAMP_QUERY_COUNT,
        })
    });

    Ok(DeviceAndTargets {
        device,
        queue,
        adapter: info.name,
        adapter_luid,
        supports_win32_interop,
        supports_bc,
        linear_sampler,
        clamp_sampler,
        shadow_sampler,
        hdr_color,
        hdr_view,
        depth_tex,
        depth_view,
        depth_copy_tex,
        depth_copy_view,
        cloud_half_tex,
        cloud_half_view,
        cloud_half_depth_tex,
        cloud_half_depth_view,
        shadow_view,
        shadow_near_view,
        target,
        readback,
        query,
        resolve,
        extent,
        pitch,
    })
}

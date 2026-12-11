//! D3D12 <-> Vulkan swapchain interop target import/teardown: Win32 shared
//! Slate/backbuffer images + timeline fence wrapped onto the live `wgpu` device.

use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use ark_swapchain_interop::vk_import::{
    destroy_imported_image_on_device, destroy_imported_semaphore_on_device, import_d3d12_fence_on_device,
    import_win32_image_on_device, VkImportedImage, VkImportedImageMeta,
};
use ark_swapchain_interop::{InteropFormat, SharedHandleKind};
use ash::vk;

use super::super::pipelines::build_post_composite_pipeline;
use super::super::{LiveBackend, TIMESTAMP_READBACK_BYTES};
use super::{ImportedSwapchainTarget, SwapchainInteropConfig, SwapchainInteropTargets};

#[inline]
pub(super) fn interop_format_to_wgpu(fmt: InteropFormat) -> wgpu::TextureFormat {
    match fmt {
        InteropFormat::R8G8B8A8Unorm => wgpu::TextureFormat::Rgba8Unorm,
        InteropFormat::R8G8B8A8UnormSrgb => wgpu::TextureFormat::Rgba8UnormSrgb,
        InteropFormat::B8G8R8A8Unorm => wgpu::TextureFormat::Bgra8Unorm,
        InteropFormat::B8G8R8A8UnormSrgb => wgpu::TextureFormat::Bgra8UnormSrgb,
        InteropFormat::R10G10B10A2Unorm => wgpu::TextureFormat::Rgb10a2Unorm,
        InteropFormat::R16G16B16A16Float => wgpu::TextureFormat::Rgba16Float,
    }
}

#[inline]
pub(in crate::live) fn interop_format_needs_srgb_encode(fmt: InteropFormat) -> bool {
    matches!(
        fmt,
        InteropFormat::R8G8B8A8Unorm | InteropFormat::B8G8R8A8Unorm | InteropFormat::R10G10B10A2Unorm
    )
}

impl LiveBackend {
    /// Imports a D3D12 shared Slate overlay texture, shared backbuffer target(s), and shared
    /// `ID3D12Fence` timeline semaphore directly onto this `LiveBackend`'s Vulkan device.
    ///
    /// Fails closed on LUID mismatch, missing extensions, invalid handles, or import errors.
    /// Tears down any previous epoch's imported Vulkan objects cleanly (`0` leaks).
    pub fn configure_swapchain_interop(&mut self, cfg: &SwapchainInteropConfig) -> Result<(), String> {
        self.teardown_swapchain_interop();

        if !self.supports_win32_interop {
            return Err("Vulkan device lacks VK_KHR_external_{memory,semaphore}_win32".into());
        }
        if !cfg.expected_luid.matches_strict(self.adapter_luid) {
            return Err(format!(
                "adapter LUID mismatch: D3D12 {} vs Vulkan {}",
                cfg.expected_luid, self.adapter_luid
            ));
        }
        if cfg.width == 0 || cfg.height == 0 || cfg.backbuffer_handles.is_empty() {
            return Err("invalid swapchain interop dimensions or empty backbuffers".into());
        }

        self.resize_render_targets(cfg.width, cfg.height);

        let target_wgpu_format = interop_format_to_wgpu(cfg.backbuffer_format);
        let slate_wgpu_format = interop_format_to_wgpu(cfg.slate_format);

        let hal_wrap_tex = |raw_image: vk::Image,
                            label: &'static str,
                            wgpu_fmt: wgpu::TextureFormat,
                            hal_usage: wgpu::TextureUses,
                            wgpu_usage: wgpu::TextureUsages,
                            initial_state: wgpu::TextureUses|
         -> Result<wgpu::Texture, String> {
            let size = wgpu::Extent3d {
                width: cfg.width,
                height: cfg.height,
                depth_or_array_layers: 1,
            };
            let hal_desc = wgpu::hal::TextureDescriptor {
                label: Some(label),
                size,
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu_fmt,
                usage: hal_usage,
                memory_flags: wgpu::hal::MemoryFlags::empty(),
                view_formats: Vec::new(),
            };
            let hal_tex = unsafe {
                let hal_dev = self
                    .device
                    .as_hal::<wgpu::hal::api::Vulkan>()
                    .ok_or_else(|| "Vulkan HAL device unavailable".to_owned())?;
                // Drop callback is a no-op because `SwapchainInteropTargets` owns & destroys
                // the `VkImportedImage` explicitly AFTER `vkDeviceWaitIdle` in `teardown_swapchain_interop`.
                hal_dev.texture_from_raw(
                    raw_image,
                    &hal_desc,
                    Some(Box::new(|| {})),
                    wgpu::hal::vulkan::TextureMemory::External,
                )
            };
            let wgpu_desc = wgpu::TextureDescriptor {
                label: Some(label),
                size,
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu_fmt,
                usage: wgpu_usage,
                view_formats: &[],
            };
            Ok(unsafe {
                self.device
                    .create_texture_from_hal::<wgpu::hal::api::Vulkan>(hal_tex, &wgpu_desc, initial_state)
            })
        };

        let (mut slate_imported, raw_bbs, mut timeline_sem) = unsafe {
            let hal_dev = self
                .device
                .as_hal::<wgpu::hal::api::Vulkan>()
                .ok_or_else(|| "Vulkan HAL device unavailable".to_owned())?;
            let raw_inst = hal_dev.shared_instance().raw_instance();
            let raw_pd = hal_dev.raw_physical_device();
            let raw_dev = hal_dev.raw_device();

            let slate_meta = VkImportedImageMeta {
                width: cfg.width,
                height: cfg.height,
                format: cfg.slate_format,
                handle_kind: SharedHandleKind::D3d12Resource,
                resize_epoch: cfg.resize_epoch,
                slot_index: 0,
            };
            let slate_img =
                import_win32_image_on_device(raw_inst, raw_pd, raw_dev, cfg.slate_handle as vk::HANDLE, slate_meta)
                    .map_err(|e| format!("import Slate shared handle failed: {e}"))?;

            let mut bbs = Vec::with_capacity(cfg.backbuffer_handles.len());
            for (slot, &h) in cfg.backbuffer_handles.iter().enumerate() {
                let bb_meta = VkImportedImageMeta {
                    width: cfg.width,
                    height: cfg.height,
                    format: cfg.backbuffer_format,
                    handle_kind: SharedHandleKind::D3d12Resource,
                    resize_epoch: cfg.resize_epoch,
                    slot_index: slot as u32,
                };
                match import_win32_image_on_device(raw_inst, raw_pd, raw_dev, h as vk::HANDLE, bb_meta) {
                    Ok(img) => bbs.push(img),
                    Err(e) => {
                        let mut s = slate_img;
                        destroy_imported_image_on_device(raw_dev, &mut s);
                        for mut b in bbs {
                            destroy_imported_image_on_device(raw_dev, &mut b);
                        }
                        return Err(format!("import backbuffer[{slot}] shared handle failed: {e}"));
                    }
                }
            }

            let sem = match import_d3d12_fence_on_device(
                raw_inst,
                raw_dev,
                cfg.timeline_fence_handle as vk::HANDLE,
                true,
                cfg.timeline_initial_value,
            ) {
                Ok(sem) => sem,
                Err(e) => {
                    let mut s = slate_img;
                    destroy_imported_image_on_device(raw_dev, &mut s);
                    for mut b in bbs {
                        destroy_imported_image_on_device(raw_dev, &mut b);
                    }
                    return Err(format!("import D3D12 timeline fence failed: {e}"));
                }
            };
            (slate_img, bbs, sem)
        };

        let wrap_res: Result<
            (
                wgpu::Texture,
                wgpu::TextureView,
                Vec<(wgpu::Texture, wgpu::TextureView)>,
                wgpu::RenderPipeline,
                wgpu::BindGroup,
                [wgpu::Buffer; 2],
            ),
            String,
        > = (|| {
            let slate_wgpu = hal_wrap_tex(
                slate_imported.image,
                "interop D3D12 Slate overlay",
                slate_wgpu_format,
                wgpu::TextureUses::RESOURCE | wgpu::TextureUses::COPY_SRC,
                wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_SRC,
                wgpu::TextureUses::RESOURCE,
            )?;
            let slate_view = slate_wgpu.create_view(&Default::default());

            let mut bb_views = Vec::with_capacity(raw_bbs.len());
            for bb_img in &raw_bbs {
                let bb_wgpu = hal_wrap_tex(
                    bb_img.image,
                    "interop D3D12 swapchain target",
                    target_wgpu_format,
                    wgpu::TextureUses::COLOR_TARGET | wgpu::TextureUses::COPY_SRC | wgpu::TextureUses::COPY_DST,
                    wgpu::TextureUsages::RENDER_ATTACHMENT
                        | wgpu::TextureUsages::COPY_SRC
                        | wgpu::TextureUsages::COPY_DST,
                    wgpu::TextureUses::UNINITIALIZED,
                )?;
                let view = bb_wgpu.create_view(&Default::default());
                bb_views.push((bb_wgpu, view));
            }

            let post_composite_pipeline = build_post_composite_pipeline(
                &self.device,
                &self.pipeline_layouts.post_composite,
                &self.wgsl_source,
                target_wgpu_format,
            )?;
            let post_composite_bg = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("live post+slate composite bg"),
                layout: &self.post_composite_bgl,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(&self.hdr_view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::Sampler(&self.clamp_sampler),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: self.frame_uniform.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 3,
                        resource: wgpu::BindingResource::TextureView(&slate_view),
                    },
                ],
            });
            let make_ts_buf = || {
                self.device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("interop gpu timestamp readback"),
                    size: TIMESTAMP_READBACK_BYTES,
                    usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                })
            };
            Ok((
                slate_wgpu,
                slate_view,
                bb_views,
                post_composite_pipeline,
                post_composite_bg,
                [make_ts_buf(), make_ts_buf()],
            ))
        })();

        match wrap_res {
            Ok((slate_wgpu, slate_view, bb_views, post_composite_pipeline, post_composite_bg, ts_readback)) => {
                let backbuffers = raw_bbs
                    .into_iter()
                    .zip(bb_views)
                    .map(|(imported, (wgpu_texture, view))| ImportedSwapchainTarget {
                        imported,
                        _wgpu_texture: wgpu_texture,
                        view,
                    })
                    .collect();
                self.swapchain_interop = Some(SwapchainInteropTargets {
                    resize_epoch: cfg.resize_epoch,
                    target_format: cfg.backbuffer_format,
                    target_wgpu_format,
                    slate_imported,
                    _slate_wgpu: slate_wgpu,
                    _slate_view: slate_view,
                    backbuffers,
                    timeline_sem,
                    post_composite_pipeline,
                    post_composite_bg,
                    ts_readback,
                    ts_mapped: [false, false],
                    ts_ready: [Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false))],
                    last_gpu_ms: 0.0,
                    last_pass_gpu_ms: [0.0; 6],
                });
                Ok(())
            }
            Err(e) => {
                // Clean up raw Vulkan handles if wrapping failed partway.
                unsafe {
                    if let Some(hal_dev) = self.device.as_hal::<wgpu::hal::api::Vulkan>() {
                        let raw_dev = hal_dev.raw_device();
                        let _ = raw_dev.device_wait_idle();
                        destroy_imported_image_on_device(raw_dev, &mut slate_imported);
                        for mut b in raw_bbs {
                            destroy_imported_image_on_device(raw_dev, &mut b);
                        }
                        destroy_imported_semaphore_on_device(raw_dev, &mut timeline_sem);
                    }
                }
                Err(e)
            }
        }
    }

    /// Drains the Vulkan device and destroys every imported Win32 image/semaphore cleanly (`0` leaks).
    pub fn teardown_swapchain_interop(&mut self) {
        let Some(mut interop) = self.swapchain_interop.take() else {
            return;
        };
        let _ = self.device.poll(wgpu::PollType::Wait {
            submission_index: None,
            timeout: None,
        });
        // Extract raw Vulkan handles, drop all wgpu wrappers first, then wait idle & free Vk objects.
        let mut slate_imported = interop.slate_imported;
        let mut timeline_sem = interop.timeline_sem;
        let mut bb_imgs: Vec<VkImportedImage> = interop.backbuffers.drain(..).map(|b| b.imported).collect();
        drop(interop.post_composite_bg);
        drop(interop.post_composite_pipeline);
        drop(interop._slate_view);
        drop(interop._slate_wgpu);
        drop(interop.ts_readback);

        unsafe {
            if let Some(hal_dev) = self.device.as_hal::<wgpu::hal::api::Vulkan>() {
                let raw_dev = hal_dev.raw_device();
                let _ = raw_dev.device_wait_idle();
                destroy_imported_image_on_device(raw_dev, &mut slate_imported);
                for img in &mut bb_imgs {
                    destroy_imported_image_on_device(raw_dev, img);
                }
                destroy_imported_semaphore_on_device(raw_dev, &mut timeline_sem);
            }
        }
    }
}

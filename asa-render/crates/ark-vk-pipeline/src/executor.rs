//! Vulkan 1.3 dynamic-rendering graphics & compute pass executor (`executor`).
//!
//! Executes translated SPIR-V pipelines from `PipelineCacheManager` with real uniform/storage
//! buffers, mipmapped 2D/Array/3D textures, per-slot samplers, bindless descriptor arrays,
//! push constants, `vkCmdWriteTimestamp` GPU timing, and RGBA8/RGBA32F readback.

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use ark_dxil_vk::translator::{
    DIRECT_CBV_BINDING_BASE, DIRECT_SAMPLER_BINDING_BASE, DIRECT_SRV_BINDING_BASE,
    DIRECT_UAV_BINDING_BASE,
};
use ash::vk;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::cache::{CacheError, CachedPipeline, PipelineCacheManager};
use crate::device::{
    cmd_transition_image, DeviceError, GpuBuffer, GpuImage, ImageCreateDesc, VkDeviceContext,
};
use crate::pso_map::{format_bytes_per_pixel, TranslatedComputePso, TranslatedGraphicsPso};
use crate::readback::{
    bgra8_to_rgba8, rgba32f_to_rgba8, write_rgba32f_buffer, write_rgba8_png, ReadbackError,
    Rgba32fSidecar,
};

#[derive(Debug, Error)]
pub enum ExecutorError {
    #[error("device error: {0}")]
    Device(#[from] DeviceError),
    #[error("pipeline cache error: {0}")]
    Cache(#[from] CacheError),
    #[error("readback error: {0}")]
    Readback(#[from] ReadbackError),
    #[error("Vulkan call `{op}` failed in executor: {err:?}")]
    Vulkan { op: &'static str, err: vk::Result },
    #[error("graphics pass `{pass}` has no color attachments configured for readback")]
    NoColorAttachment { pass: String },
    #[error("unsupported color readback format {0:?}")]
    UnsupportedReadbackFormat(vk::Format),
    #[error("unsupported render attachment format {0:?}")]
    UnsupportedAttachmentFormat(vk::Format),
    #[error("invalid descriptor binding: set {set} out of range (layout has {set_count} sets)")]
    DescriptorSetOutOfRange { set: u32, set_count: usize },
    #[error("texel buffer descriptors unsupported on device `{0}`: Lavapipe segfaults in vkUpdateDescriptorSets for texel buffer views (verified with a minimal C probe on Mesa 24.x and 26.3)")]
    UnsupportedTexelBufferDevice(String),
    #[error("invalid external attachment configuration: {0}")]
    InvalidExternalAttachment(String),
    #[error("async compute error: {0}")]
    AsyncCompute(#[from] crate::async_compute::AsyncComputeError),
}

/// One concrete GPU resource bound to a Vulkan `(set, binding, array_element)` slot.
#[derive(Debug, Clone)]
pub enum ResourceBinding {
    UniformBuffer {
        set: u32,
        binding: u32,
        array_element: u32,
        buffer: vk::Buffer,
        offset: vk::DeviceSize,
        range: vk::DeviceSize,
    },
    StorageBuffer {
        set: u32,
        binding: u32,
        array_element: u32,
        buffer: vk::Buffer,
        offset: vk::DeviceSize,
        range: vk::DeviceSize,
    },
    SampledImage {
        set: u32,
        binding: u32,
        array_element: u32,
        view: vk::ImageView,
        layout: vk::ImageLayout,
    },
    StorageImage {
        set: u32,
        binding: u32,
        array_element: u32,
        view: vk::ImageView,
        layout: vk::ImageLayout,
    },
    Sampler {
        set: u32,
        binding: u32,
        array_element: u32,
        sampler: vk::Sampler,
    },
    /// `VkBufferView` texel buffer descriptor. The view handle is borrowed: the caller owns
    /// it and MUST keep it alive until the pass completes (the bridge destroys the views it
    /// creates immediately after execution returns).
    TexelBuffer {
        set: u32,
        binding: u32,
        array_element: u32,
        view: vk::BufferView,
        storage: bool,
    },
}

impl ResourceBinding {
    pub fn cbv(set: u32, d3d_reg: u32, buf: &GpuBuffer) -> Self {
        Self::UniformBuffer {
            set,
            binding: DIRECT_CBV_BINDING_BASE + d3d_reg,
            array_element: 0,
            buffer: buf.buffer,
            offset: 0,
            range: buf.size,
        }
    }

    pub fn srv_buffer(set: u32, d3d_reg: u32, buf: &GpuBuffer) -> Self {
        Self::StorageBuffer {
            set,
            binding: DIRECT_SRV_BINDING_BASE + d3d_reg,
            array_element: 0,
            buffer: buf.buffer,
            offset: 0,
            range: buf.size,
        }
    }

    pub fn uav_buffer(set: u32, d3d_reg: u32, buf: &GpuBuffer) -> Self {
        Self::StorageBuffer {
            set,
            binding: DIRECT_UAV_BINDING_BASE + d3d_reg,
            array_element: 0,
            buffer: buf.buffer,
            offset: 0,
            range: buf.size,
        }
    }

    pub fn srv_image(set: u32, d3d_reg: u32, img: &GpuImage) -> Self {
        Self::SampledImage {
            set,
            binding: DIRECT_SRV_BINDING_BASE + d3d_reg,
            array_element: 0,
            view: img.view,
            layout: vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
        }
    }

    pub fn uav_image(set: u32, d3d_reg: u32, img: &GpuImage) -> Self {
        Self::StorageImage {
            set,
            binding: DIRECT_UAV_BINDING_BASE + d3d_reg,
            array_element: 0,
            view: img.view,
            layout: vk::ImageLayout::GENERAL,
        }
    }

    pub fn sampler(set: u32, d3d_reg: u32, sampler: vk::Sampler) -> Self {
        Self::Sampler {
            set,
            binding: DIRECT_SAMPLER_BINDING_BASE + d3d_reg,
            array_element: 0,
            sampler,
        }
    }

    pub fn bindless_sampled_image(set: u32, array_element: u32, img: &GpuImage) -> Self {
        Self::SampledImage {
            set,
            binding: 0,
            array_element,
            view: img.view,
            layout: vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
        }
    }

    pub fn bindless_storage_buffer(set: u32, array_element: u32, buf: &GpuBuffer) -> Self {
        Self::StorageBuffer {
            set,
            binding: 0,
            array_element,
            buffer: buf.buffer,
            offset: 0,
            range: buf.size,
        }
    }

    pub fn bindless_sampler(set: u32, array_element: u32, sampler: vk::Sampler) -> Self {
        Self::Sampler {
            set,
            binding: 0,
            array_element,
            sampler,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub enum DrawCommand {
    Draw {
        vertex_count: u32,
        instance_count: u32,
        first_vertex: u32,
        first_instance: u32,
    },
    DrawIndexed {
        index_count: u32,
        instance_count: u32,
        first_index: u32,
        vertex_offset: i32,
        first_instance: u32,
    },
}

pub struct IndexBufferBinding<'a> {
    pub buffer: &'a GpuBuffer,
    pub index_type: vk::IndexType,
    pub offset: vk::DeviceSize,
}

/// Caller-owned / imported Vulkan color or depth-stencil attachment for zero-copy dynamic rendering.
#[derive(Debug, Clone, Copy)]
pub struct ExternalAttachment {
    pub image: vk::Image,
    pub view: vk::ImageView,
    pub format: vk::Format,
    pub aspect: vk::ImageAspectFlags,
    pub initial_layout: vk::ImageLayout,
    pub final_layout: vk::ImageLayout,
    pub load_op: vk::AttachmentLoadOp,
}

/// Raw imported vertex buffer slot (`vk::Buffer` + byte offset).
#[derive(Debug, Clone, Copy)]
pub struct RawBufferBinding {
    pub buffer: vk::Buffer,
    pub offset: vk::DeviceSize,
}

/// Raw imported index buffer binding (`vk::Buffer` + byte offset + index type).
#[derive(Debug, Clone, Copy)]
pub struct RawIndexBufferBinding {
    pub buffer: vk::Buffer,
    pub offset: vk::DeviceSize,
    pub index_type: vk::IndexType,
}

/// Graphics pass descriptor targeting caller-owned / imported Vulkan attachments and buffers
/// (`0` internal RT/DSV/VB/IB allocations).
pub struct ExternalGraphicsPassDesc<'a> {
    pub name: &'a str,
    pub width: u32,
    pub height: u32,
    pub clear_color: [f32; 4],
    pub clear_depth: f32,
    pub clear_stencil: u32,
    pub color_attachments: &'a [ExternalAttachment],
    pub depth_attachment: Option<ExternalAttachment>,
    pub vertex_buffers: &'a [RawBufferBinding],
    pub index_buffer: Option<RawIndexBufferBinding>,
    pub draw: DrawCommand,
    pub bindings: &'a [ResourceBinding],
    pub push_constants: &'a [u8],
}

pub struct GraphicsPassDesc<'a> {
    pub name: &'a str,
    pub width: u32,
    pub height: u32,
    pub clear_color: [f32; 4],
    pub clear_depth: f32,
    pub clear_stencil: u32,
    pub vertex_buffers: &'a [&'a GpuBuffer],
    pub index_buffer: Option<IndexBufferBinding<'a>>,
    pub draw: DrawCommand,
    pub bindings: &'a [ResourceBinding],
    pub push_constants: &'a [u8],
}

#[derive(Debug, Clone)]
pub enum ReadbackPixels {
    Rgba8 {
        width: u32,
        height: u32,
        data: Vec<u8>,
    },
    Rgba32f {
        width: u32,
        height: u32,
        data: Vec<[f32; 4]>,
    },
}

impl ReadbackPixels {
    pub fn to_rgba8(&self) -> (u32, u32, Vec<u8>) {
        match self {
            Self::Rgba8 {
                width,
                height,
                data,
            } => (*width, *height, data.clone()),
            Self::Rgba32f {
                width,
                height,
                data,
            } => (*width, *height, rgba32f_to_rgba8(data)),
        }
    }

    pub fn write_png(&self, path: &Path) -> Result<(), ReadbackError> {
        let (w, h, rgba) = self.to_rgba8();
        write_rgba8_png(path, w, h, &rgba)
    }

    pub fn write_rgba32f(&self, path: &Path) -> Result<Option<Rgba32fSidecar>, ReadbackError> {
        match self {
            Self::Rgba32f {
                width,
                height,
                data,
            } => Ok(Some(write_rgba32f_buffer(path, *width, *height, data)?)),
            Self::Rgba8 { .. } => Ok(None),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PassTiming {
    pub pass_name: String,
    pub pso_hash: String,
    pub kind: String,
    pub gpu_time_ns: u64,
    pub gpu_time_ms: f64,
    pub pipeline_from_memory_cache: bool,
    pub pipeline_from_disk_cache: bool,
}

#[derive(Debug, Clone)]
pub struct GraphicsPassResult {
    pub timing: PassTiming,
    pub format: vk::Format,
    pub pixels: ReadbackPixels,
}

pub struct ComputePassDesc<'a> {
    pub name: &'a str,
    pub dispatch: [u32; 3],
    pub bindings: &'a [ResourceBinding],
    pub push_constants: &'a [u8],
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ComputePassResult {
    pub timing: PassTiming,
    pub dispatch: [u32; 3],
}

/// Vulkan 1.3 pass executor owning a `VkDeviceContext` and `PipelineCacheManager`.
pub struct PassExecutor {
    ctx: Arc<VkDeviceContext>,
    cache: PipelineCacheManager,
    /// Async compute scheduler (dedicated queue when available, graceful
    /// single-queue fallback otherwise). `None` only when timeline-semaphore
    /// creation failed; compute then stays on the graphics queue.
    async_compute: Option<crate::async_compute::AsyncComputeScheduler>,
}

impl PassExecutor {
    pub fn new(ctx: Arc<VkDeviceContext>, cache_dir: &Path) -> Result<Self, ExecutorError> {
        let cache = PipelineCacheManager::open(Arc::clone(&ctx), cache_dir)?;
        let async_compute = crate::async_compute::AsyncComputeScheduler::new(Arc::clone(&ctx)).ok();
        Ok(Self {
            ctx,
            cache,
            async_compute,
        })
    }

    /// Async compute scheduler, when constructed for this device.
    pub fn async_compute(&self) -> Option<&crate::async_compute::AsyncComputeScheduler> {
        self.async_compute.as_ref()
    }

    /// Async queue selection kind for telemetry/tests.
    pub fn async_compute_kind(&self) -> Option<crate::async_compute::AsyncQueueKind> {
        self.async_compute.as_ref().map(|s| s.kind())
    }

    pub fn device_ctx(&self) -> &Arc<VkDeviceContext> {
        &self.ctx
    }

    pub fn cache(&self) -> &PipelineCacheManager {
        &self.cache
    }

    pub fn cache_mut(&mut self) -> &mut PipelineCacheManager {
        &mut self.cache
    }

    /// Execute a Vulkan 1.3 dynamic-rendering graphics pass (`vkCmdBeginRendering` ->
    /// `vkCmdDraw` / `vkCmdDrawIndexed` -> `vkCmdEndRendering`), record GPU timestamps,
    /// and read back color attachment 0.
    pub fn execute_graphics_pass(
        &mut self,
        pso: &TranslatedGraphicsPso,
        vs: &ark_dxil_vk::translator::TranslatedShader,
        ps: Option<&ark_dxil_vk::translator::TranslatedShader>,
        desc: &GraphicsPassDesc<'_>,
    ) -> Result<GraphicsPassResult, ExecutorError> {
        let (timing, format, pixels) =
            self.execute_graphics_pass_inner(pso, vs, ps, desc, true)?;
        Ok(GraphicsPassResult {
            timing,
            format,
            pixels: pixels.expect("readback pixels computed when readback=true"),
        })
    }

    /// Execute a Vulkan 1.3 dynamic-rendering graphics pass and return GPU timing without
    /// staging readback. Supports all device-renderable color formats (including HDR
    /// `B10G11R11_UFLOAT_PACK32`, `R16G16B16A16_SFLOAT`, `A2B10G10R10_UNORM_PACK32`),
    /// MSAA attachment sample counts, and depth-only passes.
    pub fn execute_graphics_pass_timed(
        &mut self,
        pso: &TranslatedGraphicsPso,
        vs: &ark_dxil_vk::translator::TranslatedShader,
        ps: Option<&ark_dxil_vk::translator::TranslatedShader>,
        desc: &GraphicsPassDesc<'_>,
    ) -> Result<PassTiming, ExecutorError> {
        let (timing, _, _) = self.execute_graphics_pass_inner(pso, vs, ps, desc, false)?;
        Ok(timing)
    }

    fn execute_graphics_pass_inner(
        &mut self,
        pso: &TranslatedGraphicsPso,
        vs: &ark_dxil_vk::translator::TranslatedShader,
        ps: Option<&ark_dxil_vk::translator::TranslatedShader>,
        desc: &GraphicsPassDesc<'_>,
        readback: bool,
    ) -> Result<(PassTiming, vk::Format, Option<ReadbackPixels>), ExecutorError> {
        if readback && pso.color_attachment_formats.is_empty() {
            return Err(ExecutorError::NoColorAttachment {
                pass: desc.name.to_owned(),
            });
        }
        if pso.color_attachment_formats.is_empty()
            && pso.depth_attachment_format == vk::Format::UNDEFINED
        {
            return Err(ExecutorError::NoColorAttachment {
                pass: desc.name.to_owned(),
            });
        }
        let primary_fmt = pso
            .color_attachment_formats
            .first()
            .copied()
            .unwrap_or(pso.depth_attachment_format);
        let readback_bpp = if readback {
            Some(
                format_bytes_per_pixel(primary_fmt)
                    .ok_or(ExecutorError::UnsupportedReadbackFormat(primary_fmt))?,
            )
        } else {
            None
        };

        for &fmt in &pso.color_attachment_formats {
            let props = unsafe {
                self.ctx
                    .instance
                    .get_physical_device_format_properties(self.ctx.physical_device, fmt)
            };
            if !props
                .optimal_tiling_features
                .contains(vk::FormatFeatureFlags::COLOR_ATTACHMENT)
            {
                return Err(ExecutorError::UnsupportedAttachmentFormat(fmt));
            }
        }
        if pso.depth_attachment_format != vk::Format::UNDEFINED {
            let props = unsafe {
                self.ctx.instance.get_physical_device_format_properties(
                    self.ctx.physical_device,
                    pso.depth_attachment_format,
                )
            };
            if !props
                .optimal_tiling_features
                .contains(vk::FormatFeatureFlags::DEPTH_STENCIL_ATTACHMENT)
            {
                return Err(ExecutorError::UnsupportedAttachmentFormat(
                    pso.depth_attachment_format,
                ));
            }
        }

        let compiled = self
            .cache
            .get_or_create_graphics_pipeline(pso, vs, ps)?;

        let samples = if readback {
            vk::SampleCountFlags::TYPE_1
        } else {
            pso.sample_count
        };

        // Allocate color attachments matching the PSO's dynamic rendering RT formats.
        let mut color_imgs = Vec::with_capacity(pso.color_attachment_formats.len());
        let color_usage = if readback {
            vk::ImageUsageFlags::COLOR_ATTACHMENT | vk::ImageUsageFlags::TRANSFER_SRC
        } else {
            vk::ImageUsageFlags::COLOR_ATTACHMENT
        };
        for &fmt in &pso.color_attachment_formats {
            match self.ctx.create_image(&ImageCreateDesc {
                image_type: vk::ImageType::TYPE_2D,
                view_type: vk::ImageViewType::TYPE_2D,
                format: fmt,
                extent: vk::Extent3D {
                    width: desc.width,
                    height: desc.height,
                    depth: 1,
                },
                mip_levels: 1,
                array_layers: 1,
                samples,
                usage: color_usage,
            }) {
                Ok(img) => color_imgs.push(img),
                Err(err) => {
                    for prev in color_imgs {
                        self.ctx.destroy_image(prev);
                    }
                    return Err(err.into());
                }
            }
        }

        let depth_img = if pso.depth_attachment_format != vk::Format::UNDEFINED {
            match self.ctx.create_image(&ImageCreateDesc {
                image_type: vk::ImageType::TYPE_2D,
                view_type: vk::ImageViewType::TYPE_2D,
                format: pso.depth_attachment_format,
                extent: vk::Extent3D {
                    width: desc.width,
                    height: desc.height,
                    depth: 1,
                },
                mip_levels: 1,
                array_layers: 1,
                samples,
                usage: vk::ImageUsageFlags::DEPTH_STENCIL_ATTACHMENT,
            }) {
                Ok(img) => Some(img),
                Err(err) => {
                    for prev in color_imgs {
                        self.ctx.destroy_image(prev);
                    }
                    return Err(err.into());
                }
            }
        } else {
            None
        };

        let readback_bytes = readback_bpp
            .map(|bpp| (desc.width as usize) * (desc.height as usize) * bpp)
            .unwrap_or(0);
        let readback_buf = if readback {
            match self.ctx.create_host_buffer(
                readback_bytes as vk::DeviceSize,
                vk::BufferUsageFlags::TRANSFER_DST,
            ) {
                Ok(buf) => Some(buf),
                Err(err) => {
                    for img in color_imgs {
                        self.ctx.destroy_image(img);
                    }
                    if let Some(dimg) = depth_img {
                        self.ctx.destroy_image(dimg);
                    }
                    return Err(err.into());
                }
            }
        } else {
            None
        };

        let (desc_pool, desc_sets) = match self.allocate_and_write_descriptors(&compiled, desc.bindings)
        {
            Ok(pair) => pair,
            Err(err) => {
                if let Some(buf) = readback_buf {
                    self.ctx.destroy_buffer(buf);
                }
                for img in color_imgs {
                    self.ctx.destroy_image(img);
                }
                if let Some(dimg) = depth_img {
                    self.ctx.destroy_image(dimg);
                }
                return Err(err);
            }
        };
        let ts_pool = match self.ctx.create_timestamp_pool(2) {
            Ok(pool) => pool,
            Err(err) => {
                unsafe {
                    if let Some(pool) = desc_pool {
                        self.ctx.device.destroy_descriptor_pool(pool, None);
                    }
                }
                if let Some(buf) = readback_buf {
                    self.ctx.destroy_buffer(buf);
                }
                for img in color_imgs {
                    self.ctx.destroy_image(img);
                }
                if let Some(dimg) = depth_img {
                    self.ctx.destroy_image(dimg);
                }
                return Err(err.into());
            }
        };

        let exec_res = self.ctx.submit_one_shot(|cmd| {
            unsafe {
                self.ctx.device.cmd_reset_query_pool(cmd, ts_pool, 0, 2);
            }

            // Transition all color attachments UNDEFINED -> COLOR_ATTACHMENT_OPTIMAL.
            for img in &color_imgs {
                cmd_transition_image(
                    &self.ctx.device,
                    cmd,
                    img.image,
                    vk::ImageSubresourceRange {
                        aspect_mask: vk::ImageAspectFlags::COLOR,
                        base_mip_level: 0,
                        level_count: 1,
                        base_array_layer: 0,
                        layer_count: 1,
                    },
                    vk::ImageLayout::UNDEFINED,
                    vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
                    vk::AccessFlags::empty(),
                    vk::AccessFlags::COLOR_ATTACHMENT_WRITE,
                    vk::PipelineStageFlags::TOP_OF_PIPE,
                    vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
                );
            }
            if let Some(dimg) = &depth_img {
                cmd_transition_image(
                    &self.ctx.device,
                    cmd,
                    dimg.image,
                    vk::ImageSubresourceRange {
                        aspect_mask: dimg.aspect,
                        base_mip_level: 0,
                        level_count: 1,
                        base_array_layer: 0,
                        layer_count: 1,
                    },
                    vk::ImageLayout::UNDEFINED,
                    vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL,
                    vk::AccessFlags::empty(),
                    vk::AccessFlags::DEPTH_STENCIL_ATTACHMENT_WRITE,
                    vk::PipelineStageFlags::TOP_OF_PIPE,
                    vk::PipelineStageFlags::EARLY_FRAGMENT_TESTS,
                );
            }

            let color_attachments: Vec<vk::RenderingAttachmentInfo<'_>> = color_imgs
                .iter()
                .map(|img| {
                    vk::RenderingAttachmentInfo::default()
                        .image_view(img.view)
                        .image_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
                        .load_op(vk::AttachmentLoadOp::CLEAR)
                        .store_op(vk::AttachmentStoreOp::STORE)
                        .clear_value(vk::ClearValue {
                            color: vk::ClearColorValue {
                                float32: desc.clear_color,
                            },
                        })
                })
                .collect();

            let depth_attachment = depth_img.as_ref().map(|dimg| {
                vk::RenderingAttachmentInfo::default()
                    .image_view(dimg.view)
                    .image_layout(vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL)
                    .load_op(vk::AttachmentLoadOp::CLEAR)
                    .store_op(vk::AttachmentStoreOp::STORE)
                    .clear_value(vk::ClearValue {
                        depth_stencil: vk::ClearDepthStencilValue {
                            depth: desc.clear_depth,
                            stencil: desc.clear_stencil,
                        },
                    })
            });

            let render_area = vk::Rect2D {
                offset: vk::Offset2D { x: 0, y: 0 },
                extent: vk::Extent2D {
                    width: desc.width,
                    height: desc.height,
                },
            };
            let mut rendering = vk::RenderingInfo::default()
                .render_area(render_area)
                .layer_count(1)
                .color_attachments(&color_attachments);
            if let Some(da) = &depth_attachment {
                rendering = rendering.depth_attachment(da);
                if pso.stencil_attachment_format != vk::Format::UNDEFINED {
                    rendering = rendering.stencil_attachment(da);
                }
            }

            let viewport = vk::Viewport {
                x: 0.0,
                y: 0.0,
                width: desc.width as f32,
                height: desc.height as f32,
                min_depth: 0.0,
                max_depth: 1.0,
            };

            unsafe {
                if self.ctx.identity.timestamps_supported {
                    self.ctx.device.cmd_write_timestamp(
                        cmd,
                        vk::PipelineStageFlags::TOP_OF_PIPE,
                        ts_pool,
                        0,
                    );
                }

                self.ctx.device.cmd_begin_rendering(cmd, &rendering);
                self.ctx
                    .device
                    .cmd_set_viewport(cmd, 0, std::slice::from_ref(&viewport));
                self.ctx
                    .device
                    .cmd_set_scissor(cmd, 0, std::slice::from_ref(&render_area));
                self.ctx.device.cmd_bind_pipeline(
                    cmd,
                    vk::PipelineBindPoint::GRAPHICS,
                    compiled.pipeline,
                );
                if !desc_sets.is_empty() {
                    self.ctx.device.cmd_bind_descriptor_sets(
                        cmd,
                        vk::PipelineBindPoint::GRAPHICS,
                        compiled.pipeline_layout,
                        0,
                        &desc_sets,
                        &[],
                    );
                }
                if !desc.push_constants.is_empty() && !compiled.layout_spec.push_constant_ranges.is_empty() {
                    let range = compiled.layout_spec.push_constant_ranges[0];
                    self.ctx.device.cmd_push_constants(
                        cmd,
                        compiled.pipeline_layout,
                        range.stage_flags,
                        0,
                        desc.push_constants,
                    );
                }
                if !desc.vertex_buffers.is_empty() {
                    let vbs: Vec<vk::Buffer> = desc.vertex_buffers.iter().map(|b| b.buffer).collect();
                    let offs = vec![0u64; vbs.len()];
                    self.ctx.device.cmd_bind_vertex_buffers(cmd, 0, &vbs, &offs);
                }
                if let Some(ib) = &desc.index_buffer {
                    self.ctx.device.cmd_bind_index_buffer(
                        cmd,
                        ib.buffer.buffer,
                        ib.offset,
                        ib.index_type,
                    );
                }
                match desc.draw {
                    DrawCommand::Draw {
                        vertex_count,
                        instance_count,
                        first_vertex,
                        first_instance,
                    } => {
                        self.ctx.device.cmd_draw(
                            cmd,
                            vertex_count,
                            instance_count,
                            first_vertex,
                            first_instance,
                        );
                    }
                    DrawCommand::DrawIndexed {
                        index_count,
                        instance_count,
                        first_index,
                        vertex_offset,
                        first_instance,
                    } => {
                        self.ctx.device.cmd_draw_indexed(
                            cmd,
                            index_count,
                            instance_count,
                            first_index,
                            vertex_offset,
                            first_instance,
                        );
                    }
                }
                self.ctx.device.cmd_end_rendering(cmd);

                if self.ctx.identity.timestamps_supported {
                    self.ctx.device.cmd_write_timestamp(
                        cmd,
                        vk::PipelineStageFlags::BOTTOM_OF_PIPE,
                        ts_pool,
                        1,
                    );
                }
            }

            if let Some(rb_buf) = &readback_buf {
                // Transition color attachment 0 -> TRANSFER_SRC_OPTIMAL and copy to readback buffer.
                cmd_transition_image(
                    &self.ctx.device,
                    cmd,
                    color_imgs[0].image,
                    vk::ImageSubresourceRange {
                        aspect_mask: vk::ImageAspectFlags::COLOR,
                        base_mip_level: 0,
                        level_count: 1,
                        base_array_layer: 0,
                        layer_count: 1,
                    },
                    vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
                    vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                    vk::AccessFlags::COLOR_ATTACHMENT_WRITE,
                    vk::AccessFlags::TRANSFER_READ,
                    vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
                    vk::PipelineStageFlags::TRANSFER,
                );

                let copy_region = vk::BufferImageCopy {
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
                        width: desc.width,
                        height: desc.height,
                        depth: 1,
                    },
                };
                unsafe {
                    self.ctx.device.cmd_copy_image_to_buffer(
                        cmd,
                        color_imgs[0].image,
                        vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                        rb_buf.buffer,
                        &[copy_region],
                    );
                }
            }
            Ok(())
        });

        let gpu_time_ns = if exec_res.is_ok() {
            self.ctx.read_timestamp_elapsed_ns(ts_pool).unwrap_or(0)
        } else {
            0
        };

        let raw_readback = match (&exec_res, &readback_buf) {
            (Ok(()), Some(rb_buf)) => Some(self.ctx.read_buffer_bytes(rb_buf, readback_bytes)),
            _ => None,
        };

        // Always clean up per-pass transient Vulkan objects before returning.
        unsafe {
            self.ctx.device.destroy_query_pool(ts_pool, None);
            if let Some(pool) = desc_pool {
                self.ctx.device.destroy_descriptor_pool(pool, None);
            }
        }
        if let Some(buf) = readback_buf {
            self.ctx.destroy_buffer(buf);
        }
        for img in color_imgs {
            self.ctx.destroy_image(img);
        }
        if let Some(dimg) = depth_img {
            self.ctx.destroy_image(dimg);
        }

        exec_res?;
        let pixels = if readback {
            let raw_bytes = raw_readback.expect("readback computed")?;
            let decoded = match primary_fmt {
                vk::Format::R8G8B8A8_UNORM | vk::Format::R8G8B8A8_SRGB => ReadbackPixels::Rgba8 {
                    width: desc.width,
                    height: desc.height,
                    data: raw_bytes,
                },
                vk::Format::B8G8R8A8_UNORM | vk::Format::B8G8R8A8_SRGB => {
                    let mut converted = raw_bytes;
                    bgra8_to_rgba8(&mut converted);
                    ReadbackPixels::Rgba8 {
                        width: desc.width,
                        height: desc.height,
                        data: converted,
                    }
                }
                vk::Format::R32G32B32A32_SFLOAT => {
                    let count = (desc.width as usize) * (desc.height as usize);
                    let mut floats = vec![[0.0f32; 4]; count];
                    bytemuck::cast_slice_mut::<[f32; 4], u8>(&mut floats).copy_from_slice(&raw_bytes);
                    ReadbackPixels::Rgba32f {
                        width: desc.width,
                        height: desc.height,
                        data: floats,
                    }
                }
                other => return Err(ExecutorError::UnsupportedReadbackFormat(other)),
            };
            Some(decoded)
        } else {
            None
        };

        let timing = PassTiming {
            pass_name: desc.name.to_owned(),
            pso_hash: pso.pso_hash.clone(),
            kind: "graphics".to_owned(),
            gpu_time_ns,
            gpu_time_ms: (gpu_time_ns as f64) / 1_000_000.0,
            pipeline_from_memory_cache: compiled.from_memory_cache,
            pipeline_from_disk_cache: compiled.from_disk_cache,
        };
        Ok((timing, primary_fmt, pixels))
    }

    /// Execute a Vulkan 1.3 dynamic-rendering graphics pass directly against caller-owned /
    /// imported color/depth attachments and vertex/index buffers (`0` internal RT/DSV allocations).
    pub fn execute_graphics_pass_external(
        &mut self,
        pso: &TranslatedGraphicsPso,
        vs: &ark_dxil_vk::translator::TranslatedShader,
        ps: Option<&ark_dxil_vk::translator::TranslatedShader>,
        desc: &ExternalGraphicsPassDesc<'_>,
    ) -> Result<PassTiming, ExecutorError> {
        if desc.color_attachments.len() != pso.color_attachment_formats.len() {
            return Err(ExecutorError::InvalidExternalAttachment(format!(
                "pass `{}` expected {} color attachment(s), got {}",
                desc.name,
                pso.color_attachment_formats.len(),
                desc.color_attachments.len()
            )));
        }
        for (idx, (att, &expected_fmt)) in desc
            .color_attachments
            .iter()
            .zip(pso.color_attachment_formats.iter())
            .enumerate()
        {
            if att.view == vk::ImageView::null() {
                return Err(ExecutorError::InvalidExternalAttachment(format!(
                    "pass `{}` RT[{idx}] has null VkImageView",
                    desc.name
                )));
            }
            if att.format != vk::Format::UNDEFINED && att.format != expected_fmt {
                return Err(ExecutorError::InvalidExternalAttachment(format!(
                    "pass `{}` RT[{idx}] format {:?} != PSO format {:?}",
                    desc.name, att.format, expected_fmt
                )));
            }
        }
        if pso.depth_attachment_format != vk::Format::UNDEFINED {
            let Some(datt) = desc.depth_attachment else {
                return Err(ExecutorError::InvalidExternalAttachment(format!(
                    "pass `{}` requires depth attachment {:?}",
                    desc.name, pso.depth_attachment_format
                )));
            };
            if datt.view == vk::ImageView::null() {
                return Err(ExecutorError::InvalidExternalAttachment(format!(
                    "pass `{}` depth attachment has null VkImageView",
                    desc.name
                )));
            }
            if datt.format != vk::Format::UNDEFINED && datt.format != pso.depth_attachment_format {
                return Err(ExecutorError::InvalidExternalAttachment(format!(
                    "pass `{}` DSV format {:?} != PSO format {:?}",
                    desc.name, datt.format, pso.depth_attachment_format
                )));
            }
        }

        let compiled = self.cache.get_or_create_graphics_pipeline(pso, vs, ps)?;
        let (desc_pool, desc_sets) = self.allocate_and_write_descriptors(&compiled, desc.bindings)?;
        let ts_pool = match self.ctx.create_timestamp_pool(2) {
            Ok(pool) => pool,
            Err(err) => {
                unsafe {
                    if let Some(pool) = desc_pool {
                        self.ctx.device.destroy_descriptor_pool(pool, None);
                    }
                }
                return Err(err.into());
            }
        };

        let exec_res = self.ctx.submit_one_shot(|cmd| {
            unsafe {
                self.ctx.device.cmd_reset_query_pool(cmd, ts_pool, 0, 2);
            }

            for att in desc.color_attachments {
                if att.image != vk::Image::null()
                    && att.initial_layout != vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL
                {
                    cmd_transition_image(
                        &self.ctx.device,
                        cmd,
                        att.image,
                        vk::ImageSubresourceRange {
                            aspect_mask: vk::ImageAspectFlags::COLOR,
                            base_mip_level: 0,
                            level_count: 1,
                            base_array_layer: 0,
                            layer_count: 1,
                        },
                        att.initial_layout,
                        vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
                        vk::AccessFlags::MEMORY_WRITE | vk::AccessFlags::MEMORY_READ,
                        vk::AccessFlags::COLOR_ATTACHMENT_WRITE
                            | vk::AccessFlags::COLOR_ATTACHMENT_READ,
                        vk::PipelineStageFlags::ALL_COMMANDS,
                        vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
                    );
                }
            }
            if let Some(datt) = &desc.depth_attachment {
                if datt.image != vk::Image::null()
                    && datt.initial_layout != vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL
                {
                    cmd_transition_image(
                        &self.ctx.device,
                        cmd,
                        datt.image,
                        vk::ImageSubresourceRange {
                            aspect_mask: datt.aspect,
                            base_mip_level: 0,
                            level_count: 1,
                            base_array_layer: 0,
                            layer_count: 1,
                        },
                        datt.initial_layout,
                        vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL,
                        vk::AccessFlags::MEMORY_WRITE | vk::AccessFlags::MEMORY_READ,
                        vk::AccessFlags::DEPTH_STENCIL_ATTACHMENT_WRITE
                            | vk::AccessFlags::DEPTH_STENCIL_ATTACHMENT_READ,
                        vk::PipelineStageFlags::ALL_COMMANDS,
                        vk::PipelineStageFlags::EARLY_FRAGMENT_TESTS,
                    );
                }
            }

            let color_attachments: Vec<vk::RenderingAttachmentInfo<'_>> = desc
                .color_attachments
                .iter()
                .map(|att| {
                    vk::RenderingAttachmentInfo::default()
                        .image_view(att.view)
                        .image_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
                        .load_op(att.load_op)
                        .store_op(vk::AttachmentStoreOp::STORE)
                        .clear_value(vk::ClearValue {
                            color: vk::ClearColorValue {
                                float32: desc.clear_color,
                            },
                        })
                })
                .collect();

            let depth_attachment = desc.depth_attachment.as_ref().map(|datt| {
                vk::RenderingAttachmentInfo::default()
                    .image_view(datt.view)
                    .image_layout(vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL)
                    .load_op(datt.load_op)
                    .store_op(vk::AttachmentStoreOp::STORE)
                    .clear_value(vk::ClearValue {
                        depth_stencil: vk::ClearDepthStencilValue {
                            depth: desc.clear_depth,
                            stencil: desc.clear_stencil,
                        },
                    })
            });

            let render_area = vk::Rect2D {
                offset: vk::Offset2D { x: 0, y: 0 },
                extent: vk::Extent2D {
                    width: desc.width,
                    height: desc.height,
                },
            };
            let mut rendering = vk::RenderingInfo::default()
                .render_area(render_area)
                .layer_count(1)
                .color_attachments(&color_attachments);
            if let Some(da) = &depth_attachment {
                rendering = rendering.depth_attachment(da);
                if pso.stencil_attachment_format != vk::Format::UNDEFINED {
                    rendering = rendering.stencil_attachment(da);
                }
            }

            let viewport = vk::Viewport {
                x: 0.0,
                y: 0.0,
                width: desc.width as f32,
                height: desc.height as f32,
                min_depth: 0.0,
                max_depth: 1.0,
            };

            unsafe {
                if self.ctx.identity.timestamps_supported {
                    self.ctx.device.cmd_write_timestamp(
                        cmd,
                        vk::PipelineStageFlags::TOP_OF_PIPE,
                        ts_pool,
                        0,
                    );
                }
                self.ctx.device.cmd_begin_rendering(cmd, &rendering);
                self.ctx
                    .device
                    .cmd_set_viewport(cmd, 0, std::slice::from_ref(&viewport));
                self.ctx
                    .device
                    .cmd_set_scissor(cmd, 0, std::slice::from_ref(&render_area));
                self.ctx.device.cmd_bind_pipeline(
                    cmd,
                    vk::PipelineBindPoint::GRAPHICS,
                    compiled.pipeline,
                );
                if !desc_sets.is_empty() {
                    self.ctx.device.cmd_bind_descriptor_sets(
                        cmd,
                        vk::PipelineBindPoint::GRAPHICS,
                        compiled.pipeline_layout,
                        0,
                        &desc_sets,
                        &[],
                    );
                }
                if !desc.push_constants.is_empty()
                    && !compiled.layout_spec.push_constant_ranges.is_empty()
                {
                    let range = compiled.layout_spec.push_constant_ranges[0];
                    self.ctx.device.cmd_push_constants(
                        cmd,
                        compiled.pipeline_layout,
                        range.stage_flags,
                        0,
                        desc.push_constants,
                    );
                }
                if !desc.vertex_buffers.is_empty() {
                    let vbs: Vec<vk::Buffer> =
                        desc.vertex_buffers.iter().map(|b| b.buffer).collect();
                    let offs: Vec<vk::DeviceSize> =
                        desc.vertex_buffers.iter().map(|b| b.offset).collect();
                    self.ctx.device.cmd_bind_vertex_buffers(cmd, 0, &vbs, &offs);
                }
                if let Some(ib) = &desc.index_buffer {
                    self.ctx.device.cmd_bind_index_buffer(
                        cmd,
                        ib.buffer,
                        ib.offset,
                        ib.index_type,
                    );
                }
                match desc.draw {
                    DrawCommand::Draw {
                        vertex_count,
                        instance_count,
                        first_vertex,
                        first_instance,
                    } => {
                        self.ctx.device.cmd_draw(
                            cmd,
                            vertex_count,
                            instance_count,
                            first_vertex,
                            first_instance,
                        );
                    }
                    DrawCommand::DrawIndexed {
                        index_count,
                        instance_count,
                        first_index,
                        vertex_offset,
                        first_instance,
                    } => {
                        self.ctx.device.cmd_draw_indexed(
                            cmd,
                            index_count,
                            instance_count,
                            first_index,
                            vertex_offset,
                            first_instance,
                        );
                    }
                }
                self.ctx.device.cmd_end_rendering(cmd);
            }

            for att in desc.color_attachments {
                if att.image != vk::Image::null()
                    && att.final_layout != vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL
                {
                    cmd_transition_image(
                        &self.ctx.device,
                        cmd,
                        att.image,
                        vk::ImageSubresourceRange {
                            aspect_mask: vk::ImageAspectFlags::COLOR,
                            base_mip_level: 0,
                            level_count: 1,
                            base_array_layer: 0,
                            layer_count: 1,
                        },
                        vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
                        att.final_layout,
                        vk::AccessFlags::COLOR_ATTACHMENT_WRITE,
                        vk::AccessFlags::MEMORY_READ
                            | vk::AccessFlags::MEMORY_WRITE
                            | vk::AccessFlags::TRANSFER_READ,
                        vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
                        vk::PipelineStageFlags::ALL_COMMANDS,
                    );
                }
            }
            if let Some(datt) = &desc.depth_attachment {
                if datt.image != vk::Image::null()
                    && datt.final_layout != vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL
                {
                    cmd_transition_image(
                        &self.ctx.device,
                        cmd,
                        datt.image,
                        vk::ImageSubresourceRange {
                            aspect_mask: datt.aspect,
                            base_mip_level: 0,
                            level_count: 1,
                            base_array_layer: 0,
                            layer_count: 1,
                        },
                        vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL,
                        datt.final_layout,
                        vk::AccessFlags::DEPTH_STENCIL_ATTACHMENT_WRITE,
                        vk::AccessFlags::MEMORY_READ | vk::AccessFlags::MEMORY_WRITE,
                        vk::PipelineStageFlags::LATE_FRAGMENT_TESTS,
                        vk::PipelineStageFlags::ALL_COMMANDS,
                    );
                }
            }

            unsafe {
                if self.ctx.identity.timestamps_supported {
                    self.ctx.device.cmd_write_timestamp(
                        cmd,
                        vk::PipelineStageFlags::BOTTOM_OF_PIPE,
                        ts_pool,
                        1,
                    );
                }
            }
            Ok(())
        });

        let gpu_time_ns = if exec_res.is_ok() {
            self.ctx.read_timestamp_elapsed_ns(ts_pool).unwrap_or(0)
        } else {
            0
        };

        unsafe {
            self.ctx.device.destroy_query_pool(ts_pool, None);
            if let Some(pool) = desc_pool {
                self.ctx.device.destroy_descriptor_pool(pool, None);
            }
        }
        exec_res?;

        Ok(PassTiming {
            pass_name: desc.name.to_owned(),
            pso_hash: pso.pso_hash.clone(),
            kind: "graphics".to_owned(),
            gpu_time_ns,
            gpu_time_ms: (gpu_time_ns as f64) / 1_000_000.0,
            pipeline_from_memory_cache: compiled.from_memory_cache,
            pipeline_from_disk_cache: compiled.from_disk_cache,
        })
    }

    /// Execute a Vulkan 1.3 compute pass (`vkCmdDispatch`) with per-pass GPU timestamps.
    pub fn execute_compute_pass(
        &mut self,
        pso: &TranslatedComputePso,
        cs: &ark_dxil_vk::translator::TranslatedShader,
        desc: &ComputePassDesc<'_>,
    ) -> Result<ComputePassResult, ExecutorError> {
        self.execute_compute_pass_inner(pso, cs, desc, false)
    }

    /// Execute a compute pass on the async compute queue (dedicated family
    /// when available, graceful single-queue fallback otherwise), signaling
    /// the shared timeline semaphore so later graphics work can overlap.
    pub fn execute_compute_pass_async(
        &mut self,
        pso: &TranslatedComputePso,
        cs: &ark_dxil_vk::translator::TranslatedShader,
        desc: &ComputePassDesc<'_>,
    ) -> Result<ComputePassResult, ExecutorError> {
        self.execute_compute_pass_inner(pso, cs, desc, true)
    }

    fn execute_compute_pass_inner(
        &mut self,
        pso: &TranslatedComputePso,
        cs: &ark_dxil_vk::translator::TranslatedShader,
        desc: &ComputePassDesc<'_>,
        use_async: bool,
    ) -> Result<ComputePassResult, ExecutorError> {
        let compiled = self.cache.get_or_create_compute_pipeline(pso, cs)?;
        let (desc_pool, desc_sets) = self.allocate_and_write_descriptors(&compiled, desc.bindings)?;
        let ts_pool = self.ctx.create_timestamp_pool(2)?;

        let record = |cmd: vk::CommandBuffer| -> Result<(), DeviceError> {
            unsafe {
                self.ctx.device.cmd_reset_query_pool(cmd, ts_pool, 0, 2);
                if self.ctx.identity.timestamps_supported {
                    self.ctx.device.cmd_write_timestamp(
                        cmd,
                        vk::PipelineStageFlags::TOP_OF_PIPE,
                        ts_pool,
                        0,
                    );
                }

                self.ctx.device.cmd_bind_pipeline(
                    cmd,
                    vk::PipelineBindPoint::COMPUTE,
                    compiled.pipeline,
                );
                if !desc_sets.is_empty() {
                    self.ctx.device.cmd_bind_descriptor_sets(
                        cmd,
                        vk::PipelineBindPoint::COMPUTE,
                        compiled.pipeline_layout,
                        0,
                        &desc_sets,
                        &[],
                    );
                }
                if !desc.push_constants.is_empty()
                    && !compiled.layout_spec.push_constant_ranges.is_empty()
                {
                    let range = compiled.layout_spec.push_constant_ranges[0];
                    self.ctx.device.cmd_push_constants(
                        cmd,
                        compiled.pipeline_layout,
                        range.stage_flags,
                        0,
                        desc.push_constants,
                    );
                }
                self.ctx.device.cmd_dispatch(
                    cmd,
                    desc.dispatch[0].max(1),
                    desc.dispatch[1].max(1),
                    desc.dispatch[2].max(1),
                );

                // Ensure compute writes are visible to host readback.
                let mem_barrier = vk::MemoryBarrier::default()
                    .src_access_mask(vk::AccessFlags::SHADER_WRITE)
                    .dst_access_mask(vk::AccessFlags::HOST_READ | vk::AccessFlags::SHADER_READ);
                self.ctx.device.cmd_pipeline_barrier(
                    cmd,
                    vk::PipelineStageFlags::COMPUTE_SHADER,
                    vk::PipelineStageFlags::HOST | vk::PipelineStageFlags::COMPUTE_SHADER,
                    vk::DependencyFlags::empty(),
                    &[mem_barrier],
                    &[],
                    &[],
                );

                if self.ctx.identity.timestamps_supported {
                    self.ctx.device.cmd_write_timestamp(
                        cmd,
                        vk::PipelineStageFlags::BOTTOM_OF_PIPE,
                        ts_pool,
                        1,
                    );
                }
            }
            Ok(())
        };

        let exec_res: Result<(), ExecutorError> = if use_async {
            match self.async_compute.as_ref() {
                Some(sched) => sched
                    .submit_one_shot_and_wait(|cmd| {
                        let _ = record(cmd);
                    })
                    .map(|_| ())
                    .map_err(ExecutorError::from),
                None => self.ctx.submit_one_shot(record).map_err(ExecutorError::from),
            }
        } else {
            self.ctx.submit_one_shot(record).map_err(ExecutorError::from)
        };

        let gpu_time_ns = if exec_res.is_ok() {
            self.ctx.read_timestamp_elapsed_ns(ts_pool).unwrap_or(0)
        } else {
            0
        };

        unsafe {
            self.ctx.device.destroy_query_pool(ts_pool, None);
            if let Some(pool) = desc_pool {
                self.ctx.device.destroy_descriptor_pool(pool, None);
            }
        }
        exec_res?;

        Ok(ComputePassResult {
            timing: PassTiming {
                pass_name: desc.name.to_owned(),
                pso_hash: pso.pso_hash.clone(),
                kind: "compute".to_owned(),
                gpu_time_ns,
                gpu_time_ms: (gpu_time_ns as f64) / 1_000_000.0,
                pipeline_from_memory_cache: compiled.from_memory_cache,
                pipeline_from_disk_cache: compiled.from_disk_cache,
            },
            dispatch: desc.dispatch,
        })
    }

    fn allocate_and_write_descriptors(
        &self,
        compiled: &CachedPipeline,
        bindings: &[ResourceBinding],
    ) -> Result<(Option<vk::DescriptorPool>, Vec<vk::DescriptorSet>), ExecutorError> {
        let set_count = compiled.descriptor_set_layouts.len();
        if set_count == 0 {
            return Ok((None, Vec::new()));
        }
        // Lavapipe (llvmpipe) segfaults inside vkUpdateDescriptorSets for ANY
        // texel-buffer descriptor write (proven with a minimal C probe against
        // stock Mesa and Mesa 26.3; buffer/image writes on the same device are
        // fine). Fail closed BEFORE the crashing call instead of taking the
        // whole process down; real GPUs execute texel descriptors normally.
        if bindings.iter().any(|b| matches!(b, ResourceBinding::TexelBuffer { .. }))
            && self.ctx.identity.device_name.to_ascii_lowercase().contains("llvmpipe")
        {
            return Err(ExecutorError::UnsupportedTexelBufferDevice(
                self.ctx.identity.device_name.clone(),
            ));
        }

        let mut pool_counts: HashMap<vk::DescriptorType, u32> = HashMap::new();
        for set_spec in &compiled.layout_spec.sets {
            for b in &set_spec.bindings {
                *pool_counts.entry(b.descriptor_type).or_insert(0) += b.descriptor_count.max(1);
            }
        }
        if pool_counts.is_empty() {
            pool_counts.insert(vk::DescriptorType::UNIFORM_BUFFER, 1);
        }

        let pool_sizes: Vec<vk::DescriptorPoolSize> = pool_counts
            .into_iter()
            .map(|(ty, count)| vk::DescriptorPoolSize {
                ty,
                descriptor_count: count,
            })
            .collect();

        let pool_info = vk::DescriptorPoolCreateInfo::default()
            .max_sets(set_count as u32)
            .pool_sizes(&pool_sizes);
        let pool = unsafe { self.ctx.device.create_descriptor_pool(&pool_info, None) }.map_err(
            |err| ExecutorError::Vulkan {
                op: "create_descriptor_pool",
                err,
            },
        )?;

        let alloc_info = vk::DescriptorSetAllocateInfo::default()
            .descriptor_pool(pool)
            .set_layouts(&compiled.descriptor_set_layouts);
        let sets = match unsafe { self.ctx.device.allocate_descriptor_sets(&alloc_info) } {
            Ok(s) => s,
            Err(err) => {
                unsafe { self.ctx.device.destroy_descriptor_pool(pool, None) };
                return Err(ExecutorError::Vulkan {
                    op: "allocate_descriptor_sets",
                    err,
                });
            }
        };

        enum WritePayload {
            Buffer(vk::DescriptorBufferInfo),
            Image(vk::DescriptorImageInfo),
            Texel(vk::BufferView),
        }

        let mut payloads: Vec<(usize, u32, u32, vk::DescriptorType, WritePayload)> =
            Vec::with_capacity(bindings.len());

        for b in bindings {
            let (set, dst_binding, array_elem, ty, payload) = match *b {
                ResourceBinding::UniformBuffer {
                    set,
                    binding,
                    array_element,
                    buffer,
                    offset,
                    range,
                } => (
                    set,
                    binding,
                    array_element,
                    vk::DescriptorType::UNIFORM_BUFFER,
                    WritePayload::Buffer(
                        vk::DescriptorBufferInfo::default()
                            .buffer(buffer)
                            .offset(offset)
                            .range(range),
                    ),
                ),
                ResourceBinding::StorageBuffer {
                    set,
                    binding,
                    array_element,
                    buffer,
                    offset,
                    range,
                } => (
                    set,
                    binding,
                    array_element,
                    vk::DescriptorType::STORAGE_BUFFER,
                    WritePayload::Buffer(
                        vk::DescriptorBufferInfo::default()
                            .buffer(buffer)
                            .offset(offset)
                            .range(range),
                    ),
                ),
                ResourceBinding::SampledImage {
                    set,
                    binding,
                    array_element,
                    view,
                    layout,
                } => (
                    set,
                    binding,
                    array_element,
                    vk::DescriptorType::SAMPLED_IMAGE,
                    WritePayload::Image(
                        vk::DescriptorImageInfo::default()
                            .image_view(view)
                            .image_layout(layout),
                    ),
                ),
                ResourceBinding::StorageImage {
                    set,
                    binding,
                    array_element,
                    view,
                    layout,
                } => (
                    set,
                    binding,
                    array_element,
                    vk::DescriptorType::STORAGE_IMAGE,
                    WritePayload::Image(
                        vk::DescriptorImageInfo::default()
                            .image_view(view)
                            .image_layout(layout),
                    ),
                ),
                ResourceBinding::Sampler {
                    set,
                    binding,
                    array_element,
                    sampler,
                } => (
                    set,
                    binding,
                    array_element,
                    vk::DescriptorType::SAMPLER,
                    WritePayload::Image(vk::DescriptorImageInfo::default().sampler(sampler)),
                ),
                ResourceBinding::TexelBuffer {
                    set,
                    binding,
                    array_element,
                    view,
                    storage,
                } => (
                    set,
                    binding,
                    array_element,
                    if storage {
                        vk::DescriptorType::STORAGE_TEXEL_BUFFER
                    } else {
                        vk::DescriptorType::UNIFORM_TEXEL_BUFFER
                    },
                    WritePayload::Texel(view),
                ),
            };
            if (set as usize) >= set_count {
                unsafe { self.ctx.device.destroy_descriptor_pool(pool, None) };
                return Err(ExecutorError::DescriptorSetOutOfRange { set, set_count });
            }
            payloads.push((set as usize, dst_binding, array_elem, ty, payload));
        }

        let writes: Vec<vk::WriteDescriptorSet<'_>> = payloads
            .iter()
            .map(|(set_idx, dst_binding, array_elem, ty, payload)| {
                let base = vk::WriteDescriptorSet::default()
                    .dst_set(sets[*set_idx])
                    .dst_binding(*dst_binding)
                    .dst_array_element(*array_elem)
                    .descriptor_type(*ty);
                match payload {
                    WritePayload::Buffer(bi) => base.buffer_info(std::slice::from_ref(bi)),
                    WritePayload::Image(ii) => base.image_info(std::slice::from_ref(ii)),
                    WritePayload::Texel(view) => base.texel_buffer_view(std::slice::from_ref(view)),
                }
            })
            .collect();

        if !writes.is_empty() {
            unsafe {
                self.ctx.device.update_descriptor_sets(&writes, &[]);
            }
        }

        Ok((Some(pool), sets))
    }
}

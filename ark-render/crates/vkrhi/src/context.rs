//! Records commands against D3D11-style bound state. Bindings are looked up when a
//! draw or dispatch is recorded: each shader binding the translator made names a stage
//! slot (b#, t#, s#, u#), and whatever is bound there (or a null descriptor, which reads
//! 0 like an unbound D3D11 slot) goes into a fresh descriptor set.
use crate::pipeline::descriptor_type;
use crate::resource::ViewKind;
use crate::{Buffer, ComputePipeline, Device, GraphicsPipeline, Result, Sampler, Texture, View, err};
use ash::vk;
use dxbc::spirv::{BINDING_UAV, BindingKind};
use std::any::Any;
use std::sync::Arc;

/// A shader stage's slot table. Discriminants are the translator's stage numbers.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Stage {
    Pixel = 0,
    Vertex = 1,
    Geometry = 2,
    Compute = 5,
}

impl Stage {
    fn table(self) -> usize {
        match self {
            Stage::Pixel => 0,
            Stage::Vertex => 1,
            Stage::Geometry => 2,
            Stage::Compute => 3,
        }
    }
}

#[derive(Clone)]
struct Slots {
    cbs: [Option<(Arc<Buffer>, u64, u64)>; 16],
    srvs: Vec<Option<Arc<View>>>,
    samplers: [Option<Arc<Sampler>>; 16],
    uavs: Vec<Option<Arc<View>>>,
    /// Buffers at fixed bindings outside D3D's slots (the translator's loop guard and
    /// output capture).
    extra: Vec<(u32, Arc<Buffer>)>,
}

impl Default for Slots {
    fn default() -> Slots {
        Slots { cbs: Default::default(), srvs: vec![None; 128], samplers: Default::default(), uavs: vec![None; 64], extra: vec![] }
    }
}

/// Work recorded for one submission, kept until the GPU finishes it.
struct Batch {
    pool: vk::CommandPool,
    init: vk::CommandBuffer,
    init_used: bool,
    main: vk::CommandBuffer,
    descriptor_pools: Vec<vk::DescriptorPool>,
    keep: Vec<Arc<dyn Any + Send + Sync>>,
}

enum Bound {
    None,
    Compute(Arc<ComputePipeline>),
    Graphics(Arc<GraphicsPipeline>),
}

pub struct Context {
    pub device: Arc<Device>,
    batch: Batch,
    in_flight: Vec<(u64, Batch)>,
    free_batches: Vec<Batch>,
    free_descriptor_pools: Vec<vk::DescriptorPool>,
    slots: [Slots; 4],
    pipeline: Bound,
    rendering: bool,
    default_sampler: Arc<Sampler>,
}

/// One color or depth target for a render pass, with an optional clear.
pub struct Target {
    pub view: Arc<View>,
    pub clear: Option<vk::ClearValue>,
}

fn full_barrier(d: &ash::Device, cb: vk::CommandBuffer) {
    let mb = [vk::MemoryBarrier2::default()
        .src_stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)
        .src_access_mask(vk::AccessFlags2::MEMORY_WRITE)
        .dst_stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)
        .dst_access_mask(vk::AccessFlags2::MEMORY_READ | vk::AccessFlags2::MEMORY_WRITE)];
    unsafe { d.cmd_pipeline_barrier2(cb, &vk::DependencyInfo::default().memory_barriers(&mb)) }
}

impl Context {
    pub fn new(device: &Arc<Device>) -> Result<Context> {
        let default_sampler = Sampler::new(device, &vk::SamplerCreateInfo::default().max_lod(vk::LOD_CLAMP_NONE))?;
        let mut c = Context {
            device: device.clone(),
            batch: Self::new_batch(device)?,
            in_flight: vec![],
            free_batches: vec![],
            free_descriptor_pools: vec![],
            slots: Default::default(),
            pipeline: Bound::None,
            rendering: false,
            default_sampler,
        };
        c.begin_batch()?;
        Ok(c)
    }

    fn new_batch(device: &Device) -> Result<Batch> {
        let d = &device.raw;
        unsafe {
            let pool = d
                .create_command_pool(&vk::CommandPoolCreateInfo::default().queue_family_index(device.queue_family).flags(vk::CommandPoolCreateFlags::TRANSIENT), None)
                .map_err(err)?;
            let cbs = d.allocate_command_buffers(&vk::CommandBufferAllocateInfo::default().command_pool(pool).command_buffer_count(2)).map_err(err)?;
            Ok(Batch { pool, init: cbs[0], init_used: false, main: cbs[1], descriptor_pools: vec![], keep: vec![] })
        }
    }

    fn begin_batch(&mut self) -> Result<()> {
        unsafe {
            self.device
                .raw
                .begin_command_buffer(self.batch.main, &vk::CommandBufferBeginInfo::default().flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT))
                .map_err(err)
        }
    }

    fn keep(&mut self, x: Arc<dyn Any + Send + Sync>) {
        self.batch.keep.push(x);
    }

    /// Moves a texture into GENERAL the first time anything uses it. Recorded in the
    /// batch's init buffer, which runs before the main one, so it is legal even while a
    /// render pass is open.
    fn touch(&mut self, t: &Arc<Texture>) -> Result<()> {
        if !t.needs_init() {
            return Ok(());
        }
        let d = &self.device.raw;
        unsafe {
            if !self.batch.init_used {
                d.begin_command_buffer(self.batch.init, &vk::CommandBufferBeginInfo::default().flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT)).map_err(err)?;
                self.batch.init_used = true;
            }
            let b = [vk::ImageMemoryBarrier2::default()
                .image(t.raw)
                .old_layout(vk::ImageLayout::UNDEFINED)
                .new_layout(vk::ImageLayout::GENERAL)
                .src_stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)
                .dst_stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)
                .dst_access_mask(vk::AccessFlags2::MEMORY_READ | vk::AccessFlags2::MEMORY_WRITE)
                .subresource_range(vk::ImageSubresourceRange {
                    aspect_mask: t.aspect(),
                    base_mip_level: 0,
                    level_count: vk::REMAINING_MIP_LEVELS,
                    base_array_layer: 0,
                    layer_count: vk::REMAINING_ARRAY_LAYERS,
                })];
            d.cmd_pipeline_barrier2(self.batch.init, &vk::DependencyInfo::default().image_memory_barriers(&b));
        }
        self.keep(t.clone());
        Ok(())
    }

    fn touch_view(&mut self, v: &Arc<View>) -> Result<()> {
        if let Some(t) = v.texture() {
            let t = t.clone();
            self.touch(&t)?;
        }
        self.keep(v.clone());
        Ok(())
    }

    // ---- bound state ----

    pub fn set_constant_buffer(&mut self, stage: Stage, slot: u32, buffer: Option<(Arc<Buffer>, u64, u64)>) {
        self.slots[stage.table()].cbs[slot as usize] = buffer;
    }

    pub fn set_srv(&mut self, stage: Stage, slot: u32, view: Option<Arc<View>>) {
        self.slots[stage.table()].srvs[slot as usize] = view;
    }

    pub fn set_sampler(&mut self, stage: Stage, slot: u32, sampler: Option<Arc<Sampler>>) {
        self.slots[stage.table()].samplers[slot as usize] = sampler;
    }

    pub fn set_uav(&mut self, stage: Stage, slot: u32, view: Option<Arc<View>>) {
        self.slots[stage.table()].uavs[slot as usize] = view;
    }

    /// A buffer at a fixed binding number outside the D3D slots.
    pub fn set_extra(&mut self, stage: Stage, binding: u32, buffer: Arc<Buffer>) {
        let e = &mut self.slots[stage.table()].extra;
        e.retain(|(b, _)| *b != binding);
        e.push((binding, buffer));
    }

    pub fn clear_bindings(&mut self) {
        for s in &mut self.slots {
            *s = Slots::default();
        }
    }

    /// Writes a descriptor set for one shader from its stage's slots.
    fn descriptors(&mut self, shader: &Arc<crate::Shader>, table: usize) -> Result<vk::DescriptorSet> {
        let set = self.allocate_set(shader.set_layout)?;
        let slots = self.slots[table].clone();
        let mut buffers = vec![];
        let mut images = vec![];
        let mut texels = vec![];
        let mut writes: Vec<(u32, vk::DescriptorType, usize, u8)> = vec![];
        for b in &shader.translated.bindings {
            let ty = descriptor_type(b.kind);
            let s = b.slot as usize;
            match b.kind {
                BindingKind::UniformBuffer => {
                    let info = match &slots.cbs.get(s).cloned().flatten() {
                        Some((buf, off, size)) => {
                            self.keep(buf.clone());
                            vk::DescriptorBufferInfo { buffer: buf.raw, offset: *off, range: (*size).min(65536) }
                        }
                        None => vk::DescriptorBufferInfo { buffer: vk::Buffer::null(), offset: 0, range: vk::WHOLE_SIZE },
                    };
                    buffers.push(info);
                    writes.push((b.binding, ty, buffers.len() - 1, 0));
                }
                BindingKind::Sampler => {
                    let smp = slots.samplers.get(s).cloned().flatten().unwrap_or_else(|| self.default_sampler.clone());
                    images.push(vk::DescriptorImageInfo { sampler: smp.raw, image_view: vk::ImageView::null(), image_layout: vk::ImageLayout::UNDEFINED });
                    self.keep(smp);
                    writes.push((b.binding, ty, images.len() - 1, 1));
                }
                _ => {
                    let extra = slots.extra.iter().find(|(x, _)| *x == b.binding).map(|(_, buf)| buf.clone());
                    if let Some(buf) = extra {
                        buffers.push(vk::DescriptorBufferInfo { buffer: buf.raw, offset: 0, range: vk::WHOLE_SIZE });
                        self.keep(buf);
                        writes.push((b.binding, ty, buffers.len() - 1, 0));
                        continue;
                    }
                    let is_uav = b.binding >= BINDING_UAV;
                    let view = if is_uav { slots.uavs.get(s).cloned().flatten() } else { slots.srvs.get(s).cloned().flatten() };
                    if let Some(v) = &view {
                        self.touch_view(v)?;
                    }
                    match (b.kind, view.as_ref().map(|v| &v.kind)) {
                        (BindingKind::SampledImage | BindingKind::StorageImage, Some(ViewKind::Image { raw, .. })) => {
                            images.push(vk::DescriptorImageInfo { sampler: vk::Sampler::null(), image_view: *raw, image_layout: vk::ImageLayout::GENERAL });
                            writes.push((b.binding, ty, images.len() - 1, 1));
                        }
                        (BindingKind::SampledImage | BindingKind::StorageImage, _) => {
                            images.push(vk::DescriptorImageInfo { sampler: vk::Sampler::null(), image_view: vk::ImageView::null(), image_layout: vk::ImageLayout::GENERAL });
                            writes.push((b.binding, ty, images.len() - 1, 1));
                        }
                        (BindingKind::UniformTexelBuffer | BindingKind::StorageTexelBuffer, Some(ViewKind::Texel { raw, .. })) => {
                            texels.push(*raw);
                            writes.push((b.binding, ty, texels.len() - 1, 2));
                        }
                        (BindingKind::UniformTexelBuffer | BindingKind::StorageTexelBuffer, _) => {
                            texels.push(vk::BufferView::null());
                            writes.push((b.binding, ty, texels.len() - 1, 2));
                        }
                        (_, Some(ViewKind::Range { buffer, offset, size })) => {
                            buffers.push(vk::DescriptorBufferInfo { buffer: buffer.raw, offset: *offset, range: *size });
                            writes.push((b.binding, ty, buffers.len() - 1, 0));
                        }
                        _ => {
                            buffers.push(vk::DescriptorBufferInfo { buffer: vk::Buffer::null(), offset: 0, range: vk::WHOLE_SIZE });
                            writes.push((b.binding, ty, buffers.len() - 1, 0));
                        }
                    }
                }
            }
        }
        let w: Vec<vk::WriteDescriptorSet> = writes
            .iter()
            .map(|&(binding, ty, i, which)| {
                let w = vk::WriteDescriptorSet::default().dst_set(set).dst_binding(binding).descriptor_type(ty);
                match which {
                    0 => w.buffer_info(std::slice::from_ref(&buffers[i])),
                    1 => w.image_info(std::slice::from_ref(&images[i])),
                    _ => w.texel_buffer_view(std::slice::from_ref(&texels[i])),
                }
            })
            .collect();
        unsafe { self.device.raw.update_descriptor_sets(&w, &[]) };
        Ok(set)
    }

    fn allocate_set(&mut self, layout: vk::DescriptorSetLayout) -> Result<vk::DescriptorSet> {
        let layouts = [layout];
        if let Some(&pool) = self.batch.descriptor_pools.last() {
            match unsafe { self.device.raw.allocate_descriptor_sets(&vk::DescriptorSetAllocateInfo::default().descriptor_pool(pool).set_layouts(&layouts)) } {
                Ok(s) => return Ok(s[0]),
                Err(vk::Result::ERROR_OUT_OF_POOL_MEMORY | vk::Result::ERROR_FRAGMENTED_POOL) => {}
                Err(e) => return Err(err(e)),
            }
        }
        let pool = match self.free_descriptor_pools.pop() {
            Some(p) => p,
            None => {
                let sizes = [
                    vk::DescriptorType::UNIFORM_BUFFER,
                    vk::DescriptorType::STORAGE_BUFFER,
                    vk::DescriptorType::SAMPLER,
                    vk::DescriptorType::SAMPLED_IMAGE,
                    vk::DescriptorType::STORAGE_IMAGE,
                    vk::DescriptorType::UNIFORM_TEXEL_BUFFER,
                    vk::DescriptorType::STORAGE_TEXEL_BUFFER,
                ]
                .map(|ty| vk::DescriptorPoolSize { ty, descriptor_count: 8192 });
                unsafe { self.device.raw.create_descriptor_pool(&vk::DescriptorPoolCreateInfo::default().max_sets(2048).pool_sizes(&sizes), None).map_err(err)? }
            }
        };
        self.batch.descriptor_pools.push(pool);
        unsafe { Ok(self.device.raw.allocate_descriptor_sets(&vk::DescriptorSetAllocateInfo::default().descriptor_pool(pool).set_layouts(&layouts)).map_err(err)?[0]) }
    }

    // ---- compute ----

    pub fn set_compute_pipeline(&mut self, p: &Arc<ComputePipeline>) {
        self.pipeline = Bound::Compute(p.clone());
    }

    pub fn dispatch(&mut self, x: u32, y: u32, z: u32) -> Result<()> {
        self.end_rendering();
        let Bound::Compute(p) = &self.pipeline else { return Err("dispatch with no compute pipeline".into()) };
        let p = p.clone();
        let set = self.descriptors(&p.shader, Stage::Compute.table())?;
        let d = &self.device.raw;
        let cb = self.batch.main;
        unsafe {
            full_barrier(d, cb);
            d.cmd_bind_pipeline(cb, vk::PipelineBindPoint::COMPUTE, p.raw);
            d.cmd_bind_descriptor_sets(cb, vk::PipelineBindPoint::COMPUTE, p.layout, 0, &[set], &[]);
            d.cmd_dispatch(cb, x, y, z);
            full_barrier(d, cb);
        }
        self.keep(p);
        Ok(())
    }

    // ---- graphics ----

    /// Starts a render pass on `colors` (slot order; None leaves a slot empty) and
    /// `depth`, over `area` (width, height).
    pub fn begin_rendering(&mut self, colors: &[Option<Target>], depth: Option<Target>, area: (u32, u32)) -> Result<()> {
        self.end_rendering();
        let mut atts = vec![];
        for c in colors {
            let a = match c {
                Some(t) => {
                    self.touch_view(&t.view)?;
                    let ViewKind::Image { raw, .. } = &t.view.kind else { return Err("render target is not an image".into()) };
                    vk::RenderingAttachmentInfo::default()
                        .image_view(*raw)
                        .image_layout(vk::ImageLayout::GENERAL)
                        .load_op(if t.clear.is_some() { vk::AttachmentLoadOp::CLEAR } else { vk::AttachmentLoadOp::LOAD })
                        .store_op(vk::AttachmentStoreOp::STORE)
                        .clear_value(t.clear.unwrap_or_default())
                }
                None => vk::RenderingAttachmentInfo::default(),
            };
            atts.push(a);
        }
        let mut depth_att = None;
        let mut stencil = false;
        if let Some(t) = &depth {
            self.touch_view(&t.view)?;
            let ViewKind::Image { raw, texture, .. } = &t.view.kind else { return Err("depth target is not an image".into()) };
            stencil = texture.aspect().contains(vk::ImageAspectFlags::STENCIL);
            depth_att = Some(
                vk::RenderingAttachmentInfo::default()
                    .image_view(*raw)
                    .image_layout(vk::ImageLayout::GENERAL)
                    .load_op(if t.clear.is_some() { vk::AttachmentLoadOp::CLEAR } else { vk::AttachmentLoadOp::LOAD })
                    .store_op(vk::AttachmentStoreOp::STORE)
                    .clear_value(t.clear.unwrap_or_default()),
            );
        }
        let rect = vk::Rect2D { offset: vk::Offset2D::default(), extent: vk::Extent2D { width: area.0, height: area.1 } };
        let mut ri = vk::RenderingInfo::default().render_area(rect).layer_count(1).color_attachments(&atts);
        if let Some(a) = depth_att.as_ref() {
            ri = ri.depth_attachment(a);
            if stencil {
                ri = ri.stencil_attachment(a);
            }
        }
        unsafe { self.device.raw.cmd_begin_rendering(self.batch.main, &ri) };
        self.rendering = true;
        Ok(())
    }

    pub fn end_rendering(&mut self) {
        if self.rendering {
            unsafe {
                self.device.raw.cmd_end_rendering(self.batch.main);
                full_barrier(&self.device.raw, self.batch.main);
            }
            self.rendering = false;
        }
    }

    pub fn set_graphics_pipeline(&mut self, p: &Arc<GraphicsPipeline>) {
        unsafe { self.device.raw.cmd_bind_pipeline(self.batch.main, vk::PipelineBindPoint::GRAPHICS, p.raw) };
        self.pipeline = Bound::Graphics(p.clone());
    }

    /// A D3D viewport (y down); flipped here so clip space matches D3D.
    pub fn set_viewport(&mut self, x: f32, y: f32, w: f32, h: f32, min_z: f32, max_z: f32) {
        let v = vk::Viewport { x, y: y + h, width: w, height: -h, min_depth: min_z, max_depth: max_z };
        unsafe { self.device.raw.cmd_set_viewport(self.batch.main, 0, &[v]) }
    }

    pub fn set_scissor(&mut self, x: i32, y: i32, w: u32, h: u32) {
        let r = vk::Rect2D { offset: vk::Offset2D { x, y }, extent: vk::Extent2D { width: w, height: h } };
        unsafe { self.device.raw.cmd_set_scissor(self.batch.main, 0, &[r]) }
    }

    pub fn set_blend_factor(&mut self, f: [f32; 4]) {
        unsafe { self.device.raw.cmd_set_blend_constants(self.batch.main, &f) }
    }

    pub fn set_stencil_ref(&mut self, r: u32) {
        unsafe { self.device.raw.cmd_set_stencil_reference(self.batch.main, vk::StencilFaceFlags::FRONT_AND_BACK, r) }
    }

    pub fn set_vertex_buffer(&mut self, slot: u32, buffer: &Arc<Buffer>, offset: u64) {
        unsafe { self.device.raw.cmd_bind_vertex_buffers(self.batch.main, slot, &[buffer.raw], &[offset]) };
        self.keep(buffer.clone());
    }

    pub fn set_index_buffer(&mut self, buffer: &Arc<Buffer>, offset: u64, wide: bool) {
        let ty = if wide { vk::IndexType::UINT32 } else { vk::IndexType::UINT16 };
        unsafe { self.device.raw.cmd_bind_index_buffer(self.batch.main, buffer.raw, offset, ty) };
        self.keep(buffer.clone());
    }

    fn flush_graphics(&mut self) -> Result<()> {
        let Bound::Graphics(p) = &self.pipeline else { return Err("draw with no graphics pipeline".into()) };
        if !self.rendering {
            return Err("draw outside a render pass".into());
        }
        let p = p.clone();
        let mut sets = vec![];
        let stages = p.stages();
        let n = if p.gs.is_some() { 3 } else { 2 };
        for (k, s) in stages.iter().enumerate().take(n) {
            let set = match s {
                Some(s) => self.descriptors(s, k)?,
                None => vk::DescriptorSet::null(),
            };
            sets.push(set);
        }
        // Sets with no shader stay unbound: their layouts are empty.
        let d = &self.device.raw;
        for (k, set) in sets.iter().enumerate() {
            if *set != vk::DescriptorSet::null() {
                unsafe { d.cmd_bind_descriptor_sets(self.batch.main, vk::PipelineBindPoint::GRAPHICS, p.layout, k as u32, &[*set], &[]) };
            }
        }
        self.keep(p);
        Ok(())
    }

    pub fn draw(&mut self, vertices: u32, instances: u32, first_vertex: u32, first_instance: u32) -> Result<()> {
        self.flush_graphics()?;
        unsafe { self.device.raw.cmd_draw(self.batch.main, vertices, instances, first_vertex, first_instance) };
        Ok(())
    }

    pub fn draw_indexed(&mut self, indices: u32, instances: u32, first_index: u32, base_vertex: i32, first_instance: u32) -> Result<()> {
        self.flush_graphics()?;
        unsafe { self.device.raw.cmd_draw_indexed(self.batch.main, indices, instances, first_index, base_vertex, first_instance) };
        Ok(())
    }

    // ---- copies ----

    fn copy_region(t: &Texture, mip: u32, layer: u32, layers: u32, buffer_offset: u64) -> vk::BufferImageCopy {
        let d = t.desc;
        let mut aspect = t.aspect();
        if aspect.contains(vk::ImageAspectFlags::DEPTH) {
            aspect = vk::ImageAspectFlags::DEPTH;
        }
        vk::BufferImageCopy::default()
            .buffer_offset(buffer_offset)
            .image_subresource(vk::ImageSubresourceLayers { aspect_mask: aspect, mip_level: mip, base_array_layer: layer, layer_count: layers })
            .image_extent(vk::Extent3D { width: (d.width >> mip).max(1), height: (d.height >> mip).max(1), depth: (d.depth >> mip).max(1) })
    }

    /// Fills `layers` array layers of mip `mip` from tightly packed texels in `src`.
    pub fn upload_texture(&mut self, t: &Arc<Texture>, mip: u32, layer: u32, layers: u32, src: &Arc<Buffer>, offset: u64) -> Result<()> {
        self.end_rendering();
        self.touch(t)?;
        let d = &self.device.raw;
        let cb = self.batch.main;
        unsafe {
            full_barrier(d, cb);
            d.cmd_copy_buffer_to_image(cb, src.raw, t.raw, vk::ImageLayout::GENERAL, &[Self::copy_region(t, mip, layer, layers, offset)]);
            full_barrier(d, cb);
        }
        self.keep(src.clone());
        Ok(())
    }

    pub fn read_texture(&mut self, t: &Arc<Texture>, mip: u32, layer: u32, layers: u32, dst: &Arc<Buffer>) -> Result<()> {
        self.end_rendering();
        self.touch(t)?;
        let d = &self.device.raw;
        let cb = self.batch.main;
        unsafe {
            full_barrier(d, cb);
            d.cmd_copy_image_to_buffer(cb, t.raw, vk::ImageLayout::GENERAL, dst.raw, &[Self::copy_region(t, mip, layer, layers, 0)]);
            full_barrier(d, cb);
        }
        self.keep(t.clone());
        self.keep(dst.clone());
        Ok(())
    }

    pub fn copy_buffer(&mut self, src: &Arc<Buffer>, src_offset: u64, dst: &Arc<Buffer>, dst_offset: u64, size: u64) {
        self.end_rendering();
        let d = &self.device.raw;
        let cb = self.batch.main;
        unsafe {
            full_barrier(d, cb);
            d.cmd_copy_buffer(cb, src.raw, dst.raw, &[vk::BufferCopy { src_offset, dst_offset, size }]);
            full_barrier(d, cb);
        }
        self.keep(src.clone());
        self.keep(dst.clone());
    }

    // ---- submission ----

    /// Sends everything recorded so far to the GPU and returns its submission number,
    /// for `Device::wait`.
    pub fn submit(&mut self) -> Result<u64> {
        self.end_rendering();
        let d = &self.device.raw;
        let n = {
            let mut s = self.device.submitted.lock().unwrap();
            *s += 1;
            *s
        };
        unsafe {
            // Device writes become visible to the CPU (readback buffers) once this
            // submission's semaphore value is reached.
            let mb = [vk::MemoryBarrier2::default()
                .src_stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)
                .src_access_mask(vk::AccessFlags2::MEMORY_WRITE)
                .dst_stage_mask(vk::PipelineStageFlags2::HOST)
                .dst_access_mask(vk::AccessFlags2::HOST_READ)];
            d.cmd_pipeline_barrier2(self.batch.main, &vk::DependencyInfo::default().memory_barriers(&mb));
            d.end_command_buffer(self.batch.main).map_err(err)?;
            let mut cbs = vec![];
            if self.batch.init_used {
                d.end_command_buffer(self.batch.init).map_err(err)?;
                cbs.push(vk::CommandBufferSubmitInfo::default().command_buffer(self.batch.init));
            }
            cbs.push(vk::CommandBufferSubmitInfo::default().command_buffer(self.batch.main));
            let sig = [vk::SemaphoreSubmitInfo::default().semaphore(self.device.timeline).value(n).stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)];
            let submit = [vk::SubmitInfo2::default().command_buffer_infos(&cbs).signal_semaphore_infos(&sig)];
            d.queue_submit2(self.device.queue, &submit, vk::Fence::null()).map_err(err)?;
        }
        let next = match self.free_batches.pop() {
            Some(b) => b,
            None => Self::new_batch(&self.device)?,
        };
        let done = std::mem::replace(&mut self.batch, next);
        self.in_flight.push((n, done));
        self.begin_batch()?;
        self.collect();
        Ok(n)
    }

    /// Submits and waits for the GPU to finish.
    pub fn flush(&mut self) -> Result<()> {
        let n = self.submit()?;
        self.device.wait(n)?;
        self.collect();
        Ok(())
    }

    /// Recycles what finished submissions held: command buffers, descriptor pools, and
    /// the references that kept their resources alive.
    pub fn collect(&mut self) {
        let done = self.device.completed();
        let d = &self.device.raw;
        let mut k = 0;
        while k < self.in_flight.len() {
            if self.in_flight[k].0 > done {
                k += 1;
                continue;
            }
            let (_, mut b) = self.in_flight.swap_remove(k);
            unsafe {
                let _ = d.reset_command_pool(b.pool, vk::CommandPoolResetFlags::empty());
                for p in b.descriptor_pools.drain(..) {
                    let _ = d.reset_descriptor_pool(p, vk::DescriptorPoolResetFlags::empty());
                    self.free_descriptor_pools.push(p);
                }
            }
            b.keep.clear();
            b.init_used = false;
            self.free_batches.push(b);
        }
    }
}

impl Drop for Context {
    fn drop(&mut self) {
        unsafe {
            let _ = self.device.raw.device_wait_idle();
        }
        self.collect();
        let d = &self.device.raw;
        unsafe {
            let mut all: Vec<Batch> = self.free_batches.drain(..).collect();
            all.extend(self.in_flight.drain(..).map(|(_, b)| b));
            all.push(std::mem::replace(&mut self.batch, Batch { pool: vk::CommandPool::null(), init: vk::CommandBuffer::null(), init_used: false, main: vk::CommandBuffer::null(), descriptor_pools: vec![], keep: vec![] }));
            for b in all {
                for p in b.descriptor_pools {
                    d.destroy_descriptor_pool(p, None);
                }
                if b.pool != vk::CommandPool::null() {
                    d.destroy_command_pool(b.pool, None);
                }
            }
            for p in self.free_descriptor_pools.drain(..) {
                d.destroy_descriptor_pool(p, None);
            }
        }
    }
}

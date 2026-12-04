//! Vulkan side of the comparison: runs a translated shader against resources built
//! from a `Resource` list and reads every writable one back.
use crate::{Draw, Resource, Shape};
use ash::vk;
use dxbc::spirv::{BindingKind, Translated, Ty};

pub struct Vk {
    _entry: ash::Entry,
    _instance: ash::Instance,
    pub device: ash::Device,
    queue: vk::Queue,
    pool: vk::CommandPool,
    mem: vk::PhysicalDeviceMemoryProperties,
    /// Everything one run creates, destroyed when the next run starts (the previous
    /// run has waited for the GPU by then, and its results have been read).
    made: std::cell::RefCell<Vec<Made>>,
}

enum Made {
    Buffer(vk::Buffer),
    Memory(vk::DeviceMemory),
    BufferView(vk::BufferView),
    Sampler(vk::Sampler),
    Image(vk::Image),
    ImageView(vk::ImageView),
    SetLayout(vk::DescriptorSetLayout),
    Pool(vk::DescriptorPool),
    PipelineLayout(vk::PipelineLayout),
    Module(vk::ShaderModule),
    Pipeline(vk::Pipeline),
}

fn format(t: Ty, components: u32) -> vk::Format {
    match (t, components) {
        (Ty::F, 1) => vk::Format::R32_SFLOAT,
        (Ty::I, 1) => vk::Format::R32_SINT,
        (Ty::U, 1) => vk::Format::R32_UINT,
        (Ty::F, _) => vk::Format::R32G32B32A32_SFLOAT,
        (Ty::I, _) => vk::Format::R32G32B32A32_SINT,
        (Ty::U, _) => vk::Format::R32G32B32A32_UINT,
    }
}

struct Buf {
    buf: vk::Buffer,
    mem: vk::DeviceMemory,
    size: u64,
}

impl Vk {
    pub fn new() -> Vk {
        unsafe {
            let entry = ash::Entry::load().expect("vulkan-1.dll");
            let app = vk::ApplicationInfo::default().api_version(vk::API_VERSION_1_3);
            let instance = entry
                .create_instance(
                    &vk::InstanceCreateInfo::default().application_info(&app),
                    None,
                )
                .unwrap();
            let pds = instance.enumerate_physical_devices().unwrap();
            let pd = *pds
                .iter()
                .find(|&&p| {
                    instance.get_physical_device_properties(p).device_type
                        == vk::PhysicalDeviceType::DISCRETE_GPU
                })
                .unwrap_or(&pds[0]);
            let qf = instance
                .get_physical_device_queue_family_properties(pd)
                .iter()
                .position(|q| {
                    q.queue_flags
                        .contains(vk::QueueFlags::GRAPHICS | vk::QueueFlags::COMPUTE)
                })
                .unwrap() as u32;
            // D3D11 defines out-of-range buffer and image access (reads 0, writes
            // dropped); Vulkan only does with robustness on.
            let features = vk::PhysicalDeviceFeatures::default()
                .robust_buffer_access(true)
                .geometry_shader(true)
                .sample_rate_shading(true)
                .image_cube_array(true)
                .shader_image_gather_extended(true)
                .shader_storage_image_read_without_format(true)
                .shader_storage_image_write_without_format(true)
                .fragment_stores_and_atomics(true)
                .vertex_pipeline_stores_and_atomics(true)
                .multi_viewport(true);
            let mut v11 =
                vk::PhysicalDeviceVulkan11Features::default().shader_draw_parameters(true);
            let mut v13 = vk::PhysicalDeviceVulkan13Features::default()
                .dynamic_rendering(true)
                .synchronization2(true)
                .robust_image_access(true);
            let mut robust2 = vk::PhysicalDeviceRobustness2FeaturesEXT::default()
                .robust_buffer_access2(true)
                .robust_image_access2(true)
                .null_descriptor(true);
            let exts = [ash::ext::robustness2::NAME.as_ptr()];
            let prio = [1.0];
            let q = [vk::DeviceQueueCreateInfo::default()
                .queue_family_index(qf)
                .queue_priorities(&prio)];
            let info = vk::DeviceCreateInfo::default()
                .queue_create_infos(&q)
                .enabled_features(&features)
                .enabled_extension_names(&exts)
                .push_next(&mut v11)
                .push_next(&mut v13)
                .push_next(&mut robust2);
            let device = instance.create_device(pd, &info, None).unwrap();
            let queue = device.get_device_queue(qf, 0);
            let pool = device
                .create_command_pool(
                    &vk::CommandPoolCreateInfo::default()
                        .queue_family_index(qf)
                        .flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER),
                    None,
                )
                .unwrap();
            let mem = instance.get_physical_device_memory_properties(pd);
            Vk {
                _entry: entry,
                _instance: instance,
                device,
                queue,
                pool,
                mem,
                made: Default::default(),
            }
        }
    }

    fn made(&self, m: Made) {
        self.made.borrow_mut().push(m);
    }

    /// Destroys what the previous run created, newest first.
    unsafe fn release(&self) {
        let d = &self.device;
        for m in self.made.borrow_mut().drain(..).rev() {
            match m {
                Made::Buffer(x) => d.destroy_buffer(x, None),
                Made::Memory(x) => d.free_memory(x, None),
                Made::BufferView(x) => d.destroy_buffer_view(x, None),
                Made::Sampler(x) => d.destroy_sampler(x, None),
                Made::Image(x) => d.destroy_image(x, None),
                Made::ImageView(x) => d.destroy_image_view(x, None),
                Made::SetLayout(x) => d.destroy_descriptor_set_layout(x, None),
                Made::Pool(x) => d.destroy_descriptor_pool(x, None),
                Made::PipelineLayout(x) => d.destroy_pipeline_layout(x, None),
                Made::Module(x) => d.destroy_shader_module(x, None),
                Made::Pipeline(x) => d.destroy_pipeline(x, None),
            }
        }
    }

    fn mem_type(&self, bits: u32, flags: vk::MemoryPropertyFlags) -> u32 {
        (0..self.mem.memory_type_count)
            .find(|&i| {
                bits & (1 << i) != 0
                    && self.mem.memory_types[i as usize]
                        .property_flags
                        .contains(flags)
            })
            .unwrap()
    }

    fn buffer(&self, size: u64, usage: vk::BufferUsageFlags, data: Option<&[u32]>) -> Buf {
        let d = &self.device;
        unsafe {
            let buf = d
                .create_buffer(
                    &vk::BufferCreateInfo::default().size(size).usage(usage),
                    None,
                )
                .unwrap();
            let req = d.get_buffer_memory_requirements(buf);
            let t = self.mem_type(
                req.memory_type_bits,
                vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT,
            );
            let mem = d
                .allocate_memory(
                    &vk::MemoryAllocateInfo::default()
                        .allocation_size(req.size)
                        .memory_type_index(t),
                    None,
                )
                .unwrap();
            d.bind_buffer_memory(buf, mem, 0).unwrap();
            self.made(Made::Memory(mem));
            self.made(Made::Buffer(buf));
            let p = d
                .map_memory(mem, 0, size, vk::MemoryMapFlags::empty())
                .unwrap() as *mut u8;
            match data {
                Some(w) => std::ptr::copy_nonoverlapping(
                    w.as_ptr() as *const u8,
                    p,
                    (w.len() * 4).min(size as usize),
                ),
                None => std::ptr::write_bytes(p, 0, size as usize),
            }
            d.unmap_memory(mem);
            Buf { buf, mem, size }
        }
    }

    fn read(&self, b: &Buf) -> Vec<u32> {
        unsafe {
            let p = self
                .device
                .map_memory(b.mem, 0, b.size, vk::MemoryMapFlags::empty())
                .unwrap() as *const u32;
            let v = std::slice::from_raw_parts(p, (b.size / 4) as usize).to_vec();
            self.device.unmap_memory(b.mem);
            v
        }
    }

    /// Builds every resource, its descriptor set (set number = D3D stage number: pixel
    /// 0, vertex 1, geometry 2, compute 0) and
    /// the loop-guard buffer.
    unsafe fn bind(&self, t: &Translated, resources: &[Resource], capture_size: u64) -> Bound {
        let d = &self.device;
        let mut image_infos = vec![];
        let mut buffer_infos = vec![];
        let mut texel_views = vec![];
        let mut layout_bindings = vec![];
        let mut readbacks: Vec<Option<(Buf, Option<(vk::Image, Shape)>)>> = vec![];
        let mut uploads: Vec<(Buf, vk::Image, Shape)> = vec![];
        for r in resources {
            let ty = match r.kind {
                BindingKind::UniformBuffer => vk::DescriptorType::UNIFORM_BUFFER,
                BindingKind::Sampler => vk::DescriptorType::SAMPLER,
                BindingKind::SampledImage => vk::DescriptorType::SAMPLED_IMAGE,
                BindingKind::UniformTexelBuffer => vk::DescriptorType::UNIFORM_TEXEL_BUFFER,
                BindingKind::StorageImage => vk::DescriptorType::STORAGE_IMAGE,
                BindingKind::StorageTexelBuffer => vk::DescriptorType::STORAGE_TEXEL_BUFFER,
                BindingKind::StorageBuffer => vk::DescriptorType::STORAGE_BUFFER,
            };
            layout_bindings.push(vk::DescriptorSetLayoutBinding::default().binding(r.binding).descriptor_type(ty).descriptor_count(1).stage_flags(vk::ShaderStageFlags::ALL));
            let size = (r.data.len() * 4) as u64;
            match r.kind {
                BindingKind::UniformBuffer | BindingKind::StorageBuffer => {
                    let usage = if r.kind == BindingKind::UniformBuffer { vk::BufferUsageFlags::UNIFORM_BUFFER } else { vk::BufferUsageFlags::STORAGE_BUFFER };
                    let b = self.buffer(size, usage, Some(&r.data));
                    buffer_infos.push((r.binding, ty, vk::DescriptorBufferInfo::default().buffer(b.buf).range(size)));
                    readbacks.push(if r.writable { Some((b, None)) } else { None });
                }
                BindingKind::UniformTexelBuffer | BindingKind::StorageTexelBuffer => {
                    let usage = vk::BufferUsageFlags::UNIFORM_TEXEL_BUFFER | vk::BufferUsageFlags::STORAGE_TEXEL_BUFFER;
                    let b = self.buffer(size, usage, Some(&r.data));
                    let view = d.create_buffer_view(&vk::BufferViewCreateInfo::default().buffer(b.buf).format(format(r.ty, r.components)).range(size), None).unwrap();
                    self.made(Made::BufferView(view));
                    texel_views.push((r.binding, ty, view));
                    readbacks.push(if r.writable { Some((b, None)) } else { None });
                }
                BindingKind::Sampler => {
                    let mut info = vk::SamplerCreateInfo::default()
                        .mag_filter(vk::Filter::NEAREST)
                        .min_filter(vk::Filter::NEAREST)
                        .mipmap_mode(vk::SamplerMipmapMode::NEAREST)
                        .address_mode_u(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                        .address_mode_v(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                        .address_mode_w(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                        .max_lod(16.0);
                    if r.comparison {
                        info = info.compare_enable(true).compare_op(vk::CompareOp::LESS_OR_EQUAL);
                    }
                    let s = d.create_sampler(&info, None).unwrap();
                    self.made(Made::Sampler(s));
                    image_infos.push((r.binding, ty, vk::DescriptorImageInfo::default().sampler(s)));
                    readbacks.push(None);
                }
                BindingKind::SampledImage | BindingKind::StorageImage => {
                    let sh = r.shape;
                    let (itype, vtype, flags) = match r.dim {
                        5 => (vk::ImageType::TYPE_3D, vk::ImageViewType::TYPE_3D, vk::ImageCreateFlags::empty()),
                        6 => (vk::ImageType::TYPE_2D, vk::ImageViewType::CUBE, vk::ImageCreateFlags::CUBE_COMPATIBLE),
                        10 => (vk::ImageType::TYPE_2D, vk::ImageViewType::CUBE_ARRAY, vk::ImageCreateFlags::CUBE_COMPATIBLE),
                        8 => (vk::ImageType::TYPE_2D, vk::ImageViewType::TYPE_2D_ARRAY, vk::ImageCreateFlags::empty()),
                        2 => (vk::ImageType::TYPE_1D, vk::ImageViewType::TYPE_1D, vk::ImageCreateFlags::empty()),
                        _ => (vk::ImageType::TYPE_2D, vk::ImageViewType::TYPE_2D, vk::ImageCreateFlags::empty()),
                    };
                    let img = d
                        .create_image(
                            &vk::ImageCreateInfo::default()
                                .flags(flags)
                                .image_type(itype)
                                .format(format(r.ty, r.components))
                                .extent(vk::Extent3D { width: sh.w, height: sh.h, depth: sh.d })
                                .mip_levels(1)
                                .array_layers(sh.layers)
                                .samples(vk::SampleCountFlags::TYPE_1)
                                .tiling(vk::ImageTiling::OPTIMAL)
                                .usage(vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::STORAGE | vk::ImageUsageFlags::TRANSFER_DST | vk::ImageUsageFlags::TRANSFER_SRC),
                            None,
                        )
                        .unwrap();
                    let (_, view) = self.memory_and_view(img, vtype, format(r.ty, r.components), sh.layers, vk::ImageAspectFlags::COLOR);
                    image_infos.push((r.binding, ty, vk::DescriptorImageInfo::default().image_view(view).image_layout(vk::ImageLayout::GENERAL)));
                    let staging = self.buffer(size, vk::BufferUsageFlags::TRANSFER_SRC | vk::BufferUsageFlags::TRANSFER_DST, Some(&r.data));
                    uploads.push((staging, img, sh));
                    readbacks.push(if r.writable { Some((self.buffer(size, vk::BufferUsageFlags::TRANSFER_DST, None), Some((img, sh)))) } else { None });
                }
            }
        }
        let mut capture = None;
        if t.bindings.iter().any(|b| b.binding == dxbc::spirv::BINDING_CAPTURE) {
            let size = capture_size.max(16);
            let buf = self.buffer(size, vk::BufferUsageFlags::STORAGE_BUFFER, None);
            layout_bindings.push(
                vk::DescriptorSetLayoutBinding::default()
                    .binding(dxbc::spirv::BINDING_CAPTURE)
                    .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                    .descriptor_count(1)
                    .stage_flags(vk::ShaderStageFlags::ALL),
            );
            buffer_infos.push((dxbc::spirv::BINDING_CAPTURE, vk::DescriptorType::STORAGE_BUFFER, vk::DescriptorBufferInfo::default().buffer(buf.buf).range(size)));
            capture = Some(buf);
        }
        let guard = self.buffer(8192, vk::BufferUsageFlags::STORAGE_BUFFER, None);
        if t.bindings.iter().any(|b| b.binding == dxbc::spirv::BINDING_LOOP_GUARD) {
            layout_bindings.push(
                vk::DescriptorSetLayoutBinding::default()
                    .binding(dxbc::spirv::BINDING_LOOP_GUARD)
                    .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                    .descriptor_count(1)
                    .stage_flags(vk::ShaderStageFlags::ALL),
            );
            buffer_infos.push((dxbc::spirv::BINDING_LOOP_GUARD, vk::DescriptorType::STORAGE_BUFFER, vk::DescriptorBufferInfo::default().buffer(guard.buf).range(8192)));
        }
        let set_layout = d.create_descriptor_set_layout(&vk::DescriptorSetLayoutCreateInfo::default().bindings(&layout_bindings), None).unwrap();
        self.made(Made::SetLayout(set_layout));
        let sizes = [
            (vk::DescriptorType::UNIFORM_BUFFER, 32),
            (vk::DescriptorType::STORAGE_BUFFER, 32),
            (vk::DescriptorType::SAMPLER, 32),
            (vk::DescriptorType::SAMPLED_IMAGE, 64),
            (vk::DescriptorType::STORAGE_IMAGE, 32),
            (vk::DescriptorType::UNIFORM_TEXEL_BUFFER, 32),
            (vk::DescriptorType::STORAGE_TEXEL_BUFFER, 32),
        ]
        .map(|(ty, n)| vk::DescriptorPoolSize { ty, descriptor_count: n });
        let pool = d.create_descriptor_pool(&vk::DescriptorPoolCreateInfo::default().max_sets(1).pool_sizes(&sizes), None).unwrap();
        self.made(Made::Pool(pool));
        let set = d.allocate_descriptor_sets(&vk::DescriptorSetAllocateInfo::default().descriptor_pool(pool).set_layouts(&[set_layout])).unwrap()[0];
        let bufs: Vec<(u32, vk::DescriptorType, [vk::DescriptorBufferInfo; 1])> = buffer_infos.iter().map(|(b, t, i)| (*b, *t, [*i])).collect();
        let imgs: Vec<(u32, vk::DescriptorType, [vk::DescriptorImageInfo; 1])> = image_infos.iter().map(|(b, t, i)| (*b, *t, [*i])).collect();
        let tvs: Vec<(u32, vk::DescriptorType, [vk::BufferView; 1])> = texel_views.iter().map(|(b, t, v)| (*b, *t, [*v])).collect();
        let mut writes = vec![];
        for (b, ty, i) in &bufs {
            writes.push(vk::WriteDescriptorSet::default().dst_set(set).dst_binding(*b).descriptor_type(*ty).buffer_info(i));
        }
        for (b, ty, i) in &imgs {
            writes.push(vk::WriteDescriptorSet::default().dst_set(set).dst_binding(*b).descriptor_type(*ty).image_info(i));
        }
        for (b, ty, v) in &tvs {
            writes.push(vk::WriteDescriptorSet::default().dst_set(set).dst_binding(*b).descriptor_type(*ty).texel_buffer_view(v));
        }
        d.update_descriptor_sets(&writes, &[]);
        Bound { set_layout, set, readbacks, uploads, guard, capture }
    }

    unsafe fn memory_and_view(&self, img: vk::Image, vtype: vk::ImageViewType, f: vk::Format, layers: u32, aspect: vk::ImageAspectFlags) -> (vk::DeviceMemory, vk::ImageView) {
        let d = &self.device;
        let req = d.get_image_memory_requirements(img);
        let t = self.mem_type(req.memory_type_bits, vk::MemoryPropertyFlags::DEVICE_LOCAL);
        let mem = d.allocate_memory(&vk::MemoryAllocateInfo::default().allocation_size(req.size).memory_type_index(t), None).unwrap();
        d.bind_image_memory(img, mem, 0).unwrap();
        self.made(Made::Memory(mem));
        self.made(Made::Image(img));
        let view = d
            .create_image_view(
                &vk::ImageViewCreateInfo::default().image(img).view_type(vtype).format(f).subresource_range(vk::ImageSubresourceRange::default().aspect_mask(aspect).level_count(1).layer_count(layers)),
                None,
            )
            .unwrap();
        self.made(Made::ImageView(view));
        (mem, view)
    }

    unsafe fn begin(&self) -> vk::CommandBuffer {
        let d = &self.device;
        let cb = d.allocate_command_buffers(&vk::CommandBufferAllocateInfo::default().command_pool(self.pool).command_buffer_count(1)).unwrap()[0];
        d.begin_command_buffer(cb, &vk::CommandBufferBeginInfo::default()).unwrap();
        cb
    }

    unsafe fn upload(&self, cb: vk::CommandBuffer, b: &Bound) {
        let d = &self.device;
        for (staging, img, sh) in &b.uploads {
            barrier(d, cb, *img, sh.layers, vk::ImageLayout::UNDEFINED, vk::ImageLayout::TRANSFER_DST_OPTIMAL);
            d.cmd_copy_buffer_to_image(cb, staging.buf, *img, vk::ImageLayout::TRANSFER_DST_OPTIMAL, &[copy(sh)]);
            barrier(d, cb, *img, sh.layers, vk::ImageLayout::TRANSFER_DST_OPTIMAL, vk::ImageLayout::GENERAL);
        }
    }

    /// Copies writable images out, submits, waits, and reads every writable resource
    /// and the loop-guard count.
    unsafe fn finish(&self, cb: vk::CommandBuffer, b: &Bound, extra: &[(vk::Image, &Buf, Shape, vk::ImageAspectFlags)]) -> Result<(Vec<Option<Vec<u32>>>, u32), String> {
        let d = &self.device;
        let mb = vk::MemoryBarrier::default().src_access_mask(vk::AccessFlags::MEMORY_WRITE).dst_access_mask(vk::AccessFlags::TRANSFER_READ | vk::AccessFlags::HOST_READ);
        d.cmd_pipeline_barrier(cb, vk::PipelineStageFlags::ALL_COMMANDS, vk::PipelineStageFlags::TRANSFER | vk::PipelineStageFlags::HOST, vk::DependencyFlags::empty(), &[mb], &[], &[]);
        for rb in b.readbacks.iter().flatten() {
            if let (dst, Some((img, sh))) = rb {
                d.cmd_copy_image_to_buffer(cb, *img, vk::ImageLayout::GENERAL, dst.buf, &[copy(sh)]);
            }
        }
        for (img, dst, sh, aspect) in extra {
            let mut c = copy(sh);
            c.image_subresource.aspect_mask = *aspect;
            d.cmd_copy_image_to_buffer(cb, *img, vk::ImageLayout::TRANSFER_SRC_OPTIMAL, dst.buf, &[c]);
        }
        let mb = vk::MemoryBarrier::default().src_access_mask(vk::AccessFlags::TRANSFER_WRITE).dst_access_mask(vk::AccessFlags::HOST_READ);
        d.cmd_pipeline_barrier(cb, vk::PipelineStageFlags::TRANSFER, vk::PipelineStageFlags::HOST, vk::DependencyFlags::empty(), &[mb], &[], &[]);
        d.end_command_buffer(cb).unwrap();
        let cbs = [cb];
        d.queue_submit(self.queue, &[vk::SubmitInfo::default().command_buffers(&cbs)], vk::Fence::null()).unwrap();
        d.queue_wait_idle(self.queue).map_err(|e| format!("{e:?}"))?;
        let out = b.readbacks.iter().map(|rb| rb.as_ref().map(|(x, _)| self.read(x))).collect();
        let gw = self.read(&b.guard);
        let pw = dxbc::spirv::PROBE_WORD as usize;
        if gw[pw] > 0 {
            eprintln!("probe after instruction {}: {}", gw[pw + 1], regs(&gw[pw + 2..]));
        }
        if gw[0] > 0 {
            eprintln!("loop guard: loop #{} ran away; registers {}", gw[2], regs(&gw[3..]));
        }
        d.free_command_buffers(self.pool, &cbs);
        Ok((out, gw[0]))
    }

    /// Runs a compute shader once (one thread group). Returns the contents of every
    /// writable resource, in `resources` order (None for read-only ones), and the
    /// loop-guard count.
    pub fn run_compute(&self, t: &Translated, resources: &[Resource]) -> Result<(Vec<Option<Vec<u32>>>, u32), String> {
        let d = &self.device;
        unsafe {
            self.release();
            let b = self.bind(t, resources, 0);
            let pl = d.create_pipeline_layout(&vk::PipelineLayoutCreateInfo::default().set_layouts(&[b.set_layout]), None).unwrap();
            self.made(Made::PipelineLayout(pl));
            let module = d.create_shader_module(&vk::ShaderModuleCreateInfo::default().code(&t.words), None).map_err(|e| format!("{e:?}"))?;
            self.made(Made::Module(module));
            let stage = vk::PipelineShaderStageCreateInfo::default().stage(vk::ShaderStageFlags::COMPUTE).module(module).name(c"main");
            let pipe = d
                .create_compute_pipelines(vk::PipelineCache::null(), &[vk::ComputePipelineCreateInfo::default().stage(stage).layout(pl)], None)
                .map_err(|e| format!("{:?}", e.1))?[0];
            self.made(Made::Pipeline(pipe));
            let cb = self.begin();
            self.upload(cb, &b);
            d.cmd_bind_pipeline(cb, vk::PipelineBindPoint::COMPUTE, pipe);
            d.cmd_bind_descriptor_sets(cb, vk::PipelineBindPoint::COMPUTE, pl, 0, &[b.set], &[]);
            d.cmd_dispatch(cb, 1, 1, 1);
            self.finish(cb, &b, &[])
        }
    }

    /// Draws one full-screen triangle: `vs` (the translated feeder) into the
    /// translated pixel shader `ps`. The viewport is flipped (negative height) so
    /// clip space, pixel positions and facing all match D3D11. Returns writable
    /// resources, render targets in `draw.targets` order, the depth buffer if the
    /// shader writes depth, and the loop-guard count.
    pub fn run_pixel(&self, vs: &Translated, ps: &Translated, resources: &[Resource], draw: &Draw) -> Result<(Vec<Option<Vec<u32>>>, Vec<Vec<u32>>, Option<Vec<u32>>, u32), String> {
        let d = &self.device;
        unsafe {
            self.release();
            let b = self.bind(ps, resources, 0);
            let empty = d.create_descriptor_set_layout(&vk::DescriptorSetLayoutCreateInfo::default(), None).unwrap();
            self.made(Made::SetLayout(empty));
            let pl = d.create_pipeline_layout(&vk::PipelineLayoutCreateInfo::default().set_layouts(&[b.set_layout, empty]), None).unwrap();
            self.made(Made::PipelineLayout(pl));
            let vm = d.create_shader_module(&vk::ShaderModuleCreateInfo::default().code(&vs.words), None).map_err(|e| format!("feeder vs: {e:?}"))?;
            self.made(Made::Module(vm));
            let pm = d.create_shader_module(&vk::ShaderModuleCreateInfo::default().code(&ps.words), None).map_err(|e| format!("{e:?}"))?;
            self.made(Made::Module(pm));
            let stages = [
                vk::PipelineShaderStageCreateInfo::default().stage(vk::ShaderStageFlags::VERTEX).module(vm).name(c"main"),
                vk::PipelineShaderStageCreateInfo::default().stage(vk::ShaderStageFlags::FRAGMENT).module(pm).name(c"main"),
            ];
            let count = draw.targets.iter().map(|t| t.0 + 1).max().unwrap_or(0);
            let formats: Vec<vk::Format> = (0..count).map(|l| draw.targets.iter().find(|t| t.0 == l).map(|t| format(t.1, 4)).unwrap_or(vk::Format::UNDEFINED)).collect();
            let blends: Vec<vk::PipelineColorBlendAttachmentState> = formats.iter().map(|_| vk::PipelineColorBlendAttachmentState::default().color_write_mask(vk::ColorComponentFlags::RGBA)).collect();
            let vi = vk::PipelineVertexInputStateCreateInfo::default();
            let ia = vk::PipelineInputAssemblyStateCreateInfo::default().topology(vk::PrimitiveTopology::TRIANGLE_LIST);
            let vp = vk::PipelineViewportStateCreateInfo::default().viewport_count(1).scissor_count(1);
            let rs = vk::PipelineRasterizationStateCreateInfo::default().line_width(1.0).cull_mode(vk::CullModeFlags::NONE).front_face(vk::FrontFace::CLOCKWISE);
            let ms = vk::PipelineMultisampleStateCreateInfo::default().rasterization_samples(vk::SampleCountFlags::TYPE_1);
            let cbs = vk::PipelineColorBlendStateCreateInfo::default().attachments(&blends);
            let ds = vk::PipelineDepthStencilStateCreateInfo::default().depth_test_enable(draw.depth).depth_write_enable(draw.depth).depth_compare_op(vk::CompareOp::ALWAYS);
            let dynamic = [vk::DynamicState::VIEWPORT, vk::DynamicState::SCISSOR];
            let dy = vk::PipelineDynamicStateCreateInfo::default().dynamic_states(&dynamic);
            let depth_format = if draw.depth { vk::Format::D32_SFLOAT } else { vk::Format::UNDEFINED };
            let mut rendering = vk::PipelineRenderingCreateInfo::default().color_attachment_formats(&formats).depth_attachment_format(depth_format);
            let info = vk::GraphicsPipelineCreateInfo::default()
                .stages(&stages)
                .vertex_input_state(&vi)
                .input_assembly_state(&ia)
                .viewport_state(&vp)
                .rasterization_state(&rs)
                .multisample_state(&ms)
                .depth_stencil_state(&ds)
                .color_blend_state(&cbs)
                .dynamic_state(&dy)
                .layout(pl)
                .push_next(&mut rendering);
            let pipe = d.create_graphics_pipelines(vk::PipelineCache::null(), &[info], None).map_err(|e| format!("{:?}", e.1))?[0];
            self.made(Made::Pipeline(pipe));

            let (w, h) = (draw.w, draw.h);
            let sh = Shape { w, h, d: 1, layers: 1 };
            let mut targets = vec![];
            let mut attachments: Vec<vk::RenderingAttachmentInfo> = vec![vk::RenderingAttachmentInfo::default(); count as usize];
            for &(slot, ty) in &draw.targets {
                let f = format(ty, 4);
                let img = d
                    .create_image(
                        &vk::ImageCreateInfo::default()
                            .image_type(vk::ImageType::TYPE_2D)
                            .format(f)
                            .extent(vk::Extent3D { width: w, height: h, depth: 1 })
                            .mip_levels(1)
                            .array_layers(1)
                            .samples(vk::SampleCountFlags::TYPE_1)
                            .usage(vk::ImageUsageFlags::COLOR_ATTACHMENT | vk::ImageUsageFlags::TRANSFER_SRC),
                        None,
                    )
                    .unwrap();
                let (_, view) = self.memory_and_view(img, vk::ImageViewType::TYPE_2D, f, 1, vk::ImageAspectFlags::COLOR);
                let clear = match ty {
                    Ty::F => vk::ClearColorValue { float32: [-12345.0; 4] },
                    Ty::U => vk::ClearColorValue { uint32: [51966; 4] },
                    Ty::I => vk::ClearColorValue { int32: [51966; 4] },
                };
                attachments[slot as usize] = vk::RenderingAttachmentInfo::default()
                    .image_view(view)
                    .image_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
                    .load_op(vk::AttachmentLoadOp::CLEAR)
                    .store_op(vk::AttachmentStoreOp::STORE)
                    .clear_value(vk::ClearValue { color: clear });
                let out = self.buffer((w * h * 16) as u64, vk::BufferUsageFlags::TRANSFER_DST, None);
                targets.push((img, out));
            }
            let depth = draw.depth.then(|| {
                let img = d
                    .create_image(
                        &vk::ImageCreateInfo::default()
                            .image_type(vk::ImageType::TYPE_2D)
                            .format(vk::Format::D32_SFLOAT)
                            .extent(vk::Extent3D { width: w, height: h, depth: 1 })
                            .mip_levels(1)
                            .array_layers(1)
                            .samples(vk::SampleCountFlags::TYPE_1)
                            .usage(vk::ImageUsageFlags::DEPTH_STENCIL_ATTACHMENT | vk::ImageUsageFlags::TRANSFER_SRC),
                        None,
                    )
                    .unwrap();
                let (_, view) = self.memory_and_view(img, vk::ImageViewType::TYPE_2D, vk::Format::D32_SFLOAT, 1, vk::ImageAspectFlags::DEPTH);
                let out = self.buffer((w * h * 4) as u64, vk::BufferUsageFlags::TRANSFER_DST, None);
                (img, view, out)
            });
            let depth_att = depth.as_ref().map(|(_, view, _)| {
                vk::RenderingAttachmentInfo::default()
                    .image_view(*view)
                    .image_layout(vk::ImageLayout::DEPTH_ATTACHMENT_OPTIMAL)
                    .load_op(vk::AttachmentLoadOp::CLEAR)
                    .store_op(vk::AttachmentStoreOp::STORE)
                    .clear_value(vk::ClearValue { depth_stencil: vk::ClearDepthStencilValue { depth: 1.0, stencil: 0 } })
            });

            let cb = self.begin();
            self.upload(cb, &b);
            for (img, _) in &targets {
                layout(d, cb, *img, vk::ImageAspectFlags::COLOR, vk::ImageLayout::UNDEFINED, vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL);
            }
            if let Some((img, _, _)) = &depth {
                layout(d, cb, *img, vk::ImageAspectFlags::DEPTH, vk::ImageLayout::UNDEFINED, vk::ImageLayout::DEPTH_ATTACHMENT_OPTIMAL);
            }
            let area = vk::Rect2D { offset: vk::Offset2D::default(), extent: vk::Extent2D { width: w, height: h } };
            let mut ri = vk::RenderingInfo::default().render_area(area).layer_count(1).color_attachments(&attachments);
            if let Some(a) = depth_att.as_ref() {
                ri = ri.depth_attachment(a);
            }
            d.cmd_begin_rendering(cb, &ri);
            d.cmd_bind_pipeline(cb, vk::PipelineBindPoint::GRAPHICS, pipe);
            d.cmd_bind_descriptor_sets(cb, vk::PipelineBindPoint::GRAPHICS, pl, 0, &[b.set], &[]);
            d.cmd_set_viewport(cb, 0, &[vk::Viewport { x: 0.0, y: h as f32, width: w as f32, height: -(h as f32), min_depth: 0.0, max_depth: 1.0 }]);
            d.cmd_set_scissor(cb, 0, &[area]);
            if std::env::var_os("DIFFTEST_NODRAW").is_none() {
                d.cmd_draw(cb, 3, 1, 0, 0);
            }
            d.cmd_end_rendering(cb);
            for (img, _) in &targets {
                layout(d, cb, *img, vk::ImageAspectFlags::COLOR, vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL, vk::ImageLayout::TRANSFER_SRC_OPTIMAL);
            }
            if let Some((img, _, _)) = &depth {
                layout(d, cb, *img, vk::ImageAspectFlags::DEPTH, vk::ImageLayout::DEPTH_ATTACHMENT_OPTIMAL, vk::ImageLayout::TRANSFER_SRC_OPTIMAL);
            }
            let mut extra: Vec<(vk::Image, &Buf, Shape, vk::ImageAspectFlags)> = targets.iter().map(|(img, out)| (*img, out, sh, vk::ImageAspectFlags::COLOR)).collect();
            if let Some((img, _, out)) = &depth {
                extra.push((*img, out, sh, vk::ImageAspectFlags::DEPTH));
            }
            let (out, guard) = self.finish(cb, &b, &extra)?;
            let rts = targets.iter().map(|(_, o)| self.read(o)).collect();
            let dep = depth.as_ref().map(|(_, _, o)| self.read(o));
            Ok((out, rts, dep, guard))
        }
    }

    /// Runs a vertex shader over `count` vertices (a point list, rasterizer off) fed
    /// from `vertices` (16 bytes per input register, `regs_in` registers per vertex).
    /// Returns writable resources, the captured output registers, and the loop-guard
    /// count.
    pub fn run_vertex(&self, t: &Translated, resources: &[Resource], vertices: &[u32], regs_in: u32, count: u32, regs_out: u32) -> Result<(Vec<Option<Vec<u32>>>, Vec<u32>, u32), String> {
        let d = &self.device;
        unsafe {
            self.release();
            let b = self.bind(t, resources, (count * regs_out * 16) as u64);
            let empty = d.create_descriptor_set_layout(&vk::DescriptorSetLayoutCreateInfo::default(), None).unwrap();
            self.made(Made::SetLayout(empty));
            let pl = d.create_pipeline_layout(&vk::PipelineLayoutCreateInfo::default().set_layouts(&[empty, b.set_layout]), None).unwrap();
            self.made(Made::PipelineLayout(pl));
            let vm = d.create_shader_module(&vk::ShaderModuleCreateInfo::default().code(&t.words), None).map_err(|e| format!("{e:?}"))?;
            self.made(Made::Module(vm));
            let stages = [vk::PipelineShaderStageCreateInfo::default().stage(vk::ShaderStageFlags::VERTEX).module(vm).name(c"main")];
            let stride = regs_in.max(1) * 16;
            let vb = [vk::VertexInputBindingDescription::default().binding(0).stride(stride)];
            let attrs: Vec<vk::VertexInputAttributeDescription> =
                t.inputs.iter().map(|&(loc, ty)| vk::VertexInputAttributeDescription::default().location(loc).binding(0).format(format(ty, 4)).offset(loc * 16)).collect();
            let vi = vk::PipelineVertexInputStateCreateInfo::default().vertex_binding_descriptions(&vb).vertex_attribute_descriptions(&attrs);
            let ia = vk::PipelineInputAssemblyStateCreateInfo::default().topology(vk::PrimitiveTopology::POINT_LIST);
            let vp = vk::PipelineViewportStateCreateInfo::default().viewport_count(1).scissor_count(1);
            let rs = vk::PipelineRasterizationStateCreateInfo::default().line_width(1.0).rasterizer_discard_enable(true);
            let ms = vk::PipelineMultisampleStateCreateInfo::default().rasterization_samples(vk::SampleCountFlags::TYPE_1);
            let dynamic = [vk::DynamicState::VIEWPORT, vk::DynamicState::SCISSOR];
            let dy = vk::PipelineDynamicStateCreateInfo::default().dynamic_states(&dynamic);
            let mut rendering = vk::PipelineRenderingCreateInfo::default();
            let info = vk::GraphicsPipelineCreateInfo::default()
                .stages(&stages)
                .vertex_input_state(&vi)
                .input_assembly_state(&ia)
                .viewport_state(&vp)
                .rasterization_state(&rs)
                .multisample_state(&ms)
                .dynamic_state(&dy)
                .layout(pl)
                .push_next(&mut rendering);
            let pipe = d.create_graphics_pipelines(vk::PipelineCache::null(), &[info], None).map_err(|e| format!("{:?}", e.1))?[0];
            self.made(Made::Pipeline(pipe));
            let vbuf = self.buffer((vertices.len() * 4).max(16) as u64, vk::BufferUsageFlags::VERTEX_BUFFER, Some(vertices));
            let cb = self.begin();
            self.upload(cb, &b);
            let area = vk::Rect2D { offset: vk::Offset2D::default(), extent: vk::Extent2D { width: 1, height: 1 } };
            d.cmd_begin_rendering(cb, &vk::RenderingInfo::default().render_area(area).layer_count(1));
            d.cmd_bind_pipeline(cb, vk::PipelineBindPoint::GRAPHICS, pipe);
            d.cmd_bind_descriptor_sets(cb, vk::PipelineBindPoint::GRAPHICS, pl, 1, &[b.set], &[]);
            d.cmd_bind_vertex_buffers(cb, 0, &[vbuf.buf], &[0]);
            d.cmd_set_viewport(cb, 0, &[vk::Viewport { x: 0.0, y: 1.0, width: 1.0, height: -1.0, min_depth: 0.0, max_depth: 1.0 }]);
            d.cmd_set_scissor(cb, 0, &[area]);
            d.cmd_draw(cb, count, 1, 0, 0);
            d.cmd_end_rendering(cb);
            let (out, guard) = self.finish(cb, &b, &[])?;
            let cap = b.capture.as_ref().map(|x| self.read(x)).unwrap_or_default();
            Ok((out, cap, guard))
        }
    }
}

struct Bound {
    set_layout: vk::DescriptorSetLayout,
    set: vk::DescriptorSet,
    readbacks: Vec<Option<(Buf, Option<(vk::Image, Shape)>)>>,
    uploads: Vec<(Buf, vk::Image, Shape)>,
    guard: Buf,
    capture: Option<Buf>,
}

fn regs(w: &[u32]) -> String {
    w[..4 * 16].chunks(4).enumerate().map(|(k, r)| format!("r{k}={:x?}", r)).collect::<Vec<_>>().join(" ")
}

fn layout(d: &ash::Device, cb: vk::CommandBuffer, img: vk::Image, aspect: vk::ImageAspectFlags, from: vk::ImageLayout, to: vk::ImageLayout) {
    let b = vk::ImageMemoryBarrier::default()
        .image(img)
        .old_layout(from)
        .new_layout(to)
        .src_access_mask(vk::AccessFlags::MEMORY_WRITE)
        .dst_access_mask(vk::AccessFlags::MEMORY_READ | vk::AccessFlags::MEMORY_WRITE)
        .subresource_range(vk::ImageSubresourceRange::default().aspect_mask(aspect).level_count(1).layer_count(1));
    unsafe { d.cmd_pipeline_barrier(cb, vk::PipelineStageFlags::ALL_COMMANDS, vk::PipelineStageFlags::ALL_COMMANDS, vk::DependencyFlags::empty(), &[], &[], &[b]) }
}

fn range(layers: u32) -> vk::ImageSubresourceRange {
    vk::ImageSubresourceRange::default()
        .aspect_mask(vk::ImageAspectFlags::COLOR)
        .level_count(1)
        .layer_count(layers)
}

fn copy(sh: &Shape) -> vk::BufferImageCopy {
    vk::BufferImageCopy::default()
        .image_subresource(
            vk::ImageSubresourceLayers::default()
                .aspect_mask(vk::ImageAspectFlags::COLOR)
                .layer_count(sh.layers),
        )
        .image_extent(vk::Extent3D {
            width: sh.w,
            height: sh.h,
            depth: sh.d,
        })
}

fn barrier(
    d: &ash::Device,
    cb: vk::CommandBuffer,
    img: vk::Image,
    layers: u32,
    from: vk::ImageLayout,
    to: vk::ImageLayout,
) {
    let b = vk::ImageMemoryBarrier::default()
        .image(img)
        .old_layout(from)
        .new_layout(to)
        .src_access_mask(vk::AccessFlags::MEMORY_WRITE)
        .dst_access_mask(vk::AccessFlags::MEMORY_READ | vk::AccessFlags::MEMORY_WRITE)
        .subresource_range(range(layers));
    unsafe {
        d.cmd_pipeline_barrier(
            cb,
            vk::PipelineStageFlags::ALL_COMMANDS,
            vk::PipelineStageFlags::ALL_COMMANDS,
            vk::DependencyFlags::empty(),
            &[],
            &[],
            &[b],
        );
    }
}

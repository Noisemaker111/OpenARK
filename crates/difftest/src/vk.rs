//! Vulkan side of the comparison: runs a translated shader against resources built
//! from a `Resource` list and reads every writable one back.
use crate::{Resource, Shape};
use ash::vk;
use dxbc::spirv::{BindingKind, Translated, Ty};

pub struct Vk {
    _entry: ash::Entry,
    _instance: ash::Instance,
    pub device: ash::Device,
    queue: vk::Queue,
    pool: vk::CommandPool,
    mem: vk::PhysicalDeviceMemoryProperties,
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

    /// Runs a compute shader once (one thread group). Returns the contents of every
    /// writable resource, in `resources` order (None for read-only ones), and the
    /// loop-guard count.
    pub fn run_compute(
        &self,
        t: &Translated,
        resources: &[Resource],
    ) -> Result<(Vec<Option<Vec<u32>>>, u32), String> {
        let d = &self.device;
        unsafe {
            let mut writes_buffers = vec![];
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
                layout_bindings.push(
                    vk::DescriptorSetLayoutBinding::default()
                        .binding(r.binding)
                        .descriptor_type(ty)
                        .descriptor_count(1)
                        .stage_flags(vk::ShaderStageFlags::ALL),
                );
                let size = (r.data.len() * 4) as u64;
                match r.kind {
                    BindingKind::UniformBuffer | BindingKind::StorageBuffer => {
                        let usage = if r.kind == BindingKind::UniformBuffer {
                            vk::BufferUsageFlags::UNIFORM_BUFFER
                        } else {
                            vk::BufferUsageFlags::STORAGE_BUFFER
                        };
                        let b = self.buffer(size, usage, Some(&r.data));
                        buffer_infos.push((
                            r.binding,
                            ty,
                            vk::DescriptorBufferInfo::default()
                                .buffer(b.buf)
                                .range(size),
                        ));
                        readbacks.push(if r.writable { Some((b, None)) } else { None });
                    }
                    BindingKind::UniformTexelBuffer | BindingKind::StorageTexelBuffer => {
                        let usage = vk::BufferUsageFlags::UNIFORM_TEXEL_BUFFER
                            | vk::BufferUsageFlags::STORAGE_TEXEL_BUFFER;
                        let b = self.buffer(size, usage, Some(&r.data));
                        let view = d
                            .create_buffer_view(
                                &vk::BufferViewCreateInfo::default()
                                    .buffer(b.buf)
                                    .format(format(r.ty, r.components))
                                    .range(size),
                                None,
                            )
                            .unwrap();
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
                            info = info
                                .compare_enable(true)
                                .compare_op(vk::CompareOp::LESS_OR_EQUAL);
                        }
                        let s = d.create_sampler(&info, None).unwrap();
                        image_infos.push((
                            r.binding,
                            ty,
                            vk::DescriptorImageInfo::default().sampler(s),
                        ));
                        readbacks.push(None);
                    }
                    BindingKind::SampledImage | BindingKind::StorageImage => {
                        let sh = r.shape;
                        let (itype, vtype, flags) = match r.dim {
                            5 => (
                                vk::ImageType::TYPE_3D,
                                vk::ImageViewType::TYPE_3D,
                                vk::ImageCreateFlags::empty(),
                            ),
                            6 => (
                                vk::ImageType::TYPE_2D,
                                vk::ImageViewType::CUBE,
                                vk::ImageCreateFlags::CUBE_COMPATIBLE,
                            ),
                            10 => (
                                vk::ImageType::TYPE_2D,
                                vk::ImageViewType::CUBE_ARRAY,
                                vk::ImageCreateFlags::CUBE_COMPATIBLE,
                            ),
                            8 => (
                                vk::ImageType::TYPE_2D,
                                vk::ImageViewType::TYPE_2D_ARRAY,
                                vk::ImageCreateFlags::empty(),
                            ),
                            2 => (
                                vk::ImageType::TYPE_1D,
                                vk::ImageViewType::TYPE_1D,
                                vk::ImageCreateFlags::empty(),
                            ),
                            _ => (
                                vk::ImageType::TYPE_2D,
                                vk::ImageViewType::TYPE_2D,
                                vk::ImageCreateFlags::empty(),
                            ),
                        };
                        let img = d
                            .create_image(
                                &vk::ImageCreateInfo::default()
                                    .flags(flags)
                                    .image_type(itype)
                                    .format(format(r.ty, r.components))
                                    .extent(vk::Extent3D {
                                        width: sh.w,
                                        height: sh.h,
                                        depth: sh.d,
                                    })
                                    .mip_levels(1)
                                    .array_layers(sh.layers)
                                    .samples(vk::SampleCountFlags::TYPE_1)
                                    .tiling(vk::ImageTiling::OPTIMAL)
                                    .usage(
                                        vk::ImageUsageFlags::SAMPLED
                                            | vk::ImageUsageFlags::STORAGE
                                            | vk::ImageUsageFlags::TRANSFER_DST
                                            | vk::ImageUsageFlags::TRANSFER_SRC,
                                    ),
                                None,
                            )
                            .unwrap();
                        let req = d.get_image_memory_requirements(img);
                        let t = self
                            .mem_type(req.memory_type_bits, vk::MemoryPropertyFlags::DEVICE_LOCAL);
                        let mem = d
                            .allocate_memory(
                                &vk::MemoryAllocateInfo::default()
                                    .allocation_size(req.size)
                                    .memory_type_index(t),
                                None,
                            )
                            .unwrap();
                        d.bind_image_memory(img, mem, 0).unwrap();
                        let view = d
                            .create_image_view(
                                &vk::ImageViewCreateInfo::default()
                                    .image(img)
                                    .view_type(vtype)
                                    .format(format(r.ty, r.components))
                                    .subresource_range(range(sh.layers)),
                                None,
                            )
                            .unwrap();
                        image_infos.push((
                            r.binding,
                            ty,
                            vk::DescriptorImageInfo::default()
                                .image_view(view)
                                .image_layout(vk::ImageLayout::GENERAL),
                        ));
                        let staging = self.buffer(
                            size,
                            vk::BufferUsageFlags::TRANSFER_SRC | vk::BufferUsageFlags::TRANSFER_DST,
                            Some(&r.data),
                        );
                        uploads.push((staging, img, sh));
                        readbacks.push(if r.writable {
                            Some((
                                self.buffer(size, vk::BufferUsageFlags::TRANSFER_DST, None),
                                Some((img, sh)),
                            ))
                        } else {
                            None
                        });
                    }
                }
            }
            // loop guard counter
            let guard = self.buffer(8192, vk::BufferUsageFlags::STORAGE_BUFFER, None);
            if t.bindings
                .iter()
                .any(|b| b.binding == dxbc::spirv::BINDING_LOOP_GUARD)
            {
                layout_bindings.push(
                    vk::DescriptorSetLayoutBinding::default()
                        .binding(dxbc::spirv::BINDING_LOOP_GUARD)
                        .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                        .descriptor_count(1)
                        .stage_flags(vk::ShaderStageFlags::ALL),
                );
                buffer_infos.push((
                    dxbc::spirv::BINDING_LOOP_GUARD,
                    vk::DescriptorType::STORAGE_BUFFER,
                    vk::DescriptorBufferInfo::default()
                        .buffer(guard.buf)
                        .range(8192),
                ));
            }
            let set_layout = d
                .create_descriptor_set_layout(
                    &vk::DescriptorSetLayoutCreateInfo::default().bindings(&layout_bindings),
                    None,
                )
                .unwrap();
            let pl = d
                .create_pipeline_layout(
                    &vk::PipelineLayoutCreateInfo::default().set_layouts(&[set_layout]),
                    None,
                )
                .unwrap();
            let module = d
                .create_shader_module(&vk::ShaderModuleCreateInfo::default().code(&t.words), None)
                .map_err(|e| format!("{e:?}"))?;
            let stage = vk::PipelineShaderStageCreateInfo::default()
                .stage(vk::ShaderStageFlags::COMPUTE)
                .module(module)
                .name(c"main");
            let pipe = d
                .create_compute_pipelines(
                    vk::PipelineCache::null(),
                    &[vk::ComputePipelineCreateInfo::default()
                        .stage(stage)
                        .layout(pl)],
                    None,
                )
                .map_err(|e| format!("{:?}", e.1))?[0];
            let sizes = [
                vk::DescriptorPoolSize {
                    ty: vk::DescriptorType::UNIFORM_BUFFER,
                    descriptor_count: 32,
                },
                vk::DescriptorPoolSize {
                    ty: vk::DescriptorType::STORAGE_BUFFER,
                    descriptor_count: 32,
                },
                vk::DescriptorPoolSize {
                    ty: vk::DescriptorType::SAMPLER,
                    descriptor_count: 32,
                },
                vk::DescriptorPoolSize {
                    ty: vk::DescriptorType::SAMPLED_IMAGE,
                    descriptor_count: 64,
                },
                vk::DescriptorPoolSize {
                    ty: vk::DescriptorType::STORAGE_IMAGE,
                    descriptor_count: 32,
                },
                vk::DescriptorPoolSize {
                    ty: vk::DescriptorType::UNIFORM_TEXEL_BUFFER,
                    descriptor_count: 32,
                },
                vk::DescriptorPoolSize {
                    ty: vk::DescriptorType::STORAGE_TEXEL_BUFFER,
                    descriptor_count: 32,
                },
            ];
            let dpool = d
                .create_descriptor_pool(
                    &vk::DescriptorPoolCreateInfo::default()
                        .max_sets(1)
                        .pool_sizes(&sizes),
                    None,
                )
                .unwrap();
            let set = d
                .allocate_descriptor_sets(
                    &vk::DescriptorSetAllocateInfo::default()
                        .descriptor_pool(dpool)
                        .set_layouts(&[set_layout]),
                )
                .unwrap()[0];
            for (b, ty, info) in &buffer_infos {
                let i = [*info];
                writes_buffers.push((*b, *ty, i));
            }
            let mut writes = vec![];
            for (b, ty, i) in &writes_buffers {
                writes.push(
                    vk::WriteDescriptorSet::default()
                        .dst_set(set)
                        .dst_binding(*b)
                        .descriptor_type(*ty)
                        .buffer_info(i),
                );
            }
            let img_arrays: Vec<(u32, vk::DescriptorType, [vk::DescriptorImageInfo; 1])> =
                image_infos.iter().map(|(b, t, i)| (*b, *t, [*i])).collect();
            for (b, ty, i) in &img_arrays {
                writes.push(
                    vk::WriteDescriptorSet::default()
                        .dst_set(set)
                        .dst_binding(*b)
                        .descriptor_type(*ty)
                        .image_info(i),
                );
            }
            let tv: Vec<(u32, vk::DescriptorType, [vk::BufferView; 1])> =
                texel_views.iter().map(|(b, t, v)| (*b, *t, [*v])).collect();
            for (b, ty, v) in &tv {
                writes.push(
                    vk::WriteDescriptorSet::default()
                        .dst_set(set)
                        .dst_binding(*b)
                        .descriptor_type(*ty)
                        .texel_buffer_view(v),
                );
            }
            d.update_descriptor_sets(&writes, &[]);

            let cb = d
                .allocate_command_buffers(
                    &vk::CommandBufferAllocateInfo::default()
                        .command_pool(self.pool)
                        .command_buffer_count(1),
                )
                .unwrap()[0];
            d.begin_command_buffer(cb, &vk::CommandBufferBeginInfo::default())
                .unwrap();
            for (staging, img, sh) in &uploads {
                barrier(
                    d,
                    cb,
                    *img,
                    sh.layers,
                    vk::ImageLayout::UNDEFINED,
                    vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                );
                d.cmd_copy_buffer_to_image(
                    cb,
                    staging.buf,
                    *img,
                    vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                    &[copy(sh)],
                );
                barrier(
                    d,
                    cb,
                    *img,
                    sh.layers,
                    vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                    vk::ImageLayout::GENERAL,
                );
            }
            d.cmd_bind_pipeline(cb, vk::PipelineBindPoint::COMPUTE, pipe);
            d.cmd_bind_descriptor_sets(cb, vk::PipelineBindPoint::COMPUTE, pl, 0, &[set], &[]);
            d.cmd_dispatch(cb, 1, 1, 1);
            let mb = vk::MemoryBarrier::default()
                .src_access_mask(vk::AccessFlags::SHADER_WRITE)
                .dst_access_mask(vk::AccessFlags::TRANSFER_READ | vk::AccessFlags::HOST_READ);
            d.cmd_pipeline_barrier(
                cb,
                vk::PipelineStageFlags::COMPUTE_SHADER,
                vk::PipelineStageFlags::TRANSFER | vk::PipelineStageFlags::HOST,
                vk::DependencyFlags::empty(),
                &[mb],
                &[],
                &[],
            );
            for rb in readbacks.iter().flatten() {
                if let (dst, Some((img, sh))) = rb {
                    d.cmd_copy_image_to_buffer(
                        cb,
                        *img,
                        vk::ImageLayout::GENERAL,
                        dst.buf,
                        &[copy(sh)],
                    );
                }
            }
            let mb = vk::MemoryBarrier::default()
                .src_access_mask(vk::AccessFlags::TRANSFER_WRITE)
                .dst_access_mask(vk::AccessFlags::HOST_READ);
            d.cmd_pipeline_barrier(
                cb,
                vk::PipelineStageFlags::TRANSFER,
                vk::PipelineStageFlags::HOST,
                vk::DependencyFlags::empty(),
                &[mb],
                &[],
                &[],
            );
            d.end_command_buffer(cb).unwrap();
            let cbs = [cb];
            d.queue_submit(
                self.queue,
                &[vk::SubmitInfo::default().command_buffers(&cbs)],
                vk::Fence::null(),
            )
            .unwrap();
            d.queue_wait_idle(self.queue)
                .map_err(|e| format!("{e:?}"))?;
            let out = readbacks
                .iter()
                .map(|rb| rb.as_ref().map(|(b, _)| self.read(b)))
                .collect();
            let gw = self.read(&guard);
            let g = gw[0];
            let pw = dxbc::spirv::PROBE_WORD as usize;
            if gw[pw] > 0 {
                let regs: Vec<String> = gw[pw + 2..pw + 2 + 4 * 16]
                    .chunks(4)
                    .enumerate()
                    .map(|(k, r)| format!("r{k}={:x?}", r))
                    .collect();
                eprintln!("probe after instruction {}: {}", gw[pw + 1], regs.join(" "));
            }
            if g > 0 {
                let regs: Vec<String> = gw[3..3 + 4 * 16]
                    .chunks(4)
                    .enumerate()
                    .map(|(k, r)| format!("r{k}={:x?}", r))
                    .collect();
                eprintln!(
                    "loop guard: loop #{} ran away; registers {}",
                    gw[2],
                    regs.join(" ")
                );
            }
            d.free_command_buffers(self.pool, &cbs);
            d.destroy_descriptor_pool(dpool, None);
            Ok((out, g))
        }
    }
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

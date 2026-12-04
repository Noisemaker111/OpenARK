//! `vkcheck <dxbc files or dirs>...`: translates every shader and asks the real Vulkan
//! driver to build a pipeline from it, with descriptor layouts, vertex inputs and
//! render target formats taken from the translation. A shader the driver accepts here
//! is one the backend can use; a rejected one is a translator bug, reported by name.
use ash::vk;
use dxbc::spirv::{BindingKind, Translated, Ty};
use std::collections::BTreeMap;
use std::ffi::CStr;
use std::path::{Path, PathBuf};

fn files(p: &Path, out: &mut Vec<PathBuf>) {
    if p.is_dir() {
        for e in std::fs::read_dir(p).into_iter().flatten().flatten() {
            files(&e.path(), out);
        }
    } else if p.extension().is_some_and(|e| e == "dxbc" || e == "bin") {
        out.push(p.to_path_buf());
    }
}

struct Gpu {
    device: ash::Device,
    name: String,
}

fn gpu(entry: &ash::Entry) -> Gpu {
    unsafe {
        let app = vk::ApplicationInfo::default().api_version(vk::API_VERSION_1_3);
        let instance = entry.create_instance(&vk::InstanceCreateInfo::default().application_info(&app), None).unwrap();
        let pds = instance.enumerate_physical_devices().unwrap();
        let pd = *pds
            .iter()
            .find(|&&p| instance.get_physical_device_properties(p).device_type == vk::PhysicalDeviceType::DISCRETE_GPU)
            .unwrap_or(&pds[0]);
        let props = instance.get_physical_device_properties(pd);
        let name = CStr::from_ptr(props.device_name.as_ptr()).to_string_lossy().into_owned();
        let qf = instance
            .get_physical_device_queue_family_properties(pd)
            .iter()
            .position(|q| q.queue_flags.contains(vk::QueueFlags::GRAPHICS | vk::QueueFlags::COMPUTE))
            .unwrap() as u32;
        let features = vk::PhysicalDeviceFeatures::default()
            .geometry_shader(true)
            .sample_rate_shading(true)
            .image_cube_array(true)
            .shader_image_gather_extended(true)
            .shader_storage_image_read_without_format(true)
            .shader_storage_image_write_without_format(true)
            .fragment_stores_and_atomics(true)
            .vertex_pipeline_stores_and_atomics(true)
            .multi_viewport(true);
        let mut v11 = vk::PhysicalDeviceVulkan11Features::default().shader_draw_parameters(true);
        let mut v13 = vk::PhysicalDeviceVulkan13Features::default().dynamic_rendering(true);
        let prio = [1.0];
        let q = [vk::DeviceQueueCreateInfo::default().queue_family_index(qf).queue_priorities(&prio)];
        let info = vk::DeviceCreateInfo::default()
            .queue_create_infos(&q)
            .enabled_features(&features)
            .push_next(&mut v11)
            .push_next(&mut v13);
        let device = instance.create_device(pd, &info, None).unwrap();
        Gpu { device, name }
    }
}

fn descriptor_type(k: BindingKind) -> vk::DescriptorType {
    match k {
        BindingKind::UniformBuffer => vk::DescriptorType::UNIFORM_BUFFER,
        BindingKind::Sampler => vk::DescriptorType::SAMPLER,
        BindingKind::SampledImage => vk::DescriptorType::SAMPLED_IMAGE,
        BindingKind::UniformTexelBuffer => vk::DescriptorType::UNIFORM_TEXEL_BUFFER,
        BindingKind::StorageImage => vk::DescriptorType::STORAGE_IMAGE,
        BindingKind::StorageTexelBuffer => vk::DescriptorType::STORAGE_TEXEL_BUFFER,
        BindingKind::StorageBuffer => vk::DescriptorType::STORAGE_BUFFER,
    }
}

fn format(t: Ty) -> vk::Format {
    match t {
        Ty::F => vk::Format::R32G32B32A32_SFLOAT,
        Ty::I => vk::Format::R32G32B32A32_SINT,
        Ty::U => vk::Format::R32G32B32A32_UINT,
    }
}

fn layout(d: &ash::Device, t: &Translated) -> vk::PipelineLayout {
    let max_set = t.bindings.iter().map(|b| b.set).max().unwrap_or(0);
    let sets: Vec<vk::DescriptorSetLayout> = (0..=max_set)
        .map(|s| {
            let b: Vec<vk::DescriptorSetLayoutBinding> = t
                .bindings
                .iter()
                .filter(|b| b.set == s)
                .map(|b| {
                    vk::DescriptorSetLayoutBinding::default()
                        .binding(b.binding)
                        .descriptor_type(descriptor_type(b.kind))
                        .descriptor_count(1)
                        .stage_flags(vk::ShaderStageFlags::ALL)
                })
                .collect();
            unsafe { d.create_descriptor_set_layout(&vk::DescriptorSetLayoutCreateInfo::default().bindings(&b), None).unwrap() }
        })
        .collect();
    unsafe { d.create_pipeline_layout(&vk::PipelineLayoutCreateInfo::default().set_layouts(&sets), None).unwrap() }
}

fn module(d: &ash::Device, words: &[u32]) -> Result<vk::ShaderModule, vk::Result> {
    unsafe { d.create_shader_module(&vk::ShaderModuleCreateInfo::default().code(words), None) }
}

/// A vertex shader that feeds a pixel shader: position plus one flat/smooth vec4 per
/// pixel shader input location, of the type the pixel shader expects.
fn feeder_vs(inputs: &[(u32, Ty)]) -> Vec<u32> {
    use rspirv::dr::{Builder, Operand};
    use rspirv::spirv;
    let mut b = Builder::new();
    b.set_version(1, 3);
    b.capability(spirv::Capability::Shader);
    b.memory_model(spirv::AddressingModel::Logical, spirv::MemoryModel::GLSL450);
    let void = b.type_void();
    let f = b.type_float(32, None);
    let i = b.type_int(32, 1);
    let u = b.type_int(32, 0);
    let vt = |b: &mut Builder, t: Ty| {
        let s = match t {
            Ty::F => f,
            Ty::I => i,
            Ty::U => u,
        };
        b.type_vector(s, 4)
    };
    let f4 = vt(&mut b, Ty::F);
    let pf4 = b.type_pointer(None, spirv::StorageClass::Output, f4);
    let pos = b.variable(pf4, None, spirv::StorageClass::Output, None);
    b.decorate(pos, spirv::Decoration::BuiltIn, [Operand::BuiltIn(spirv::BuiltIn::Position)]);
    let mut iface = vec![pos];
    let mut outs = vec![];
    for &(loc, t) in inputs {
        let v4 = vt(&mut b, t);
        let p = b.type_pointer(None, spirv::StorageClass::Output, v4);
        let v = b.variable(p, None, spirv::StorageClass::Output, None);
        b.decorate(v, spirv::Decoration::Location, [Operand::LiteralBit32(loc)]);
        if t != Ty::F {
            b.decorate(v, spirv::Decoration::Flat, []);
        }
        iface.push(v);
        outs.push((v, v4));
    }
    let ft = b.type_function(void, []);
    let main = b.begin_function(void, None, spirv::FunctionControl::NONE, ft).unwrap();
    b.begin_block(None).unwrap();
    let z = b.constant_null(f4);
    b.store(pos, z, None, []).unwrap();
    for (v, t) in outs {
        let z = b.constant_null(t);
        b.store(v, z, None, []).unwrap();
    }
    b.ret().unwrap();
    b.end_function().unwrap();
    b.entry_point(spirv::ExecutionModel::Vertex, main, "main", iface);
    use rspirv::binary::Assemble;
    b.module().assemble()
}

fn graphics(d: &ash::Device, t: &Translated, vs: vk::ShaderModule, ps: Option<vk::ShaderModule>) -> Result<(), vk::Result> {
    let main = c"main";
    let mut stages = vec![vk::PipelineShaderStageCreateInfo::default().stage(vk::ShaderStageFlags::VERTEX).module(vs).name(main)];
    if let Some(ps) = ps {
        stages.push(vk::PipelineShaderStageCreateInfo::default().stage(vk::ShaderStageFlags::FRAGMENT).module(ps).name(main));
    }
    let vs_inputs: &[(u32, Ty)] = if ps.is_none() { &t.inputs } else { &[] };
    let vb = [vk::VertexInputBindingDescription::default().binding(0).stride(16 * 16)];
    let attrs: Vec<vk::VertexInputAttributeDescription> = vs_inputs
        .iter()
        .map(|&(loc, ty)| vk::VertexInputAttributeDescription::default().location(loc).binding(0).format(format(ty)).offset(loc * 16))
        .collect();
    let vi = if attrs.is_empty() {
        vk::PipelineVertexInputStateCreateInfo::default()
    } else {
        vk::PipelineVertexInputStateCreateInfo::default().vertex_binding_descriptions(&vb).vertex_attribute_descriptions(&attrs)
    };
    let ia = vk::PipelineInputAssemblyStateCreateInfo::default().topology(vk::PrimitiveTopology::TRIANGLE_LIST);
    let vp = vk::PipelineViewportStateCreateInfo::default().viewport_count(1).scissor_count(1);
    let rs = vk::PipelineRasterizationStateCreateInfo::default().line_width(1.0).rasterizer_discard_enable(ps.is_none());
    let ms = vk::PipelineMultisampleStateCreateInfo::default().rasterization_samples(vk::SampleCountFlags::TYPE_1);
    let color_count = t.outputs.iter().map(|o| o.0 + 1).max().unwrap_or(0);
    let formats: Vec<vk::Format> = (0..color_count)
        .map(|l| t.outputs.iter().find(|o| o.0 == l).map(|o| format(o.1)).unwrap_or(vk::Format::R8G8B8A8_UNORM))
        .collect();
    let blends: Vec<vk::PipelineColorBlendAttachmentState> = formats
        .iter()
        .map(|_| vk::PipelineColorBlendAttachmentState::default().color_write_mask(vk::ColorComponentFlags::RGBA))
        .collect();
    let cb = vk::PipelineColorBlendStateCreateInfo::default().attachments(&blends);
    let ds = vk::PipelineDepthStencilStateCreateInfo::default();
    let dynamic = [vk::DynamicState::VIEWPORT, vk::DynamicState::SCISSOR];
    let dy = vk::PipelineDynamicStateCreateInfo::default().dynamic_states(&dynamic);
    let mut rendering = vk::PipelineRenderingCreateInfo::default()
        .color_attachment_formats(if ps.is_some() { &formats } else { &[] })
        .depth_attachment_format(vk::Format::D32_SFLOAT);
    let pl = layout(d, t);
    let info = vk::GraphicsPipelineCreateInfo::default()
        .stages(&stages)
        .vertex_input_state(&vi)
        .input_assembly_state(&ia)
        .viewport_state(&vp)
        .rasterization_state(&rs)
        .multisample_state(&ms)
        .depth_stencil_state(&ds)
        .color_blend_state(&cb)
        .dynamic_state(&dy)
        .layout(pl)
        .push_next(&mut rendering);
    unsafe { d.create_graphics_pipelines(vk::PipelineCache::null(), &[info], None) }.map(|_| ()).map_err(|e| e.1)
}

fn compute(d: &ash::Device, t: &Translated, m: vk::ShaderModule) -> Result<(), vk::Result> {
    let stage = vk::PipelineShaderStageCreateInfo::default().stage(vk::ShaderStageFlags::COMPUTE).module(m).name(c"main");
    let info = vk::ComputePipelineCreateInfo::default().stage(stage).layout(layout(d, t));
    unsafe { d.create_compute_pipelines(vk::PipelineCache::null(), &[info], None) }.map(|_| ()).map_err(|e| e.1)
}

fn main() {
    let mut paths = vec![];
    for a in std::env::args().skip(1) {
        files(Path::new(&a), &mut paths);
    }
    let entry = unsafe { ash::Entry::load().expect("vulkan-1.dll") };
    let g = gpu(&entry);
    let d = &g.device;
    let mut seen = std::collections::HashSet::new();
    let mut ok: BTreeMap<&str, usize> = BTreeMap::new();
    let mut bad: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for p in &paths {
        let bytes = std::fs::read(p).unwrap();
        let mut at = 0;
        while let Some(i) = bytes[at..].windows(4).position(|w| w == b"DXBC") {
            let start = at + i;
            at = start + 4;
            let Some(len) = dxbc::container_len(&bytes[start..]) else { continue };
            let blob = &bytes[start..start + len];
            at = start + len;
            if !seen.insert(blob.to_vec()) {
                continue;
            }
            let h = blob.iter().fold(0xcbf29ce484222325u64, |h, &b| (h ^ b as u64).wrapping_mul(0x100000001b3));
            let t = match dxbc::spirv::translate(blob) {
                Ok(t) => t,
                Err(e) => {
                    bad.entry(format!("translate: {}", e.0)).or_default().push(format!("{h:016x}"));
                    continue;
                }
            };
            let stage = dxbc::STAGES[t.stage];
            let r = module(d, &t.words).and_then(|m| match t.stage {
                5 => compute(d, &t, m),
                1 => graphics(d, &t, m, None),
                0 => {
                    let vs = module(d, &feeder_vs(&t.inputs))?;
                    graphics(d, &t, vs, Some(m))
                }
                _ => Err(vk::Result::ERROR_FEATURE_NOT_PRESENT),
            });
            match r {
                Ok(()) => *ok.entry(stage).or_default() += 1,
                Err(e) => bad.entry(format!("{stage}: {e:?}")).or_default().push(format!("{h:016x}")),
            }
        }
    }
    println!("{}: driver accepted {:?}", g.name, ok);
    for (k, v) in &bad {
        println!("  {k}: {} (e.g. {})", v.len(), v[0]);
    }
}

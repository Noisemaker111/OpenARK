//! Shaders (DXBC in, translated once) and pipelines. A pipeline's descriptor set N is
//! D3D stage N's slots (pixel 0, vertex 1, geometry 2; compute 0), as the translator
//! numbers them.
use crate::{Device, Result, err};
use ash::vk;
use dxbc::spirv::{BindingKind, Options, Translated};
use std::sync::Arc;

pub struct Shader {
    device: Arc<Device>,
    pub module: vk::ShaderModule,
    pub translated: Translated,
    pub(crate) set_layout: vk::DescriptorSetLayout,
    pub hash: u64,
}

pub(crate) fn descriptor_type(k: BindingKind) -> vk::DescriptorType {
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

impl Shader {
    /// Translates a DXBC container (as the game hands it over) and builds its module.
    pub fn new(device: &Arc<Device>, dxbc: &[u8], opts: Options) -> Result<Arc<Shader>> {
        let translated = dxbc::spirv::translate_with(dxbc, opts).map_err(|e| e.0)?;
        Self::from_translated(device, translated, dxbc::hash(dxbc))
    }

    pub fn from_translated(device: &Arc<Device>, translated: Translated, hash: u64) -> Result<Arc<Shader>> {
        let d = &device.raw;
        unsafe {
            let module = d.create_shader_module(&vk::ShaderModuleCreateInfo::default().code(&translated.words), None).map_err(err)?;
            let bindings: Vec<vk::DescriptorSetLayoutBinding> = translated
                .bindings
                .iter()
                .map(|b| vk::DescriptorSetLayoutBinding::default().binding(b.binding).descriptor_type(descriptor_type(b.kind)).descriptor_count(1).stage_flags(vk::ShaderStageFlags::ALL))
                .collect();
            let set_layout = d.create_descriptor_set_layout(&vk::DescriptorSetLayoutCreateInfo::default().bindings(&bindings), None).map_err(err)?;
            Ok(Arc::new(Shader { device: device.clone(), module, translated, set_layout, hash }))
        }
    }

    pub fn stage(&self) -> usize {
        self.translated.stage
    }
}

impl Drop for Shader {
    fn drop(&mut self) {
        unsafe {
            self.device.raw.destroy_shader_module(self.module, None);
            self.device.raw.destroy_descriptor_set_layout(self.set_layout, None);
        }
    }
}

fn empty_layout(device: &Device) -> Result<vk::DescriptorSetLayout> {
    unsafe { device.raw.create_descriptor_set_layout(&vk::DescriptorSetLayoutCreateInfo::default(), None).map_err(err) }
}

pub struct ComputePipeline {
    device: Arc<Device>,
    pub shader: Arc<Shader>,
    pub(crate) layout: vk::PipelineLayout,
    pub(crate) raw: vk::Pipeline,
}

impl ComputePipeline {
    pub fn new(device: &Arc<Device>, shader: &Arc<Shader>) -> Result<Arc<ComputePipeline>> {
        let d = &device.raw;
        unsafe {
            let layout = d.create_pipeline_layout(&vk::PipelineLayoutCreateInfo::default().set_layouts(&[shader.set_layout]), None).map_err(err)?;
            let stage = vk::PipelineShaderStageCreateInfo::default().stage(vk::ShaderStageFlags::COMPUTE).module(shader.module).name(c"main");
            let raw = match d.create_compute_pipelines(vk::PipelineCache::null(), &[vk::ComputePipelineCreateInfo::default().stage(stage).layout(layout)], None) {
                Ok(p) => p[0],
                Err((_, e)) => {
                    d.destroy_pipeline_layout(layout, None);
                    return Err(err(e));
                }
            };
            Ok(Arc::new(ComputePipeline { device: device.clone(), shader: shader.clone(), layout, raw }))
        }
    }
}

impl Drop for ComputePipeline {
    fn drop(&mut self) {
        unsafe {
            self.device.raw.destroy_pipeline(self.raw, None);
            self.device.raw.destroy_pipeline_layout(self.layout, None);
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct VertexBinding {
    pub binding: u32,
    pub stride: u32,
    pub per_instance: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct VertexAttribute {
    pub location: u32,
    pub binding: u32,
    pub format: vk::Format,
    pub offset: u32,
}

/// D3D11 rasterizer state.
#[derive(Clone, Copy, Debug)]
pub struct Raster {
    pub cull: vk::CullModeFlags,
    /// D3D FrontCounterClockwise.
    pub front_ccw: bool,
    pub wireframe: bool,
    pub depth_bias: f32,
    pub depth_bias_clamp: f32,
    pub slope_bias: f32,
    pub depth_clip: bool,
    /// No pixel stage at all (stream-out style runs).
    pub discard: bool,
}

impl Default for Raster {
    fn default() -> Raster {
        Raster { cull: vk::CullModeFlags::BACK, front_ccw: false, wireframe: false, depth_bias: 0.0, depth_bias_clamp: 0.0, slope_bias: 0.0, depth_clip: true, discard: false }
    }
}

/// D3D11 depth-stencil state.
#[derive(Clone, Copy, Debug, Default)]
pub struct DepthStencil {
    pub test: bool,
    pub write: bool,
    pub compare: vk::CompareOp,
    pub stencil: bool,
    pub front: vk::StencilOpState,
    pub back: vk::StencilOpState,
}

pub struct GraphicsDesc {
    pub vs: Arc<Shader>,
    pub gs: Option<Arc<Shader>>,
    pub ps: Option<Arc<Shader>>,
    pub bindings: Vec<VertexBinding>,
    pub attributes: Vec<VertexAttribute>,
    pub topology: vk::PrimitiveTopology,
    pub raster: Raster,
    pub depth: DepthStencil,
    /// One per color target, in slot order.
    pub blend: Vec<vk::PipelineColorBlendAttachmentState>,
    pub alpha_to_coverage: bool,
    pub color_formats: Vec<vk::Format>,
    pub depth_format: vk::Format,
    pub samples: vk::SampleCountFlags,
}

pub struct GraphicsPipeline {
    device: Arc<Device>,
    pub vs: Arc<Shader>,
    pub gs: Option<Arc<Shader>>,
    pub ps: Option<Arc<Shader>>,
    pub(crate) layout: vk::PipelineLayout,
    /// Sets no shader uses (owned here).
    empty: vk::DescriptorSetLayout,
    pub(crate) raw: vk::Pipeline,
    pub color_formats: Vec<vk::Format>,
    pub depth_format: vk::Format,
}

impl GraphicsPipeline {
    pub fn new(device: &Arc<Device>, g: &GraphicsDesc) -> Result<Arc<GraphicsPipeline>> {
        let d = &device.raw;
        unsafe {
            let empty = empty_layout(device)?;
            let sets = [g.ps.as_ref().map(|s| s.set_layout).unwrap_or(empty), g.vs.set_layout, g.gs.as_ref().map(|s| s.set_layout).unwrap_or(empty)];
            let n = if g.gs.is_some() { 3 } else { 2 };
            let layout = d.create_pipeline_layout(&vk::PipelineLayoutCreateInfo::default().set_layouts(&sets[..n]), None).map_err(err)?;
            let mut stages = vec![vk::PipelineShaderStageCreateInfo::default().stage(vk::ShaderStageFlags::VERTEX).module(g.vs.module).name(c"main")];
            if let Some(gs) = &g.gs {
                stages.push(vk::PipelineShaderStageCreateInfo::default().stage(vk::ShaderStageFlags::GEOMETRY).module(gs.module).name(c"main"));
            }
            if let Some(ps) = &g.ps {
                stages.push(vk::PipelineShaderStageCreateInfo::default().stage(vk::ShaderStageFlags::FRAGMENT).module(ps.module).name(c"main"));
            }
            let vb: Vec<vk::VertexInputBindingDescription> = g
                .bindings
                .iter()
                .map(|b| {
                    vk::VertexInputBindingDescription::default()
                        .binding(b.binding)
                        .stride(b.stride)
                        .input_rate(if b.per_instance { vk::VertexInputRate::INSTANCE } else { vk::VertexInputRate::VERTEX })
                })
                .collect();
            let va: Vec<vk::VertexInputAttributeDescription> =
                g.attributes.iter().map(|a| vk::VertexInputAttributeDescription::default().location(a.location).binding(a.binding).format(a.format).offset(a.offset)).collect();
            let vi = vk::PipelineVertexInputStateCreateInfo::default().vertex_binding_descriptions(&vb).vertex_attribute_descriptions(&va);
            let ia = vk::PipelineInputAssemblyStateCreateInfo::default().topology(g.topology);
            let vp = vk::PipelineViewportStateCreateInfo::default().viewport_count(1).scissor_count(1);
            let r = g.raster;
            // The context flips every viewport (negative height) so clip space matches
            // D3D; with that flip D3D's clockwise front faces stay clockwise.
            let rs = vk::PipelineRasterizationStateCreateInfo::default()
                .line_width(1.0)
                .cull_mode(r.cull)
                .front_face(if r.front_ccw { vk::FrontFace::COUNTER_CLOCKWISE } else { vk::FrontFace::CLOCKWISE })
                .polygon_mode(if r.wireframe { vk::PolygonMode::LINE } else { vk::PolygonMode::FILL })
                .depth_bias_enable(r.depth_bias != 0.0 || r.slope_bias != 0.0)
                .depth_bias_constant_factor(r.depth_bias)
                .depth_bias_clamp(r.depth_bias_clamp)
                .depth_bias_slope_factor(r.slope_bias)
                .depth_clamp_enable(!r.depth_clip)
                .rasterizer_discard_enable(r.discard);
            let ms = vk::PipelineMultisampleStateCreateInfo::default().rasterization_samples(g.samples).alpha_to_coverage_enable(g.alpha_to_coverage);
            let ds = vk::PipelineDepthStencilStateCreateInfo::default()
                .depth_test_enable(g.depth.test)
                .depth_write_enable(g.depth.write)
                .depth_compare_op(g.depth.compare)
                .stencil_test_enable(g.depth.stencil)
                .front(g.depth.front)
                .back(g.depth.back);
            let cb = vk::PipelineColorBlendStateCreateInfo::default().attachments(&g.blend);
            let dynamic = [vk::DynamicState::VIEWPORT, vk::DynamicState::SCISSOR, vk::DynamicState::BLEND_CONSTANTS, vk::DynamicState::STENCIL_REFERENCE];
            let dy = vk::PipelineDynamicStateCreateInfo::default().dynamic_states(&dynamic);
            let mut rendering = vk::PipelineRenderingCreateInfo::default().color_attachment_formats(&g.color_formats).depth_attachment_format(g.depth_format);
            if crate::resource::aspect_of(g.depth_format).contains(vk::ImageAspectFlags::STENCIL) {
                rendering = rendering.stencil_attachment_format(g.depth_format);
            }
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
                .layout(layout)
                .push_next(&mut rendering);
            let raw = match d.create_graphics_pipelines(vk::PipelineCache::null(), &[info], None) {
                Ok(p) => p[0],
                Err((_, e)) => {
                    d.destroy_pipeline_layout(layout, None);
                    d.destroy_descriptor_set_layout(empty, None);
                    return Err(err(e));
                }
            };
            Ok(Arc::new(GraphicsPipeline {
                device: device.clone(),
                vs: g.vs.clone(),
                gs: g.gs.clone(),
                ps: g.ps.clone(),
                layout,
                empty,
                raw,
                color_formats: g.color_formats.clone(),
                depth_format: g.depth_format,
            }))
        }
    }

    /// The shaders by descriptor set number.
    pub(crate) fn stages(&self) -> [Option<&Arc<Shader>>; 3] {
        [self.ps.as_ref(), Some(&self.vs), self.gs.as_ref()]
    }
}

impl Drop for GraphicsPipeline {
    fn drop(&mut self) {
        unsafe {
            self.device.raw.destroy_pipeline(self.raw, None);
            self.device.raw.destroy_pipeline_layout(self.layout, None);
            self.device.raw.destroy_descriptor_set_layout(self.empty, None);
        }
    }
}

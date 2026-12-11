//! Vulkan side of the comparison, run through the renderer's own Vulkan core (`vkrhi`):
//! every shader check also exercises its resources, slot bindings, pipelines and
//! submission. Builds resources from a `Resource` list, runs the translated shader,
//! and reads every writable resource back.
use crate::{Draw, Resource, Shape};
use dxbc::spirv::{BINDING_CAPTURE, BINDING_LOOP_GUARD, BINDING_UAV, BindingKind, Translated, Ty};
use std::cell::RefCell;
use std::sync::Arc;
use vkrhi::context::Target;
use vkrhi::pipeline::{DepthStencil, Raster};
use vkrhi::{Buffer, ComputePipeline, Context, Device, GraphicsDesc, GraphicsPipeline, Memory, Sampler, Shader, Stage, Texture, TextureDesc, VertexAttribute, VertexBinding, View, vk};

pub struct Vk {
    device: Arc<Device>,
    ctx: RefCell<Context>,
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

fn bytes(w: &[u32]) -> Vec<u8> {
    w.iter().flat_map(|x| x.to_le_bytes()).collect()
}

/// Where a writable resource's contents come back from after the run.
enum Readback {
    /// A CPU-visible buffer the shader wrote directly.
    Buffer(Arc<Buffer>),
    /// A texture, copied into this buffer.
    Texture(Arc<Texture>, Arc<Buffer>),
}

struct Bound {
    readbacks: Vec<Option<Readback>>,
    guard: Arc<Buffer>,
    capture: Option<Arc<Buffer>>,
}

fn view_kind(dim: u32) -> vk::ImageViewType {
    match dim {
        2 => vk::ImageViewType::TYPE_1D,
        9 => vk::ImageViewType::TYPE_2D_ARRAY,
        5 => vk::ImageViewType::TYPE_3D,
        6 => vk::ImageViewType::CUBE,
        8 => vk::ImageViewType::TYPE_2D_ARRAY,
        10 => vk::ImageViewType::CUBE_ARRAY,
        _ => vk::ImageViewType::TYPE_2D,
    }
}

impl Vk {
    pub fn new() -> Vk {
        let device = Arc::new(Device::new().expect("vulkan device"));
        let ctx = RefCell::new(Context::new(&device).expect("vulkan context"));
        Vk { device, ctx }
    }

    /// Creates every resource, binds it to its D3D slot on `stage`, and adds the
    /// loop-guard and output-capture buffers the translation asks for.
    fn bind(&self, ctx: &mut Context, stage: Stage, t: &Translated, resources: &[Resource], capture_size: u64) -> Result<Bound, String> {
        let dev = &self.device;
        ctx.clear_bindings();
        let mut readbacks = vec![];
        for r in resources {
            let is_uav = r.binding >= BINDING_UAV;
            let size = (r.data.len() * 4) as u64;
            match r.kind {
                BindingKind::UniformBuffer => {
                    let b = Buffer::with_data(dev, &bytes(&r.data))?;
                    ctx.set_constant_buffer(stage, r.slot, Some((b, 0, size)));
                    readbacks.push(None);
                }
                BindingKind::StorageBuffer => {
                    let b = Buffer::with_data(dev, &bytes(&r.data))?;
                    let v = View::range(&b, 0, size);
                    if is_uav { ctx.set_uav(stage, r.slot, Some(v)) } else { ctx.set_srv(stage, r.slot, Some(v)) }
                    readbacks.push(r.writable.then_some(Readback::Buffer(b)));
                }
                BindingKind::UniformTexelBuffer | BindingKind::StorageTexelBuffer => {
                    let b = Buffer::with_data(dev, &bytes(&r.data))?;
                    let v = View::texel(&b, format(r.ty, r.components), 0, size)?;
                    if is_uav { ctx.set_uav(stage, r.slot, Some(v)) } else { ctx.set_srv(stage, r.slot, Some(v)) }
                    readbacks.push(r.writable.then_some(Readback::Buffer(b)));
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
                    ctx.set_sampler(stage, r.slot, Some(Sampler::new(dev, &info)?));
                    readbacks.push(None);
                }
                BindingKind::SampledImage if matches!(r.dim, 4 | 9) => {
                    let tex = self.ms_texture(ctx, r)?;
                    ctx.set_srv(stage, r.slot, Some(tex.view()?));
                    readbacks.push(None);
                }
                BindingKind::SampledImage | BindingKind::StorageImage => {
                    let sh: Shape = r.shape;
                    let f = format(r.ty, r.components);
                    let desc = TextureDesc {
                        kind: view_kind(r.dim),
                        width: sh.w,
                        height: sh.h,
                        depth: sh.d,
                        layers: sh.layers,
                        mips: 1,
                        samples: vk::SampleCountFlags::TYPE_1,
                        format: f,
                        usage: vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::STORAGE,
                    };
                    let tex = Texture::new(dev, desc)?;
                    let staging = Buffer::with_data(dev, &bytes(&r.data))?;
                    ctx.upload_texture(&tex, 0, 0, sh.layers, &staging, 0)?;
                    let v = tex.view()?;
                    if is_uav { ctx.set_uav(stage, r.slot, Some(v)) } else { ctx.set_srv(stage, r.slot, Some(v)) }
                    readbacks.push(r.writable.then(|| Buffer::new(dev, size, Memory::Readback).map(|b| Readback::Texture(tex, b))).transpose()?);
                }
            }
        }
        let guard = Buffer::new(dev, 8192, Memory::Readback)?;
        if t.bindings.iter().any(|b| b.binding == BINDING_LOOP_GUARD) {
            ctx.set_extra(stage, BINDING_LOOP_GUARD, guard.clone());
        }
        let mut capture = None;
        if t.bindings.iter().any(|b| b.binding == BINDING_CAPTURE) {
            let c = Buffer::new(dev, capture_size.max(16), Memory::Readback)?;
            ctx.set_extra(stage, BINDING_CAPTURE, c.clone());
            capture = Some(c);
        }
        Ok(Bound { readbacks, guard, capture })
    }

    /// Copies writable textures out, submits, waits, and returns every writable
    /// resource's contents and the loop-guard count.
    fn finish(&self, ctx: &mut Context, b: &Bound) -> Result<(Vec<Option<Vec<u32>>>, u32), String> {
        for rb in b.readbacks.iter().flatten() {
            if let Readback::Texture(tex, dst) = rb {
                ctx.read_texture(tex, 0, 0, tex.desc.layers, dst)?;
            }
        }
        ctx.flush()?;
        let out = b
            .readbacks
            .iter()
            .map(|rb| {
                rb.as_ref().map(|rb| match rb {
                    Readback::Buffer(x) | Readback::Texture(_, x) => x.read_u32(),
                })
            })
            .collect();
        let gw = b.guard.read_u32();
        let pw = dxbc::spirv::PROBE_WORD as usize;
        if gw[pw] > 0 {
            eprintln!("probe after instruction {}: {}", gw[pw + 1], regs(&gw[pw + 2..]));
        }
        if gw[0] > 0 {
            eprintln!("loop guard: loop #{} ran away; registers {}", gw[2], regs(&gw[3..]));
        }
        Ok((out, gw[0]))
    }

    /// Runs a compute shader once (one thread group). Returns the contents of every
    /// writable resource, in `resources` order (None for read-only ones), and the
    /// loop-guard count.
    pub fn run_compute(&self, t: &Translated, resources: &[Resource]) -> Result<(Vec<Option<Vec<u32>>>, u32), String> {
        let ctx = &mut *self.ctx.borrow_mut();
        let shader = Shader::from_translated(&self.device, t.clone(), 0)?;
        let pipe = ComputePipeline::new(&self.device, &shader)?;
        let b = self.bind(ctx, Stage::Compute, t, resources, 0)?;
        ctx.set_compute_pipeline(&pipe);
        ctx.dispatch(1, 1, 1)?;
        self.finish(ctx, &b)
    }

    /// A 4x multisampled texture filled by drawing `crate::ms_fill` into each layer,
    /// the same draws the D3D11 side makes.
    fn ms_texture(&self, ctx: &mut Context, r: &Resource) -> Result<Arc<Texture>, String> {
        let dev = &self.device;
        let sh = r.shape;
        let f = format(r.ty, r.components);
        let kind = if r.dim == 9 { vk::ImageViewType::TYPE_2D_ARRAY } else { vk::ImageViewType::TYPE_2D };
        let tex = Texture::new(
            dev,
            TextureDesc {
                kind,
                width: sh.w,
                height: sh.h,
                depth: 1,
                layers: sh.layers,
                mips: 1,
                samples: vk::SampleCountFlags::TYPE_4,
                format: f,
                usage: vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::COLOR_ATTACHMENT,
            },
        )?;
        for l in 0..sh.layers {
            let (vs, ps) = crate::ms_fill(r.ty, l);
            let vsh = Shader::new(dev, &vs, Default::default())?;
            let psh = Shader::new(dev, &ps, Default::default())?;
            let pipe = GraphicsPipeline::new(
                dev,
                &GraphicsDesc {
                    vs: vsh,
                    gs: None,
                    ps: Some(psh),
                    bindings: vec![],
                    attributes: vec![],
                    topology: vk::PrimitiveTopology::TRIANGLE_LIST,
                    raster: Raster { cull: vk::CullModeFlags::NONE, ..Default::default() },
                    depth: DepthStencil::default(),
                    blend: vec![vk::PipelineColorBlendAttachmentState::default().color_write_mask(vk::ColorComponentFlags::RGBA)],
                    alpha_to_coverage: false,
                    color_formats: vec![f],
                    depth_format: vk::Format::UNDEFINED,
                    samples: vk::SampleCountFlags::TYPE_4,
                },
            )?;
            let view = tex.view_of(vk::ImageViewType::TYPE_2D, f, 0, 1, l, 1)?;
            ctx.begin_rendering(&[Some(Target { view, clear: None })], None, (sh.w, sh.h))?;
            ctx.set_graphics_pipeline(&pipe);
            ctx.set_viewport(0.0, 0.0, sh.w as f32, sh.h as f32, 0.0, 1.0);
            ctx.set_scissor(0, 0, sh.w, sh.h);
            ctx.draw(3, 1, 0, 0)?;
            ctx.end_rendering();
        }
        Ok(tex)
    }

    /// Draws one full-screen triangle: `vs` (the translated feeder) into the
    /// translated pixel shader `ps`. Returns writable resources, render targets in
    /// `draw.targets` order, the depth buffer if the shader writes depth, and the
    /// loop-guard count.
    pub fn run_pixel(&self, vs: &Translated, ps: &Translated, resources: &[Resource], draw: &Draw) -> Result<(Vec<Option<Vec<u32>>>, Vec<Vec<u32>>, Option<Vec<u32>>, u32), String> {
        let ctx = &mut *self.ctx.borrow_mut();
        let dev = &self.device;
        let vsh = Shader::from_translated(dev, vs.clone(), 0)?;
        let psh = Shader::from_translated(dev, ps.clone(), 0)?;
        let count = draw.targets.iter().map(|t| t.0 + 1).max().unwrap_or(0);
        let color_formats: Vec<vk::Format> = (0..count).map(|l| draw.targets.iter().find(|t| t.0 == l).map(|t| format(t.1, 4)).unwrap_or(vk::Format::UNDEFINED)).collect();
        let blend = color_formats.iter().map(|_| vk::PipelineColorBlendAttachmentState::default().color_write_mask(vk::ColorComponentFlags::RGBA)).collect();
        let depth_format = if draw.depth { vk::Format::D32_SFLOAT } else { vk::Format::UNDEFINED };
        let pipe = GraphicsPipeline::new(
            dev,
            &GraphicsDesc {
                vs: vsh,
                gs: None,
                ps: Some(psh),
                bindings: vec![],
                attributes: vec![],
                topology: vk::PrimitiveTopology::TRIANGLE_LIST,
                raster: Raster { cull: vk::CullModeFlags::NONE, ..Default::default() },
                depth: DepthStencil { test: draw.depth, write: draw.depth, compare: vk::CompareOp::ALWAYS, ..Default::default() },
                blend,
                alpha_to_coverage: false,
                color_formats,
                depth_format,
                samples: vk::SampleCountFlags::TYPE_1,
            },
        )?;
        let b = self.bind(ctx, Stage::Pixel, ps, resources, 0)?;
        let (w, h) = (draw.w, draw.h);
        let mut targets: Vec<Option<Target>> = (0..count).map(|_| None).collect();
        let mut textures = vec![];
        for &(slot, ty) in &draw.targets {
            let tex = Texture::new(dev, TextureDesc::d2(w, h, format(ty, 4), vk::ImageUsageFlags::COLOR_ATTACHMENT))?;
            let clear = match ty {
                Ty::F => vk::ClearColorValue { float32: [-12345.0; 4] },
                Ty::U => vk::ClearColorValue { uint32: [51966; 4] },
                Ty::I => vk::ClearColorValue { int32: [51966; 4] },
            };
            targets[slot as usize] = Some(Target { view: tex.view()?, clear: Some(vk::ClearValue { color: clear }) });
            textures.push(tex);
        }
        let depth = if draw.depth { Some(Texture::new(dev, TextureDesc::d2(w, h, vk::Format::D32_SFLOAT, vk::ImageUsageFlags::DEPTH_STENCIL_ATTACHMENT))?) } else { None };
        let depth_target = match &depth {
            Some(t) => Some(Target { view: t.view()?, clear: Some(vk::ClearValue { depth_stencil: vk::ClearDepthStencilValue { depth: 1.0, stencil: 0 } }) }),
            None => None,
        };
        ctx.begin_rendering(&targets, depth_target, (w, h))?;
        ctx.set_graphics_pipeline(&pipe);
        ctx.set_viewport(0.0, 0.0, w as f32, h as f32, 0.0, 1.0);
        ctx.set_scissor(0, 0, w, h);
        ctx.draw(3, 1, 0, 0)?;
        ctx.end_rendering();
        let mut rt_out = vec![];
        for tex in &textures {
            let buf = Buffer::new(dev, (w * h * 16) as u64, Memory::Readback)?;
            ctx.read_texture(tex, 0, 0, 1, &buf)?;
            rt_out.push(buf);
        }
        let depth_out = match &depth {
            Some(t) => {
                let buf = Buffer::new(dev, (w * h * 4) as u64, Memory::Readback)?;
                ctx.read_texture(t, 0, 0, 1, &buf)?;
                Some(buf)
            }
            None => None,
        };
        let (out, guard) = self.finish(ctx, &b)?;
        Ok((out, rt_out.iter().map(|b| b.read_u32()).collect(), depth_out.map(|b| b.read_u32()), guard))
    }

    /// Runs a vertex shader over `count` vertices (a point list, rasterizer off) fed
    /// from `vertices` (16 bytes per input register, `regs_in` registers per vertex).
    /// Returns writable resources, the captured output registers, and the loop-guard
    /// count.
    pub fn run_vertex(&self, t: &Translated, resources: &[Resource], vertices: &[u32], regs_in: u32, count: u32, regs_out: u32, first_instance: u32) -> Result<(Vec<Option<Vec<u32>>>, Vec<u32>, u32), String> {
        let ctx = &mut *self.ctx.borrow_mut();
        let dev = &self.device;
        let vsh = Shader::from_translated(dev, t.clone(), 0)?;
        let stride = regs_in.max(1) * 16;
        let pipe = GraphicsPipeline::new(
            dev,
            &GraphicsDesc {
                vs: vsh,
                gs: None,
                ps: None,
                bindings: vec![VertexBinding { binding: 0, stride, per_instance: false }],
                attributes: t.inputs.iter().map(|&(loc, ty)| VertexAttribute { location: loc, binding: 0, format: format(ty, 4), offset: loc * 16 }).collect(),
                topology: vk::PrimitiveTopology::POINT_LIST,
                raster: Raster { discard: true, ..Default::default() },
                depth: DepthStencil::default(),
                blend: vec![],
                alpha_to_coverage: false,
                color_formats: vec![],
                depth_format: vk::Format::UNDEFINED,
                samples: vk::SampleCountFlags::TYPE_1,
            },
        )?;
        let b = self.bind(ctx, Stage::Vertex, t, resources, (count * regs_out * 16) as u64)?;
        let vbuf = Buffer::with_data(dev, &bytes(if vertices.is_empty() { &[0; 4] } else { vertices }))?;
        ctx.begin_rendering(&[], None, (1, 1))?;
        ctx.set_graphics_pipeline(&pipe);
        ctx.set_vertex_buffer(0, &vbuf, 0);
        ctx.set_viewport(0.0, 0.0, 1.0, 1.0, 0.0, 1.0);
        ctx.set_scissor(0, 0, 1, 1);
        ctx.draw(count, 1, 0, first_instance)?;
        ctx.end_rendering();
        let (out, guard) = self.finish(ctx, &b)?;
        let cap = b.capture.as_ref().map(|c| c.read_u32()).unwrap_or_default();
        Ok((out, cap, guard))
    }
}

fn regs(w: &[u32]) -> String {
    w[..4 * 16].chunks(4).enumerate().map(|(k, r)| format!("r{k}={:x?}", r)).collect::<Vec<_>>().join(" ")
}

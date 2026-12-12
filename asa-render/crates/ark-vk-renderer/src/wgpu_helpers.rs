//! Shared wgpu constructors (`pub(crate)`): bind-group-layout entry builders,
//! pipeline-layout / bind-group-layout shortcuts, and a concise render-pipeline
//! builder. Single home for the literals previously hand-spelled in
//! `backend/helpers.rs` and `live/pipelines/`.

pub(crate) fn uniform_entry(binding: u32, visibility: wgpu::ShaderStages) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility,
        ty: wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Uniform,
            has_dynamic_offset: false,
            min_binding_size: None,
        },
        count: None,
    }
}

pub(crate) fn storage_ro_entry(binding: u32, visibility: wgpu::ShaderStages) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility,
        ty: wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Storage { read_only: true },
            has_dynamic_offset: false,
            min_binding_size: None,
        },
        count: None,
    }
}

pub(crate) fn depth_tex_entry(binding: u32, visibility: wgpu::ShaderStages) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility,
        ty: wgpu::BindingType::Texture {
            sample_type: wgpu::TextureSampleType::Depth,
            view_dimension: wgpu::TextureViewDimension::D2,
            multisampled: false,
        },
        count: None,
    }
}

pub(crate) fn float_tex_entry(binding: u32, visibility: wgpu::ShaderStages) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility,
        ty: wgpu::BindingType::Texture {
            sample_type: wgpu::TextureSampleType::Float { filterable: true },
            view_dimension: wgpu::TextureViewDimension::D2,
            multisampled: false,
        },
        count: None,
    }
}

pub(crate) fn cmp_sampler_entry(binding: u32, visibility: wgpu::ShaderStages) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility,
        ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Comparison),
        count: None,
    }
}

pub(crate) fn filt_sampler_entry(binding: u32, visibility: wgpu::ShaderStages) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility,
        ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
        count: None,
    }
}

/// Creates a bind group layout from `entries` under `label`.
pub(crate) fn bgl(device: &wgpu::Device, label: &str, entries: &[wgpu::BindGroupLayoutEntry]) -> wgpu::BindGroupLayout {
    device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some(label),
        entries,
    })
}

/// Creates a pipeline layout binding `bgls` (in group order) under `label`.
pub(crate) fn layout(device: &wgpu::Device, label: &str, bgls: &[&wgpu::BindGroupLayout]) -> wgpu::PipelineLayout {
    let layouts: Vec<Option<&wgpu::BindGroupLayout>> = bgls.iter().map(|b| Some(*b)).collect();
    device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some(label),
        bind_group_layouts: &layouts,
        immediate_size: 0,
    })
}

type Frag<'a> = (
    &'a str,
    Option<(wgpu::TextureFormat, Option<wgpu::BlendState>, wgpu::ColorWrites)>,
);

/// Concise render-pipeline builder: vertex-only by default, optional fragment
/// stage (empty-target or single color target), optional depth state, and
/// optional primitive state. Mirrors the descriptor defaults hand-spelled at
/// every `create_render_pipeline` call site (`Default::default()` everywhere
/// else, `multiview_mask: None`, `cache: None`).
pub(crate) struct Pipe<'a> {
    label: &'a str,
    layout: &'a wgpu::PipelineLayout,
    module: &'a wgpu::ShaderModule,
    vs_entry: &'a str,
    buffers: &'a [Option<wgpu::VertexBufferLayout<'a>>],
    frag: Option<Frag<'a>>,
    depth: Option<wgpu::DepthStencilState>,
    primitive: wgpu::PrimitiveState,
}

pub(crate) fn pipe<'a>(
    label: &'a str,
    layout: &'a wgpu::PipelineLayout,
    module: &'a wgpu::ShaderModule,
    vs_entry: &'a str,
    buffers: &'a [Option<wgpu::VertexBufferLayout<'a>>],
) -> Pipe<'a> {
    Pipe {
        label,
        layout,
        module,
        vs_entry,
        buffers,
        frag: None,
        depth: None,
        primitive: wgpu::PrimitiveState::default(),
    }
}

impl<'a> Pipe<'a> {
    /// Fragment stage with ZERO color targets (depth-only cutout passes).
    pub(crate) fn frag_empty(mut self, fs_entry: &'a str) -> Self {
        self.frag = Some((fs_entry, None));
        self
    }

    /// Fragment stage writing one color target (`blend: None`, `ALL` writes).
    pub(crate) fn frag(mut self, fs_entry: &'a str, format: wgpu::TextureFormat) -> Self {
        self.frag = Some((fs_entry, Some((format, None, wgpu::ColorWrites::ALL))));
        self
    }

    /// Fragment stage writing one color target with `blend: None` and explicit write-mask.
    pub(crate) fn frag_write(
        mut self,
        fs_entry: &'a str,
        format: wgpu::TextureFormat,
        write_mask: wgpu::ColorWrites,
    ) -> Self {
        self.frag = Some((fs_entry, Some((format, None, write_mask))));
        self
    }

    /// Fragment stage writing one color target with explicit blend/write-mask.
    pub(crate) fn frag_blend(
        mut self,
        fs_entry: &'a str,
        format: wgpu::TextureFormat,
        blend: wgpu::BlendState,
        write_mask: wgpu::ColorWrites,
    ) -> Self {
        self.frag = Some((fs_entry, Some((format, Some(blend), write_mask))));
        self
    }

    pub(crate) fn depth(mut self, depth: wgpu::DepthStencilState) -> Self {
        self.depth = Some(depth);
        self
    }

    pub(crate) fn prim(mut self, primitive: wgpu::PrimitiveState) -> Self {
        self.primitive = primitive;
        self
    }

    pub(crate) fn build(self, device: &wgpu::Device) -> wgpu::RenderPipeline {
        let target: Option<wgpu::ColorTargetState> = match &self.frag {
            Some((_, Some((format, blend, write_mask)))) => Some(wgpu::ColorTargetState {
                format: *format,
                blend: *blend,
                write_mask: *write_mask,
            }),
            _ => None,
        };
        let targets: &[Option<wgpu::ColorTargetState>] = match &self.frag {
            Some((_, Some(_))) => &[target],
            Some((_, None)) => &[],
            None => &[],
        };
        device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some(self.label),
            layout: Some(self.layout),
            vertex: wgpu::VertexState {
                module: self.module,
                entry_point: Some(self.vs_entry),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: self.buffers,
            },
            fragment: self.frag.as_ref().map(|(entry, _)| wgpu::FragmentState {
                module: self.module,
                entry_point: Some(entry),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets,
            }),
            primitive: self.primitive,
            depth_stencil: self.depth,
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        })
    }
}

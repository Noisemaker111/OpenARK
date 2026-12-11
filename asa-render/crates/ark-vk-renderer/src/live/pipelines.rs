//! Render pipeline & bind group layout creation plus fast live WGSL hot-reload.

use std::borrow::Cow;

use super::{LiveBackend, LiveInstance, LiveSkinnedInstance, LiveSkinnedVertex, LiveVertex};

/// Prepends `ark_material_bridge::UNIVERSAL_PBR_WGSL` when compiling `live.wgsl` (idempotent).
pub(super) fn compose_live_wgsl(wgsl_source: &str) -> Cow<'_, str> {
    if wgsl_source.contains("struct UniversalMaterialGpu") {
        Cow::Borrowed(wgsl_source)
    } else {
        let mut combined = String::with_capacity(ark_material_bridge::UNIVERSAL_PBR_WGSL.len() + wgsl_source.len() + 2);
        combined.push_str(ark_material_bridge::UNIVERSAL_PBR_WGSL);
        combined.push('\n');
        combined.push_str(wgsl_source);
        Cow::Owned(combined)
    }
}

/// WGSL for the Pass 3B half-res depth downsample: writes the nearest (max reversed-Z) of each
/// `2x2` full-res depth block into the half-res depth target via `@builtin(frag_depth)`, so the
/// unmodified volumetric cloud shader (which loads depth at fragment `clip.xy`) occludes clouds
/// correctly when raymarched at `1/2 x 1/2` resolution.
pub(super) const CLOUD_DEPTH_DOWNSAMPLE_WGSL: &str = r#"
@group(0) @binding(0) var scene_depth_tex: texture_depth_2d;
struct VsOut { @builtin(position) pos: vec4f, @location(0) ndc: vec2f };
@vertex fn vs_depth_downsample(@builtin(vertex_index) vid: u32) -> VsOut {
    var pos = array<vec2f, 3>(vec2f(-1.0, -1.0), vec2f(3.0, -1.0), vec2f(-1.0, 3.0));
    let p = pos[vid];
    return VsOut(vec4f(p, 0.0, 1.0), p);
}
struct FsOut { @builtin(frag_depth) depth: f32 }
@fragment fn fs_depth_downsample(in: VsOut) -> FsOut {
    let dims = textureDimensions(scene_depth_tex);
    let max_px = vec2i(i32(max(dims.x, 1u) - 1u), i32(max(dims.y, 1u) - 1u));
    let base = clamp(vec2i(in.pos.xy) * 2, vec2i(0, 0), max_px);
    var d = textureLoad(scene_depth_tex, base, 0);
    d = max(d, textureLoad(scene_depth_tex, clamp(base + vec2i(1, 0), vec2i(0, 0), max_px), 0));
    d = max(d, textureLoad(scene_depth_tex, clamp(base + vec2i(0, 1), vec2i(0, 0), max_px), 0));
    d = max(d, textureLoad(scene_depth_tex, clamp(base + vec2i(1, 1), vec2i(0, 0), max_px), 0));
    return FsOut(d);
}
"#;

/// WGSL for the Pass 3B bilinear upsample composite: samples the half-res premultiplied cloud
/// radiance/alpha with a linear clamp sampler and blends it over the full-res HDR sky.
pub(super) const CLOUD_UPSAMPLE_WGSL: &str = r#"
@group(0) @binding(0) var cloud_tex: texture_2d<f32>;
@group(0) @binding(1) var cloud_sampler: sampler;
struct VsOut { @builtin(position) pos: vec4f, @location(0) ndc: vec2f };
@vertex fn vs_cloud_upsample(@builtin(vertex_index) vid: u32) -> VsOut {
    var pos = array<vec2f, 3>(vec2f(-1.0, -1.0), vec2f(3.0, -1.0), vec2f(-1.0, 3.0));
    let p = pos[vid];
    return VsOut(vec4f(p, 0.0, 1.0), p);
}
@fragment fn fs_cloud_upsample(in: VsOut) -> @location(0) vec4f {
    let uv = vec2f(in.ndc.x * 0.5 + 0.5, 0.5 - in.ndc.y * 0.5);
    return textureSample(cloud_tex, cloud_sampler, uv);
}
"#;

pub(super) struct LiveBindGroupLayouts {
    pub(super) shadow_frame_bgl: wgpu::BindGroupLayout,
    pub(super) frame_bgl: wgpu::BindGroupLayout,
    pub(super) texture_bgl: wgpu::BindGroupLayout,
    pub(super) landscape_weightmap_bgl: wgpu::BindGroupLayout,
    pub(super) bone_bgl: wgpu::BindGroupLayout,
    pub(super) water_depth_bgl: wgpu::BindGroupLayout,
    pub(super) post_bgl: wgpu::BindGroupLayout,
    pub(super) post_composite_bgl: wgpu::BindGroupLayout,
    pub(super) cloud_depth_bgl: wgpu::BindGroupLayout,
    pub(super) cloud_upsample_bgl: wgpu::BindGroupLayout,
}

pub(super) struct LivePipelineLayouts {
    pub(super) shadow_opaque: wgpu::PipelineLayout,
    pub(super) shadow_masked: wgpu::PipelineLayout,
    pub(super) shadow_skinned: wgpu::PipelineLayout,
    pub(super) terrain: wgpu::PipelineLayout,
    pub(super) sky: wgpu::PipelineLayout,
    pub(super) clouds: wgpu::PipelineLayout,
    pub(super) mesh: wgpu::PipelineLayout,
    pub(super) mesh_skinned: wgpu::PipelineLayout,
    pub(super) water: wgpu::PipelineLayout,
    pub(super) post: wgpu::PipelineLayout,
    pub(super) post_composite: wgpu::PipelineLayout,
    pub(super) cloud_depth_downsample: wgpu::PipelineLayout,
    pub(super) cloud_upsample: wgpu::PipelineLayout,
}

/// Early-Z contract (Stage 3C · Agent 3C.1, Stage U3.1): Pass 2A is vertex-only for
/// opaque draws (`fragment: None`, zero color targets) plus a depth-only alpha cutout
/// (`fs_zprepass_masked`, zero color targets) for masked draws, so occluded fragments
/// never execute shading; Pass 2B opaque/masked shading uses the zero-discard
/// `fs_main_opaque` entry and re-tests with `Equal` + no depth write so hardware
/// Early-Z rejects fragments already covered by the prepass. These constants mirror
/// the pipeline descriptors built below and are asserted by unit test (wgpu pipelines
/// are opaque).
pub(super) const Z_PREPASS_HAS_FRAGMENT: bool = false;
pub(super) const Z_PREPASS_COLOR_TARGET_COUNT: usize = 0;

/// Pass 2A depth prepass: writes reversed-Z depth, no color/fragment work.
pub(super) fn z_prepass_depth_state(format: wgpu::TextureFormat) -> wgpu::DepthStencilState {
    wgpu::DepthStencilState {
        format,
        depth_write_enabled: Some(true),
        depth_compare: Some(wgpu::CompareFunction::GreaterEqual),
        stencil: Default::default(),
        bias: Default::default(),
    }
}

/// Pass 2B opaque terrain/static and masked static shading: exact-match (`Equal`)
/// Early-Z test against the Pass 2A prepass depth, never writes depth. Requires the
/// zero-discard `fs_main_opaque` entry plus `2A-masked` for masked draws, so only
/// fragments whose depth exactly matches the prepass run shading.
pub(super) fn opaque_shading_depth_state(format: wgpu::TextureFormat) -> wgpu::DepthStencilState {
    wgpu::DepthStencilState {
        format,
        depth_write_enabled: Some(false),
        depth_compare: Some(wgpu::CompareFunction::Equal),
        stencil: Default::default(),
        bias: Default::default(),
    }
}

/// Pass 2B skinned shading (not in Pass 2A): depth-tests against the prepass and
/// writes its own depth for later transparents/sky/water consumers.
pub(super) fn depth_writing_shading_depth_state(format: wgpu::TextureFormat) -> wgpu::DepthStencilState {
    wgpu::DepthStencilState {
        format,
        depth_write_enabled: Some(true),
        depth_compare: Some(wgpu::CompareFunction::GreaterEqual),
        stencil: Default::default(),
        bias: Default::default(),
    }
}

pub(super) struct LivePipelines {
    pub(super) depth_prepass_mesh_pipeline: wgpu::RenderPipeline,
    pub(super) depth_prepass_masked_pipeline: wgpu::RenderPipeline,
    pub(super) depth_prepass_terrain_pipeline: wgpu::RenderPipeline,
    pub(super) shadow_opaque_pipeline: wgpu::RenderPipeline,
    pub(super) shadow_masked_pipeline: wgpu::RenderPipeline,
    pub(super) shadow_skinned_pipeline: wgpu::RenderPipeline,
    pub(super) shadow_opaque_near_pipeline: wgpu::RenderPipeline,
    pub(super) shadow_masked_near_pipeline: wgpu::RenderPipeline,
    pub(super) shadow_skinned_near_pipeline: wgpu::RenderPipeline,
    pub(super) mesh_opaque_pipeline: wgpu::RenderPipeline,
    pub(super) mesh_masked_pipeline: wgpu::RenderPipeline,
    pub(super) mesh_skinned_pipeline: wgpu::RenderPipeline,
    pub(super) terrain_pipeline: wgpu::RenderPipeline,
    pub(super) sky_pipeline: wgpu::RenderPipeline,
    pub(super) cloud_pipeline: wgpu::RenderPipeline,
    pub(super) cloud_depth_downsample_pipeline: wgpu::RenderPipeline,
    pub(super) cloud_upsample_pipeline: wgpu::RenderPipeline,
    pub(super) water_pipeline: wgpu::RenderPipeline,
    pub(super) post_pipeline: wgpu::RenderPipeline,
}

pub(super) fn create_bind_group_and_pipeline_layouts(
    device: &wgpu::Device,
    cloud_bgl: &wgpu::BindGroupLayout,
) -> (LiveBindGroupLayouts, LivePipelineLayouts) {
    let shadow_frame_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("live shadow frame bgl"),
        entries: &[wgpu::BindGroupLayoutEntry {
            binding: 0,
            visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Uniform,
                has_dynamic_offset: false,
                min_binding_size: None,
            },
            count: None,
        }],
    });

    let frame_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("live frame bgl"),
        entries: &[
            wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 1,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Storage { read_only: true },
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 2,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Depth,
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 3,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Comparison),
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 4,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Depth,
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 5,
                visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Storage { read_only: true },
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 6,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: true },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 7,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                count: None,
            },
        ],
    });

    let texture_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("live pbr material texture bgl"),
        entries: &[
            wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: true },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 1,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 2,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: true },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 3,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: true },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 4,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: true },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 5,
                visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            },
        ],
    });

    let landscape_weightmap_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("live landscape weightmap @group(1) bgl"),
        entries: &[
            wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: true },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 1,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 2,
                visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            },
        ],
    });

    let bone_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("live bone palette bgl"),
        entries: &[wgpu::BindGroupLayoutEntry {
            binding: 0,
            visibility: wgpu::ShaderStages::VERTEX,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Storage { read_only: true },
                has_dynamic_offset: false,
                min_binding_size: None,
            },
            count: None,
        }],
    });

    let water_depth_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("live water depth bgl"),
        entries: &[wgpu::BindGroupLayoutEntry {
            binding: 0,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Depth,
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        }],
    });

    let post_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("live post bgl"),
        entries: &[
            wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: true },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 1,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 2,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            },
        ],
    });

    let post_composite_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("live post+slate composite bgl"),
        entries: &[
            wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: true },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 1,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 2,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 3,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: true },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            },
        ],
    });

    let cloud_depth_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("cloud half-res depth downsample bgl"),
        entries: &[wgpu::BindGroupLayoutEntry {
            binding: 0,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Depth,
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        }],
    });

    let cloud_upsample_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("cloud half-res upsample bgl"),
        entries: &[
            wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: true },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 1,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                count: None,
            },
        ],
    });

    let pipeline_layouts = LivePipelineLayouts {
        shadow_opaque: device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("shadow opaque layout"),
            bind_group_layouts: &[Some(&shadow_frame_bgl)],
            immediate_size: 0,
        }),
        shadow_masked: device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("shadow masked layout"),
            bind_group_layouts: &[Some(&shadow_frame_bgl), Some(&texture_bgl)],
            immediate_size: 0,
        }),
        shadow_skinned: device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("shadow skinned layout"),
            bind_group_layouts: &[Some(&shadow_frame_bgl), Some(&texture_bgl), Some(&bone_bgl)],
            immediate_size: 0,
        }),
        terrain: device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("terrain weightmap layout"),
            bind_group_layouts: &[Some(&frame_bgl), Some(&landscape_weightmap_bgl)],
            immediate_size: 0,
        }),
        sky: device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("sky dome layout"),
            bind_group_layouts: &[Some(&frame_bgl)],
            immediate_size: 0,
        }),
        clouds: device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("volumetric clouds layout"),
            bind_group_layouts: &[Some(cloud_bgl)],
            immediate_size: 0,
        }),
        mesh: device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("mesh pbr layout"),
            bind_group_layouts: &[Some(&frame_bgl), Some(&texture_bgl)],
            immediate_size: 0,
        }),
        mesh_skinned: device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("mesh skinned pbr layout"),
            bind_group_layouts: &[Some(&frame_bgl), Some(&texture_bgl), Some(&bone_bgl)],
            immediate_size: 0,
        }),
        water: device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("water layout"),
            bind_group_layouts: &[Some(&frame_bgl), Some(&water_depth_bgl)],
            immediate_size: 0,
        }),
        post: device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("post layout"),
            bind_group_layouts: &[Some(&post_bgl), Some(&water_depth_bgl), Some(&frame_bgl)],
            immediate_size: 0,
        }),
        post_composite: device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("post+slate composite layout"),
            bind_group_layouts: &[Some(&post_composite_bgl), Some(&water_depth_bgl), Some(&frame_bgl)],
            immediate_size: 0,
        }),
        cloud_depth_downsample: device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("cloud depth downsample layout"),
            bind_group_layouts: &[Some(&cloud_depth_bgl)],
            immediate_size: 0,
        }),
        cloud_upsample: device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("cloud upsample layout"),
            bind_group_layouts: &[Some(&cloud_upsample_bgl)],
            immediate_size: 0,
        }),
    };

    let bgls = LiveBindGroupLayouts {
        shadow_frame_bgl,
        frame_bgl,
        texture_bgl,
        landscape_weightmap_bgl,
        bone_bgl,
        water_depth_bgl,
        post_bgl,
        post_composite_bgl,
        cloud_depth_bgl,
        cloud_upsample_bgl,
    };
    (bgls, pipeline_layouts)
}

pub(super) fn build_live_pipelines(
    device: &wgpu::Device,
    layouts: &LivePipelineLayouts,
    wgsl_source: &str,
    clouds_wgsl_source: &str,
) -> Result<LivePipelines, String> {
    let hdr_format = wgpu::TextureFormat::Rgba16Float;
    let ldr_format = wgpu::TextureFormat::Rgba8UnormSrgb;
    let depth_format = wgpu::TextureFormat::Depth32Float;

    let composed_wgsl = compose_live_wgsl(wgsl_source);
    let error_scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
    let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("ASA live 2D shaders"),
        source: wgpu::ShaderSource::Wgsl(composed_wgsl),
    });

    let mesh_vertex_buffers = [
        Some(wgpu::VertexBufferLayout {
            array_stride: std::mem::size_of::<LiveVertex>() as u64,
            step_mode: wgpu::VertexStepMode::Vertex,
            attributes: &wgpu::vertex_attr_array![
                0 => Float32x3,
                1 => Float32x3,
                2 => Float32x2,
                3 => Float32x4
            ],
        }),
        Some(wgpu::VertexBufferLayout {
            array_stride: std::mem::size_of::<LiveInstance>() as u64,
            step_mode: wgpu::VertexStepMode::Instance,
            attributes: &wgpu::vertex_attr_array![
                4 => Float32x4,
                5 => Float32x4,
                6 => Float32x4,
                7 => Float32x4,
                8 => Float32x4
            ],
        }),
    ];

    let skinned_vertex_buffers = [
        Some(wgpu::VertexBufferLayout {
            array_stride: std::mem::size_of::<LiveSkinnedVertex>() as u64,
            step_mode: wgpu::VertexStepMode::Vertex,
            attributes: &wgpu::vertex_attr_array![
                0 => Float32x3,
                1 => Float32x3,
                2 => Float32x2,
                3 => Float32x4,
                4 => Uint32x4,
                5 => Float32x4
            ],
        }),
        Some(wgpu::VertexBufferLayout {
            array_stride: std::mem::size_of::<LiveSkinnedInstance>() as u64,
            step_mode: wgpu::VertexStepMode::Instance,
            attributes: &wgpu::vertex_attr_array![
                6 => Float32x4,
                7 => Float32x4,
                8 => Float32x4,
                9 => Float32x4,
                10 => Float32x4,
                11 => Uint32x2
            ],
        }),
    ];

    let shadow_depth_state = wgpu::DepthStencilState {
        format: depth_format,
        depth_write_enabled: Some(true),
        depth_compare: Some(wgpu::CompareFunction::LessEqual),
        stencil: Default::default(),
        bias: wgpu::DepthBiasState {
            constant: 2,
            slope_scale: 2.0,
            clamp: 0.0,
        },
    };

    let shadow_opaque_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("live shadow opaque"),
        layout: Some(&layouts.shadow_opaque),
        vertex: wgpu::VertexState {
            module: &shader,
            entry_point: Some("vs_shadow"),
            compilation_options: Default::default(),
            buffers: &mesh_vertex_buffers,
        },
        fragment: None,
        primitive: Default::default(),
        depth_stencil: Some(shadow_depth_state.clone()),
        multisample: Default::default(),
        multiview_mask: None,
        cache: None,
    });

    let shadow_masked_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("live shadow masked"),
        layout: Some(&layouts.shadow_masked),
        vertex: wgpu::VertexState {
            module: &shader,
            entry_point: Some("vs_shadow_masked"),
            compilation_options: Default::default(),
            buffers: &mesh_vertex_buffers,
        },
        fragment: Some(wgpu::FragmentState {
            module: &shader,
            entry_point: Some("fs_shadow_masked"),
            compilation_options: Default::default(),
            targets: &[],
        }),
        primitive: Default::default(),
        depth_stencil: Some(shadow_depth_state.clone()),
        multisample: Default::default(),
        multiview_mask: None,
        cache: None,
    });

    let shadow_skinned_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("live shadow skinned"),
        layout: Some(&layouts.shadow_skinned),
        vertex: wgpu::VertexState {
            module: &shader,
            entry_point: Some("vs_skinned_shadow"),
            compilation_options: Default::default(),
            buffers: &skinned_vertex_buffers,
        },
        fragment: None,
        primitive: Default::default(),
        depth_stencil: Some(shadow_depth_state.clone()),
        multisample: Default::default(),
        multiview_mask: None,
        cache: None,
    });

    let shadow_opaque_near_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("live shadow opaque near"),
        layout: Some(&layouts.shadow_opaque),
        vertex: wgpu::VertexState {
            module: &shader,
            entry_point: Some("vs_shadow_near"),
            compilation_options: Default::default(),
            buffers: &mesh_vertex_buffers,
        },
        fragment: None,
        primitive: Default::default(),
        depth_stencil: Some(shadow_depth_state.clone()),
        multisample: Default::default(),
        multiview_mask: None,
        cache: None,
    });

    let shadow_masked_near_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("live shadow masked near"),
        layout: Some(&layouts.shadow_masked),
        vertex: wgpu::VertexState {
            module: &shader,
            entry_point: Some("vs_shadow_masked_near"),
            compilation_options: Default::default(),
            buffers: &mesh_vertex_buffers,
        },
        fragment: Some(wgpu::FragmentState {
            module: &shader,
            entry_point: Some("fs_shadow_masked"),
            compilation_options: Default::default(),
            targets: &[],
        }),
        primitive: Default::default(),
        depth_stencil: Some(shadow_depth_state.clone()),
        multisample: Default::default(),
        multiview_mask: None,
        cache: None,
    });

    let shadow_skinned_near_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("live shadow skinned near"),
        layout: Some(&layouts.shadow_skinned),
        vertex: wgpu::VertexState {
            module: &shader,
            entry_point: Some("vs_skinned_shadow_near"),
            compilation_options: Default::default(),
            buffers: &skinned_vertex_buffers,
        },
        fragment: None,
        primitive: Default::default(),
        depth_stencil: Some(shadow_depth_state),
        multisample: Default::default(),
        multiview_mask: None,
        cache: None,
    });

    // Pass 2A Early-Z depth prepass (Stage 3C · Agent 3C.1): vertex-only, ZERO color
    // targets (`fragment: None`), writes reversed-Z depth for opaque terrain + static/ISM
    // only. Layouts match the shading pipelines so the `@group(1)` uniforms `vs_main`
    // (wind WPO `draw_material`) / `vs_terrain` (`landscape_splat_meta`) depend on are
    // bound identically and prepass clip depth matches shading clip depth bit-for-bit.
    debug_assert!(!Z_PREPASS_HAS_FRAGMENT && Z_PREPASS_COLOR_TARGET_COUNT == 0);
    let depth_prepass_mesh_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("live depth prepass mesh (Pass 2A)"),
        layout: Some(&layouts.mesh),
        vertex: wgpu::VertexState {
            module: &shader,
            entry_point: Some("vs_main"),
            compilation_options: Default::default(),
            buffers: &mesh_vertex_buffers,
        },
        fragment: None,
        primitive: Default::default(),
        depth_stencil: Some(z_prepass_depth_state(depth_format)),
        multisample: Default::default(),
        multiview_mask: None,
        cache: None,
    });

    // Pass 2A-masked (Stage U3.1): depth-only alpha cutout for masked foliage/static.
    // `fs_zprepass_masked` samples albedo alpha and clips empty card pixels so Pass 2B
    // masked shading (`fs_main_opaque`, `Equal` + no depth write) only shades texels
    // whose depth survived the cutout.
    let depth_prepass_masked_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("live depth prepass masked (Pass 2A)"),
        layout: Some(&layouts.mesh),
        vertex: wgpu::VertexState {
            module: &shader,
            entry_point: Some("vs_main"),
            compilation_options: Default::default(),
            buffers: &mesh_vertex_buffers,
        },
        fragment: Some(wgpu::FragmentState {
            module: &shader,
            entry_point: Some("fs_zprepass_masked"),
            compilation_options: Default::default(),
            targets: &[],
        }),
        primitive: wgpu::PrimitiveState {
            cull_mode: None,
            ..Default::default()
        },
        depth_stencil: Some(z_prepass_depth_state(depth_format)),
        multisample: Default::default(),
        multiview_mask: None,
        cache: None,
    });

    let depth_prepass_terrain_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("live depth prepass terrain (Pass 2A)"),
        layout: Some(&layouts.terrain),
        vertex: wgpu::VertexState {
            module: &shader,
            entry_point: Some("vs_terrain"),
            compilation_options: Default::default(),
            buffers: &mesh_vertex_buffers,
        },
        fragment: None,
        primitive: Default::default(),
        depth_stencil: Some(z_prepass_depth_state(depth_format)),
        multisample: Default::default(),
        multiview_mask: None,
        cache: None,
    });

    let mesh_opaque_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("live mesh pbr opaque"),
        layout: Some(&layouts.mesh),
        vertex: wgpu::VertexState {
            module: &shader,
            entry_point: Some("vs_main"),
            compilation_options: Default::default(),
            buffers: &mesh_vertex_buffers,
        },
        fragment: Some(wgpu::FragmentState {
            module: &shader,
            entry_point: Some("fs_main_opaque"),
            compilation_options: Default::default(),
            targets: &[Some(hdr_format.into())],
        }),
        primitive: Default::default(),
        depth_stencil: Some(opaque_shading_depth_state(depth_format)),
        multisample: Default::default(),
        multiview_mask: None,
        cache: None,
    });

    let mesh_masked_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("live mesh pbr masked"),
        layout: Some(&layouts.mesh),
        vertex: wgpu::VertexState {
            module: &shader,
            entry_point: Some("vs_main"),
            compilation_options: Default::default(),
            buffers: &mesh_vertex_buffers,
        },
        fragment: Some(wgpu::FragmentState {
            module: &shader,
            entry_point: Some("fs_main_opaque"),
            compilation_options: Default::default(),
            targets: &[Some(hdr_format.into())],
        }),
        primitive: Default::default(),
        depth_stencil: Some(opaque_shading_depth_state(depth_format)),
        multisample: Default::default(),
        multiview_mask: None,
        cache: None,
    });

    let mesh_skinned_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("live mesh skinned pbr"),
        layout: Some(&layouts.mesh_skinned),
        vertex: wgpu::VertexState {
            module: &shader,
            entry_point: Some("vs_skinned_main"),
            compilation_options: Default::default(),
            buffers: &skinned_vertex_buffers,
        },
        fragment: Some(wgpu::FragmentState {
            module: &shader,
            entry_point: Some("fs_main"),
            compilation_options: Default::default(),
            targets: &[Some(hdr_format.into())],
        }),
        primitive: Default::default(),
        depth_stencil: Some(depth_writing_shading_depth_state(depth_format)),
        multisample: Default::default(),
        multiview_mask: None,
        cache: None,
    });

    let terrain_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("live landscape terrain"),
        layout: Some(&layouts.terrain),
        vertex: wgpu::VertexState {
            module: &shader,
            entry_point: Some("vs_terrain"),
            compilation_options: Default::default(),
            buffers: &mesh_vertex_buffers,
        },
        fragment: Some(wgpu::FragmentState {
            module: &shader,
            entry_point: Some("fs_terrain"),
            compilation_options: Default::default(),
            targets: &[Some(hdr_format.into())],
        }),
        // Culling stays disabled here deliberately: captured UE landscape triangles are
        // back-facing (wgpu CCW-front) when viewed from above (proven by the landscape
        // weightmap test: `Face::Back` culling removes the visible terrain), and the shared
        // mesh PBR pipelines serve both `two_sided` values, so hardware culling needs a
        // winding audit + split one-sided/two-sided pipeline variants before it is safe.
        primitive: Default::default(),
        depth_stencil: Some(opaque_shading_depth_state(depth_format)),
        multisample: Default::default(),
        multiview_mask: None,
        cache: None,
    });

    let sky_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("live sky atmosphere dome"),
        layout: Some(&layouts.sky),
        vertex: wgpu::VertexState {
            module: &shader,
            entry_point: Some("vs_sky"),
            compilation_options: Default::default(),
            buffers: &[],
        },
        fragment: Some(wgpu::FragmentState {
            module: &shader,
            entry_point: Some("fs_sky"),
            compilation_options: Default::default(),
            targets: &[Some(hdr_format.into())],
        }),
        primitive: Default::default(),
        depth_stencil: Some(wgpu::DepthStencilState {
            format: depth_format,
            depth_write_enabled: Some(false),
            depth_compare: Some(wgpu::CompareFunction::Equal),
            stencil: Default::default(),
            bias: Default::default(),
        }),
        multisample: Default::default(),
        multiview_mask: None,
        cache: None,
    });

    // Stage 3H.1: clouds WGSL is hot-loadable (`--clouds-wgsl` / `reload_clouds_wgsl`);
    // callers pass the embedded `VOLUMETRIC_CLOUDS_WGSL` when no override is given.
    // Covered by the same push/pop error scope as `live.wgsl` below, so an invalid
    // override fails construction/reload instead of silently rendering stale clouds.
    let cloud_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("ASA live 3D volumetric clouds shader"),
        source: wgpu::ShaderSource::Wgsl(Cow::Borrowed(clouds_wgsl_source)),
    });
    let cloud_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("live 3D volumetric clouds"),
        layout: Some(&layouts.clouds),
        vertex: wgpu::VertexState {
            module: &cloud_shader,
            entry_point: Some("vs_volumetric_clouds"),
            compilation_options: Default::default(),
            buffers: &[],
        },
        fragment: Some(wgpu::FragmentState {
            module: &cloud_shader,
            entry_point: Some("fs_volumetric_clouds"),
            compilation_options: Default::default(),
            targets: &[Some(wgpu::ColorTargetState {
                format: hdr_format,
                // Pass 3B now raymarches into the CLEARED half-res target (transparent black),
                // not over the sky: premultiplied RGB accumulates over black, and the alpha
                // channel stores cloud opacity (`srcA*1 + dstA*(1-srcA)` over dstA=0) so the
                // bilinear upsample composite can blend with `OneMinusSrcAlpha` exactly.
                blend: Some(wgpu::BlendState {
                    color: wgpu::BlendComponent {
                        src_factor: wgpu::BlendFactor::One,
                        dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
                        operation: wgpu::BlendOperation::Add,
                    },
                    alpha: wgpu::BlendComponent {
                        src_factor: wgpu::BlendFactor::One,
                        dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
                        operation: wgpu::BlendOperation::Add,
                    },
                }),
                write_mask: wgpu::ColorWrites::ALL,
            })],
        }),
        primitive: Default::default(),
        depth_stencil: None,
        multisample: Default::default(),
        multiview_mask: None,
        cache: None,
    });

    let water_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("live water surface"),
        layout: Some(&layouts.water),
        vertex: wgpu::VertexState {
            module: &shader,
            entry_point: Some("vs_water"),
            compilation_options: Default::default(),
            buffers: &[Some(wgpu::VertexBufferLayout {
                array_stride: 12,
                step_mode: wgpu::VertexStepMode::Vertex,
                attributes: &wgpu::vertex_attr_array![0 => Float32x3],
            })],
        },
        fragment: Some(wgpu::FragmentState {
            module: &shader,
            entry_point: Some("fs_water"),
            compilation_options: Default::default(),
            targets: &[Some(wgpu::ColorTargetState {
                format: hdr_format,
                blend: None,
                write_mask: wgpu::ColorWrites::ALPHA,
            })],
        }),
        primitive: Default::default(),
        depth_stencil: Some(wgpu::DepthStencilState {
            format: depth_format,
            depth_write_enabled: Some(false),
            depth_compare: Some(wgpu::CompareFunction::Greater),
            stencil: Default::default(),
            bias: Default::default(),
        }),
        multisample: Default::default(),
        multiview_mask: None,
        cache: None,
    });

    let post_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("live ACES post"),
        layout: Some(&layouts.post),
        vertex: wgpu::VertexState {
            module: &shader,
            entry_point: Some("vs_post"),
            compilation_options: Default::default(),
            buffers: &[],
        },
        fragment: Some(wgpu::FragmentState {
            module: &shader,
            entry_point: Some("fs_post"),
            compilation_options: Default::default(),
            targets: &[Some(ldr_format.into())],
        }),
        primitive: Default::default(),
        depth_stencil: None,
        multisample: Default::default(),
        multiview_mask: None,
        cache: None,
    });

    // Pass 3B half-res helpers: full-res depth -> half-res depth (2x2 nearest max via frag_depth),
    // and half-res premultiplied clouds -> full-res HDR bilinear upsample over the sky.
    let depth_downsample_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("cloud half-res depth downsample shader"),
        source: wgpu::ShaderSource::Wgsl(Cow::Borrowed(CLOUD_DEPTH_DOWNSAMPLE_WGSL)),
    });
    let cloud_depth_downsample_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("cloud half-res depth downsample"),
        layout: Some(&layouts.cloud_depth_downsample),
        vertex: wgpu::VertexState {
            module: &depth_downsample_shader,
            entry_point: Some("vs_depth_downsample"),
            compilation_options: Default::default(),
            buffers: &[],
        },
        fragment: Some(wgpu::FragmentState {
            module: &depth_downsample_shader,
            entry_point: Some("fs_depth_downsample"),
            compilation_options: Default::default(),
            targets: &[],
        }),
        primitive: Default::default(),
        depth_stencil: Some(wgpu::DepthStencilState {
            format: depth_format,
            depth_write_enabled: Some(true),
            depth_compare: Some(wgpu::CompareFunction::Always),
            stencil: Default::default(),
            bias: Default::default(),
        }),
        multisample: Default::default(),
        multiview_mask: None,
        cache: None,
    });

    let cloud_upsample_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("cloud half-res upsample shader"),
        source: wgpu::ShaderSource::Wgsl(Cow::Borrowed(CLOUD_UPSAMPLE_WGSL)),
    });
    let cloud_upsample_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("cloud half-res upsample composite"),
        layout: Some(&layouts.cloud_upsample),
        vertex: wgpu::VertexState {
            module: &cloud_upsample_shader,
            entry_point: Some("vs_cloud_upsample"),
            compilation_options: Default::default(),
            buffers: &[],
        },
        fragment: Some(wgpu::FragmentState {
            module: &cloud_upsample_shader,
            entry_point: Some("fs_cloud_upsample"),
            compilation_options: Default::default(),
            targets: &[Some(wgpu::ColorTargetState {
                format: hdr_format,
                blend: Some(wgpu::BlendState {
                    color: wgpu::BlendComponent {
                        src_factor: wgpu::BlendFactor::One,
                        dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
                        operation: wgpu::BlendOperation::Add,
                    },
                    alpha: wgpu::BlendComponent {
                        src_factor: wgpu::BlendFactor::Zero,
                        dst_factor: wgpu::BlendFactor::One,
                        operation: wgpu::BlendOperation::Add,
                    },
                }),
                write_mask: wgpu::ColorWrites::ALL,
            })],
        }),
        primitive: Default::default(),
        depth_stencil: None,
        multisample: Default::default(),
        multiview_mask: None,
        cache: None,
    });

    if let Some(err) = pollster::block_on(error_scope.pop()) {
        return Err(format!("WGSL validation failed: {err}"));
    }

    Ok(LivePipelines {
        depth_prepass_mesh_pipeline,
        depth_prepass_masked_pipeline,
        depth_prepass_terrain_pipeline,
        shadow_opaque_pipeline,
        shadow_masked_pipeline,
        shadow_skinned_pipeline,
        shadow_opaque_near_pipeline,
        shadow_masked_near_pipeline,
        shadow_skinned_near_pipeline,
        mesh_opaque_pipeline,
        mesh_masked_pipeline,
        mesh_skinned_pipeline,
        terrain_pipeline,
        sky_pipeline,
        cloud_pipeline,
        cloud_depth_downsample_pipeline,
        cloud_upsample_pipeline,
        water_pipeline,
        post_pipeline,
    })
}

/// Builds the Pass 6 ACES + native UE5 Slate HUD composite pipeline targeting the exact
/// swapchain surface format (`Rgba8Unorm`, `Bgra8Unorm`, `Rgb10a2Unorm`, etc.).
pub(super) fn build_post_composite_pipeline(
    device: &wgpu::Device,
    layout: &wgpu::PipelineLayout,
    wgsl_source: &str,
    target_format: wgpu::TextureFormat,
) -> Result<wgpu::RenderPipeline, String> {
    let composed_wgsl = compose_live_wgsl(wgsl_source);
    let error_scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
    let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("ASA live 2E post+slate shader"),
        source: wgpu::ShaderSource::Wgsl(composed_wgsl),
    });
    let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("live ACES + Slate HUD composite"),
        layout: Some(layout),
        vertex: wgpu::VertexState {
            module: &shader,
            entry_point: Some("vs_post"),
            compilation_options: Default::default(),
            buffers: &[],
        },
        fragment: Some(wgpu::FragmentState {
            module: &shader,
            entry_point: Some("fs_post_composite"),
            compilation_options: Default::default(),
            targets: &[Some(target_format.into())],
        }),
        primitive: Default::default(),
        depth_stencil: None,
        multisample: Default::default(),
        multiview_mask: None,
        cache: None,
    });
    if let Some(err) = pollster::block_on(error_scope.pop()) {
        return Err(format!("WGSL Pass 6 composite validation failed: {err}"));
    }
    Ok(pipeline)
}

impl LiveBackend {
    /// Hot-swaps only the WGSL shader module & render pipelines in ~15 ms while keeping
    /// all uploaded meshes, skinned meshes, textures, and render targets resident in VRAM!
    pub fn reload_wgsl(&mut self, wgsl_source: &str) -> Result<f64, String> {
        let t0 = std::time::Instant::now();
        let pipes = build_live_pipelines(
            &self.device,
            &self.pipeline_layouts,
            wgsl_source,
            &self.clouds_wgsl_source,
        )?;
        if let Some(interop) = self.swapchain_interop.as_mut() {
            interop.post_composite_pipeline = build_post_composite_pipeline(
                &self.device,
                &self.pipeline_layouts.post_composite,
                wgsl_source,
                interop.target_wgpu_format,
            )?;
        }
        self.wgsl_source = wgsl_source.to_owned();
        self.depth_prepass_mesh_pipeline = pipes.depth_prepass_mesh_pipeline;
        self.depth_prepass_masked_pipeline = pipes.depth_prepass_masked_pipeline;
        self.depth_prepass_terrain_pipeline = pipes.depth_prepass_terrain_pipeline;
        self.shadow_opaque_pipeline = pipes.shadow_opaque_pipeline;
        self.shadow_masked_pipeline = pipes.shadow_masked_pipeline;
        self.shadow_skinned_pipeline = pipes.shadow_skinned_pipeline;
        self.shadow_opaque_near_pipeline = pipes.shadow_opaque_near_pipeline;
        self.shadow_masked_near_pipeline = pipes.shadow_masked_near_pipeline;
        self.shadow_skinned_near_pipeline = pipes.shadow_skinned_near_pipeline;
        self.mesh_opaque_pipeline = pipes.mesh_opaque_pipeline;
        self.mesh_masked_pipeline = pipes.mesh_masked_pipeline;
        self.mesh_skinned_pipeline = pipes.mesh_skinned_pipeline;
        self.terrain_pipeline = pipes.terrain_pipeline;
        self.sky_pipeline = pipes.sky_pipeline;
        self.cloud_pipeline = pipes.cloud_pipeline;
        self.cloud_depth_downsample_pipeline = pipes.cloud_depth_downsample_pipeline;
        self.cloud_upsample_pipeline = pipes.cloud_upsample_pipeline;
        self.water_pipeline = pipes.water_pipeline;
        self.post_pipeline = pipes.post_pipeline;
        Ok(t0.elapsed().as_secs_f64() * 1000.0)
    }

    /// Hot-swaps only the volumetric-clouds WGSL (Stage 3H.1, `--clouds-wgsl`) while
    /// keeping all meshes/textures/render targets resident. Rebuilds the full pipeline
    /// set through the same validated path as [`LiveBackend::reload_wgsl`] (so an
    /// invalid override fails closed) but only adopts the cloud pipelines and the
    /// new clouds source; `live.wgsl` pipelines are left untouched.
    pub fn reload_clouds_wgsl(&mut self, clouds_wgsl_source: &str) -> Result<f64, String> {
        let t0 = std::time::Instant::now();
        let live_source = self.wgsl_source.clone();
        let pipes = build_live_pipelines(&self.device, &self.pipeline_layouts, &live_source, clouds_wgsl_source)?;
        self.clouds_wgsl_source = clouds_wgsl_source.to_owned();
        self.cloud_pipeline = pipes.cloud_pipeline;
        self.cloud_depth_downsample_pipeline = pipes.cloud_depth_downsample_pipeline;
        self.cloud_upsample_pipeline = pipes.cloud_upsample_pipeline;
        Ok(t0.elapsed().as_secs_f64() * 1000.0)
    }
}

#[cfg(test)]
mod tests {
    use std::mem::offset_of;

    use super::*;
    use crate::live::LiveFrameUniform;

    #[test]
    fn cloud_half_res_wgsl_parses_and_validates_with_naga() {
        for (label, src) in [
            ("depth downsample", CLOUD_DEPTH_DOWNSAMPLE_WGSL),
            ("upsample", CLOUD_UPSAMPLE_WGSL),
        ] {
            let module = wgpu::naga::front::wgsl::parse_str(src)
                .unwrap_or_else(|e| panic!("{label} WGSL parse failed:\n{}", e.emit_to_string(src)));
            let mut validator = wgpu::naga::valid::Validator::new(
                wgpu::naga::valid::ValidationFlags::all(),
                wgpu::naga::valid::Capabilities::all(),
            );
            validator
                .validate(&module)
                .unwrap_or_else(|e| panic!("{label} WGSL naga validation failed:\n{e:#?}"));
        }
    }

    #[test]
    fn live_wgsl_parses_validates_with_naga_all_flags_and_matches_frame_uniform_layout() {
        let composed = compose_live_wgsl(include_str!("../live.wgsl"));
        let module = wgpu::naga::front::wgsl::parse_str(&composed)
            .unwrap_or_else(|e| panic!("live.wgsl parse failed:\n{}", e.emit_to_string(&composed)));

        let mut validator = wgpu::naga::valid::Validator::new(
            wgpu::naga::valid::ValidationFlags::all(),
            wgpu::naga::valid::Capabilities::all(),
        );
        validator
            .validate(&module)
            .unwrap_or_else(|e| panic!("live.wgsl naga validation failed:\n{e:#?}"));

        let entry_names: Vec<&str> = module.entry_points.iter().map(|e| e.name.as_str()).collect();
        for required in [
            "vs_shadow",
            "vs_shadow_near",
            "vs_skinned_shadow",
            "vs_skinned_shadow_near",
            "vs_shadow_masked",
            "vs_shadow_masked_near",
            "fs_shadow_masked",
            "vs_terrain",
            "fs_terrain",
            "vs_main",
            "vs_skinned_main",
            "fs_main",
            "fs_main_opaque",
            "fs_zprepass_masked",
            "vs_sky",
            "fs_sky",
            "vs_water",
            "fs_water",
            "vs_post",
            "fs_post",
            "fs_post_composite",
        ] {
            assert!(
                entry_names.contains(&required),
                "missing WGSL entry point `{required}` (found {entry_names:?})"
            );
        }

        // Verify WGSL `struct FrameUniform` matches Rust `LiveFrameUniform` byte-for-byte!
        let frame_ty = module
            .types
            .iter()
            .find_map(|(_, ty)| (ty.name.as_deref() == Some("FrameUniform")).then_some(ty))
            .expect("FrameUniform struct must exist in live.wgsl");
        let wgpu::naga::TypeInner::Struct { members, span } = &frame_ty.inner else {
            panic!("FrameUniform must be a WGSL struct");
        };
        assert_eq!(
            *span as usize,
            std::mem::size_of::<LiveFrameUniform>(),
            "WGSL FrameUniform span must match Rust size_of::<LiveFrameUniform>()"
        );
        let expected: &[(&str, usize)] = &[
            ("view_proj", offset_of!(LiveFrameUniform, view_proj)),
            ("inv_view_proj", offset_of!(LiveFrameUniform, inv_view_proj)),
            ("sun_view_proj", offset_of!(LiveFrameUniform, sun_view_proj)),
            ("sun_view_proj_near", offset_of!(LiveFrameUniform, sun_view_proj_near)),
            ("sun_dir_intensity", offset_of!(LiveFrameUniform, sun_dir_intensity)),
            ("sun_color_exposure", offset_of!(LiveFrameUniform, sun_color_exposure)),
            ("sky_zenith_time", offset_of!(LiveFrameUniform, sky_zenith_time)),
            ("sky_horizon_fog", offset_of!(LiveFrameUniform, sky_horizon_fog)),
            ("water_and_cam", offset_of!(LiveFrameUniform, water_and_cam)),
            ("viewport_and_lights", offset_of!(LiveFrameUniform, viewport_and_lights)),
            (
                "sky_lower_hemi_intensity",
                offset_of!(LiveFrameUniform, sky_lower_hemi_intensity),
            ),
            (
                "fog_inscatter_falloff",
                offset_of!(LiveFrameUniform, fog_inscatter_falloff),
            ),
            (
                "fog_start_cloud_bounds",
                offset_of!(LiveFrameUniform, fog_start_cloud_bounds),
            ),
            ("post_params", offset_of!(LiveFrameUniform, post_params)),
        ];
        assert_eq!(members.len(), expected.len());
        for (m, (name, off)) in members.iter().zip(expected.iter()) {
            assert_eq!(m.name.as_deref(), Some(*name));
            assert_eq!(m.offset as usize, *off, "FrameUniform offset mismatch for `{name}`");
        }

        // Verify vertex layouts carry real 16-byte tangents (48 B LiveVertex, 80 B LiveSkinnedVertex).
        assert_eq!(std::mem::size_of::<LiveVertex>(), 48);
        assert_eq!(offset_of!(LiveVertex, tangent), 32);
        assert_eq!(std::mem::size_of::<LiveSkinnedVertex>(), 80);
        assert_eq!(offset_of!(LiveSkinnedVertex, tangent), 32);
        assert_eq!(offset_of!(LiveSkinnedVertex, joints), 48);
        assert_eq!(offset_of!(LiveSkinnedVertex, weights), 64);
    }

    #[test]
    fn early_z_prepass_and_opaque_shading_depth_config() {
        // Pass 2A: vertex-only, zero color targets (no fragment execution).
        assert!(!Z_PREPASS_HAS_FRAGMENT);
        assert_eq!(Z_PREPASS_COLOR_TARGET_COUNT, 0);
        let prepass = z_prepass_depth_state(wgpu::TextureFormat::Depth32Float);
        assert_eq!(prepass.format, wgpu::TextureFormat::Depth32Float);
        assert_eq!(prepass.depth_write_enabled, Some(true));
        assert_eq!(prepass.depth_compare, Some(wgpu::CompareFunction::GreaterEqual));

        // Pass 2B opaque terrain/static AND masked static shading share the exact-match
        // Early-Z state (`Equal`, no depth write) against Pass 2A / 2A-masked.
        let opaque = opaque_shading_depth_state(wgpu::TextureFormat::Depth32Float);
        assert_eq!(opaque.format, wgpu::TextureFormat::Depth32Float);
        assert_eq!(opaque.depth_write_enabled, Some(false));
        assert_eq!(opaque.depth_compare, Some(wgpu::CompareFunction::Equal));

        // Stage U3.1 zero-discard split: both Pass 2B static pipelines use
        // `fs_main_opaque`, whose body (and `shade_mesh_no_discard`) contain no
        // discard statement, so hardware Early-Z stays enabled on NVIDIA.
        let wgsl = include_str!("../live.wgsl");
        assert_eq!(wgsl.matches("fs_main_opaque").count(), 1, "entry-point definition");
        let opaque_body = wgsl
            .split("@fragment fn fs_main_opaque")
            .nth(1)
            .expect("fs_main_opaque entry point")
            .split("@fragment")
            .next()
            .expect("fs_main_opaque body");
        assert!(
            !opaque_body.contains("discard;"),
            "fs_main_opaque must not discard: {opaque_body}"
        );
        let shade_body = wgsl
            .split("fn shade_mesh_no_discard")
            .nth(1)
            .expect("shade_mesh_no_discard helper")
            .split("@fragment fn fs_main_opaque")
            .next()
            .expect("shade_mesh_no_discard body");
        assert!(
            !shade_body.contains("discard;"),
            "shade_mesh_no_discard must contain zero discard statements"
        );
        assert!(wgsl.contains("fn should_discard_mesh"), "shared alpha-clip helper");
        assert!(
            wgsl.contains("@fragment fn fs_zprepass_masked"),
            "2A-masked entry point"
        );
        assert!(
            wgsl.contains("eval_alpha_mask"),
            "universal alpha-clip via eval_alpha_mask"
        );

        // Pass 2B skinned shading: tests against prepass, still writes depth.
        let writing = depth_writing_shading_depth_state(wgpu::TextureFormat::Depth32Float);
        assert_eq!(writing.format, wgpu::TextureFormat::Depth32Float);
        assert_eq!(writing.depth_write_enabled, Some(true));
        assert_eq!(writing.depth_compare, Some(wgpu::CompareFunction::GreaterEqual));
    }
}

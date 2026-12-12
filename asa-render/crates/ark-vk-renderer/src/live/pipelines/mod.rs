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
    /// Stage V2.3: physical SkyAtmosphere LUT pair + sampler for the volumetric
    /// cloud pipeline (`@group(1)` bindings 0/1/2 there; the live pipelines bind
    /// the same textures via frame-BG bindings 8/9/10 instead).
    pub(super) sky_lut_bgl: wgpu::BindGroupLayout,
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
            // Stage V2.3: physical SkyAtmosphere LUTs — SkyViewLUT (binding 8) +
            // TransmittanceLUT (binding 9), Rgba16Float, sampled with the shared
            // LUT sampler (binding 10). Also visible to the post section, which
            // binds this same layout at @group(2).
            wgpu::BindGroupLayoutEntry {
                binding: 8,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: true },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 9,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: true },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 10,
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

    let sky_lut_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("live sky atmosphere LUT bgl (cloud @group(1))"),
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
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: true },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 2,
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
            bind_group_layouts: &[Some(cloud_bgl), Some(&sky_lut_bgl)],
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
        sky_lut_bgl,
    };
    (bgls, pipeline_layouts)
}

mod build;

#[cfg(test)]
mod tests;

pub(super) use build::{build_live_pipelines, build_post_composite_pipeline};

//! Live pipeline construction (`build_live_pipelines`, post composite) and WGSL hot-reload impls.

use super::*;
use crate::wgpu_helpers::pipe;

pub(in crate::live) fn build_live_pipelines(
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
            attributes: &wgpu::vertex_attr_array![0 => Float32x3, 1 => Float32x3, 2 => Float32x2, 3 => Float32x4],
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

    let shadow_opaque_pipeline = pipe(
        "live shadow opaque",
        &layouts.shadow_opaque,
        &shader,
        "vs_shadow",
        &mesh_vertex_buffers,
    )
    .depth(shadow_depth_state.clone())
    .build(device);
    let shadow_masked_pipeline = pipe(
        "live shadow masked",
        &layouts.shadow_masked,
        &shader,
        "vs_shadow_masked",
        &mesh_vertex_buffers,
    )
    .frag_empty("fs_shadow_masked")
    .depth(shadow_depth_state.clone())
    .build(device);
    let shadow_skinned_pipeline = pipe(
        "live shadow skinned",
        &layouts.shadow_skinned,
        &shader,
        "vs_skinned_shadow",
        &skinned_vertex_buffers,
    )
    .depth(shadow_depth_state.clone())
    .build(device);
    let shadow_opaque_near_pipeline = pipe(
        "live shadow opaque near",
        &layouts.shadow_opaque,
        &shader,
        "vs_shadow_near",
        &mesh_vertex_buffers,
    )
    .depth(shadow_depth_state.clone())
    .build(device);
    let shadow_masked_near_pipeline = pipe(
        "live shadow masked near",
        &layouts.shadow_masked,
        &shader,
        "vs_shadow_masked_near",
        &mesh_vertex_buffers,
    )
    .frag_empty("fs_shadow_masked")
    .depth(shadow_depth_state.clone())
    .build(device);
    let shadow_skinned_near_pipeline = pipe(
        "live shadow skinned near",
        &layouts.shadow_skinned,
        &shader,
        "vs_skinned_shadow_near",
        &skinned_vertex_buffers,
    )
    .depth(shadow_depth_state)
    .build(device);

    // Pass 2A Early-Z depth prepass (Stage 3C · Agent 3C.1): vertex-only, ZERO color
    // targets (`fragment: None`), writes reversed-Z depth for opaque terrain + static/ISM
    // only. Layouts match the shading pipelines so the `@group(1)` uniforms `vs_main`
    // (wind WPO `draw_material`) / `vs_terrain` (`landscape_splat_meta`) depend on are
    // bound identically and prepass clip depth matches shading clip depth bit-for-bit.
    debug_assert!(!Z_PREPASS_HAS_FRAGMENT && Z_PREPASS_COLOR_TARGET_COUNT == 0);
    let depth_prepass_mesh_pipeline = pipe(
        "live depth prepass mesh (Pass 2A)",
        &layouts.mesh,
        &shader,
        "vs_main",
        &mesh_vertex_buffers,
    )
    .depth(z_prepass_depth_state(depth_format))
    .build(device);
    // Pass 2A-masked (Stage U3.1): depth-only alpha cutout for masked foliage/static.
    // `fs_zprepass_masked` samples albedo alpha and clips empty card pixels so Pass 2B
    // masked shading (`fs_main_opaque`, `Equal` + no depth write) only shades texels
    // whose depth survived the cutout.
    let depth_prepass_masked_pipeline = pipe(
        "live depth prepass masked (Pass 2A)",
        &layouts.mesh,
        &shader,
        "vs_main",
        &mesh_vertex_buffers,
    )
    .frag_empty("fs_zprepass_masked")
    .prim(wgpu::PrimitiveState {
        cull_mode: None,
        ..Default::default()
    })
    .depth(z_prepass_depth_state(depth_format))
    .build(device);
    let depth_prepass_terrain_pipeline = pipe(
        "live depth prepass terrain (Pass 2A)",
        &layouts.terrain,
        &shader,
        "vs_terrain",
        &mesh_vertex_buffers,
    )
    .depth(z_prepass_depth_state(depth_format))
    .build(device);

    let mesh_opaque_pipeline = pipe(
        "live mesh pbr opaque",
        &layouts.mesh,
        &shader,
        "vs_main",
        &mesh_vertex_buffers,
    )
    .frag("fs_main_opaque", hdr_format)
    .depth(opaque_shading_depth_state(depth_format))
    .build(device);
    let mesh_masked_pipeline = pipe(
        "live mesh pbr masked",
        &layouts.mesh,
        &shader,
        "vs_main",
        &mesh_vertex_buffers,
    )
    .frag("fs_main", hdr_format)
    .depth(depth_writing_shading_depth_state(depth_format))
    .build(device);
    let mesh_skinned_pipeline = pipe(
        "live mesh skinned pbr",
        &layouts.mesh_skinned,
        &shader,
        "vs_skinned_main",
        &skinned_vertex_buffers,
    )
    .frag("fs_main", hdr_format)
    .depth(depth_writing_shading_depth_state(depth_format))
    .build(device);
    // Culling stays disabled here deliberately: captured UE landscape triangles are
    // back-facing (wgpu CCW-front) when viewed from above (proven by the landscape
    // weightmap test: `Face::Back` culling removes the visible terrain), and the shared
    // mesh PBR pipelines serve both `two_sided` values, so hardware culling needs a
    // winding audit + split one-sided/two-sided pipeline variants before it is safe.
    let terrain_pipeline = pipe(
        "live landscape terrain",
        &layouts.terrain,
        &shader,
        "vs_terrain",
        &mesh_vertex_buffers,
    )
    .frag("fs_terrain", hdr_format)
    .depth(opaque_shading_depth_state(depth_format))
    .build(device);

    let sky_pipeline = pipe("live sky atmosphere dome", &layouts.sky, &shader, "vs_sky", &[])
        .frag("fs_sky", hdr_format)
        .depth(wgpu::DepthStencilState {
            format: depth_format,
            depth_write_enabled: Some(false),
            depth_compare: Some(wgpu::CompareFunction::Equal),
            stencil: Default::default(),
            bias: Default::default(),
        })
        .build(device);

    // Stage 3H.1: clouds WGSL is hot-loadable (`--clouds-wgsl` / `reload_clouds_wgsl`);
    // callers pass the embedded `VOLUMETRIC_CLOUDS_WGSL` when no override is given.
    // Covered by the same push/pop error scope as `live.wgsl` below, so an invalid
    // override fails construction/reload instead of silently rendering stale clouds.
    let cloud_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("ASA live 3D volumetric clouds shader"),
        source: wgpu::ShaderSource::Wgsl(Cow::Borrowed(clouds_wgsl_source)),
    });
    let comp = |src_factor, dst_factor| wgpu::BlendComponent {
        src_factor,
        dst_factor,
        operation: wgpu::BlendOperation::Add,
    };
    // Pass 3B now raymarches into the CLEARED half-res target (transparent black),
    // not over the sky: premultiplied RGB accumulates over black, and the alpha
    // channel stores cloud opacity (`srcA*1 + dstA*(1-srcA)` over dstA=0) so the
    // bilinear upsample composite can blend with `OneMinusSrcAlpha` exactly.
    let cloud_blend = wgpu::BlendState {
        color: comp(wgpu::BlendFactor::One, wgpu::BlendFactor::OneMinusSrcAlpha),
        alpha: comp(wgpu::BlendFactor::One, wgpu::BlendFactor::OneMinusSrcAlpha),
    };
    let cloud_pipeline = pipe(
        "live 3D volumetric clouds",
        &layouts.clouds,
        &cloud_shader,
        "vs_volumetric_clouds",
        &[],
    )
    .frag_blend("fs_volumetric_clouds", hdr_format, cloud_blend, wgpu::ColorWrites::ALL)
    .build(device);

    let water_buffers = [Some(wgpu::VertexBufferLayout {
        array_stride: 12,
        step_mode: wgpu::VertexStepMode::Vertex,
        attributes: &wgpu::vertex_attr_array![0 => Float32x3],
    })];
    let water_pipeline = pipe(
        "live water surface",
        &layouts.water,
        &shader,
        "vs_water",
        &water_buffers,
    )
    .frag_write("fs_water", hdr_format, wgpu::ColorWrites::ALPHA)
    .depth(wgpu::DepthStencilState {
        format: depth_format,
        depth_write_enabled: Some(false),
        depth_compare: Some(wgpu::CompareFunction::Greater),
        stencil: Default::default(),
        bias: Default::default(),
    })
    .build(device);

    let post_pipeline = pipe("live ACES post", &layouts.post, &shader, "vs_post", &[])
        .frag("fs_post", ldr_format)
        .build(device);

    // Pass 3B half-res helpers: full-res depth -> half-res depth (2x2 nearest max via frag_depth),
    // and half-res premultiplied clouds -> full-res HDR bilinear upsample over the sky.
    let depth_downsample_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("cloud half-res depth downsample shader"),
        source: wgpu::ShaderSource::Wgsl(Cow::Owned(cloud_depth_downsample_wgsl())),
    });
    let cloud_depth_downsample_pipeline = pipe(
        "cloud half-res depth downsample",
        &layouts.cloud_depth_downsample,
        &depth_downsample_shader,
        "vs_depth_downsample",
        &[],
    )
    .frag_empty("fs_depth_downsample")
    .depth(wgpu::DepthStencilState {
        format: depth_format,
        depth_write_enabled: Some(true),
        depth_compare: Some(wgpu::CompareFunction::Always),
        stencil: Default::default(),
        bias: Default::default(),
    })
    .build(device);

    let cloud_upsample_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("cloud half-res upsample shader"),
        source: wgpu::ShaderSource::Wgsl(Cow::Owned(cloud_upsample_wgsl())),
    });
    let cloud_upsample_pipeline = pipe(
        "cloud half-res upsample composite",
        &layouts.cloud_upsample,
        &cloud_upsample_shader,
        "vs_cloud_upsample",
        &[],
    )
    .frag_blend(
        "fs_cloud_upsample",
        hdr_format,
        wgpu::BlendState {
            color: comp(wgpu::BlendFactor::One, wgpu::BlendFactor::OneMinusSrcAlpha),
            alpha: comp(wgpu::BlendFactor::Zero, wgpu::BlendFactor::One),
        },
        wgpu::ColorWrites::ALL,
    )
    .build(device);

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
pub(in crate::live) fn build_post_composite_pipeline(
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
    let pipeline = pipe("live ACES + Slate HUD composite", layout, &shader, "vs_post", &[])
        .frag("fs_post_composite", target_format)
        .build(device);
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
        self.pipes = pipes;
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
        self.pipes.cloud_pipeline = pipes.cloud_pipeline;
        self.pipes.cloud_depth_downsample_pipeline = pipes.cloud_depth_downsample_pipeline;
        self.pipes.cloud_upsample_pipeline = pipes.cloud_upsample_pipeline;
        Ok(t0.elapsed().as_secs_f64() * 1000.0)
    }
}

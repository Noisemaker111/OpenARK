//! Live pipeline construction (`build_live_pipelines`, post composite) and WGSL hot-reload impls.

use super::*;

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

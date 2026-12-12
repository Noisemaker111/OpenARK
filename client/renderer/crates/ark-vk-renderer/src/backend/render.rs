//! Headless backend construction (`ArkRendererBackend::new_headless`).

use super::*;

impl ArkRendererBackend {
    /// Creates a headless GPU backend (no window, no surface) targeting DX12/Vulkan automatically.
    pub fn new_headless(width: u32, height: u32) -> Result<Self, String> {
        // Validate the canonical 6-pass render graph before spinning up GPU resources.
        let (graph_builder, _handles) = FrameGraphBuilder::build_ark_6pass(width, height, width, height);
        let _compiled = graph_builder
            .compile()
            .map_err(|e| format!("6-pass frame graph compile failed: {e}"))?;

        let instance = wgpu::Instance::default();
        let adapter = pollster::block_on(async {
            let hw = instance
                .request_adapter(&wgpu::RequestAdapterOptions {
                    power_preference: wgpu::PowerPreference::HighPerformance,
                    compatible_surface: None,
                    force_fallback_adapter: false,
                    ..Default::default()
                })
                .await;
            match hw {
                Ok(a) => Ok(a),
                Err(_) => {
                    instance
                        .request_adapter(&wgpu::RequestAdapterOptions {
                            power_preference: wgpu::PowerPreference::LowPower,
                            compatible_surface: None,
                            force_fallback_adapter: true,
                            ..Default::default()
                        })
                        .await
                }
            }
        })
        .map_err(|e| format!("failed to acquire headless GPU/software adapter: {e}"))?;

        let info = adapter.get_info();
        let adapter_name = info.name.clone();
        let backend_name = format!("{:?}", info.backend);
        let device_type = format!("{:?}", info.device_type);

        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("ark-vk-renderer-device"),
            required_features: wgpu::Features::empty(),
            required_limits: wgpu::Limits::default(),
            ..Default::default()
        }))
        .map_err(|e| format!("request_device failed: {e}"))?;

        // Offscreen textures
        let shadow_tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("ShadowMap_1024"),
            size: wgpu::Extent3d {
                width: 1024,
                height: 1024,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Depth32Float,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let shadow_view = shadow_tex.create_view(&wgpu::TextureViewDescriptor::default());

        let depth_tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("SceneDepth_D32"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Depth32Float,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let depth_view = depth_tex.create_view(&wgpu::TextureViewDescriptor::default());

        let hiz_tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("HiZ_Mip0_R32F"),
            size: wgpu::Extent3d {
                width: (width / 2).max(1),
                height: (height / 2).max(1),
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::R32Float,
            usage: wgpu::TextureUsages::STORAGE_BINDING | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let hiz_view = hiz_tex.create_view(&wgpu::TextureViewDescriptor::default());

        let ddgi_tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("DDGI_Probes_64x64"),
            size: wgpu::Extent3d {
                width: 64,
                height: 64,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba16Float,
            usage: wgpu::TextureUsages::STORAGE_BINDING | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let ddgi_view = ddgi_tex.create_view(&wgpu::TextureViewDescriptor::default());

        let hdr_tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("SceneHDR_RGBA16F"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba16Float,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let hdr_view = hdr_tex.create_view(&wgpu::TextureViewDescriptor::default());

        let output_tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("OffscreenOutput_RGBA8"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let output_view = output_tex.create_view(&wgpu::TextureViewDescriptor::default());

        let unpadded_bpr = width * 4;
        let align = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
        let padded_bytes_per_row = unpadded_bpr.div_ceil(align) * align;
        let readback_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("OffscreenReadbackStaging"),
            size: u64::from(padded_bytes_per_row) * u64::from(height),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });

        let shadow_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("ShadowPCFSampler"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            compare: Some(wgpu::CompareFunction::LessEqual),
            ..Default::default()
        });
        let linear_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("LinearClampSampler"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });

        // Compile WGSL shader modules
        let sm_hiz = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("hiz_downsample.wgsl"),
            source: wgpu::ShaderSource::Wgsl(WGSL_HIZ_DOWNSAMPLE.into()),
        });
        let sm_ddgi = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("ddgi_probe_update.wgsl"),
            source: wgpu::ShaderSource::Wgsl(wgsl_ddgi_probe_update().into()),
        });
        let sm_instanced = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("instanced_pbr.wgsl"),
            source: wgpu::ShaderSource::Wgsl(wgsl_instanced_pbr().into()),
        });
        let sm_skeletal = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("skeletal_pbr.wgsl"),
            source: wgpu::ShaderSource::Wgsl(wgsl_skeletal_pbr().into()),
        });
        let sm_terrain = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("terrain_pbr.wgsl"),
            source: wgpu::ShaderSource::Wgsl(wgsl_terrain_pbr().into()),
        });
        let sm_sky = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("atmosphere_clouds.wgsl"),
            source: wgpu::ShaderSource::Wgsl(wgsl_atmosphere_clouds().into()),
        });
        let sm_post = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("post_slate_composite.wgsl"),
            source: wgpu::ShaderSource::Wgsl(WGSL_POST_SLATE_COMPOSITE.into()),
        });

        // Bind group layouts
        let bgl_hiz = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("BGL_HiZ"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Depth,
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::StorageTexture {
                        access: wgpu::StorageTextureAccess::WriteOnly,
                        format: wgpu::TextureFormat::R32Float,
                        view_dimension: wgpu::TextureViewDimension::D2,
                    },
                    count: None,
                },
            ],
        });

        let bgl_ddgi = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("BGL_DDGI"),
            entries: &[
                uniform_entry(0, wgpu::ShaderStages::COMPUTE),
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::StorageTexture {
                        access: wgpu::StorageTextureAccess::WriteOnly,
                        format: wgpu::TextureFormat::Rgba16Float,
                        view_dimension: wgpu::TextureViewDimension::D2,
                    },
                    count: None,
                },
            ],
        });

        let bgl_instanced_depth = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("BGL_InstancedDepth"),
            entries: &[
                uniform_entry(0, wgpu::ShaderStages::VERTEX),
                storage_ro_entry(1, wgpu::ShaderStages::VERTEX),
                storage_ro_entry(2, wgpu::ShaderStages::VERTEX),
            ],
        });

        let bgl_instanced = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("BGL_InstancedPBR"),
            entries: &[
                uniform_entry(0, wgpu::ShaderStages::VERTEX_FRAGMENT),
                storage_ro_entry(1, wgpu::ShaderStages::VERTEX),
                storage_ro_entry(2, wgpu::ShaderStages::VERTEX),
                storage_ro_entry(3, wgpu::ShaderStages::VERTEX_FRAGMENT),
                storage_ro_entry(4, wgpu::ShaderStages::FRAGMENT),
                depth_tex_entry(5, wgpu::ShaderStages::FRAGMENT),
                cmp_sampler_entry(6, wgpu::ShaderStages::FRAGMENT),
                float_tex_entry(7, wgpu::ShaderStages::FRAGMENT),
                filt_sampler_entry(8, wgpu::ShaderStages::FRAGMENT),
            ],
        });

        let bgl_skeletal_depth = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("BGL_SkeletalDepth"),
            entries: &[
                uniform_entry(0, wgpu::ShaderStages::VERTEX),
                storage_ro_entry(1, wgpu::ShaderStages::VERTEX),
                storage_ro_entry(2, wgpu::ShaderStages::VERTEX),
                storage_ro_entry(3, wgpu::ShaderStages::VERTEX),
            ],
        });

        let bgl_skeletal = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("BGL_SkeletalPBR"),
            entries: &[
                uniform_entry(0, wgpu::ShaderStages::VERTEX_FRAGMENT),
                storage_ro_entry(1, wgpu::ShaderStages::VERTEX),
                storage_ro_entry(2, wgpu::ShaderStages::VERTEX),
                storage_ro_entry(3, wgpu::ShaderStages::VERTEX),
                storage_ro_entry(4, wgpu::ShaderStages::FRAGMENT),
                storage_ro_entry(5, wgpu::ShaderStages::FRAGMENT),
                depth_tex_entry(6, wgpu::ShaderStages::FRAGMENT),
                cmp_sampler_entry(7, wgpu::ShaderStages::FRAGMENT),
                float_tex_entry(8, wgpu::ShaderStages::FRAGMENT),
                filt_sampler_entry(9, wgpu::ShaderStages::FRAGMENT),
            ],
        });

        let bgl_terrain = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("BGL_TerrainPBR"),
            entries: &[
                uniform_entry(0, wgpu::ShaderStages::VERTEX_FRAGMENT),
                storage_ro_entry(1, wgpu::ShaderStages::FRAGMENT),
                depth_tex_entry(2, wgpu::ShaderStages::FRAGMENT),
                cmp_sampler_entry(3, wgpu::ShaderStages::FRAGMENT),
                float_tex_entry(4, wgpu::ShaderStages::FRAGMENT),
                filt_sampler_entry(5, wgpu::ShaderStages::FRAGMENT),
            ],
        });

        let bgl_sky = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("BGL_Sky"),
            entries: &[uniform_entry(0, wgpu::ShaderStages::VERTEX_FRAGMENT)],
        });

        let bgl_post = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("BGL_PostSlate"),
            entries: &[
                uniform_entry(0, wgpu::ShaderStages::FRAGMENT),
                float_tex_entry(1, wgpu::ShaderStages::FRAGMENT),
                float_tex_entry(2, wgpu::ShaderStages::FRAGMENT),
                filt_sampler_entry(3, wgpu::ShaderStages::FRAGMENT),
            ],
        });

        // Compute pipelines
        let pipe_hiz = create_compute_pipeline(&device, "Pipe_HiZ", &bgl_hiz, &sm_hiz, "cs_hiz_downsample");
        let pipe_ddgi = create_compute_pipeline(&device, "Pipe_DDGI", &bgl_ddgi, &sm_ddgi, "cs_ddgi_update");

        let static_vbuf = static_vertex_layout();
        let skinned_vbuf = skinned_vertex_layout();

        // Graphics pipelines
        let pl_inst_depth = create_pipeline_layout(&device, "PL_InstancedDepth", &bgl_instanced_depth);
        let pl_inst = create_pipeline_layout(&device, "PL_Instanced", &bgl_instanced);
        let pl_skel_depth = create_pipeline_layout(&device, "PL_SkeletalDepth", &bgl_skeletal_depth);
        let pl_skel = create_pipeline_layout(&device, "PL_Skeletal", &bgl_skeletal);
        let pl_terr = create_pipeline_layout(&device, "PL_Terrain", &bgl_terrain);
        let pl_sky = create_pipeline_layout(&device, "PL_Sky", &bgl_sky);
        let pl_post = create_pipeline_layout(&device, "PL_Post", &bgl_post);

        let pipe_instanced_shadow = create_depth_only_pipeline(
            &device,
            "Pipe_InstancedShadow",
            &pl_inst_depth,
            &sm_instanced,
            "vs_shadow",
            &[Some(static_vbuf.clone())],
            true,
        );
        let pipe_instanced_depth = create_depth_only_pipeline(
            &device,
            "Pipe_InstancedDepth",
            &pl_inst_depth,
            &sm_instanced,
            "vs_depth",
            &[Some(static_vbuf.clone())],
            false,
        );
        let pipe_instanced_pbr = create_hdr_color_pipeline(
            &device,
            "Pipe_InstancedPBR",
            &pl_inst,
            &sm_instanced,
            "vs_main",
            "fs_main",
            &[Some(static_vbuf.clone())],
            wgpu::CompareFunction::LessEqual,
            true,
            Some(wgpu::Face::Back),
        );

        let pipe_skel_shadow = create_depth_only_pipeline(
            &device,
            "Pipe_SkelShadow",
            &pl_skel_depth,
            &sm_skeletal,
            "vs_skel_shadow",
            &[Some(skinned_vbuf.clone())],
            true,
        );
        let pipe_skel_depth = create_depth_only_pipeline(
            &device,
            "Pipe_SkelDepth",
            &pl_skel_depth,
            &sm_skeletal,
            "vs_skel_depth",
            &[Some(skinned_vbuf.clone())],
            false,
        );
        let pipe_skel_pbr = create_hdr_color_pipeline(
            &device,
            "Pipe_SkelPBR",
            &pl_skel,
            &sm_skeletal,
            "vs_skel_main",
            "fs_skel_main",
            &[Some(skinned_vbuf)],
            wgpu::CompareFunction::LessEqual,
            false,
            Some(wgpu::Face::Back),
        );

        let pipe_terrain_depth = create_depth_only_pipeline(
            &device,
            "Pipe_TerrainDepth",
            &pl_sky,
            &sm_terrain,
            "vs_terrain_depth",
            &[Some(static_vbuf.clone())],
            false,
        );
        let pipe_terrain_pbr = create_hdr_color_pipeline(
            &device,
            "Pipe_TerrainPBR",
            &pl_terr,
            &sm_terrain,
            "vs_terrain_main",
            "fs_terrain_main",
            &[Some(static_vbuf)],
            wgpu::CompareFunction::LessEqual,
            false,
            Some(wgpu::Face::Back),
        );

        // Sky runs ONLY where depth == 1.0 (zero work on terrain/foliage/dino pixels!)
        let pipe_sky = create_hdr_color_pipeline(
            &device,
            "Pipe_SkyClouds",
            &pl_sky,
            &sm_sky,
            "vs_sky",
            "fs_sky",
            &[],
            wgpu::CompareFunction::Equal,
            false,
            None,
        );

        let pipe_post = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("Pipe_PostSlateComposite"),
            layout: Some(&pl_post),
            vertex: wgpu::VertexState {
                module: &sm_post,
                entry_point: Some("vs_post"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[],
            },
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            fragment: Some(wgpu::FragmentState {
                module: &sm_post,
                entry_point: Some("fs_post"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: wgpu::TextureFormat::Rgba8Unorm,
                    blend: None,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            multiview_mask: None,
            cache: None,
        });

        Ok(Self {
            adapter_name,
            backend_name,
            device_type,
            width,
            height,
            device,
            queue,
            shadow_view,
            depth_view,
            hiz_view,
            ddgi_view,
            hdr_view,
            output_tex,
            output_view,
            readback_buf,
            padded_bytes_per_row,
            shadow_sampler,
            linear_sampler,
            bgl_hiz,
            bgl_ddgi,
            bgl_instanced_depth,
            bgl_instanced,
            bgl_skeletal_depth,
            bgl_skeletal,
            bgl_terrain,
            bgl_sky,
            bgl_post,
            pipe_hiz,
            pipe_ddgi,
            pipe_instanced_shadow,
            pipe_instanced_depth,
            pipe_instanced_pbr,
            pipe_skel_shadow,
            pipe_skel_depth,
            pipe_skel_pbr,
            pipe_terrain_depth,
            pipe_terrain_pbr,
            pipe_sky,
            pipe_post,
            cull_ws: CullWorkspace::with_capacity(16_384, 512, 1024),
        })
    }
}

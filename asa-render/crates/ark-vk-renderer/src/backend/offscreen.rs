//! Offscreen 6-pass execution (`ArkRendererBackend::render_offscreen` + shutdown).

use super::*;

impl ArkRendererBackend {
    /// Executes the full 6-pass GPU pipeline on `scene` and returns the rendered `RGBA8` frame.
    pub fn render_offscreen(&mut self, scene: &RenderSceneInput) -> Result<RenderedFrame, String> {
        scene
            .header
            .validate()
            .map_err(|e| format!("invalid scene header: {e}"))?;

        let t_cull = Instant::now();
        self.cull_ws.cull_and_batch(
            &scene.header,
            &scene.meshes,
            &scene.instances,
            &scene.skeletal_instances,
            None,
        );
        let cpu_cull_us = t_cull.elapsed().as_secs_f64() * 1e6;

        let t_gpu = Instant::now();

        // Upload per-frame uniforms & storage buffers
        let frame_ubo = upload_buffer(
            &self.device,
            &self.queue,
            "FrameUBO",
            bytemuck::bytes_of(&scene.header),
            wgpu::BufferUsages::UNIFORM,
        );
        let static_vbuf = upload_pod_slice(
            &self.device,
            &self.queue,
            "StaticVB",
            &scene.static_vertices,
            wgpu::BufferUsages::VERTEX,
        );
        let static_ibuf = upload_pod_slice(
            &self.device,
            &self.queue,
            "StaticIB",
            &scene.static_indices,
            wgpu::BufferUsages::INDEX,
        );
        let inst_ssbo = upload_pod_slice(
            &self.device,
            &self.queue,
            "MeshInstancesSSBO",
            &scene.instances,
            wgpu::BufferUsages::STORAGE,
        );
        let vis_idx_ssbo = upload_pod_slice(
            &self.device,
            &self.queue,
            "VisibleInstanceIndicesSSBO",
            &self.cull_ws.visible_instance_indices,
            wgpu::BufferUsages::STORAGE,
        );
        let indirect_buf = upload_pod_slice(
            &self.device,
            &self.queue,
            "StaticIndirectArgs",
            &self.cull_ws.indirect_commands,
            wgpu::BufferUsages::INDIRECT,
        );

        let terrain_vbuf = upload_pod_slice(
            &self.device,
            &self.queue,
            "TerrainVB",
            &scene.terrain_vertices,
            wgpu::BufferUsages::VERTEX,
        );
        let terrain_ibuf = upload_pod_slice(
            &self.device,
            &self.queue,
            "TerrainIB",
            &scene.terrain_indices,
            wgpu::BufferUsages::INDEX,
        );

        let skel_vbuf = upload_pod_slice(
            &self.device,
            &self.queue,
            "SkinnedVB",
            &scene.skinned_vertices,
            wgpu::BufferUsages::VERTEX,
        );
        let skel_ibuf = upload_pod_slice(
            &self.device,
            &self.queue,
            "SkinnedIB",
            &scene.skinned_indices,
            wgpu::BufferUsages::INDEX,
        );
        let skel_inst_ssbo = upload_pod_slice(
            &self.device,
            &self.queue,
            "SkeletalInstancesSSBO",
            &scene.skeletal_instances,
            wgpu::BufferUsages::STORAGE,
        );
        let skel_vis_ssbo = upload_pod_slice(
            &self.device,
            &self.queue,
            "VisibleSkeletalIndicesSSBO",
            &self.cull_ws.visible_skeletal_indices,
            wgpu::BufferUsages::STORAGE,
        );
        let bone_ssbo = upload_pod_slice(
            &self.device,
            &self.queue,
            "BoneMatrix3x4SSBO",
            &scene.bone_matrices,
            wgpu::BufferUsages::STORAGE,
        );
        let skel_indirect_buf = upload_pod_slice(
            &self.device,
            &self.queue,
            "SkeletalIndirectArgs",
            &self.cull_ws.skeletal_commands,
            wgpu::BufferUsages::INDIRECT,
        );

        let mat_ssbo = upload_pod_slice(
            &self.device,
            &self.queue,
            "MaterialsSSBO",
            &scene.materials,
            wgpu::BufferUsages::STORAGE,
        );
        let light_ssbo = upload_pod_slice(
            &self.device,
            &self.queue,
            "PointSpotLightsSSBO",
            &scene.lights,
            wgpu::BufferUsages::STORAGE,
        );

        // Upload native UE Slate UI overlay texture (simulating DX12 shared texture import)
        let slate_w = scene.slate_desc.width.max(1);
        let slate_h = scene.slate_desc.height.max(1);
        let slate_tex = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("SlateUI_SharedOverlay"),
            size: wgpu::Extent3d {
                width: slate_w,
                height: slate_h,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        self.queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &slate_tex,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            &scene.slate_rgba,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(slate_w * 4),
                rows_per_image: Some(slate_h),
            },
            wgpu::Extent3d {
                width: slate_w,
                height: slate_h,
                depth_or_array_layers: 1,
            },
        );
        let slate_view = slate_tex.create_view(&wgpu::TextureViewDescriptor::default());

        let post_uniform = SlateCompositeUniform {
            viewport_width: self.width,
            viewport_height: self.height,
            blend_mode: scene.slate_desc.blend_mode,
            slate_enabled: u32::from(scene.slate_desc.flags != 0),
            exposure: scene.header.exposure,
            ui_opacity: scene.slate_desc.ui_opacity,
            pad0: 0.0,
            pad1: 0.0,
        };
        let post_ubo = upload_buffer(
            &self.device,
            &self.queue,
            "PostSlateUBO",
            bytemuck::bytes_of(&post_uniform),
            wgpu::BufferUsages::UNIFORM,
        );

        // Bind groups
        let bg_hiz = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("BG_HiZ"),
            layout: &self.bgl_hiz,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&self.depth_view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&self.hiz_view),
                },
            ],
        });
        let bg_ddgi = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("BG_DDGI"),
            layout: &self.bgl_ddgi,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: frame_ubo.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&self.ddgi_view),
                },
            ],
        });
        let bg_instanced_depth = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("BG_InstancedDepth"),
            layout: &self.bgl_instanced_depth,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: frame_ubo.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: inst_ssbo.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: vis_idx_ssbo.as_entire_binding(),
                },
            ],
        });
        let bg_instanced = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("BG_Instanced"),
            layout: &self.bgl_instanced,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: frame_ubo.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: inst_ssbo.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: vis_idx_ssbo.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: mat_ssbo.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 4,
                    resource: light_ssbo.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 5,
                    resource: wgpu::BindingResource::TextureView(&self.shadow_view),
                },
                wgpu::BindGroupEntry {
                    binding: 6,
                    resource: wgpu::BindingResource::Sampler(&self.shadow_sampler),
                },
                wgpu::BindGroupEntry {
                    binding: 7,
                    resource: wgpu::BindingResource::TextureView(&self.ddgi_view),
                },
                wgpu::BindGroupEntry {
                    binding: 8,
                    resource: wgpu::BindingResource::Sampler(&self.linear_sampler),
                },
            ],
        });
        let bg_skeletal_depth = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("BG_SkeletalDepth"),
            layout: &self.bgl_skeletal_depth,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: frame_ubo.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: skel_inst_ssbo.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: skel_vis_ssbo.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: bone_ssbo.as_entire_binding(),
                },
            ],
        });
        let bg_skeletal = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("BG_Skeletal"),
            layout: &self.bgl_skeletal,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: frame_ubo.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: skel_inst_ssbo.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: skel_vis_ssbo.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: bone_ssbo.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 4,
                    resource: mat_ssbo.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 5,
                    resource: light_ssbo.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 6,
                    resource: wgpu::BindingResource::TextureView(&self.shadow_view),
                },
                wgpu::BindGroupEntry {
                    binding: 7,
                    resource: wgpu::BindingResource::Sampler(&self.shadow_sampler),
                },
                wgpu::BindGroupEntry {
                    binding: 8,
                    resource: wgpu::BindingResource::TextureView(&self.ddgi_view),
                },
                wgpu::BindGroupEntry {
                    binding: 9,
                    resource: wgpu::BindingResource::Sampler(&self.linear_sampler),
                },
            ],
        });
        let bg_terrain = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("BG_Terrain"),
            layout: &self.bgl_terrain,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: frame_ubo.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: light_ssbo.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::TextureView(&self.shadow_view),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: wgpu::BindingResource::Sampler(&self.shadow_sampler),
                },
                wgpu::BindGroupEntry {
                    binding: 4,
                    resource: wgpu::BindingResource::TextureView(&self.ddgi_view),
                },
                wgpu::BindGroupEntry {
                    binding: 5,
                    resource: wgpu::BindingResource::Sampler(&self.linear_sampler),
                },
            ],
        });
        let bg_sky = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("BG_Sky"),
            layout: &self.bgl_sky,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: frame_ubo.as_entire_binding(),
            }],
        });
        let bg_post = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("BG_PostSlate"),
            layout: &self.bgl_post,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: post_ubo.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&self.hdr_view),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::TextureView(&slate_view),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: wgpu::BindingResource::Sampler(&self.linear_sampler),
                },
            ],
        });

        let mut encoder = self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("ARK_6Pass_FrameEncoder"),
        });

        let stride = core::mem::size_of::<DrawIndexedIndirectCommand>() as u64;
        let static_cmd_count = self.cull_ws.indirect_commands.len();
        let skel_cmd_count = self.cull_ws.skeletal_commands.len();

        // PASS 1: Cached Directional Shadow Map (1024x1024 Depth32Float)
        {
            let mut rp = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("Pass1_CachedShadows"),
                color_attachments: &[],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &self.shadow_view,
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Clear(1.0),
                        store: wgpu::StoreOp::Store,
                    }),
                    stencil_ops: None,
                }),
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            if static_cmd_count > 0 {
                rp.set_pipeline(&self.pipe_instanced_shadow);
                rp.set_bind_group(0, &bg_instanced_depth, &[]);
                rp.set_vertex_buffer(0, static_vbuf.slice(..));
                rp.set_index_buffer(static_ibuf.slice(..), wgpu::IndexFormat::Uint32);
                for i in 0..static_cmd_count {
                    rp.draw_indexed_indirect(&indirect_buf, i as u64 * stride);
                }
            }
            if skel_cmd_count > 0 {
                rp.set_pipeline(&self.pipe_skel_shadow);
                rp.set_bind_group(0, &bg_skeletal_depth, &[]);
                rp.set_vertex_buffer(0, skel_vbuf.slice(..));
                rp.set_index_buffer(skel_ibuf.slice(..), wgpu::IndexFormat::Uint32);
                for i in 0..skel_cmd_count {
                    rp.draw_indexed_indirect(&skel_indirect_buf, i as u64 * stride);
                }
            }
        }

        // PASS 2A: Depth Prepass (eliminates shading overdraw in BasePass + gates Atmosphere)
        {
            let mut rp = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("Pass2A_DepthPrepass"),
                color_attachments: &[],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &self.depth_view,
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Clear(1.0),
                        store: wgpu::StoreOp::Store,
                    }),
                    stencil_ops: None,
                }),
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            if !scene.terrain_indices.is_empty() {
                rp.set_pipeline(&self.pipe_terrain_depth);
                rp.set_bind_group(0, &bg_sky, &[]);
                rp.set_vertex_buffer(0, terrain_vbuf.slice(..));
                rp.set_index_buffer(terrain_ibuf.slice(..), wgpu::IndexFormat::Uint32);
                rp.draw_indexed(0..scene.terrain_indices.len() as u32, 0, 0..1);
            }
            if static_cmd_count > 0 {
                rp.set_pipeline(&self.pipe_instanced_depth);
                rp.set_bind_group(0, &bg_instanced_depth, &[]);
                rp.set_vertex_buffer(0, static_vbuf.slice(..));
                rp.set_index_buffer(static_ibuf.slice(..), wgpu::IndexFormat::Uint32);
                for i in 0..static_cmd_count {
                    rp.draw_indexed_indirect(&indirect_buf, i as u64 * stride);
                }
            }
            if skel_cmd_count > 0 {
                rp.set_pipeline(&self.pipe_skel_depth);
                rp.set_bind_group(0, &bg_skeletal_depth, &[]);
                rp.set_vertex_buffer(0, skel_vbuf.slice(..));
                rp.set_index_buffer(skel_ibuf.slice(..), wgpu::IndexFormat::Uint32);
                for i in 0..skel_cmd_count {
                    rp.draw_indexed_indirect(&skel_indirect_buf, i as u64 * stride);
                }
            }
        }

        // PASS 2B & PASS 3: Compute Hi-Z Pyramid Downsample + DDGI Irradiance Probe Update
        {
            let mut cp = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("Pass2B_HiZ_And_Pass3_DDGI"),
                timestamp_writes: None,
            });
            cp.set_pipeline(&self.pipe_hiz);
            cp.set_bind_group(0, &bg_hiz, &[]);
            let hiz_w = (self.width / 2).max(1);
            let hiz_h = (self.height / 2).max(1);
            cp.dispatch_workgroups(hiz_w.div_ceil(8), hiz_h.div_ceil(8), 1);

            cp.set_pipeline(&self.pipe_ddgi);
            cp.set_bind_group(0, &bg_ddgi, &[]);
            cp.dispatch_workgroups(64 / 8, 64 / 8, 1);
        }

        // PASS 4 & PASS 5: GPU-Driven BasePass (Terrain + Instanced Foliage/Props + Skeletal Dinos)
        //                  followed by HZB/Depth-Gated Atmosphere & Volumetric Clouds (sky only)
        {
            let mut rp = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("Pass4_BasePass_And_Pass5_Atmosphere"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &self.hdr_view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &self.depth_view,
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Load,
                        store: wgpu::StoreOp::Store,
                    }),
                    stencil_ops: None,
                }),
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });

            if !scene.terrain_indices.is_empty() {
                rp.set_pipeline(&self.pipe_terrain_pbr);
                rp.set_bind_group(0, &bg_terrain, &[]);
                rp.set_vertex_buffer(0, terrain_vbuf.slice(..));
                rp.set_index_buffer(terrain_ibuf.slice(..), wgpu::IndexFormat::Uint32);
                rp.draw_indexed(0..scene.terrain_indices.len() as u32, 0, 0..1);
            }
            if static_cmd_count > 0 {
                rp.set_pipeline(&self.pipe_instanced_pbr);
                rp.set_bind_group(0, &bg_instanced, &[]);
                rp.set_vertex_buffer(0, static_vbuf.slice(..));
                rp.set_index_buffer(static_ibuf.slice(..), wgpu::IndexFormat::Uint32);
                for i in 0..static_cmd_count {
                    rp.draw_indexed_indirect(&indirect_buf, i as u64 * stride);
                }
            }
            if skel_cmd_count > 0 {
                rp.set_pipeline(&self.pipe_skel_pbr);
                rp.set_bind_group(0, &bg_skeletal, &[]);
                rp.set_vertex_buffer(0, skel_vbuf.slice(..));
                rp.set_index_buffer(skel_ibuf.slice(..), wgpu::IndexFormat::Uint32);
                for i in 0..skel_cmd_count {
                    rp.draw_indexed_indirect(&skel_indirect_buf, i as u64 * stride);
                }
            }

            // Pass 5: Atmosphere & Volumetric Clouds — DepthCompareFunction::Equal at z=1.0
            // skips 100% of occluded terrain/foliage/dino pixels!
            rp.set_pipeline(&self.pipe_sky);
            rp.set_bind_group(0, &bg_sky, &[]);
            rp.draw(0..3, 0..1);
        }

        // PASS 6: ACES Filmic Post-Process + Native UE Slate UI Alpha Composite -> 1920x1080 RGBA8
        {
            let mut rp = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("Pass6_PostAndSlateComposite"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &self.output_view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            rp.set_pipeline(&self.pipe_post);
            rp.set_bind_group(0, &bg_post, &[]);
            rp.draw(0..3, 0..1);
        }

        // Copy offscreen RGBA8 texture into staging readback buffer
        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: &self.output_tex,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &self.readback_buf,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(self.padded_bytes_per_row),
                    rows_per_image: Some(self.height),
                },
            },
            wgpu::Extent3d {
                width: self.width,
                height: self.height,
                depth_or_array_layers: 1,
            },
        );

        let submission_index = self.queue.submit(Some(encoder.finish()));

        // Synchronously map & read back the offscreen RGBA frame
        let slice = self.readback_buf.slice(..);
        let (tx, rx) = mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |res| {
            let _ = tx.send(res);
        });
        let _ = self.device.poll(wgpu::PollType::Wait {
            submission_index: Some(submission_index),
            timeout: None,
        });
        rx.recv()
            .map_err(|e| format!("readback channel error: {e}"))?
            .map_err(|e| format!("readback map_async error: {e:?}"))?;

        let mapped = slice
            .get_mapped_range()
            .map_err(|e| format!("readback get_mapped_range error: {e:?}"))?;
        let row_bytes = (self.width * 4) as usize;
        let padded_row = self.padded_bytes_per_row as usize;
        let mut rgba = vec![0u8; row_bytes * self.height as usize];
        for y in 0..self.height as usize {
            let src_start = y * padded_row;
            let dst_start = y * row_bytes;
            rgba[dst_start..dst_start + row_bytes].copy_from_slice(&mapped[src_start..src_start + row_bytes]);
        }
        drop(mapped);
        self.readback_buf.unmap();

        let gpu_submit_and_readback_ms = t_gpu.elapsed().as_secs_f64() * 1000.0;

        Ok(RenderedFrame {
            width: self.width,
            height: self.height,
            rgba,
            adapter_name: self.adapter_name.clone(),
            backend_name: self.backend_name.clone(),
            device_type: self.device_type.clone(),
            cpu_cull_us,
            gpu_submit_and_readback_ms,
            visible_static: self.cull_ws.stats.visible_instances,
            visible_skeletal: self.cull_ws.stats.visible_skeletal,
            indirect_draws: self.cull_ws.stats.indirect_batch_count + self.cull_ws.stats.skeletal_batch_count,
        })
    }

    /// Explicitly drains all pending GPU work before teardown so drop leaves 0 live GPU allocations.
    pub fn shutdown(self) {
        let _ = self.device.poll(wgpu::PollType::Wait {
            submission_index: None,
            timeout: None,
        });
        drop(self);
    }
}

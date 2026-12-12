//! Pass 3B clouds, Pass 4 water, Pass 5/6 post/swapchain submit impls.

use super::*;

impl LiveBackend {
    /// Uploads per-frame 3D volumetric cloud parameters into the persistent `CloudGpuResources`
    /// uniform buffer (zero per-frame allocations), synchronized with `ResolvedFrameParams`.
    pub(super) fn upload_cloud_uniforms(
        &self,
        packet: &LiveFramePacket,
        sun_dir: [f32; 3],
        resolved: &ResolvedFrameParams,
    ) {
        let cam_z_m = if packet.camera_world_z.is_finite() {
            (packet.camera_world_z * 0.01).clamp(-50.0, 10_000.0)
        } else {
            0.0
        };
        let safe_time = if packet.time_seconds.is_finite() {
            packet.time_seconds
        } else {
            0.0
        };
        let frame_idx = (safe_time.rem_euclid(1024.0) * 60.0) as u32 & 63;
        // Half-res raymarch: report the half-res height so the shader's pixel-footprint
        // Nyquist terms (`pixel_rad = 2/height`) match the actual half-res fragment density.
        let (cloud_half_w, cloud_half_h) = half_res_cloud_extent(self.extent.width, self.extent.height);
        let cloud_u = VolumetricCloudUniforms::from_resolved_params(
            packet.inv_view_projection,
            [0.0, 0.0, cam_z_m],
            sun_dir,
            resolved,
            safe_time,
            frame_idx,
            cloud_half_w,
            cloud_half_h,
        );
        self.queue
            .write_buffer(&self.cloud_gpu.uniform_buffer, 0, bytemuck::bytes_of(&cloud_u));
    }

    /// Pass 3B: Real 3D raymarched volumetric clouds composited with premultiplied alpha over
    /// Pass 3A's atmospheric sky dome and depth-bounded against `depth_copy_tex` so clouds wrap
    /// naturally behind/around tall distant landmarks without cutting through foreground geometry.
    pub(super) fn encode_volumetric_clouds_pass(&self, encoder: &mut wgpu::CommandEncoder) {
        // 3B-0: 2x2 nearest-max depth downsample (full-res depth_copy -> half-res depth) so the
        // unmodified cloud shader loads occlusion depth at half-res fragment coordinates.
        // Clouds timestamp segment begins here so downsample + raymarch + upsample time as one group.
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("Pass 3B-0: Half-Res Depth Downsample"),
                color_attachments: &[],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &self.cloud_half_depth_view,
                    stencil_ops: None,
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Clear(0.0),
                        store: wgpu::StoreOp::Store,
                    }),
                }),
                timestamp_writes: self.ts_writes(Some(TS_CLOUDS_BEGIN), None),
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(&self.pipes.cloud_depth_downsample_pipeline);
            pass.set_bind_group(0, &self.cloud_depth_downsample_bg, &[]);
            pass.draw(0..3, 0..1);
        }

        // 3B-1: Raymarch at HALF resolution (1/4 the pixels) into the cleared half target.
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("Pass 3B-1: 3D Volumetric Clouds (half-res)"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &self.cloud_half_view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(&self.pipes.cloud_pipeline);
            pass.set_bind_group(0, &self.cloud_half_bg, &[]);
            // Stage V2.3: physical SkyAtmosphere LUTs for sun transmittance/ambient.
            pass.set_bind_group(1, &self.sky_lut_cloud_bg, &[]);
            pass.draw(0..3, 0..1);
        }

        // 3B-2: Bilinear upsample + premultiplied composite over the full-res HDR sky.
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("Pass 3B-2: Cloud Bilinear Upsample Composite"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &self.hdr_view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Load,
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: self.ts_writes(None, Some(TS_CLOUDS_END)),
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(&self.pipes.cloud_upsample_pipeline);
            pass.set_bind_group(0, &self.cloud_upsample_bg, &[]);
            pass.draw(0..3, 0..1);
        }
    }

    /// Empty pass that only brackets the water timestamp slots when water is disabled, so the water
    /// segment resolves to ~0 ms instead of reading unwritten queries.
    pub(super) fn encode_disabled_water_timestamp_pass(&self, encoder: &mut wgpu::CommandEncoder) {
        let _pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("Pass 4: Water (disabled, timestamps only)"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &self.hdr_view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Load,
                    // MUST be Store (not Discard): Discard may legally drop the HDR contents
                    // the post pass still needs to sample.
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: self.ts_writes(Some(TS_WATER_BEGIN), Some(TS_WATER_END)),
            occlusion_query_set: None,
            multiview_mask: None,
        });
    }

    pub(super) fn encode_water_pass(&self, encoder: &mut wgpu::CommandEncoder) {
        // --- Pass 4: Hardware Depth-Tested Water Mask (writes HDR alpha = 0.0; RGB seabed stays pristine for Pass 5 SSR+refraction!) ---
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("Pass 4: Water Surface"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &self.hdr_view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Load,
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                view: &self.depth_view,
                stencil_ops: None,
                depth_ops: Some(wgpu::Operations {
                    load: wgpu::LoadOp::Load,
                    store: wgpu::StoreOp::Discard,
                }),
            }),
            timestamp_writes: self.ts_writes(Some(TS_WATER_BEGIN), Some(TS_WATER_END)),
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.set_pipeline(&self.pipes.water_pipeline);
        pass.set_bind_group(0, &self.frame_bind_group, &[]);
        pass.set_bind_group(1, &self.water_depth_bg, &[]);
        pass.set_vertex_buffer(0, self.water_vb.slice(..));
        pass.set_index_buffer(self.water_ib.slice(..), wgpu::IndexFormat::Uint32);
        pass.draw_indexed(0..self.water_index_count, 0, 0..1);
    }

    pub(super) fn encode_post_pass(&self, encoder: &mut wgpu::CommandEncoder, ldr_view: &wgpu::TextureView) {
        // --- Pass 5: ACES Filmic Tonemap -> sRGB Output ---
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("Pass 5: ACES Filmic Post"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: ldr_view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: self.ts_writes(Some(TS_POST_BEGIN), Some(TS_POST_END)),
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.set_pipeline(&self.pipes.post_pipeline);
        pass.set_bind_group(0, &self.post_bg, &[]);
        pass.set_bind_group(1, &self.water_depth_bg, &[]);
        pass.set_bind_group(2, &self.frame_bind_group, &[]);
        pass.draw(0..3, 0..1);
    }

    pub(super) fn submit_and_readback(
        &mut self,
        mut encoder: wgpu::CommandEncoder,
        start: Instant,
        upload_ms: f64,
    ) -> Result<LiveImage, String> {
        encoder.copy_texture_to_buffer(
            self.target.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &self.readback,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(self.pitch),
                    rows_per_image: Some(self.extent.height),
                },
            },
            self.extent,
        );
        let image_bytes = u64::from(self.pitch) * u64::from(self.extent.height);
        if let Some(query) = &self.query {
            encoder.resolve_query_set(query, 0..TIMESTAMP_QUERY_COUNT, &self.resolve, 0);
            encoder.copy_buffer_to_buffer(&self.resolve, 0, &self.readback, image_bytes, TIMESTAMP_READBACK_BYTES);
        }

        let index = self.queue.submit([encoder.finish()]);
        let (send, recv) = mpsc::sync_channel(1);
        self.readback.slice(..).map_async(wgpu::MapMode::Read, move |result| {
            let _ = send.send(result);
        });
        self.device
            .poll(wgpu::PollType::Wait {
                submission_index: Some(index),
                timeout: None,
            })
            .map_err(|e| e.to_string())?;
        recv.recv().map_err(|e| e.to_string())?.map_err(|e| e.to_string())?;
        let mapped = self.readback.slice(..).get_mapped_range().map_err(|e| e.to_string())?;
        let (pixels, timestamps) = mapped.split_at(image_bytes as usize);
        let mut ts = [0u64; TIMESTAMP_QUERY_COUNT as usize];
        if self.query.is_some() {
            for (i, t) in ts.iter_mut().enumerate() {
                *t = u64::from_le_bytes(timestamps[i * 8..i * 8 + 8].try_into().unwrap_or([0; 8]));
            }
        }
        let period = self.queue.get_timestamp_period();
        let pass_gpu_ms = pass_gpu_ms_from_timestamps(&ts, period);
        let (z_prepass_ms, opaque_shade_ms) = pass2_split_ms_from_timestamps(&ts, period);
        let gpu_ms = total_gpu_ms_from_timestamps(&ts, period);
        self.last_pass_gpu_ms = pass_gpu_ms;
        let rgba = pixels
            .chunks_exact(self.pitch as usize)
            .flat_map(|row| &row[..self.extent.width as usize * 4])
            .copied()
            .collect();
        drop(mapped);
        self.readback.unmap();
        Ok(LiveImage {
            rgba,
            gpu_ms,
            pass_gpu_ms,
            z_prepass_ms,
            opaque_shade_ms,
            draw_state_changes_saved: self.last_draw_state_changes_saved,
            upload_ms,
            submit_and_readback_ms: start.elapsed().as_secs_f64() * 1000.0,
        })
    }
}

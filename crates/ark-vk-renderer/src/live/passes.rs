//! 5/6-pass GPU command encoding:
//! - Pass 1A/1B: 2-cascade sun shadow map (near +-28 m + far +-80 m)
//! - Pass 2+3: HDR PBR/terrain/skinned main pass + depth-gated atmospheric sky & clouds
//! - Pass 4: Depth-aware physically-based live water surface
//! - Pass 5: ACES filmic tonemap + readback/timestamp resolve (ShadowPreview / replay)
//! - Pass 6: Direct swapchain ACES tonemap + native UE5 Slate HUD alpha composite (Phase 2E cutover,
//!           ZERO CPU staging readback, GPU-only timeline semaphore wait/signal!)

use std::{
    sync::{atomic::Ordering, mpsc},
    time::Instant,
};

use ash::vk;

use super::clouds::VolumetricCloudUniforms;
use super::resources::interop_format_needs_srgb_encode;
use super::{
    build_sun_ortho_zup, normalize3, LiveBackend, LiveFramePacket, LiveFrameUniform, LiveImage,
    LiveInteropFrameResult,
};

impl LiveBackend {
    pub fn render(&mut self, packet: &LiveFramePacket) -> Result<LiveImage, String> {
        if packet.draws.is_empty()
            && packet.skinned_draws.is_empty()
            && packet.landscape_draws.is_empty()
        {
            return Err("no live UE geometry in the captured view".into());
        }
        let start = Instant::now();
        let upload_start = Instant::now();

        self.upload_frame_dynamic_buffers(packet);

        // 2-cascade camera-centered orthographic sun view-projections:
        // Near +-28 m (2.7 cm/texel crisp foreground palm/beach shadows) + Far +-100 m (treeline/cliffs)
        let sun_dir = normalize3(packet.sun_direction);
        let sun_vp_near = build_sun_ortho_zup(sun_dir, 2_800.0, 14_000.0);
        let sun_vp = build_sun_ortho_zup(sun_dir, 10_000.0, 26_000.0);

        let uniform = LiveFrameUniform {
            view_proj: packet.view_projection,
            inv_view_proj: packet.inv_view_projection,
            sun_view_proj: sun_vp,
            sun_view_proj_near: sun_vp_near,
            sun_dir_intensity: [sun_dir[0], sun_dir[1], sun_dir[2], packet.sun_intensity],
            sun_color_exposure: [
                packet.sun_color[0],
                packet.sun_color[1],
                packet.sun_color[2],
                1.08, // ACES exposure
            ],
            // Tropical ARK sky palette (linear sRGB)
            sky_zenith_time: [0.11, 0.36, 0.64, packet.time_seconds],
            sky_horizon_fog: [0.64, 0.76, 0.80, 0.0000032],
            water_and_cam: [
                packet.water_level_rel_z,
                if packet.water_enabled { 1.0 } else { 0.0 },
                packet.camera_world_z,
                self.extent.width as f32,
            ],
            viewport_and_lights: [
                self.extent.height as f32,
                packet.lights.len() as f32,
                0.0,
                0.0,
            ],
        };
        self.queue
            .write_buffer(&self.frame_uniform, 0, bytemuck::bytes_of(&uniform));
        self.upload_cloud_uniforms(packet, sun_dir);
        let upload_ms = upload_start.elapsed().as_secs_f64() * 1000.0;

        let mut encoder = self.device.create_command_encoder(&Default::default());
        let ldr_view = self.target.create_view(&Default::default());

        self.encode_shadow_passes(&mut encoder, packet);
        self.encode_main_and_sky_pass(&mut encoder, packet);
        // Snapshot scene depth once for Pass 3B volumetric clouds depth-wrapping + Pass 4/5 water SSR & post.
        encoder.copy_texture_to_texture(
            self.depth_tex.as_image_copy(),
            self.depth_copy_tex.as_image_copy(),
            self.extent,
        );
        self.encode_volumetric_clouds_pass(&mut encoder);
        if packet.water_enabled {
            self.encode_water_pass(&mut encoder);
        }
        self.encode_post_pass(&mut encoder, &ldr_view);

        self.submit_and_readback(encoder, start, upload_ms)
    }

    /// Phase 2E direct D3D12 <-> Vulkan swapchain cutover render with **ZERO CPU staging readback**:
    /// renders Passes 1–4 into HDR targets, composites Pass 6 (ACES + native UE5 Slate HUD alpha)
    /// directly into the imported shared target for `backbuffer_index`, waits GPU-side on
    /// `timeline_sem >= wait_fence_value`, and signals `timeline_sem = signal_fence_value` back to D3D12!
    pub fn render_to_interop_swapchain(
        &mut self,
        packet: &LiveFramePacket,
        backbuffer_index: u32,
        wait_fence_value: u64,
        signal_fence_value: u64,
        slate_blend_mode: u32,
    ) -> Result<LiveInteropFrameResult, String> {
        if packet.draws.is_empty()
            && packet.skinned_draws.is_empty()
            && packet.landscape_draws.is_empty()
        {
            return Err("no live UE geometry in the captured view".into());
        }
        let (target_format, bb_count, sem_raw) = {
            let Some(interop) = self.swapchain_interop.as_ref() else {
                return Err("swapchain interop not configured".into());
            };
            (
                interop.target_format,
                interop.backbuffers.len(),
                interop.timeline_sem.semaphore,
            )
        };
        if (backbuffer_index as usize) >= bb_count {
            return Err(format!(
                "backbuffer_index {backbuffer_index} out of range ({bb_count})"
            ));
        }

        let start = Instant::now();
        let upload_start = Instant::now();

        self.upload_frame_dynamic_buffers(packet);

        let sun_dir = normalize3(packet.sun_direction);
        let sun_vp_near = build_sun_ortho_zup(sun_dir, 2_800.0, 14_000.0);
        let sun_vp = build_sun_ortho_zup(sun_dir, 10_000.0, 26_000.0);

        let uniform = LiveFrameUniform {
            view_proj: packet.view_projection,
            inv_view_proj: packet.inv_view_projection,
            sun_view_proj: sun_vp,
            sun_view_proj_near: sun_vp_near,
            sun_dir_intensity: [sun_dir[0], sun_dir[1], sun_dir[2], packet.sun_intensity],
            sun_color_exposure: [
                packet.sun_color[0],
                packet.sun_color[1],
                packet.sun_color[2],
                1.08,
            ],
            sky_zenith_time: [0.11, 0.36, 0.64, packet.time_seconds],
            sky_horizon_fog: [0.64, 0.76, 0.80, 0.0000032],
            water_and_cam: [
                packet.water_level_rel_z,
                if packet.water_enabled { 1.0 } else { 0.0 },
                packet.camera_world_z,
                self.extent.width as f32,
            ],
            viewport_and_lights: [
                self.extent.height as f32,
                packet.lights.len() as f32,
                slate_blend_mode as f32,
                if interop_format_needs_srgb_encode(target_format) {
                    1.0
                } else {
                    0.0
                },
            ],
        };
        self.queue
            .write_buffer(&self.frame_uniform, 0, bytemuck::bytes_of(&uniform));
        self.upload_cloud_uniforms(packet, sun_dir);
        let upload_ms = upload_start.elapsed().as_secs_f64() * 1000.0;

        // Harvest any completed 16-byte GPU timestamp slots non-blockingly so we report live
        // RTX 3070 `gpu_ms` on every frame with ZERO GPU stalls and ZERO 2-slot deadlock!
        let _ = self.device.poll(wgpu::PollType::Poll);
        let mut measured_gpu_ms = self
            .swapchain_interop
            .as_ref()
            .map(|i| i.last_gpu_ms)
            .unwrap_or(0.0);
        if let Some(interop) = self.swapchain_interop.as_mut() {
            for slot in 0..2 {
                if interop.ts_mapped[slot] && interop.ts_ready[slot].load(Ordering::Acquire) {
                    if let Ok(mapped) = interop.ts_readback[slot].slice(..).get_mapped_range() {
                        let t0 = u64::from_le_bytes(mapped[..8].try_into().unwrap());
                        let t1 = u64::from_le_bytes(mapped[8..16].try_into().unwrap());
                        let ms = t1.saturating_sub(t0) as f64
                            * f64::from(self.queue.get_timestamp_period())
                            / 1e6;
                        if ms.is_finite() && ms > 0.0 && ms < 1_000.0 {
                            interop.last_gpu_ms = ms;
                            measured_gpu_ms = ms;
                        }
                        drop(mapped);
                        interop.ts_readback[slot].unmap();
                    }
                    interop.ts_mapped[slot] = false;
                    interop.ts_ready[slot].store(false, Ordering::Release);
                }
            }
        }

        let mut encoder = self.device.create_command_encoder(&Default::default());
        self.encode_shadow_passes(&mut encoder, packet);
        self.encode_main_and_sky_pass(&mut encoder, packet);
        // Snapshot scene depth once for Pass 3B volumetric clouds depth-wrapping + Pass 4/6 water SSR & post.
        encoder.copy_texture_to_texture(
            self.depth_tex.as_image_copy(),
            self.depth_copy_tex.as_image_copy(),
            self.extent,
        );
        self.encode_volumetric_clouds_pass(&mut encoder);
        if packet.water_enabled {
            self.encode_water_pass(&mut encoder);
        }

        // Pass 6: ACES Filmic Tonemap + Native UE5 Slate HUD Alpha Composite directly into the
        // imported D3D12 backbuffer/proxy target!
        {
            let interop = self.swapchain_interop.as_ref().unwrap();
            let target_view = &interop.backbuffers[backbuffer_index as usize].view;
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("Pass 6: Direct SwapChain ACES + Slate Composite"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: target_view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: Some(wgpu::RenderPassTimestampWrites {
                    query_set: &self.query,
                    beginning_of_pass_write_index: None,
                    end_of_pass_write_index: Some(1),
                }),
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(&interop.post_composite_pipeline);
            pass.set_bind_group(0, &interop.post_composite_bg, &[]);
            pass.set_bind_group(1, &self.water_depth_bg, &[]);
            pass.set_bind_group(2, &self.frame_bind_group, &[]);
            pass.draw(0..3, 0..1);
        }

        let write_ts_slot = self
            .swapchain_interop
            .as_ref()
            .and_then(|i| (0..2).find(|&s| !i.ts_mapped[s]));
        if let Some(slot) = write_ts_slot {
            encoder.resolve_query_set(&self.query, 0..2, &self.resolve, 0);
            let ts_dst = &self.swapchain_interop.as_ref().unwrap().ts_readback[slot];
            encoder.copy_buffer_to_buffer(&self.resolve, 0, ts_dst, 0, 16);
        }

        // Stage GPU-only external timeline semaphore wait (D3D12 -> Vulkan) and signal (Vulkan -> D3D12)
        // directly onto wgpu-hal's Vulkan queue BEFORE submit! Zero CPU waits!
        unsafe {
            let hal_queue = self
                .queue
                .as_hal::<wgpu::hal::api::Vulkan>()
                .ok_or_else(|| "Vulkan HAL queue unavailable".to_owned())?;
            if wait_fence_value > 0 {
                hal_queue.add_wait_semaphore(
                    sem_raw,
                    Some(wait_fence_value),
                    vk::PipelineStageFlags::FRAGMENT_SHADER,
                );
            }
            if signal_fence_value > 0 {
                hal_queue.add_signal_semaphore(sem_raw, Some(signal_fence_value));
            }
        }

        let _sub_idx = self.queue.submit([encoder.finish()]);

        if let Some(slot) = write_ts_slot {
            if let Some(interop) = self.swapchain_interop.as_mut() {
                interop.ts_ready[slot].store(false, Ordering::Release);
                let ready = interop.ts_ready[slot].clone();
                interop.ts_readback[slot]
                    .slice(..)
                    .map_async(wgpu::MapMode::Read, move |res| {
                        if res.is_ok() {
                            ready.store(true, Ordering::Release);
                        }
                    });
                interop.ts_mapped[slot] = true;
            }
        }

        Ok(LiveInteropFrameResult {
            gpu_ms: measured_gpu_ms,
            upload_ms,
            submit_ms: start.elapsed().as_secs_f64() * 1000.0,
        })
    }

    fn encode_shadow_passes(&self, encoder: &mut wgpu::CommandEncoder, packet: &LiveFramePacket) {
        // --- Pass 1A: High-Res Near Sun Shadow Cascade (2048x2048, +-22 m -> 2.1 cm/texel!) ---
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("Pass 1A: Near Sun Shadow Map"),
                color_attachments: &[],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &self.shadow_near_view,
                    stencil_ops: None,
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Clear(1.0),
                        store: wgpu::StoreOp::Store,
                    }),
                }),
                timestamp_writes: Some(wgpu::RenderPassTimestampWrites {
                    query_set: &self.query,
                    beginning_of_pass_write_index: Some(0),
                    end_of_pass_write_index: None,
                }),
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_bind_group(0, &self.shadow_frame_bind_group, &[]);
            pass.set_vertex_buffer(1, self.instance_buffer.slice(..));

            pass.set_pipeline(&self.shadow_opaque_near_pipeline);
            for draw in &packet.draws {
                if !draw.cast_shadow || !draw.near_shadow || draw.alpha_masked {
                    continue;
                }
                let Some(mesh) = self.meshes.get(&draw.mesh_key) else {
                    continue;
                };
                pass.set_vertex_buffer(0, mesh.vertices.slice(..));
                pass.set_index_buffer(mesh.indices.slice(..), wgpu::IndexFormat::Uint32);
                pass.draw_indexed(draw.indices.clone(), 0, draw.instances.clone());
            }

            pass.set_pipeline(&self.shadow_masked_near_pipeline);
            for draw in &packet.draws {
                if !draw.cast_shadow || !draw.near_shadow || !draw.alpha_masked {
                    continue;
                }
                let Some(mesh) = self.meshes.get(&draw.mesh_key) else {
                    continue;
                };
                let tex_bg = self.resolve_texture_bg(draw.texture_key);
                pass.set_bind_group(1, tex_bg, &[]);
                pass.set_vertex_buffer(0, mesh.vertices.slice(..));
                pass.set_index_buffer(mesh.indices.slice(..), wgpu::IndexFormat::Uint32);
                pass.draw_indexed(draw.indices.clone(), 0, draw.instances.clone());
            }

            if !packet.skinned_draws.is_empty() {
                pass.set_pipeline(&self.shadow_skinned_near_pipeline);
                pass.set_bind_group(0, &self.shadow_frame_bind_group, &[]);
                pass.set_bind_group(1, &self.fallback_texture_bg, &[]);
                pass.set_bind_group(2, &self.bone_bind_group, &[]);
                pass.set_vertex_buffer(1, self.skinned_instance_buffer.slice(..));
                for draw in &packet.skinned_draws {
                    if !draw.cast_shadow {
                        continue;
                    }
                    let Some(mesh) = self.skinned_meshes.get(&draw.mesh_key) else {
                        continue;
                    };
                    pass.set_vertex_buffer(0, mesh.vertices.slice(..));
                    pass.set_index_buffer(mesh.indices.slice(..), wgpu::IndexFormat::Uint32);
                    pass.draw_indexed(draw.indices.clone(), 0, draw.instances.clone());
                }
            }
        }

        // --- Pass 1B: Far Sun Shadow Cascade (2048x2048, +-105 m -> 10.2 cm/texel) ---
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("Pass 1B: Far Sun Shadow Map"),
                color_attachments: &[],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &self.shadow_view,
                    stencil_ops: None,
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Clear(1.0),
                        store: wgpu::StoreOp::Store,
                    }),
                }),
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_bind_group(0, &self.shadow_frame_bind_group, &[]);
            pass.set_vertex_buffer(1, self.instance_buffer.slice(..));

            // 1A: Opaque static/ISM/skeletal + landscape shadow casters
            pass.set_pipeline(&self.shadow_opaque_pipeline);
            for draw in &packet.draws {
                if !draw.cast_shadow || draw.alpha_masked {
                    continue;
                }
                let Some(mesh) = self.meshes.get(&draw.mesh_key) else {
                    continue;
                };
                pass.set_vertex_buffer(0, mesh.vertices.slice(..));
                pass.set_index_buffer(mesh.indices.slice(..), wgpu::IndexFormat::Uint32);
                pass.draw_indexed(draw.indices.clone(), 0, draw.instances.clone());
            }
            for tile in &packet.landscape_draws {
                let Some(mesh) = self.meshes.get(&tile.mesh_key) else {
                    continue;
                };
                pass.set_vertex_buffer(0, mesh.vertices.slice(..));
                pass.set_index_buffer(mesh.indices.slice(..), wgpu::IndexFormat::Uint32);
                pass.draw_indexed(0..mesh.index_count, 0, tile.instances.clone());
            }

            // 1B: Alpha-tested foliage shadow casters (real palm-frond shadows, including behind-camera canopy!)
            pass.set_pipeline(&self.shadow_masked_pipeline);
            for draw in &packet.draws {
                if !draw.cast_shadow || !draw.alpha_masked {
                    continue;
                }
                let Some(mesh) = self.meshes.get(&draw.mesh_key) else {
                    continue;
                };
                let tex_bg = self.resolve_texture_bg(draw.texture_key);
                pass.set_bind_group(1, tex_bg, &[]);
                pass.set_vertex_buffer(0, mesh.vertices.slice(..));
                pass.set_index_buffer(mesh.indices.slice(..), wgpu::IndexFormat::Uint32);
                pass.draw_indexed(draw.indices.clone(), 0, draw.instances.clone());
            }

            // 1C: GPU-skinned skeletal shadow casters (animated dinos!)
            if !packet.skinned_draws.is_empty() {
                pass.set_pipeline(&self.shadow_skinned_pipeline);
                pass.set_bind_group(0, &self.shadow_frame_bind_group, &[]);
                pass.set_bind_group(1, &self.fallback_texture_bg, &[]);
                pass.set_bind_group(2, &self.bone_bind_group, &[]);
                pass.set_vertex_buffer(1, self.skinned_instance_buffer.slice(..));
                for draw in &packet.skinned_draws {
                    if !draw.cast_shadow {
                        continue;
                    }
                    let Some(mesh) = self.skinned_meshes.get(&draw.mesh_key) else {
                        continue;
                    };
                    pass.set_vertex_buffer(0, mesh.vertices.slice(..));
                    pass.set_index_buffer(mesh.indices.slice(..), wgpu::IndexFormat::Uint32);
                    pass.draw_indexed(draw.indices.clone(), 0, draw.instances.clone());
                }
            }
        }
    }

    fn encode_main_and_sky_pass(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        packet: &LiveFramePacket,
    ) {
        // --- Pass 2 + Pass 3: HDR Opaque/Masked PBR + Landscape + Depth-Gated Sky/Clouds ---
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("Pass 2+3: HDR PBR + Terrain + Sky"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &self.hdr_view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color {
                        r: 0.20,
                        g: 0.42,
                        b: 0.72,
                        a: 1.0,
                    }),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                view: &self.depth_view,
                stencil_ops: None,
                depth_ops: Some(wgpu::Operations {
                    load: wgpu::LoadOp::Clear(0.0),
                    store: wgpu::StoreOp::Store,
                }),
            }),
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.set_bind_group(0, &self.frame_bind_group, &[]);
        pass.set_vertex_buffer(1, self.instance_buffer.slice(..));

        // 2A: Live ALandscape terrain first (early-Z anchor for the beach & hills!)
        if !packet.landscape_draws.is_empty() {
            pass.set_pipeline(&self.terrain_pipeline);
            for tile in &packet.landscape_draws {
                let Some(mesh) = self.meshes.get(&tile.mesh_key) else {
                    continue;
                };
                let wm_bg = self.resolve_landscape_weightmap_bg(tile.mesh_key);
                pass.set_bind_group(1, wm_bg, &[]);
                pass.set_vertex_buffer(0, mesh.vertices.slice(..));
                pass.set_index_buffer(mesh.indices.slice(..), wgpu::IndexFormat::Uint32);
                pass.draw_indexed(0..mesh.index_count, 0, tile.instances.clone());
            }
        }

        // 2B: Opaque textured PBR meshes (skip shadow-only behind-camera casters!)
        pass.set_pipeline(&self.mesh_opaque_pipeline);
        for draw in &packet.draws {
            if draw.alpha_masked || draw.shadow_only {
                continue;
            }
            let Some(mesh) = self.meshes.get(&draw.mesh_key) else {
                continue;
            };
            let tex_bg = self.resolve_texture_bg(draw.texture_key);
            pass.set_bind_group(1, tex_bg, &[]);
            pass.set_vertex_buffer(0, mesh.vertices.slice(..));
            pass.set_index_buffer(mesh.indices.slice(..), wgpu::IndexFormat::Uint32);
            pass.draw_indexed(draw.indices.clone(), 0, draw.instances.clone());
        }

        // 2C: Alpha-tested foliage cutout PBR meshes
        pass.set_pipeline(&self.mesh_masked_pipeline);
        for draw in &packet.draws {
            if !draw.alpha_masked || draw.shadow_only {
                continue;
            }
            let Some(mesh) = self.meshes.get(&draw.mesh_key) else {
                continue;
            };
            let tex_bg = self.resolve_texture_bg(draw.texture_key);
            pass.set_bind_group(1, tex_bg, &[]);
            pass.set_vertex_buffer(0, mesh.vertices.slice(..));
            pass.set_index_buffer(mesh.indices.slice(..), wgpu::IndexFormat::Uint32);
            pass.draw_indexed(draw.indices.clone(), 0, draw.instances.clone());
        }

        // 2D: GPU-skinned skeletal PBR meshes (animated dinos + 1P arms!)
        if !packet.skinned_draws.is_empty() {
            pass.set_pipeline(&self.mesh_skinned_pipeline);
            pass.set_bind_group(0, &self.frame_bind_group, &[]);
            pass.set_bind_group(2, &self.bone_bind_group, &[]);
            pass.set_vertex_buffer(1, self.skinned_instance_buffer.slice(..));
            for draw in &packet.skinned_draws {
                if draw.shadow_only {
                    continue;
                }
                let Some(mesh) = self.skinned_meshes.get(&draw.mesh_key) else {
                    continue;
                };
                let tex_bg = self.resolve_texture_bg(draw.texture_key);
                pass.set_bind_group(1, tex_bg, &[]);
                pass.set_vertex_buffer(0, mesh.vertices.slice(..));
                pass.set_index_buffer(mesh.indices.slice(..), wgpu::IndexFormat::Uint32);
                pass.draw_indexed(draw.indices.clone(), 0, draw.instances.clone());
            }
        }

        // 3A: Depth-gated atmospheric Rayleigh/Mie sky dome (runs ONLY where depth == 0.0!)
        pass.set_pipeline(&self.sky_pipeline);
        pass.draw(0..3, 0..1);
    }

    /// Uploads per-frame 3D volumetric cloud parameters into the persistent `CloudGpuResources`
    /// uniform buffer (zero per-frame allocations).
    fn upload_cloud_uniforms(&self, packet: &LiveFramePacket, sun_dir: [f32; 3]) {
        let cam_z_m = (packet.camera_world_z * 0.01).clamp(-50.0, 10_000.0);
        let safe_time = if packet.time_seconds.is_finite() {
            packet.time_seconds
        } else {
            0.0
        };
        let frame_idx = (safe_time.rem_euclid(1024.0) * 60.0) as u32 & 63;
        let cloud_u = VolumetricCloudUniforms::island_daylight(
            packet.inv_view_projection,
            [0.0, 0.0, cam_z_m],
            sun_dir,
            packet.sun_color,
            packet.sun_intensity,
            safe_time,
            frame_idx,
            self.extent.width,
            self.extent.height,
        );
        self.queue.write_buffer(
            &self.cloud_gpu.uniform_buffer,
            0,
            bytemuck::bytes_of(&cloud_u),
        );
    }

    /// Pass 3B: Real 3D raymarched volumetric clouds composited with premultiplied alpha over
    /// Pass 3A's atmospheric sky dome and depth-bounded against `depth_copy_tex` so clouds wrap
    /// naturally behind/around tall distant landmarks without cutting through foreground geometry.
    fn encode_volumetric_clouds_pass(&self, encoder: &mut wgpu::CommandEncoder) {
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("Pass 3B: 3D Volumetric Clouds"),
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
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.set_pipeline(&self.cloud_pipeline);
        pass.set_bind_group(0, &self.cloud_bg, &[]);
        pass.draw(0..3, 0..1);
    }

    fn encode_water_pass(&self, encoder: &mut wgpu::CommandEncoder) {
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
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.set_pipeline(&self.water_pipeline);
        pass.set_bind_group(0, &self.frame_bind_group, &[]);
        pass.set_bind_group(1, &self.water_depth_bg, &[]);
        pass.set_vertex_buffer(0, self.water_vb.slice(..));
        pass.set_index_buffer(self.water_ib.slice(..), wgpu::IndexFormat::Uint32);
        pass.draw_indexed(0..self.water_index_count, 0, 0..1);
    }

    fn encode_post_pass(&self, encoder: &mut wgpu::CommandEncoder, ldr_view: &wgpu::TextureView) {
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
            timestamp_writes: Some(wgpu::RenderPassTimestampWrites {
                query_set: &self.query,
                beginning_of_pass_write_index: None,
                end_of_pass_write_index: Some(1),
            }),
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.set_pipeline(&self.post_pipeline);
        pass.set_bind_group(0, &self.post_bg, &[]);
        pass.set_bind_group(1, &self.water_depth_bg, &[]);
        pass.set_bind_group(2, &self.frame_bind_group, &[]);
        pass.draw(0..3, 0..1);
    }

    fn submit_and_readback(
        &self,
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
        encoder.resolve_query_set(&self.query, 0..2, &self.resolve, 0);
        encoder.copy_buffer_to_buffer(&self.resolve, 0, &self.readback, image_bytes, 16);

        let index = self.queue.submit([encoder.finish()]);
        let (send, recv) = mpsc::sync_channel(1);
        self.readback
            .slice(..)
            .map_async(wgpu::MapMode::Read, move |result| {
                let _ = send.send(result);
            });
        self.device
            .poll(wgpu::PollType::Wait {
                submission_index: Some(index),
                timeout: None,
            })
            .map_err(|e| e.to_string())?;
        recv.recv()
            .map_err(|e| e.to_string())?
            .map_err(|e| e.to_string())?;
        let mapped = self
            .readback
            .slice(..)
            .get_mapped_range()
            .map_err(|e| e.to_string())?;
        let (pixels, timestamps) = mapped.split_at(image_bytes as usize);
        let t0 = u64::from_le_bytes(timestamps[..8].try_into().unwrap());
        let t1 = u64::from_le_bytes(timestamps[8..].try_into().unwrap());
        let rgba = pixels
            .chunks_exact(self.pitch as usize)
            .flat_map(|row| &row[..self.extent.width as usize * 4])
            .copied()
            .collect();
        drop(mapped);
        self.readback.unmap();
        Ok(LiveImage {
            rgba,
            gpu_ms: t1.saturating_sub(t0) as f64 * f64::from(self.queue.get_timestamp_period())
                / 1e6,
            upload_ms,
            submit_and_readback_ms: start.elapsed().as_secs_f64() * 1000.0,
        })
    }
}

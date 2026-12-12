//! Pass 2/3 opaque shading + sky entry points (`render*`, `encode_main_and_sky_pass`).

use super::*;

impl LiveBackend {
    pub fn render(&mut self, packet: &LiveFramePacket) -> Result<LiveImage, String> {
        let params = self.frame_params;
        self.render_with_params(packet, &params)
    }

    pub fn render_with_params(
        &mut self,
        packet: &LiveFramePacket,
        params: &LiveFrameParams,
    ) -> Result<LiveImage, String> {
        if packet.draws.is_empty() && packet.skinned_draws.is_empty() && packet.landscape_draws.is_empty() {
            return Err("no live UE geometry in the captured view".into());
        }
        let start = Instant::now();
        let upload_start = Instant::now();

        self.upload_frame_dynamic_buffers(packet);

        // 2-cascade camera-centered orthographic sun view-projections:
        // Near +-28 m (2.7 cm/texel crisp foreground palm/beach shadows) + Far +-100 m (treeline/cliffs)
        let sun_dir = normalize3(packet.sun_direction);
        let sun_vp_near = build_sun_ortho_zup(sun_dir, 2_800.0, 14_000.0);
        let fresh_far_vp = build_sun_ortho_zup(sun_dir, 10_000.0, 26_000.0);
        // Stage 3I.2: half-rate far cascade — on steady alternate frames reuse the cached
        // far depth map and its exact view-projection (see `plan_far_shadow`).
        let (sun_vp, skip_far_shadow) = self.plan_far_shadow(packet, sun_dir, fresh_far_vp);
        let resolved = params.resolve(packet.sun_color, packet.sun_intensity);

        // Stage V2.3: rebake physical SkyAtmosphere LUTs only on sun/param change.
        let sky_sh = self.ensure_sky_atmosphere(sun_dir, &resolved);
        let mut uniform = build_live_frame_uniform(
            packet,
            &resolved,
            sun_dir,
            sun_vp,
            sun_vp_near,
            self.extent.width,
            self.extent.height,
            0,
            false,
        );
        fill_sky_atmosphere(&mut uniform, &sky_sh, sky_atmo_factors(&resolved));
        self.queue
            .write_buffer(&self.frame_uniform, 0, bytemuck::bytes_of(&uniform));
        self.upload_cloud_uniforms(packet, sun_dir, &resolved);
        let upload_ms = upload_start.elapsed().as_secs_f64() * 1000.0;

        let mut encoder = self.device.create_command_encoder(&Default::default());
        let ldr_view = self.target.create_view(&Default::default());

        let shadow_saved = self.encode_shadow_passes(&mut encoder, packet, skip_far_shadow);
        let main_saved = self.encode_main_and_sky_pass(&mut encoder, packet);
        self.last_draw_state_changes_saved = shadow_saved + main_saved;
        // Snapshot scene depth once for Pass 3B volumetric clouds depth-wrapping + Pass 4/5 water SSR & post.
        encoder.copy_texture_to_texture(
            self.depth_tex.as_image_copy(),
            self.depth_copy_tex.as_image_copy(),
            self.extent,
        );
        self.encode_volumetric_clouds_pass(&mut encoder);
        if packet.water_enabled {
            self.encode_water_pass(&mut encoder);
        } else {
            // Still write the water timestamp segment (empty pass) so its slots resolve cleanly.
            self.encode_disabled_water_timestamp_pass(&mut encoder);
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
        let params = self.frame_params;
        self.render_to_interop_swapchain_with_params(
            packet,
            &params,
            backbuffer_index,
            wait_fence_value,
            signal_fence_value,
            slate_blend_mode,
        )
    }

    pub fn render_to_interop_swapchain_with_params(
        &mut self,
        packet: &LiveFramePacket,
        params: &LiveFrameParams,
        backbuffer_index: u32,
        wait_fence_value: u64,
        signal_fence_value: u64,
        slate_blend_mode: u32,
    ) -> Result<LiveInteropFrameResult, String> {
        if packet.draws.is_empty() && packet.skinned_draws.is_empty() && packet.landscape_draws.is_empty() {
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
            return Err(format!("backbuffer_index {backbuffer_index} out of range ({bb_count})"));
        }

        let start = Instant::now();
        let upload_start = Instant::now();

        self.upload_frame_dynamic_buffers(packet);

        let sun_dir = normalize3(packet.sun_direction);
        let sun_vp_near = build_sun_ortho_zup(sun_dir, 2_800.0, 14_000.0);
        let fresh_far_vp = build_sun_ortho_zup(sun_dir, 10_000.0, 26_000.0);
        // Stage 3I.2: half-rate far cascade — on steady alternate frames reuse the cached
        // far depth map and its exact view-projection (see `plan_far_shadow`).
        let (sun_vp, skip_far_shadow) = self.plan_far_shadow(packet, sun_dir, fresh_far_vp);
        let resolved = params.resolve(packet.sun_color, packet.sun_intensity);

        // Stage V2.3: rebake physical SkyAtmosphere LUTs only on sun/param change.
        let sky_sh = self.ensure_sky_atmosphere(sun_dir, &resolved);
        let mut uniform = build_live_frame_uniform(
            packet,
            &resolved,
            sun_dir,
            sun_vp,
            sun_vp_near,
            self.extent.width,
            self.extent.height,
            slate_blend_mode,
            interop_format_needs_srgb_encode(target_format),
        );
        fill_sky_atmosphere(&mut uniform, &sky_sh, sky_atmo_factors(&resolved));
        self.queue
            .write_buffer(&self.frame_uniform, 0, bytemuck::bytes_of(&uniform));
        self.upload_cloud_uniforms(packet, sun_dir, &resolved);
        let upload_ms = upload_start.elapsed().as_secs_f64() * 1000.0;

        // Harvest any completed per-pass timestamp slots non-blockingly (double-buffered ring)
        // so we report live RTX 3070 `gpu_ms` + `pass_gpu_ms` with ZERO GPU stalls!
        let _ = self.device.poll(wgpu::PollType::Poll);
        let mut measured_gpu_ms = self.swapchain_interop.as_ref().map(|i| i.last_gpu_ms).unwrap_or(0.0);
        let mut measured_pass_gpu_ms = self.last_pass_gpu_ms;
        let mut measured_z_prepass_ms = self.last_z_prepass_ms();
        let mut measured_opaque_shade_ms = self.last_opaque_shade_ms();
        if let Some(interop) = self.swapchain_interop.as_mut() {
            for slot in 0..2 {
                if interop.ts_mapped[slot] && interop.ts_ready[slot].load(Ordering::Acquire) {
                    if let Ok(mapped) = interop.ts_readback[slot].slice(..).get_mapped_range() {
                        let mut ts = [0u64; TIMESTAMP_QUERY_COUNT as usize];
                        for (i, t) in ts.iter_mut().enumerate() {
                            *t = u64::from_le_bytes(mapped[i * 8..i * 8 + 8].try_into().unwrap_or([0; 8]));
                        }
                        drop(mapped);
                        interop.ts_readback[slot].unmap();
                        let period = self.queue.get_timestamp_period();
                        let total = total_gpu_ms_from_timestamps(&ts, period);
                        if total > 0.0 {
                            interop.last_gpu_ms = total;
                            measured_gpu_ms = total;
                            interop.last_pass_gpu_ms = pass_gpu_ms_from_timestamps(&ts, period);
                            measured_pass_gpu_ms = interop.last_pass_gpu_ms;
                            let (z_ms, shade_ms) = pass2_split_ms_from_timestamps(&ts, period);
                            measured_z_prepass_ms = z_ms;
                            measured_opaque_shade_ms = shade_ms;
                        }
                    }
                    interop.ts_mapped[slot] = false;
                    interop.ts_ready[slot].store(false, Ordering::Release);
                }
            }
        }
        self.last_pass_gpu_ms = measured_pass_gpu_ms;

        let mut encoder = self.device.create_command_encoder(&Default::default());
        let shadow_saved = self.encode_shadow_passes(&mut encoder, packet, skip_far_shadow);
        let main_saved = self.encode_main_and_sky_pass(&mut encoder, packet);
        self.last_draw_state_changes_saved = shadow_saved + main_saved;
        // Snapshot scene depth once for Pass 3B volumetric clouds depth-wrapping + Pass 4/6 water SSR & post.
        encoder.copy_texture_to_texture(
            self.depth_tex.as_image_copy(),
            self.depth_copy_tex.as_image_copy(),
            self.extent,
        );
        self.encode_volumetric_clouds_pass(&mut encoder);
        if packet.water_enabled {
            self.encode_water_pass(&mut encoder);
        } else {
            // Still write the water timestamp segment (empty pass) so its slots resolve cleanly.
            self.encode_disabled_water_timestamp_pass(&mut encoder);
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
                timestamp_writes: self.ts_writes(Some(TS_POST_BEGIN), Some(TS_POST_END)),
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
            if let Some(query) = &self.query {
                encoder.resolve_query_set(query, 0..TIMESTAMP_QUERY_COUNT, &self.resolve, 0);
                let ts_dst = &self.swapchain_interop.as_ref().unwrap().ts_readback[slot];
                encoder.copy_buffer_to_buffer(&self.resolve, 0, ts_dst, 0, TIMESTAMP_READBACK_BYTES);
            }
        }

        // Stage GPU-only external timeline semaphore wait (D3D12 -> Vulkan) and signal (Vulkan -> D3D12)
        // directly onto wgpu-hal's Vulkan queue BEFORE submit! Zero CPU waits!
        unsafe {
            let hal_queue = self
                .queue
                .as_hal::<wgpu::hal::api::Vulkan>()
                .ok_or_else(|| "Vulkan HAL queue unavailable".to_owned())?;
            if wait_fence_value > 0 {
                hal_queue.add_wait_semaphore(sem_raw, Some(wait_fence_value), vk::PipelineStageFlags::FRAGMENT_SHADER);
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
            pass_gpu_ms: measured_pass_gpu_ms,
            z_prepass_ms: measured_z_prepass_ms,
            opaque_shade_ms: measured_opaque_shade_ms,
            draw_state_changes_saved: self.last_draw_state_changes_saved,
            upload_ms,
            submit_ms: start.elapsed().as_secs_f64() * 1000.0,
        })
    }

    pub(super) fn encode_main_and_sky_pass(&self, encoder: &mut wgpu::CommandEncoder, packet: &LiveFramePacket) -> u64 {
        let mut saved_total: u64 = 0;
        // --- Pass 2A: Early-Z depth prepass (Stage 3C · Agent 3C.1, Stage U3.1) ---
        // Vertex-only (`fragment: None`, ZERO color targets) over opaque terrain +
        // static/ISM, plus `2A-masked` depth-only alpha cutout (`fs_zprepass_masked`,
        // zero color targets) for masked foliage so Pass 2B masked shading can use
        // zero-discard `fs_main_opaque` with an exact `Equal` Early-Z test. Clears
        // reversed-Z depth to `0.0`, stores for Pass 2B. Stage 3F.3: Pass 2A gets its own begin/end pair
        // (`TS_Z_PREPASS_*`) so `z_prepass_ms` is measured independently of Pass 2B;
        // `pass_gpu_ms[1]` still reports the true total (`2A + 2B`).
        {
            let mut prepass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("Pass 2A: Opaque Depth Prepass (Early-Z)"),
                color_attachments: &[],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &self.depth_view,
                    stencil_ops: None,
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Clear(0.0),
                        store: wgpu::StoreOp::Store,
                    }),
                }),
                timestamp_writes: self.ts_writes(Some(TS_Z_PREPASS_BEGIN), Some(TS_Z_PREPASS_END)),
                occlusion_query_set: None,
                multiview_mask: None,
            });
            prepass.set_bind_group(0, &self.frame_bind_group, &[]);
            prepass.set_vertex_buffer(1, self.instance_buffer.slice(..));
            let mut cache = DrawStateCache::new();

            // 2A-terrain: ALandscape vertex-only (weightmap uniforms bound for vs_terrain).
            if !packet.landscape_draws.is_empty() {
                if cache.should_set_pipeline(PIPE_ZPREPASS_TERRAIN) {
                    prepass.set_pipeline(&self.pipes.depth_prepass_terrain_pipeline);
                }
                for tile in &packet.landscape_draws {
                    let Some(mesh) = self.meshes.get(&tile.mesh_key) else {
                        continue;
                    };
                    if cache.should_set_material(PIPE_ZPREPASS_TERRAIN, tile.mesh_key) {
                        let wm_bg = self.resolve_landscape_weightmap_bg(tile.mesh_key);
                        prepass.set_bind_group(1, wm_bg, &[]);
                    }
                    if cache.should_set_mesh(PIPE_ZPREPASS_TERRAIN, tile.mesh_key, false) {
                        prepass.set_vertex_buffer(0, mesh.vertices.slice(..));
                        prepass.set_index_buffer(mesh.indices.slice(..), wgpu::IndexFormat::Uint32);
                    }
                    prepass.draw_indexed(0..mesh.index_count, 0, tile.instances.clone());
                }
            }

            // 2A-mesh: opaque static/ISM only (`!alpha_masked && !shadow_only` mirrors 2B).
            if cache.should_set_pipeline(PIPE_ZPREPASS_MESH) {
                prepass.set_pipeline(&self.pipes.depth_prepass_mesh_pipeline);
            }
            for draw in &packet.draws {
                if draw.alpha_masked || draw.shadow_only {
                    continue;
                }
                let Some(mesh) = self.meshes.get(&draw.mesh_key) else {
                    continue;
                };
                if cache.should_set_material(PIPE_ZPREPASS_MESH, draw.texture_key) {
                    let tex_bg = self.resolve_texture_bg(draw.texture_key);
                    prepass.set_bind_group(1, tex_bg, &[]);
                }
                if cache.should_set_mesh(PIPE_ZPREPASS_MESH, draw.mesh_key, false) {
                    prepass.set_vertex_buffer(0, mesh.vertices.slice(..));
                    prepass.set_index_buffer(mesh.indices.slice(..), wgpu::IndexFormat::Uint32);
                }
                prepass.draw_indexed(draw.indices.clone(), 0, draw.instances.clone());
            }

            // Masked foliage stays single-pass in 2B-masked: hardware timestamps on RTX 3070 proved
            // duplicating high-tri foliage vertex/rasterization in 2A-masked adds +7.07 ms for only
            // -1.22 ms shade savings; distance LOD (`far_mesh` on foliage) cuts triangle count instead.
            let _ = PIPE_ZPREPASS_MASKED;
            saved_total += cache.state_changes_saved();
        }

        // --- Pass 2B: HDR Opaque/Masked PBR + Landscape (loads Pass 2A depth; sky split
        // into its own pass below so Pass 2 and Pass 3A get separate GPU timestamp
        // segments; depth/color load+store keeps the composite byte-identical). ---
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("Pass 2B: HDR PBR + Terrain (Early-Z shading)"),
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
                    load: wgpu::LoadOp::Load,
                    store: wgpu::StoreOp::Store,
                }),
            }),
            timestamp_writes: self.ts_writes(Some(TS_OPAQUE_SHADE_BEGIN), Some(TS_OPAQUE_SHADE_END)),
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.set_bind_group(0, &self.frame_bind_group, &[]);
        pass.set_vertex_buffer(1, self.instance_buffer.slice(..));
        let mut cache = DrawStateCache::new();

        // 2B-terrain: Live ALandscape terrain first (depth-tested, no depth write — Early-Z)
        if !packet.landscape_draws.is_empty() {
            if cache.should_set_pipeline(PIPE_TERRAIN) {
                pass.set_pipeline(&self.pipes.terrain_pipeline);
            }
            for tile in &packet.landscape_draws {
                let Some(mesh) = self.meshes.get(&tile.mesh_key) else {
                    continue;
                };
                if cache.should_set_material(PIPE_TERRAIN, tile.mesh_key) {
                    let wm_bg = self.resolve_landscape_weightmap_bg(tile.mesh_key);
                    pass.set_bind_group(1, wm_bg, &[]);
                }
                if cache.should_set_mesh(PIPE_TERRAIN, tile.mesh_key, false) {
                    pass.set_vertex_buffer(0, mesh.vertices.slice(..));
                    pass.set_index_buffer(mesh.indices.slice(..), wgpu::IndexFormat::Uint32);
                }
                pass.draw_indexed(0..mesh.index_count, 0, tile.instances.clone());
            }
        }

        // 2B-opaque: Opaque textured PBR meshes (skip shadow-only behind-camera casters!)
        if cache.should_set_pipeline(PIPE_MESH_OPAQUE) {
            pass.set_pipeline(&self.pipes.mesh_opaque_pipeline);
        }
        for draw in &packet.draws {
            if draw.alpha_masked || draw.shadow_only {
                continue;
            }
            let Some(mesh) = self.meshes.get(&draw.mesh_key) else {
                continue;
            };
            if cache.should_set_material(PIPE_MESH_OPAQUE, draw.texture_key) {
                let tex_bg = self.resolve_texture_bg(draw.texture_key);
                pass.set_bind_group(1, tex_bg, &[]);
            }
            if cache.should_set_mesh(PIPE_MESH_OPAQUE, draw.mesh_key, false) {
                pass.set_vertex_buffer(0, mesh.vertices.slice(..));
                pass.set_index_buffer(mesh.indices.slice(..), wgpu::IndexFormat::Uint32);
            }
            pass.draw_indexed(draw.indices.clone(), 0, draw.instances.clone());
        }

        // 2B-masked: Alpha-tested foliage cutout PBR meshes (zero-discard `fs_main_opaque`, exact `Equal` vs 2A-masked, no depth write)
        if cache.should_set_pipeline(PIPE_MESH_MASKED) {
            pass.set_pipeline(&self.pipes.mesh_masked_pipeline);
        }
        for draw in &packet.draws {
            if !draw.alpha_masked || draw.shadow_only {
                continue;
            }
            let Some(mesh) = self.meshes.get(&draw.mesh_key) else {
                continue;
            };
            if cache.should_set_material(PIPE_MESH_MASKED, draw.texture_key) {
                let tex_bg = self.resolve_texture_bg(draw.texture_key);
                pass.set_bind_group(1, tex_bg, &[]);
            }
            if cache.should_set_mesh(PIPE_MESH_MASKED, draw.mesh_key, false) {
                pass.set_vertex_buffer(0, mesh.vertices.slice(..));
                pass.set_index_buffer(mesh.indices.slice(..), wgpu::IndexFormat::Uint32);
            }
            pass.draw_indexed(draw.indices.clone(), 0, draw.instances.clone());
        }

        // 2B-skinned: GPU-skinned skeletal PBR meshes (animated dinos + 1P arms!)
        if !packet.skinned_draws.is_empty() {
            if cache.should_set_pipeline(PIPE_MESH_SKINNED) {
                pass.set_pipeline(&self.pipes.mesh_skinned_pipeline);
            }
            pass.set_bind_group(0, &self.frame_bind_group, &[]);
            pass.set_bind_group(2, &self.bone_bind_group, &[]);
            pass.set_vertex_buffer(1, self.skinned_instance_buffer.slice(..));
            cache.reset();
            for draw in &packet.skinned_draws {
                if draw.shadow_only {
                    continue;
                }
                let Some(mesh) = self.skinned_meshes.get(&draw.mesh_key) else {
                    continue;
                };
                if cache.should_set_material(PIPE_MESH_SKINNED, draw.texture_key) {
                    let tex_bg = self.resolve_texture_bg(draw.texture_key);
                    pass.set_bind_group(1, tex_bg, &[]);
                }
                if cache.should_set_mesh(PIPE_MESH_SKINNED, draw.mesh_key, true) {
                    pass.set_vertex_buffer(0, mesh.vertices.slice(..));
                    pass.set_index_buffer(mesh.indices.slice(..), wgpu::IndexFormat::Uint32);
                }
                pass.draw_indexed(draw.indices.clone(), 0, draw.instances.clone());
            }
        }
        saved_total += cache.state_changes_saved();

        // (Pass 2 ends here; Pass 3A sky is its own pass below for a separate timestamp segment.)
        drop(pass);

        // --- Pass 3A: Depth-gated atmospheric Rayleigh/Mie sky dome (runs ONLY where depth == 0.0!) ---
        let mut sky_pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("Pass 3A: Atmospheric Sky Dome"),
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
                    store: wgpu::StoreOp::Store,
                }),
            }),
            timestamp_writes: self.ts_writes(Some(TS_SKY_BEGIN), Some(TS_SKY_END)),
            occlusion_query_set: None,
            multiview_mask: None,
        });
        sky_pass.set_pipeline(&self.pipes.sky_pipeline);
        sky_pass.set_bind_group(0, &self.frame_bind_group, &[]);
        sky_pass.draw(0..3, 0..1);
        saved_total
    }
}

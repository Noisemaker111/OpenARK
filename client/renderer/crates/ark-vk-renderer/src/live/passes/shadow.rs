//! Pass 1 shadow encoding: timestamp writes, far-shadow cache planning, and cascaded shadow draws.

use super::*;

impl LiveBackend {
    /// Timestamp writes for one pass segment, or `None` when the adapter lacks
    /// `TIMESTAMP_QUERY` (graceful disable: passes encode identically, timings report `0.0`).
    pub(super) fn ts_writes(
        &self,
        beginning: Option<u32>,
        end: Option<u32>,
    ) -> Option<wgpu::RenderPassTimestampWrites<'_>> {
        let query_set = self.query.as_ref()?;
        if beginning.is_none() && end.is_none() {
            return None;
        }
        Some(wgpu::RenderPassTimestampWrites {
            query_set,
            beginning_of_pass_write_index: beginning,
            end_of_pass_write_index: end,
        })
    }

    /// Stage 3I.2: decide this frame's far sun view-projection under the half-rate far
    /// cascade policy. Returns `(far_view_proj, skip_far_pass)`: when `skip_far_pass` is
    /// `true` the caller must feed the cached matrix into `FrameUniform::sun_view_proj`
    /// (locked to the still-valid far depth map) and `encode_shadow_passes` must omit
    /// Pass 1B. Invalidates the cache when the backend generation (cache clear) or the
    /// render extent changed since the cached render. Camera origin is the translation
    /// column of the column-major inverse view-projection (packet units: cm).
    pub(super) fn plan_far_shadow(
        &mut self,
        packet: &LiveFramePacket,
        sun_dir: [f32; 3],
        fresh_sun_vp: [[f32; 4]; 4],
    ) -> ([[f32; 4]; 4], bool) {
        let extent = (self.extent.width, self.extent.height);
        if self.far_shadow_cache_generation != self.generation || self.far_shadow_cache_extent != extent {
            self.far_shadow_cache.invalidate();
            self.far_shadow_cache_generation = self.generation;
            self.far_shadow_cache_extent = extent;
        }
        let frame = self.frame_counter;
        self.frame_counter = self.frame_counter.wrapping_add(1);
        let t = packet.inv_view_projection[3];
        let cam_origin = [f64::from(t[0]), f64::from(t[1]), f64::from(t[2])];
        let draw_sig = far_shadow_draw_sig(packet);
        match self.far_shadow_cache.should_skip(frame, sun_dir, cam_origin, draw_sig) {
            Some(cached_vp) => {
                self.last_far_shadow_skipped = true;
                (cached_vp, true)
            }
            None => {
                self.far_shadow_cache
                    .record_rendered(frame, sun_dir, cam_origin, draw_sig, fresh_sun_vp);
                self.last_far_shadow_skipped = false;
                (fresh_sun_vp, false)
            }
        }
    }

    /// True only when EVERY instance of a static shadow draw is a tiny distant caster that is
    /// sub-texel in the given cascade (see `shadow_instance_culled`). Zero-allocation CPU scan
    /// over the draw's contiguous instance range; any kept instance keeps the whole draw.
    /// Instances are camera-relative (cm), so instance translation length is distance to camera,
    /// and world radius scales the mesh-local bounds radius by the instance's max axis scale.
    pub(super) fn shadow_draw_culled(
        &self,
        packet: &LiveFramePacket,
        draw: &LiveMeshDraw,
        mesh: &CachedGpuMesh,
        cascade_half_cm: f32,
    ) -> bool {
        if draw.instances.is_empty() {
            return false;
        }
        let b = mesh.local_bounds;
        let center = [(b[0] + b[3]) * 0.5, (b[1] + b[4]) * 0.5, (b[2] + b[5]) * 0.5];
        let local_radius = 0.5 * ((b[3] - b[0]).powi(2) + (b[4] - b[1]).powi(2) + (b[5] - b[2]).powi(2)).sqrt();
        if !local_radius.is_finite() || local_radius <= 0.0 {
            return false;
        }
        for idx in draw.instances.clone() {
            let Some(inst) = packet.instances.get(idx as usize) else {
                return false;
            };
            // rows[c][3] is the translation column (w of each row in mul_3x4_pos).
            let t = [inst.rows[0][3], inst.rows[1][3], inst.rows[2][3]];
            let scale = [0, 1, 2]
                .map(|r| {
                    let row = inst.rows[r];
                    (row[0] * row[0] + row[1] * row[1] + row[2] * row[2]).sqrt()
                })
                .into_iter()
                .fold(0.0f32, f32::max);
            let world_center = [
                inst.rows[0][0] * center[0] + inst.rows[0][1] * center[1] + inst.rows[0][2] * center[2] + t[0],
                inst.rows[1][0] * center[0] + inst.rows[1][1] * center[1] + inst.rows[1][2] * center[2] + t[1],
                inst.rows[2][0] * center[0] + inst.rows[2][1] * center[1] + inst.rows[2][2] * center[2] + t[2],
            ];
            let dist = (world_center[0] * world_center[0]
                + world_center[1] * world_center[1]
                + world_center[2] * world_center[2])
                .sqrt();
            let radius = local_radius * scale.max(0.0);
            if !shadow_instance_culled(dist, radius, cascade_half_cm, SHADOW_MAP_SIZE as f32) {
                return false;
            }
        }
        true
    }

    pub(super) fn encode_shadow_passes(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        packet: &LiveFramePacket,
        skip_far_shadow: bool,
    ) -> u64 {
        let mut saved_total: u64 = 0;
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
                // Stage 3I.2 timestamp safety: normally Pass 1A (near) writes only
                // TS_SHADOW_BEGIN and Pass 1B (far) writes TS_SHADOW_END. When the far
                // pass is skipped (half-rate), this near pass writes BOTH slots so
                // `resolve_query_set` never reads an unwritten query; the shadow
                // segment then measures the near-cascade time alone (accurate: the far
                // cascade did no GPU work this frame).
                timestamp_writes: self.ts_writes(
                    Some(TS_SHADOW_BEGIN),
                    if skip_far_shadow { Some(TS_SHADOW_END) } else { None },
                ),
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_bind_group(0, &self.shadow_frame_bind_group, &[]);
            pass.set_vertex_buffer(1, self.instance_buffer.slice(..));
            let mut cache = DrawStateCache::new();

            if cache.should_set_pipeline(PIPE_SHADOW_OPAQUE_NEAR) {
                pass.set_pipeline(&self.pipes.shadow_opaque_near_pipeline);
            }
            for draw in &packet.draws {
                if !draw.cast_shadow || !draw.near_shadow || draw.alpha_masked {
                    continue;
                }
                let Some(mesh) = self.meshes.get(&draw.mesh_key) else {
                    continue;
                };
                if self.shadow_draw_culled(packet, draw, mesh, 2_800.0) {
                    continue;
                }
                if cache.should_set_mesh(PIPE_SHADOW_OPAQUE_NEAR, draw.mesh_key, false) {
                    pass.set_vertex_buffer(0, mesh.vertices.slice(..));
                    pass.set_index_buffer(mesh.indices.slice(..), wgpu::IndexFormat::Uint32);
                }
                pass.draw_indexed(draw.indices.clone(), 0, draw.instances.clone());
            }

            if cache.should_set_pipeline(PIPE_SHADOW_MASKED_NEAR) {
                pass.set_pipeline(&self.pipes.shadow_masked_near_pipeline);
            }
            for draw in &packet.draws {
                if !draw.cast_shadow || !draw.near_shadow || !draw.alpha_masked {
                    continue;
                }
                let Some(mesh) = self.meshes.get(&draw.mesh_key) else {
                    continue;
                };
                if self.shadow_draw_culled(packet, draw, mesh, 2_800.0) {
                    continue;
                }
                if cache.should_set_material(PIPE_SHADOW_MASKED_NEAR, draw.texture_key) {
                    let tex_bg = self.resolve_texture_bg(draw.texture_key);
                    pass.set_bind_group(1, tex_bg, &[]);
                }
                if cache.should_set_mesh(PIPE_SHADOW_MASKED_NEAR, draw.mesh_key, false) {
                    pass.set_vertex_buffer(0, mesh.vertices.slice(..));
                    pass.set_index_buffer(mesh.indices.slice(..), wgpu::IndexFormat::Uint32);
                }
                pass.draw_indexed(draw.indices.clone(), 0, draw.instances.clone());
            }

            if !packet.skinned_draws.is_empty() {
                if cache.should_set_pipeline(PIPE_SHADOW_SKINNED_NEAR) {
                    pass.set_pipeline(&self.pipes.shadow_skinned_near_pipeline);
                }
                pass.set_bind_group(0, &self.shadow_frame_bind_group, &[]);
                pass.set_bind_group(1, &self.fallback_texture_bg, &[]);
                pass.set_bind_group(2, &self.bone_bind_group, &[]);
                pass.set_vertex_buffer(1, self.skinned_instance_buffer.slice(..));
                cache.reset();
                for draw in &packet.skinned_draws {
                    if !draw.cast_shadow {
                        continue;
                    }
                    let Some(mesh) = self.skinned_meshes.get(&draw.mesh_key) else {
                        continue;
                    };
                    if cache.should_set_mesh(PIPE_SHADOW_SKINNED_NEAR, draw.mesh_key, true) {
                        pass.set_vertex_buffer(0, mesh.vertices.slice(..));
                        pass.set_index_buffer(mesh.indices.slice(..), wgpu::IndexFormat::Uint32);
                    }
                    pass.draw_indexed(draw.indices.clone(), 0, draw.instances.clone());
                }
            }
            saved_total += cache.state_changes_saved();
        }

        // --- Pass 1B: Far Sun Shadow Cascade (2048x2048, +-105 m -> 10.2 cm/texel) ---
        // Stage 3I.2: skipped on steady alternate frames (half-rate far cascade); the
        // cached far depth texture and cached `sun_view_proj` stay authoritative then.
        if !skip_far_shadow {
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
                timestamp_writes: self.ts_writes(None, Some(TS_SHADOW_END)),
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_bind_group(0, &self.shadow_frame_bind_group, &[]);
            pass.set_vertex_buffer(1, self.instance_buffer.slice(..));
            let mut cache = DrawStateCache::new();

            // 1A: Opaque static/ISM/skeletal + landscape shadow casters
            if cache.should_set_pipeline(PIPE_SHADOW_OPAQUE) {
                pass.set_pipeline(&self.pipes.shadow_opaque_pipeline);
            }
            for draw in &packet.draws {
                if !draw.cast_shadow || draw.alpha_masked {
                    continue;
                }
                let Some(mesh) = self.meshes.get(&draw.mesh_key) else {
                    continue;
                };
                if self.shadow_draw_culled(packet, draw, mesh, 10_000.0) {
                    continue;
                }
                if cache.should_set_mesh(PIPE_SHADOW_OPAQUE, draw.mesh_key, false) {
                    pass.set_vertex_buffer(0, mesh.vertices.slice(..));
                    pass.set_index_buffer(mesh.indices.slice(..), wgpu::IndexFormat::Uint32);
                }
                pass.draw_indexed(draw.indices.clone(), 0, draw.instances.clone());
            }
            for tile in &packet.landscape_draws {
                let Some(mesh) = self.meshes.get(&tile.mesh_key) else {
                    continue;
                };
                if cache.should_set_mesh(PIPE_SHADOW_OPAQUE, tile.mesh_key, false) {
                    pass.set_vertex_buffer(0, mesh.vertices.slice(..));
                    pass.set_index_buffer(mesh.indices.slice(..), wgpu::IndexFormat::Uint32);
                }
                pass.draw_indexed(0..mesh.index_count, 0, tile.instances.clone());
            }

            // 1B: Alpha-tested foliage shadow casters (real palm-frond shadows, including behind-camera canopy!)
            if cache.should_set_pipeline(PIPE_SHADOW_MASKED) {
                pass.set_pipeline(&self.pipes.shadow_masked_pipeline);
            }
            for draw in &packet.draws {
                if !draw.cast_shadow || !draw.alpha_masked {
                    continue;
                }
                let Some(mesh) = self.meshes.get(&draw.mesh_key) else {
                    continue;
                };
                if self.shadow_draw_culled(packet, draw, mesh, 10_000.0) {
                    continue;
                }
                if cache.should_set_material(PIPE_SHADOW_MASKED, draw.texture_key) {
                    let tex_bg = self.resolve_texture_bg(draw.texture_key);
                    pass.set_bind_group(1, tex_bg, &[]);
                }
                if cache.should_set_mesh(PIPE_SHADOW_MASKED, draw.mesh_key, false) {
                    pass.set_vertex_buffer(0, mesh.vertices.slice(..));
                    pass.set_index_buffer(mesh.indices.slice(..), wgpu::IndexFormat::Uint32);
                }
                pass.draw_indexed(draw.indices.clone(), 0, draw.instances.clone());
            }

            // 1C: GPU-skinned skeletal shadow casters (animated dinos!)
            if !packet.skinned_draws.is_empty() {
                if cache.should_set_pipeline(PIPE_SHADOW_SKINNED) {
                    pass.set_pipeline(&self.pipes.shadow_skinned_pipeline);
                }
                pass.set_bind_group(0, &self.shadow_frame_bind_group, &[]);
                pass.set_bind_group(1, &self.fallback_texture_bg, &[]);
                pass.set_bind_group(2, &self.bone_bind_group, &[]);
                pass.set_vertex_buffer(1, self.skinned_instance_buffer.slice(..));
                cache.reset();
                for draw in &packet.skinned_draws {
                    if !draw.cast_shadow {
                        continue;
                    }
                    let Some(mesh) = self.skinned_meshes.get(&draw.mesh_key) else {
                        continue;
                    };
                    if cache.should_set_mesh(PIPE_SHADOW_SKINNED, draw.mesh_key, true) {
                        pass.set_vertex_buffer(0, mesh.vertices.slice(..));
                        pass.set_index_buffer(mesh.indices.slice(..), wgpu::IndexFormat::Uint32);
                    }
                    pass.draw_indexed(draw.indices.clone(), 0, draw.instances.clone());
                }
            }
            saved_total += cache.state_changes_saved();
        }
        saved_total
    }
}

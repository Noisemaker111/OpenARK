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
use super::resources::{interop_format_needs_srgb_encode, CachedGpuMesh, SHADOW_MAP_SIZE};
use super::{
    build_live_frame_uniform, build_sun_ortho_zup, half_res_cloud_extent, normalize3, pass2_split_ms_from_timestamps,
    pass_gpu_ms_from_timestamps, shadow_instance_culled, total_gpu_ms_from_timestamps, LiveBackend, LiveFramePacket,
    LiveFrameParams, LiveImage, LiveInteropFrameResult, LiveMeshDraw, ResolvedFrameParams, TIMESTAMP_QUERY_COUNT,
    TIMESTAMP_READBACK_BYTES, TS_CLOUDS_BEGIN, TS_CLOUDS_END, TS_OPAQUE_SHADE_BEGIN, TS_OPAQUE_SHADE_END,
    TS_POST_BEGIN, TS_POST_END, TS_SHADOW_BEGIN, TS_SHADOW_END, TS_SKY_BEGIN, TS_SKY_END, TS_WATER_BEGIN, TS_WATER_END,
    TS_Z_PREPASS_BEGIN, TS_Z_PREPASS_END,
};

/// Stable pipeline-variant ids for [`DrawStateCache`] within a single render pass.
/// Distinct per (pass-section, pipeline) so a pipeline switch always misses the
/// mesh/material keys (their bind-group layouts may differ across sections).
pub(super) const PIPE_SHADOW_OPAQUE_NEAR: u32 = 1;
pub(super) const PIPE_SHADOW_MASKED_NEAR: u32 = 2;
pub(super) const PIPE_SHADOW_SKINNED_NEAR: u32 = 3;
pub(super) const PIPE_SHADOW_OPAQUE: u32 = 4;
pub(super) const PIPE_SHADOW_MASKED: u32 = 5;
pub(super) const PIPE_SHADOW_SKINNED: u32 = 6;
pub(super) const PIPE_ZPREPASS_TERRAIN: u32 = 7;
pub(super) const PIPE_ZPREPASS_MESH: u32 = 8;
pub(super) const PIPE_TERRAIN: u32 = 9;
pub(super) const PIPE_MESH_OPAQUE: u32 = 10;
pub(super) const PIPE_MESH_MASKED: u32 = 11;
pub(super) const PIPE_MESH_SKINNED: u32 = 12;
pub(super) const PIPE_ZPREPASS_MASKED: u32 = 13;

/// Pure consecutive-draw state tracker (Stage 3F · Agent 3F.3): remembers the last
/// pipeline / mesh / material keys bound in one render pass so consecutive draws
/// sharing them skip redundant `set_pipeline` / `set_vertex_buffer` +
/// `set_index_buffer` / `set_bind_group` calls, counting each skip in
/// `state_changes_saved`. Fresh per render pass (wgpu resets pass state at pass
/// begin) and keyed by pipeline id, so a key from a different pipeline/layout
/// section can never incorrectly hit. No GPU objects — unit-testable offline.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct DrawStateCache {
    last_pipeline_id: Option<u32>,
    /// `(pipeline_id, mesh_key, skinned)` — mesh number spaces differ for skinned.
    last_mesh_key: Option<(u32, u64, bool)>,
    /// `(pipeline_id, material_key)`; `material_key` is the texture/material key
    /// (or landscape tile mesh key for weightmap bind groups).
    last_material_bg_key: Option<(u32, u64)>,
    state_changes_saved: u64,
}

impl DrawStateCache {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            last_pipeline_id: None,
            last_mesh_key: None,
            last_material_bg_key: None,
            state_changes_saved: 0,
        }
    }

    /// Returns `true` when the caller must actually call `set_pipeline`.
    pub fn should_set_pipeline(&mut self, pipeline_id: u32) -> bool {
        if self.last_pipeline_id == Some(pipeline_id) {
            self.state_changes_saved += 1;
            false
        } else {
            self.last_pipeline_id = Some(pipeline_id);
            true
        }
    }

    /// Returns `true` when the caller must actually bind the mesh vertex+index buffers.
    pub fn should_set_mesh(&mut self, pipeline_id: u32, mesh_key: u64, skinned: bool) -> bool {
        let key = (pipeline_id, mesh_key, skinned);
        if self.last_mesh_key == Some(key) {
            self.state_changes_saved += 1;
            false
        } else {
            self.last_mesh_key = Some(key);
            true
        }
    }

    /// Returns `true` when the caller must actually call `set_bind_group` for the material.
    pub fn should_set_material(&mut self, pipeline_id: u32, material_key: u64) -> bool {
        let key = (pipeline_id, material_key);
        if self.last_material_bg_key == Some(key) {
            self.state_changes_saved += 1;
            false
        } else {
            self.last_material_bg_key = Some(key);
            true
        }
    }

    /// Clears remembered bindings (counter preserved) — e.g. on an instance-buffer
    /// slot switch inside one pass.
    pub fn reset(&mut self) {
        self.last_pipeline_id = None;
        self.last_mesh_key = None;
        self.last_material_bg_key = None;
    }

    #[must_use]
    pub const fn state_changes_saved(&self) -> u64 {
        self.state_changes_saved
    }
}

/// Stage 3I.2: half-rate far shadow cascade cache (pure, unit-tested offline).
///
/// Live profiling (`island-XTqKs5`) put the two shadow cascades at `1.12 ms/frame`;
/// the far cascade (±100 m static cliffs/trees) barely changes between frames while
/// the camera and sun are steady, whereas the near cascade (±28 m) must refresh every
/// frame. [`FarShadowCache::should_skip`] therefore allows reusing the previous far
/// depth map (and its exact cached view-projection, so `sun_view_proj` stays locked to
/// the cached map with zero swimming) on the single frame immediately following a far
/// render, but only when the sun direction, camera origin, and shadow-cast draw
/// signature are all effectively unchanged. Every other case fails closed to a fresh
/// far render. Note the code labels: Pass 1A is the near cascade, Pass 1B the far one.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct FarShadowCache {
    last_frame: u64,
    last_sun_dir: [f32; 3],
    last_cam_origin: [f64; 3],
    last_draw_sig: u64,
    last_view_proj: [[f32; 4]; 4],
    valid: bool,
    skips: u64,
}

/// Minimum sun-direction dot product vs the cached render for a far-cascade skip
/// (~0.18° of sun movement; below this the far render must refresh).
pub(super) const FAR_SHADOW_MIN_SUN_DOT: f32 = 0.999_995;
/// Maximum camera travel (cm, squared) since the cached far render for a skip (2 m).
pub(super) const FAR_SHADOW_MAX_CAM_MOVE_CM_SQ: f64 = 200.0 * 200.0;

impl FarShadowCache {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            last_frame: 0,
            last_sun_dir: [0.0; 3],
            last_cam_origin: [0.0; 3],
            last_draw_sig: 0,
            last_view_proj: [[0.0; 4]; 4],
            valid: false,
            skips: 0,
        }
    }

    /// Returns `Some(cached_view_proj)` when the far cascade may be skipped this frame
    /// (reusing the cached depth map and that exact matrix), or `None` when Pass 1B
    /// must render: no valid cache, frame not strictly after the cached render, more
    /// than one frame since it, a changed draw signature, a rotated sun, a camera move
    /// over 2 m, or any non-finite input/cached value (fail closed).
    pub fn should_skip(
        &mut self,
        frame: u64,
        sun_dir: [f32; 3],
        cam_origin: [f64; 3],
        draw_sig: u64,
    ) -> Option<[[f32; 4]; 4]> {
        if !self.valid || frame <= self.last_frame || frame - self.last_frame >= 2 || draw_sig != self.last_draw_sig {
            return None;
        }
        if !sun_dir.iter().all(|c| c.is_finite())
            || !cam_origin.iter().all(|c| c.is_finite())
            || !self.last_sun_dir.iter().all(|c| c.is_finite())
            || !self.last_cam_origin.iter().all(|c| c.is_finite())
            || !self.last_view_proj.iter().flatten().all(|c| c.is_finite())
        {
            return None;
        }
        let dot =
            sun_dir[0] * self.last_sun_dir[0] + sun_dir[1] * self.last_sun_dir[1] + sun_dir[2] * self.last_sun_dir[2];
        if !(dot >= FAR_SHADOW_MIN_SUN_DOT) {
            return None;
        }
        let dx = cam_origin[0] - self.last_cam_origin[0];
        let dy = cam_origin[1] - self.last_cam_origin[1];
        let dz = cam_origin[2] - self.last_cam_origin[2];
        if !(dx * dx + dy * dy + dz * dz <= FAR_SHADOW_MAX_CAM_MOVE_CM_SQ) {
            return None;
        }
        self.skips += 1;
        Some(self.last_view_proj)
    }

    /// Marks the far cascade as freshly rendered with the given state/matrix.
    pub fn record_rendered(
        &mut self,
        frame: u64,
        sun_dir: [f32; 3],
        cam_origin: [f64; 3],
        draw_sig: u64,
        view_proj: [[f32; 4]; 4],
    ) {
        self.last_frame = frame;
        self.last_sun_dir = sun_dir;
        self.last_cam_origin = cam_origin;
        self.last_draw_sig = draw_sig;
        self.last_view_proj = view_proj;
        self.valid = true;
    }

    /// Drops the cached far map (scene reset / cache clear / replay start), forcing the
    /// next frame to render Pass 1B. The cumulative `skips` counter is preserved.
    pub fn invalidate(&mut self) {
        self.valid = false;
    }

    #[must_use]
    pub const fn skips(&self) -> u64 {
        self.skips
    }
}

/// Allocation-free FNV-1a style signature over every shadow-cast draw that feeds the
/// far cascade: mesh/texture keys, index/instance ranges, and the full instance and
/// bone transforms, so any caster motion (or animated skinned/bone change) forces a
/// far refresh while a truly steady scene keeps skipping.
fn far_shadow_draw_sig(packet: &LiveFramePacket) -> u64 {
    const OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    fn mix(h: u64, v: u64) -> u64 {
        (h ^ v).wrapping_mul(0x0000_0100_0000_01b3)
    }
    fn mix_f32(h: u64, v: f32) -> u64 {
        mix(h, u64::from(v.to_bits()))
    }
    let mut h = OFFSET;
    h = mix(h, packet.draws.len() as u64);
    for draw in &packet.draws {
        if !draw.cast_shadow {
            continue;
        }
        h = mix(h, draw.mesh_key);
        h = mix(h, draw.texture_key);
        h = mix(h, u64::from(draw.indices.start));
        h = mix(h, u64::from(draw.indices.end));
        h = mix(h, u64::from(draw.instances.end - draw.instances.start));
        for idx in draw.instances.clone() {
            match packet.instances.get(idx as usize) {
                Some(inst) => {
                    for row in &inst.rows {
                        for v in row {
                            h = mix_f32(h, *v);
                        }
                    }
                    for v in &inst.tint {
                        h = mix_f32(h, *v);
                    }
                    for v in &inst.material_params {
                        h = mix_f32(h, *v);
                    }
                }
                None => h = mix(h, u64::MAX),
            }
        }
    }
    h = mix(h, packet.skinned_draws.len() as u64);
    for draw in &packet.skinned_draws {
        if !draw.cast_shadow {
            continue;
        }
        h = mix(h, draw.mesh_key);
        h = mix(h, draw.texture_key);
        h = mix(h, u64::from(draw.indices.start));
        h = mix(h, u64::from(draw.indices.end));
        h = mix(h, u64::from(draw.instances.end - draw.instances.start));
        for idx in draw.instances.clone() {
            match packet.skinned_instances.get(idx as usize) {
                Some(inst) => {
                    for row in &inst.rows {
                        for v in row {
                            h = mix_f32(h, *v);
                        }
                    }
                    for v in &inst.tint {
                        h = mix_f32(h, *v);
                    }
                    for v in &inst.material_params {
                        h = mix_f32(h, *v);
                    }
                    h = mix(h, u64::from(inst.bone_base));
                    h = mix(h, u64::from(inst.bone_count));
                }
                None => h = mix(h, u64::MAX),
            }
        }
    }
    h = mix(h, packet.bone_matrices.len() as u64);
    for bone in &packet.bone_matrices {
        for v in bone.row0.iter().chain(&bone.row1).chain(&bone.row2) {
            h = mix_f32(h, *v);
        }
    }
    h = mix(h, packet.landscape_draws.len() as u64);
    for tile in &packet.landscape_draws {
        h = mix(h, tile.mesh_key);
        h = mix(h, u64::from(tile.instances.end - tile.instances.start));
        for idx in tile.instances.clone() {
            match packet.instances.get(idx as usize) {
                Some(inst) => {
                    for row in &inst.rows {
                        for v in row {
                            h = mix_f32(h, *v);
                        }
                    }
                }
                None => h = mix(h, u64::MAX),
            }
        }
    }
    h
}

impl LiveBackend {
    /// Timestamp writes for one pass segment, or `None` when the adapter lacks
    /// `TIMESTAMP_QUERY` (graceful disable: passes encode identically, timings report `0.0`).
    fn ts_writes(&self, beginning: Option<u32>, end: Option<u32>) -> Option<wgpu::RenderPassTimestampWrites<'_>> {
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
    fn plan_far_shadow(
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
    fn shadow_draw_culled(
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

        let uniform = build_live_frame_uniform(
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

        let uniform = build_live_frame_uniform(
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

    fn encode_shadow_passes(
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
                pass.set_pipeline(&self.shadow_opaque_near_pipeline);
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
                pass.set_pipeline(&self.shadow_masked_near_pipeline);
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
                    pass.set_pipeline(&self.shadow_skinned_near_pipeline);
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
                pass.set_pipeline(&self.shadow_opaque_pipeline);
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
                pass.set_pipeline(&self.shadow_masked_pipeline);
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
                    pass.set_pipeline(&self.shadow_skinned_pipeline);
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

    fn encode_main_and_sky_pass(&self, encoder: &mut wgpu::CommandEncoder, packet: &LiveFramePacket) -> u64 {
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
                    prepass.set_pipeline(&self.depth_prepass_terrain_pipeline);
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
                prepass.set_pipeline(&self.depth_prepass_mesh_pipeline);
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

            // 2A-masked: masked static/ISM alpha cutout only (`alpha_masked && !shadow_only`
            // mirrors 2B-masked), depth-only via `fs_zprepass_masked`.
            if cache.should_set_pipeline(PIPE_ZPREPASS_MASKED) {
                prepass.set_pipeline(&self.depth_prepass_masked_pipeline);
            }
            for draw in &packet.draws {
                if !draw.alpha_masked || draw.shadow_only {
                    continue;
                }
                let Some(mesh) = self.meshes.get(&draw.mesh_key) else {
                    continue;
                };
                if cache.should_set_material(PIPE_ZPREPASS_MASKED, draw.texture_key) {
                    let tex_bg = self.resolve_texture_bg(draw.texture_key);
                    prepass.set_bind_group(1, tex_bg, &[]);
                }
                if cache.should_set_mesh(PIPE_ZPREPASS_MASKED, draw.mesh_key, false) {
                    prepass.set_vertex_buffer(0, mesh.vertices.slice(..));
                    prepass.set_index_buffer(mesh.indices.slice(..), wgpu::IndexFormat::Uint32);
                }
                prepass.draw_indexed(draw.indices.clone(), 0, draw.instances.clone());
            }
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
                pass.set_pipeline(&self.terrain_pipeline);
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
            pass.set_pipeline(&self.mesh_opaque_pipeline);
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
            pass.set_pipeline(&self.mesh_masked_pipeline);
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
                pass.set_pipeline(&self.mesh_skinned_pipeline);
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
        sky_pass.set_pipeline(&self.sky_pipeline);
        sky_pass.set_bind_group(0, &self.frame_bind_group, &[]);
        sky_pass.draw(0..3, 0..1);
        saved_total
    }

    /// Uploads per-frame 3D volumetric cloud parameters into the persistent `CloudGpuResources`
    /// uniform buffer (zero per-frame allocations), synchronized with `ResolvedFrameParams`.
    fn upload_cloud_uniforms(&self, packet: &LiveFramePacket, sun_dir: [f32; 3], resolved: &ResolvedFrameParams) {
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
    fn encode_volumetric_clouds_pass(&self, encoder: &mut wgpu::CommandEncoder) {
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
            pass.set_pipeline(&self.cloud_depth_downsample_pipeline);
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
            pass.set_pipeline(&self.cloud_pipeline);
            pass.set_bind_group(0, &self.cloud_half_bg, &[]);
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
            pass.set_pipeline(&self.cloud_upsample_pipeline);
            pass.set_bind_group(0, &self.cloud_upsample_bg, &[]);
            pass.draw(0..3, 0..1);
        }
    }

    /// Empty pass that only brackets the water timestamp slots when water is disabled, so the water
    /// segment resolves to ~0 ms instead of reading unwritten queries.
    fn encode_disabled_water_timestamp_pass(&self, encoder: &mut wgpu::CommandEncoder) {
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
            timestamp_writes: self.ts_writes(Some(TS_WATER_BEGIN), Some(TS_WATER_END)),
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
            timestamp_writes: self.ts_writes(Some(TS_POST_BEGIN), Some(TS_POST_END)),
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn draw_state_cache_skips_redundant_consecutive_state() {
        let mut cache = DrawStateCache::new();
        // First binds always miss (must set).
        assert!(cache.should_set_pipeline(PIPE_MESH_OPAQUE));
        assert!(cache.should_set_mesh(PIPE_MESH_OPAQUE, 42, false));
        assert!(cache.should_set_material(PIPE_MESH_OPAQUE, 7));
        assert_eq!(cache.state_changes_saved(), 0);

        // Consecutive identical draws skip all three binds -> 3 saved.
        assert!(!cache.should_set_pipeline(PIPE_MESH_OPAQUE));
        assert!(!cache.should_set_mesh(PIPE_MESH_OPAQUE, 42, false));
        assert!(!cache.should_set_material(PIPE_MESH_OPAQUE, 7));
        assert_eq!(cache.state_changes_saved(), 3);

        // Same mesh, different material: only the material bind is needed.
        assert!(!cache.should_set_mesh(PIPE_MESH_OPAQUE, 42, false));
        assert!(cache.should_set_material(PIPE_MESH_OPAQUE, 9));
        assert_eq!(cache.state_changes_saved(), 4);

        // New mesh misses mesh bind; skinned-mesh key space never collides with static.
        assert!(cache.should_set_mesh(PIPE_MESH_OPAQUE, 43, false));
        assert!(cache.should_set_mesh(PIPE_MESH_OPAQUE, 43, true));
        assert_eq!(cache.state_changes_saved(), 4);
    }

    #[test]
    fn draw_state_cache_pipeline_switch_invalidates_mesh_and_material() {
        let mut cache = DrawStateCache::new();
        assert!(cache.should_set_pipeline(PIPE_TERRAIN));
        assert!(cache.should_set_mesh(PIPE_TERRAIN, 5, false));
        assert!(cache.should_set_material(PIPE_TERRAIN, 5));

        // Same keys under a different pipeline must rebind (different layouts/pipelines).
        assert!(cache.should_set_pipeline(PIPE_MESH_OPAQUE));
        assert!(cache.should_set_mesh(PIPE_MESH_OPAQUE, 5, false));
        assert!(cache.should_set_material(PIPE_MESH_OPAQUE, 5));
        assert_eq!(cache.state_changes_saved(), 0);
    }

    #[test]
    fn draw_state_cache_reset_forces_rebind_but_keeps_counter() {
        let mut cache = DrawStateCache::new();
        assert!(cache.should_set_pipeline(PIPE_MESH_SKINNED));
        assert!(cache.should_set_mesh(PIPE_MESH_SKINNED, 11, true));
        assert!(!cache.should_set_mesh(PIPE_MESH_SKINNED, 11, true));
        assert_eq!(cache.state_changes_saved(), 1);

        // Instance-slot switch: reset() forces rebinds, counter preserved.
        cache.reset();
        assert!(cache.should_set_pipeline(PIPE_MESH_SKINNED));
        assert!(cache.should_set_mesh(PIPE_MESH_SKINNED, 11, true));
        assert_eq!(cache.state_changes_saved(), 1);
        assert_eq!(
            cache,
            DrawStateCache {
                last_pipeline_id: Some(PIPE_MESH_SKINNED),
                last_mesh_key: Some((PIPE_MESH_SKINNED, 11, true)),
                last_material_bg_key: None,
                state_changes_saved: 1,
            }
        );
    }

    const FAR_VP: Mat4Fixture = [
        [1.0, 0.0, 0.0, 9.0],
        [0.0, 2.0, 0.0, 8.0],
        [0.0, 0.0, 3.0, 7.0],
        [0.0, 0.0, 0.0, 1.0],
    ];
    type Mat4Fixture = [[f32; 4]; 4];
    const FAR_SUN: [f32; 3] = [0.0, 0.0, 1.0];
    const FAR_CAM: [f64; 3] = [100.0, 200.0, 300.0];

    #[test]
    fn far_shadow_cache_first_frame_always_renders() {
        let mut cache = FarShadowCache::new();
        assert!(!cache.valid);
        assert_eq!(cache.should_skip(0, FAR_SUN, FAR_CAM, 77), None);
        assert_eq!(cache.should_skip(5, FAR_SUN, FAR_CAM, 77), None);
        assert_eq!(cache.skips(), 0);
    }

    #[test]
    fn far_shadow_cache_steady_next_frame_skips_then_refreshes() {
        let mut cache = FarShadowCache::new();
        cache.record_rendered(10, FAR_SUN, FAR_CAM, 77, FAR_VP);
        assert!(cache.valid);
        // Immediate next frame, steady sun/camera/draws: skip with the exact cached VP.
        assert_eq!(cache.should_skip(11, FAR_SUN, FAR_CAM, 77), Some(FAR_VP));
        assert_eq!(cache.skips(), 1);
        // Same frame again and two frames after the render: both must refresh
        // (`frame - last_frame >= 2` enforces the half-rate cadence).
        assert_eq!(cache.should_skip(10, FAR_SUN, FAR_CAM, 77), None);
        assert_eq!(cache.should_skip(12, FAR_SUN, FAR_CAM, 77), None);
        assert_eq!(cache.skips(), 1);
    }

    #[test]
    fn far_shadow_cache_motion_sun_or_draw_change_forces_refresh() {
        let mut cache = FarShadowCache::new();
        cache.record_rendered(10, FAR_SUN, FAR_CAM, 77, FAR_VP);
        // Camera moved 201 cm (> 2 m) since the cached render.
        assert_eq!(cache.should_skip(11, FAR_SUN, [301.0, 200.0, 300.0], 77), None);
        // Camera moved exactly 200 cm: still skippable (limit is strict `>`).
        assert_eq!(cache.should_skip(11, FAR_SUN, [300.0, 200.0, 300.0], 77), Some(FAR_VP));
        // Sun rotated well past the dot-product threshold (dot ~0.995 < 0.999995).
        let rotated_sun = [0.1, 0.0, 0.994_987_44];
        assert_eq!(cache.should_skip(11, rotated_sun, FAR_CAM, 77), None);
        // Shadow draw signature changed.
        assert_eq!(cache.should_skip(11, FAR_SUN, FAR_CAM, 78), None);
    }

    #[test]
    fn far_shadow_cache_nonfinite_fails_closed_and_invalidate_forces_refresh() {
        let mut cache = FarShadowCache::new();
        cache.record_rendered(10, FAR_SUN, FAR_CAM, 77, FAR_VP);
        assert_eq!(cache.should_skip(11, [f32::NAN, 0.0, 1.0], FAR_CAM, 77), None);
        assert_eq!(cache.should_skip(11, FAR_SUN, [f64::INFINITY, 200.0, 300.0], 77), None);
        assert_eq!(cache.should_skip(11, [f32::INFINITY, 0.0, 1.0], FAR_CAM, 77), None);
        // A poisoned cached render must never be reused either.
        cache.record_rendered(20, [f32::NAN, 0.0, 1.0], FAR_CAM, 77, FAR_VP);
        assert_eq!(cache.should_skip(21, [f32::NAN, 0.0, 1.0], FAR_CAM, 77), None);
        // Invalidate (scene reset / replay frame 0) forces a clean render.
        cache.record_rendered(30, FAR_SUN, FAR_CAM, 77, FAR_VP);
        assert_eq!(cache.should_skip(31, FAR_SUN, FAR_CAM, 77), Some(FAR_VP));
        cache.invalidate();
        assert!(!cache.valid);
        assert_eq!(cache.should_skip(31, FAR_SUN, FAR_CAM, 77), None);
        cache.record_rendered(31, FAR_SUN, FAR_CAM, 77, FAR_VP);
        assert_eq!(cache.should_skip(32, FAR_SUN, FAR_CAM, 77), Some(FAR_VP));
    }
}

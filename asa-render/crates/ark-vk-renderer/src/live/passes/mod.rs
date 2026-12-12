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
    build_live_frame_uniform, build_sun_ortho_zup, fill_sky_atmosphere, half_res_cloud_extent, normalize3,
    pass2_split_ms_from_timestamps, pass_gpu_ms_from_timestamps, shadow_instance_culled, sky_atmo_factors,
    total_gpu_ms_from_timestamps, LiveBackend, LiveFramePacket, LiveFrameParams, LiveImage, LiveInteropFrameResult,
    LiveMeshDraw, ResolvedFrameParams, TIMESTAMP_QUERY_COUNT, TIMESTAMP_READBACK_BYTES, TS_CLOUDS_BEGIN, TS_CLOUDS_END,
    TS_OPAQUE_SHADE_BEGIN, TS_OPAQUE_SHADE_END, TS_POST_BEGIN, TS_POST_END, TS_SHADOW_BEGIN, TS_SHADOW_END,
    TS_SKY_BEGIN, TS_SKY_END, TS_WATER_BEGIN, TS_WATER_END, TS_Z_PREPASS_BEGIN, TS_Z_PREPASS_END,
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
pub(super) fn far_shadow_draw_sig(packet: &LiveFramePacket) -> u64 {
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

mod opaque;
mod post;
mod shadow;

#[cfg(test)]
mod tests;

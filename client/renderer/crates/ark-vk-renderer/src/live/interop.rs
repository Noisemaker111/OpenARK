//! Timestamp telemetry & frame-result surface for the direct swapchain / interop path:
//! per-pass timestamp slot layout, `0`-alloc timestamp-to-ms aggregation, `LiveImage` /
//! `LiveInteropFrameResult`, and the `LiveBackend` last-frame timing getters. (The actual
//! `render_to_interop_swapchain` encode lives in `passes.rs`.)

use super::LiveBackend;

/// Number of Vulkan timestamp queries written per frame: one begin/end pair per GPU pass
/// segment (shadow, Pass 2A Z-prepass, Pass 2B opaque shading, sky, clouds, water, post)
/// in the `ark-vk-renderer` graph (Stage 3F · Agent 3F.3: widened `12 -> 14` so Pass 2A
/// and Pass 2B are timed independently instead of sharing one slot).
pub const TIMESTAMP_QUERY_COUNT: u32 = 14;
/// Bytes of resolved `u64` timestamps read back per frame (`TIMESTAMP_QUERY_COUNT * 8`).
pub const TIMESTAMP_READBACK_BYTES: u64 = TIMESTAMP_QUERY_COUNT as u64 * 8;
/// Timestamp query slot indices (begin/end pairs) in the 14-slot layout.
pub const TS_SHADOW_BEGIN: u32 = 0;
pub const TS_SHADOW_END: u32 = 1;
pub const TS_Z_PREPASS_BEGIN: u32 = 2;
pub const TS_Z_PREPASS_END: u32 = 3;
pub const TS_OPAQUE_SHADE_BEGIN: u32 = 4;
pub const TS_OPAQUE_SHADE_END: u32 = 5;
pub const TS_SKY_BEGIN: u32 = 6;
pub const TS_SKY_END: u32 = 7;
pub const TS_CLOUDS_BEGIN: u32 = 8;
pub const TS_CLOUDS_END: u32 = 9;
pub const TS_WATER_BEGIN: u32 = 10;
pub const TS_WATER_END: u32 = 11;
pub const TS_POST_BEGIN: u32 = 12;
pub const TS_POST_END: u32 = 13;
/// Human-readable labels for [`LiveImage::pass_gpu_ms`] / [`LiveInteropFrameResult::pass_gpu_ms`]
/// slots `0..6`. Slot 1 (`Pass 2`) is backwards-compatible total opaque time
/// (`z_prepass_ms + opaque_shade_ms`); the previously always-`0.0` slot 4 (legacy
/// `Lighting/AO`, fused into Pass 2) now reports Pass 2A `z_prepass_ms` alone, so
/// `opaque_shade_ms = pass_gpu_ms[1] - pass_gpu_ms[4]`. Slot 2 (`Sky+Clouds`) sums
/// Pass 3A sky + Pass 3B volumetric clouds.
pub const PASS_GPU_LABELS: [&str; 6] = [
    "Pass 1 Shadow",
    "Pass 2 Opaque/Nanite (2A+2B)",
    "Pass 3 Sky+Clouds",
    "Pass 4 Water",
    "Pass 2A Z-Prepass",
    "Pass 6 Post+Slate",
];

/// Half-resolution extent for the Pass 3B volumetric cloud raymarch target (`1/2 x 1/2` of the
/// full frame = `4x` fewer raymarch pixels; clouds are low-frequency and bilinear-upsampled).
/// Odd dimensions round up so the half target always covers the full frame; `0` clamps to `1`.
#[inline]
#[must_use]
pub fn half_res_cloud_extent(width: u32, height: u32) -> (u32, u32) {
    ((width.max(1) + 1) / 2, (height.max(1) + 1) / 2)
}

fn timestamp_segment_ms(ts: &[u64], period_ns: f32, begin: usize, end: usize) -> f32 {
    let (Some(&t0), Some(&t1)) = (ts.get(begin), ts.get(end)) else {
        return 0.0;
    };
    if t1 <= t0 || !period_ns.is_finite() || period_ns <= 0.0 {
        return 0.0;
    }
    let ms = (t1 - t0) as f64 * f64::from(period_ns) / 1e6;
    if ms.is_finite() && ms > 0.0 && ms < 10_000.0 {
        ms as f32
    } else {
        0.0
    }
}

/// Splits Pass 2 into `(z_prepass_ms, opaque_shade_ms)` from resolved timestamps.
/// 14-slot layout: slots `2..3` = Pass 2A Z-prepass, `4..5` = Pass 2B shading.
/// Legacy 12-slot frames shared one Pass 2 segment (`2..3`), reported as
/// `(0.0, total)` so old readbacks stay interpretable. Pure / GPU-free.
#[must_use]
pub fn pass2_split_ms_from_timestamps(ts: &[u64], period_ns: f32) -> (f32, f32) {
    if ts.len() >= TIMESTAMP_QUERY_COUNT as usize {
        (
            timestamp_segment_ms(ts, period_ns, TS_Z_PREPASS_BEGIN as usize, TS_Z_PREPASS_END as usize),
            timestamp_segment_ms(
                ts,
                period_ns,
                TS_OPAQUE_SHADE_BEGIN as usize,
                TS_OPAQUE_SHADE_END as usize,
            ),
        )
    } else {
        (
            0.0,
            timestamp_segment_ms(ts, period_ns, TS_Z_PREPASS_BEGIN as usize, TS_Z_PREPASS_END as usize),
        )
    }
}

/// Aggregates resolved per-segment timestamps into the 6-slot `pass_gpu_ms` telemetry:
/// Sky+Clouds sums its two segments, slot 1 is total opaque (`z_prepass + shade`), and
/// slot 4 is `z_prepass_ms` alone. Any segment with `end <= begin`, non-finite conversion,
/// or an implausible duration (`>= 10 s`) reports `0.0` (e.g. water disabled). Legacy
/// 12-slot slices keep the historical layout with slot 4 = `0.0`. Pure and
/// allocation-free so it is unit-testable without a GPU.
#[must_use]
pub fn pass_gpu_ms_from_timestamps(ts: &[u64], period_ns: f32) -> [f32; 6] {
    let seg_ms = |begin: usize, end: usize| timestamp_segment_ms(ts, period_ns, begin, end);
    if ts.len() >= TIMESTAMP_QUERY_COUNT as usize {
        let (z_prepass_ms, opaque_shade_ms) = pass2_split_ms_from_timestamps(ts, period_ns);
        [
            seg_ms(TS_SHADOW_BEGIN as usize, TS_SHADOW_END as usize),
            z_prepass_ms + opaque_shade_ms, // Pass 2 total (backwards-compatible)
            seg_ms(TS_SKY_BEGIN as usize, TS_SKY_END as usize)
                + seg_ms(TS_CLOUDS_BEGIN as usize, TS_CLOUDS_END as usize),
            seg_ms(TS_WATER_BEGIN as usize, TS_WATER_END as usize),
            z_prepass_ms, // Pass 2A alone (legacy Lighting/AO slot, was always 0.0)
            seg_ms(TS_POST_BEGIN as usize, TS_POST_END as usize),
        ]
    } else {
        [
            seg_ms(0, 1),                // Pass 1: shadow cascades 1A+1B
            seg_ms(2, 3),                // Pass 2: main opaque/terrain/skinned PBR (2A+2B shared)
            seg_ms(4, 5) + seg_ms(6, 7), // Pass 3: sky dome 3A + volumetric clouds 3B
            seg_ms(8, 9),                // Pass 4: water
            0.0,                         // no split in legacy layout
            seg_ms(10, 11),              // Pass 6: ACES post / post+Slate composite
        ]
    }
}

/// Total frame GPU time (shadow begin -> post end) in ms from resolved timestamps, `0.0` when
/// unavailable or implausible. Matches the historical whole-frame `gpu_ms` semantics.
#[must_use]
pub fn total_gpu_ms_from_timestamps(ts: &[u64], period_ns: f32) -> f64 {
    let end_idx = if ts.len() >= TIMESTAMP_QUERY_COUNT as usize {
        TS_POST_END as usize
    } else {
        11
    };
    let (Some(&t0), Some(&t1)) = (ts.first(), ts.get(end_idx)) else {
        return 0.0;
    };
    if t1 <= t0 || !period_ns.is_finite() || period_ns <= 0.0 {
        return 0.0;
    }
    let ms = (t1 - t0) as f64 * f64::from(period_ns) / 1e6;
    if ms.is_finite() && ms < 10_000.0 {
        ms
    } else {
        0.0
    }
}

pub struct LiveImage {
    pub rgba: Vec<u8>,
    pub gpu_ms: f64,
    /// Per-pass GPU ms (`PASS_GPU_LABELS` order); previous-frame values on the interop path.
    /// Slot 1 = total opaque, slot 4 = Pass 2A `z_prepass_ms` alone.
    pub pass_gpu_ms: [f32; 6],
    /// Pass 2A Early-Z depth-prepass GPU ms (also `pass_gpu_ms[4]`).
    pub z_prepass_ms: f32,
    /// Pass 2B opaque-shading GPU ms (`pass_gpu_ms[1] - z_prepass_ms`).
    pub opaque_shade_ms: f32,
    /// Redundant `set_pipeline` / `set_bind_group` / `set_vertex_buffer` /
    /// `set_index_buffer` calls skipped by consecutive-draw state dedup this frame.
    pub draw_state_changes_saved: u64,
    pub upload_ms: f64,
    pub submit_and_readback_ms: f64,
}

/// Timings returned by [`LiveBackend::render_to_interop_swapchain`] (zero CPU staging readback!).
#[derive(Clone, Copy, Debug, Default)]
pub struct LiveInteropFrameResult {
    pub gpu_ms: f64,
    /// Per-pass GPU ms harvested non-blockingly from the previous completed frame's
    /// double-buffered timestamp ring (`PASS_GPU_LABELS` order; all-zero on the first frame).
    pub pass_gpu_ms: [f32; 6],
    /// Pass 2A Early-Z depth-prepass GPU ms from the previous completed frame
    /// (also `pass_gpu_ms[4]`).
    pub z_prepass_ms: f32,
    /// Pass 2B opaque-shading GPU ms (`pass_gpu_ms[1] - z_prepass_ms`).
    pub opaque_shade_ms: f32,
    /// Redundant draw-state calls skipped by consecutive-draw dedup in this frame's encodes.
    pub draw_state_changes_saved: u64,
    pub upload_ms: f64,
    pub submit_ms: f64,
}

impl LiveBackend {
    /// Most recently harvested per-pass GPU ms in `PASS_GPU_LABELS` order (zeros until the first
    /// timestamp readback completes, and always zero when `TIMESTAMP_QUERY` is unsupported).
    #[inline]
    #[must_use]
    pub fn last_pass_gpu_ms(&self) -> [f32; 6] {
        self.last_pass_gpu_ms
    }

    /// Pass 2A Early-Z prepass GPU ms from the most recently harvested timestamps
    /// (`pass_gpu_ms[4]`; `0.0` until the first readback completes).
    #[inline]
    #[must_use]
    pub fn last_z_prepass_ms(&self) -> f32 {
        self.last_pass_gpu_ms[4]
    }

    /// Pass 2B opaque-shading GPU ms (`pass_gpu_ms[1] - z_prepass_ms`, clamped at `0.0`).
    #[inline]
    #[must_use]
    pub fn last_opaque_shade_ms(&self) -> f32 {
        (self.last_pass_gpu_ms[1] - self.last_pass_gpu_ms[4]).max(0.0)
    }

    /// Redundant draw-state calls skipped by consecutive-draw dedup in the most recent
    /// frame's shadow / Pass 2A / Pass 2B encodes.
    #[inline]
    #[must_use]
    pub fn last_draw_state_changes_saved(&self) -> u64 {
        self.last_draw_state_changes_saved
    }

    /// Stage 3I.2: whether the most recent render skipped the far shadow cascade
    /// (Pass 1B) under the half-rate policy, reusing the cached far depth map and its
    /// exact cached `sun_view_proj`.
    #[inline]
    #[must_use]
    pub fn last_far_shadow_skipped(&self) -> bool {
        self.last_far_shadow_skipped
    }

    /// Stage 3I.2: cumulative number of frames that skipped the far shadow cascade.
    #[inline]
    #[must_use]
    pub fn far_shadow_skips(&self) -> u64 {
        self.far_shadow_cache.skips()
    }

    /// Stage 3I.2: drop the cached far shadow map so the next render always draws
    /// Pass 1B (e.g. at snapshot-replay frame 0 / scene reset; automatic invalidation
    /// also happens on cache clear and render-target resize — see `plan_far_shadow`).
    pub fn invalidate_far_shadow_cache(&mut self) {
        self.far_shadow_cache.invalidate();
        self.last_far_shadow_skipped = false;
    }

    /// Whether per-pass Vulkan timestamp queries are active on this adapter.
    #[inline]
    #[must_use]
    pub fn timestamp_query_supported(&self) -> bool {
        self.query.is_some()
    }
}

//! Zero-Allocation Network Delta & 120 Hz Entity Interpolation Subsystem.
//!
//! Replaces jittery UE replication smoothing with:
//! - Lock-free SPSC cache-line-padded snapshot ring buffer (`SnapshotRing`)
//! - RFC 3550-style adaptive jitter buffer with bounded clock slew (`AdaptiveJitterBuffer`)
//! - Per-entity chronologically ordered history rings resilient to UDP packet loss & reordering
//! - Cubic Hermite / Linear position + shortest-path Quaternion SLERP/NLERP interpolation
//! - Strictly **0 heap allocations per tick** and `< 50 µs` per tick for 500 moving entities at 120 Hz.

use crate::math::{Quat, Vec3};
use std::cell::UnsafeCell;
use std::mem::MaybeUninit;
use std::sync::atomic::{AtomicUsize, Ordering};

/// Field presence bitmask for delta-compressed network entity updates.
pub const DELTA_POS: u8 = 1 << 0;
pub const DELTA_VEL: u8 = 1 << 1;
pub const DELTA_ROT: u8 = 1 << 2;

/// Compact `#[repr(C)]` network delta update pushed from the receive thread into `SnapshotRing`.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct NetEntityDelta {
    pub entity_id: u32,
    pub seq: u32,
    pub server_time: f64,
    pub pos: Vec3,
    pub vel: Vec3,
    pub rot: Quat,
    pub flags: u8,
    pub _pad: [u8; 3],
}

impl NetEntityDelta {
    #[inline]
    pub fn full(entity_id: u32, seq: u32, server_time: f64, pos: Vec3, vel: Vec3, rot: Quat) -> Self {
        Self {
            entity_id,
            seq,
            server_time,
            pos,
            vel,
            rot,
            flags: DELTA_POS | DELTA_VEL | DELTA_ROT,
            _pad: [0; 3],
        }
    }

    /// Encode a delta relative to `baseline`, setting only fields that changed beyond epsilon.
    #[inline]
    pub fn encode_delta(
        entity_id: u32,
        seq: u32,
        server_time: f64,
        baseline_pos: Vec3,
        baseline_vel: Vec3,
        baseline_rot: Quat,
        pos: Vec3,
        vel: Vec3,
        rot: Quat,
    ) -> Self {
        let mut flags = 0u8;
        if pos.abs_diff_max(baseline_pos) > 1e-4 {
            flags |= DELTA_POS;
        }
        if vel.abs_diff_max(baseline_vel) > 1e-4 {
            flags |= DELTA_VEL;
        }
        if rot.angular_distance(baseline_rot) > 1e-4 {
            flags |= DELTA_ROT;
        }
        Self {
            entity_id,
            seq,
            server_time,
            pos,
            vel,
            rot,
            flags,
            _pad: [0; 3],
        }
    }
}

/// Cache-line-padded atomic index to eliminate false sharing between net and game threads.
#[repr(align(64))]
struct CachePaddedAtomicUsize(AtomicUsize);

/// Lock-free Single-Producer Single-Consumer (SPSC) fixed-capacity ring buffer.
/// `CAP` must be a power of two (`>= 2`). Performs zero heap allocations on push/pop.
pub struct SnapshotRing<T: Copy, const CAP: usize> {
    head: CachePaddedAtomicUsize, // Consumer read cursor
    tail: CachePaddedAtomicUsize, // Producer write cursor
    buf: Box<[UnsafeCell<MaybeUninit<T>>; CAP]>,
}

// SAFETY: SPSC contract: producer accesses only `tail` slot, consumer accesses only `head` slot,
// synchronized with `Release`/`Acquire` orderings on `tail` and `head`.
unsafe impl<T: Copy + Send, const CAP: usize> Sync for SnapshotRing<T, CAP> {}
unsafe impl<T: Copy + Send, const CAP: usize> Send for SnapshotRing<T, CAP> {}

impl<T: Copy, const CAP: usize> SnapshotRing<T, CAP> {
    /// Allocate a fixed-capacity lock-free SPSC ring buffer once at startup.
    pub fn new() -> Self {
        assert!(
            CAP >= 2 && CAP.is_power_of_two(),
            "SnapshotRing CAP must be power of two >= 2"
        );
        let mut v: Vec<UnsafeCell<MaybeUninit<T>>> = Vec::with_capacity(CAP);
        for _ in 0..CAP {
            v.push(UnsafeCell::new(MaybeUninit::<T>::uninit()));
        }
        let boxed_slice = v.into_boxed_slice();
        // SAFETY: `boxed_slice` has exact length `CAP`.
        let buf: Box<[UnsafeCell<MaybeUninit<T>>; CAP]> =
            unsafe { Box::from_raw(Box::into_raw(boxed_slice) as *mut [UnsafeCell<MaybeUninit<T>>; CAP]) };
        Self {
            head: CachePaddedAtomicUsize(AtomicUsize::new(0)),
            tail: CachePaddedAtomicUsize(AtomicUsize::new(0)),
            buf,
        }
    }

    /// Lock-free push from producer thread. Returns `false` if full.
    #[inline(always)]
    pub fn try_push(&self, item: T) -> bool {
        let tail = self.tail.0.load(Ordering::Relaxed);
        let head = self.head.0.load(Ordering::Acquire);
        if tail.wrapping_sub(head) >= CAP {
            return false;
        }
        let slot = tail & (CAP - 1);
        // SAFETY: Producer exclusively owns `slot` until `tail` advances with `Release`.
        unsafe { (*self.buf[slot].get()).write(item) };
        self.tail.0.store(tail.wrapping_add(1), Ordering::Release);
        true
    }

    /// Lock-free pop from consumer thread. Returns `None` if empty.
    #[inline(always)]
    pub fn try_pop(&self) -> Option<T> {
        let head = self.head.0.load(Ordering::Relaxed);
        let tail = self.tail.0.load(Ordering::Acquire);
        if head == tail {
            return None;
        }
        let slot = head & (CAP - 1);
        // SAFETY: Consumer exclusively reads initialized `slot` published by `tail` (`Acquire`).
        let item = unsafe { (*self.buf[slot].get()).assume_init() };
        self.head.0.store(head.wrapping_add(1), Ordering::Release);
        Some(item)
    }

    #[inline(always)]
    pub fn len(&self) -> usize {
        let tail = self.tail.0.load(Ordering::Acquire);
        let head = self.head.0.load(Ordering::Acquire);
        tail.wrapping_sub(head)
    }

    #[inline(always)]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl<T: Copy, const CAP: usize> Default for SnapshotRing<T, CAP> {
    fn default() -> Self {
        Self::new()
    }
}

/// RFC 3550-style adaptive jitter buffer with bounded smooth delay slewing.
#[derive(Clone, Debug)]
pub struct AdaptiveJitterBuffer {
    pub nominal_interval_s: f64,
    pub min_delay_s: f64,
    pub max_delay_s: f64,
    pub max_slew_rate: f64,
    pub jitter_s: f64,
    pub target_delay_s: f64,
    pub current_delay_s: f64,
    pub loss_ewma: f64,
    last_transit_s: f64,
    last_seq: u32,
    initialized: bool,
}

impl AdaptiveJitterBuffer {
    pub fn new(nominal_server_hz: f64, min_delay_s: f64, max_delay_s: f64) -> Self {
        let interval = 1.0 / nominal_server_hz.max(1.0);
        let initial_delay = (interval * 2.0).clamp(min_delay_s, max_delay_s);
        Self {
            nominal_interval_s: interval,
            min_delay_s,
            max_delay_s,
            max_slew_rate: 0.025, // <= 2.5% clock warp prevents visible speed snaps
            jitter_s: 0.0,
            target_delay_s: initial_delay,
            current_delay_s: initial_delay,
            loss_ewma: 0.0,
            last_transit_s: 0.0,
            last_seq: 0,
            initialized: false,
        }
    }

    /// Record arrival of a packet batch from `server_time` at `local_arrival_time`.
    #[inline]
    pub fn observe_packet(&mut self, seq: u32, server_time: f64, local_arrival_time: f64) {
        let transit = local_arrival_time - server_time;
        if !self.initialized {
            self.last_transit_s = transit;
            self.last_seq = seq;
            self.initialized = true;
            return;
        }

        // RFC 3550 jitter estimator
        let d = (transit - self.last_transit_s).abs();
        self.last_transit_s = transit;
        self.jitter_s += (d - self.jitter_s) * (1.0 / 16.0);

        // Estimate packet loss from forward sequence gaps
        let seq_diff = seq.wrapping_sub(self.last_seq);
        if seq_diff > 0 && seq_diff < 1000 {
            let lost = (seq_diff - 1) as f64;
            let sample_loss = lost / (seq_diff as f64);
            self.loss_ewma = self.loss_ewma * 0.9 + sample_loss * 0.1;
            self.last_seq = seq;
        }

        let loss_margin = if self.loss_ewma > 0.02 {
            self.nominal_interval_s * (self.loss_ewma * 4.0).min(2.0)
        } else {
            0.0
        };
        self.target_delay_s = (self.nominal_interval_s * 1.5 + 3.0 * self.jitter_s + loss_margin)
            .clamp(self.min_delay_s, self.max_delay_s);
    }

    /// Smoothly slew `current_delay_s` toward `target_delay_s` over frame step `dt_s`.
    #[inline(always)]
    pub fn advance(&mut self, dt_s: f64) {
        let max_step = self.max_slew_rate * dt_s.max(0.0);
        let diff = self.target_delay_s - self.current_delay_s;
        if diff.abs() <= max_step {
            self.current_delay_s = self.target_delay_s;
        } else {
            self.current_delay_s += diff.signum() * max_step;
        }
    }
}

/// Interpolation mode for position and orientation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PosInterpMode {
    /// Cubic Hermite spline when velocities are available (C1 smooth across packet loss).
    CubicHermite,
    /// Linear interpolation.
    Linear,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RotInterpMode {
    /// Exact spherical linear interpolation.
    Slerp,
    /// Fast normalized linear interpolation.
    Nlerp,
}

#[derive(Clone, Copy, Debug)]
pub struct InterpConfig {
    pub pos_mode: PosInterpMode,
    pub rot_mode: RotInterpMode,
    pub max_extrapolation_s: f64,
    pub nominal_server_hz: f64,
    pub min_delay_s: f64,
    pub max_delay_s: f64,
}

impl Default for InterpConfig {
    fn default() -> Self {
        Self {
            pos_mode: PosInterpMode::CubicHermite,
            rot_mode: RotInterpMode::Slerp,
            max_extrapolation_s: 0.100,
            nominal_server_hz: 30.0,
            min_delay_s: 0.035,
            max_delay_s: 0.250,
        }
    }
}

const HISTORY_DEPTH: usize = 8;

#[derive(Clone, Copy, Debug, Default)]
struct EntitySample {
    server_time: f64,
    pos: Vec3,
    vel: Vec3,
    rot: Quat,
    seq: u32,
    has_vel: bool,
}

/// Fixed-depth chronologically sorted per-entity snapshot history (inline, 0 heap allocs).
#[derive(Clone, Debug)]
struct EntityHistory {
    samples: [EntitySample; HISTORY_DEPTH],
    len: usize,
    active: bool,
}

impl Default for EntityHistory {
    fn default() -> Self {
        Self {
            samples: [EntitySample::default(); HISTORY_DEPTH],
            len: 0,
            active: false,
        }
    }
}

impl EntityHistory {
    /// Insert a delta snapshot maintaining strict ascending `server_time` order.
    /// Seamlessly handles out-of-order UDP arrivals and duplicate packets with zero heap allocs.
    #[inline]
    fn insert_delta(&mut self, delta: &NetEntityDelta) {
        self.active = true;

        // Reconstruct full sample from latest baseline when delta omits unchanged fields
        let base = if self.len > 0 {
            self.samples[self.len - 1]
        } else {
            EntitySample {
                server_time: delta.server_time,
                pos: Vec3::ZERO,
                vel: Vec3::ZERO,
                rot: Quat::IDENTITY,
                seq: delta.seq,
                has_vel: false,
            }
        };

        let sample = EntitySample {
            server_time: delta.server_time,
            pos: if (delta.flags & DELTA_POS) != 0 {
                delta.pos
            } else {
                base.pos
            },
            vel: if (delta.flags & DELTA_VEL) != 0 {
                delta.vel
            } else {
                base.vel
            },
            rot: if (delta.flags & DELTA_ROT) != 0 {
                delta.rot
            } else {
                base.rot
            },
            seq: delta.seq,
            has_vel: (delta.flags & DELTA_VEL) != 0 || base.has_vel,
        };

        // Fast path: strictly newer than latest sample (common case)
        if self.len == 0 {
            self.samples[0] = sample;
            self.len = 1;
            return;
        }
        let newest_t = self.samples[self.len - 1].server_time;
        if sample.server_time > newest_t {
            if self.len < HISTORY_DEPTH {
                self.samples[self.len] = sample;
                self.len += 1;
            } else {
                // Shift left by 1 (8 elements = tiny inline memmove)
                self.samples.copy_within(1..HISTORY_DEPTH, 0);
                self.samples[HISTORY_DEPTH - 1] = sample;
            }
            return;
        }

        // Duplicate timestamp check or out-of-order insertion
        if self.len == HISTORY_DEPTH && sample.server_time <= self.samples[0].server_time {
            // Older than our entire history window: discard safely
            return;
        }

        // Find insertion slot so `samples[0..len]` remains sorted ascending by `server_time`
        let mut pos = self.len;
        while pos > 0 && self.samples[pos - 1].server_time >= sample.server_time {
            if (self.samples[pos - 1].server_time - sample.server_time).abs() < 1e-9 {
                // Duplicate timestamp: overwrite only if higher sequence number
                if sample.seq > self.samples[pos - 1].seq {
                    self.samples[pos - 1] = sample;
                }
                return;
            }
            pos -= 1;
        }

        if self.len < HISTORY_DEPTH {
            self.samples.copy_within(pos..self.len, pos + 1);
            self.samples[pos] = sample;
            self.len += 1;
        } else {
            // Buffer full and `pos > 0`: drop oldest (`0`), shift `1..pos` down to `0..pos-1`
            self.samples.copy_within(1..pos, 0);
            self.samples[pos - 1] = sample;
        }
    }

    #[inline(always)]
    fn evaluate(&self, eval_time: f64, cfg: &InterpConfig) -> InterpolatedEntity {
        if !self.active || self.len == 0 {
            return InterpolatedEntity::default();
        }
        if self.len == 1 {
            let s = self.samples[0];
            return InterpolatedEntity {
                pos: s.pos,
                vel: s.vel,
                rot: s.rot,
                sample_time: s.server_time,
                active: true,
                extrapolating: false,
            };
        }

        let last_idx = self.len - 1;
        let newest = self.samples[last_idx];

        // Ahead of newest sample -> bounded dead-reckoning extrapolation
        if eval_time >= newest.server_time {
            let dt = (eval_time - newest.server_time).min(cfg.max_extrapolation_s) as f32;
            let pos = if newest.has_vel {
                newest.pos.add(newest.vel.scale(dt))
            } else {
                newest.pos
            };
            return InterpolatedEntity {
                pos,
                vel: newest.vel,
                rot: newest.rot,
                sample_time: eval_time,
                active: true,
                extrapolating: eval_time > newest.server_time + 1e-6,
            };
        }

        // Before oldest sample -> clamp to oldest
        let oldest = self.samples[0];
        if eval_time <= oldest.server_time {
            return InterpolatedEntity {
                pos: oldest.pos,
                vel: oldest.vel,
                rot: oldest.rot,
                sample_time: oldest.server_time,
                active: true,
                extrapolating: false,
            };
        }

        // Scan from newest backwards (almost always hits in 1-2 iterations!)
        let mut idx = last_idx - 1;
        while idx > 0 && self.samples[idx].server_time > eval_time {
            idx -= 1;
        }

        let s0 = self.samples[idx];
        let s1 = self.samples[idx + 1];
        let span = s1.server_time - s0.server_time;
        let alpha = if span > 1e-9 {
            ((eval_time - s0.server_time) / span).clamp(0.0, 1.0) as f32
        } else {
            0.0
        };

        let pos = match cfg.pos_mode {
            PosInterpMode::CubicHermite if s0.has_vel && s1.has_vel => {
                cubic_hermite_pos(s0.pos, s0.vel, s1.pos, s1.vel, span as f32, alpha)
            }
            _ => s0.pos.lerp(s1.pos, alpha),
        };

        let vel = s0.vel.lerp(s1.vel, alpha);
        let rot = match cfg.rot_mode {
            RotInterpMode::Slerp => s0.rot.slerp(s1.rot, alpha),
            RotInterpMode::Nlerp => s0.rot.nlerp(s1.rot, alpha),
        };

        InterpolatedEntity {
            pos,
            vel,
            rot,
            sample_time: eval_time,
            active: true,
            extrapolating: false,
        }
    }
}

/// Exact Cubic Hermite spline position interpolation over interval `dt` at parameter `t in [0, 1]`.
#[inline(always)]
pub fn cubic_hermite_pos(p0: Vec3, v0: Vec3, p1: Vec3, v1: Vec3, dt: f32, t: f32) -> Vec3 {
    let t2 = t * t;
    let t3 = t2 * t;
    let h00 = 2.0 * t3 - 3.0 * t2 + 1.0;
    let h10 = (t3 - 2.0 * t2 + t) * dt;
    let h01 = -2.0 * t3 + 3.0 * t2;
    let h11 = (t3 - t2) * dt;
    Vec3 {
        x: h00 * p0.x + h10 * v0.x + h01 * p1.x + h11 * v1.x,
        y: h00 * p0.y + h10 * v0.y + h01 * p1.y + h11 * v1.y,
        z: h00 * p0.z + h10 * v0.z + h01 * p1.z + h11 * v1.z,
    }
}

/// Interpolated entity output state ready for UE actor transform application (`#[repr(C)]`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct InterpolatedEntity {
    pub pos: Vec3,
    pub vel: Vec3,
    pub rot: Quat,
    pub sample_time: f64,
    pub active: bool,
    pub extrapolating: bool,
}

/// Pre-allocated zero-allocation 120 Hz network interpolation engine.
pub struct NetInterpolator {
    histories: Vec<EntityHistory>,
    outputs: Vec<InterpolatedEntity>,
    pub jitter: AdaptiveJitterBuffer,
    pub config: InterpConfig,
    last_render_time: f64,
    has_clock: bool,
}

impl NetInterpolator {
    /// Allocate all entity history and output buffers once up front.
    /// Zero heap allocations occur in `ingest_ring`, `push_delta`, or `tick`.
    pub fn new(max_entities: usize, config: InterpConfig) -> Self {
        Self {
            histories: vec![EntityHistory::default(); max_entities],
            outputs: vec![InterpolatedEntity::default(); max_entities],
            jitter: AdaptiveJitterBuffer::new(config.nominal_server_hz, config.min_delay_s, config.max_delay_s),
            config,
            last_render_time: 0.0,
            has_clock: false,
        }
    }

    #[inline]
    pub fn capacity(&self) -> usize {
        self.histories.len()
    }

    /// Directly ingest one delta packet with zero allocations.
    #[inline]
    pub fn push_delta(&mut self, delta: &NetEntityDelta) -> bool {
        let id = delta.entity_id as usize;
        if id >= self.histories.len() {
            return false;
        }
        self.histories[id].insert_delta(delta);
        true
    }

    /// Drain all pending deltas from the lock-free SPSC ring buffer into entity histories
    /// and update the adaptive jitter estimator. Zero heap allocations.
    pub fn ingest_ring<const CAP: usize>(
        &mut self,
        ring: &SnapshotRing<NetEntityDelta, CAP>,
        local_arrival_time: f64,
    ) -> usize {
        let mut count = 0usize;
        let mut newest_batch_seq = 0u32;
        let mut newest_batch_time = f64::NEG_INFINITY;

        while let Some(delta) = ring.try_pop() {
            if delta.server_time > newest_batch_time {
                newest_batch_time = delta.server_time;
                newest_batch_seq = delta.seq;
            }
            if self.push_delta(&delta) {
                count += 1;
            }
        }

        if count > 0 {
            self.jitter
                .observe_packet(newest_batch_seq, newest_batch_time, local_arrival_time);
        }
        count
    }

    /// Evaluate all entities at `eval_time = local_render_time - jitter.current_delay_s()`.
    /// Performs **0 heap allocations**.
    pub fn tick(&mut self, local_render_time: f64) -> &[InterpolatedEntity] {
        let dt = if self.has_clock {
            (local_render_time - self.last_render_time).max(0.0)
        } else {
            self.has_clock = true;
            0.0
        };
        self.last_render_time = local_render_time;
        self.jitter.advance(dt);

        let eval_time = local_render_time - self.jitter.current_delay_s;
        self.tick_at_server_time(eval_time)
    }

    /// Evaluate all entities at an explicit server timestamp (exact deterministic parity entrypoint).
    /// Performs **0 heap allocations**.
    #[inline]
    pub fn tick_at_server_time(&mut self, server_eval_time: f64) -> &[InterpolatedEntity] {
        let cfg = self.config;
        for (hist, out) in self.histories.iter().zip(self.outputs.iter_mut()) {
            if hist.active {
                *out = hist.evaluate(server_eval_time, &cfg);
            }
        }
        &self.outputs
    }

    #[inline]
    pub fn outputs(&self) -> &[InterpolatedEntity] {
        &self.outputs
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::math::FastRng;
    use std::sync::Arc;
    use std::thread;
    use std::time::Instant;

    #[test]
    fn net_exact_timestamp_cubic_hermite_and_slerp_parity() {
        // Analytical cubic trajectory: p(t) = a*t^3 + b*t^2 + c*t + d
        // Derivative: v(t) = 3*a*t^2 + 2*b*t + c
        // A cubic Hermite spline reproduces ANY cubic polynomial identically!
        let pos_fn = |t: f64| -> Vec3 {
            let tf = t as f32;
            Vec3::new(
                2.5 * tf * tf * tf - 4.0 * tf * tf + 15.0 * tf + 100.0,
                -1.2 * tf * tf * tf + 3.0 * tf * tf - 8.0 * tf - 50.0,
                0.7 * tf * tf * tf - 1.5 * tf * tf + 6.0 * tf + 25.0,
            )
        };
        let vel_fn = |t: f64| -> Vec3 {
            let tf = t as f32;
            Vec3::new(
                7.5 * tf * tf - 8.0 * tf + 15.0,
                -3.6 * tf * tf + 6.0 * tf - 8.0,
                2.1 * tf * tf - 3.0 * tf + 6.0,
            )
        };
        // Constant angular velocity rotation around Z+Y axis
        let axis = Vec3::new(0.0, 0.6, 0.8).normalize();
        let rot_fn = |t: f64| -> Quat { Quat::from_axis_angle(axis, (t * 1.4) as f32) };

        let mut interp = NetInterpolator::new(4, InterpConfig::default());
        for step in 0..10u32 {
            let t = step as f64 * (1.0 / 30.0);
            interp.push_delta(&NetEntityDelta::full(0, step, t, pos_fn(t), vel_fn(t), rot_fn(t)));
        }

        // Probe at arbitrary 120 Hz sub-frame timestamps between keyframes
        let mut max_pos_err = 0.0f32;
        let mut max_rot_err = 0.0f32;
        for sub in 10..34u32 {
            let eval_t = sub as f64 * (1.0 / 120.0);
            let out = interp.tick_at_server_time(eval_t)[0];
            let exp_p = pos_fn(eval_t);
            let exp_r = rot_fn(eval_t);
            let p_err = out.pos.abs_diff_max(exp_p);
            let r_err = out.rot.angular_distance(exp_r);
            max_pos_err = max_pos_err.max(p_err);
            max_rot_err = max_rot_err.max(r_err);
            assert!(p_err < 1e-3, "t={eval_t}: Hermite pos error {p_err} too large");
            assert!(r_err < 1e-4, "t={eval_t}: SLERP rot error {r_err} too large");
        }
        eprintln!(
            "[PARITY net_interp] Cubic Hermite + SLERP exact timestamp: max_pos_err={:.2e} | max_rot_err={:.2e} rad",
            max_pos_err, max_rot_err
        );
        assert!(max_pos_err < 1e-3);
        assert!(max_rot_err < 1e-4);
    }

    #[test]
    fn net_packet_loss_and_out_of_order_reorder_resilience() {
        let mut rng = FastRng::new(0x1055_00D0);
        let ring = SnapshotRing::<NetEntityDelta, 1024>::new();
        let mut interp = NetInterpolator::new(16, InterpConfig::default());

        // True smooth dino running at 600 cm/s along X with gentle turn
        let true_pos = |t: f64| Vec3::new((600.0 * t) as f32, (200.0 * (t * 1.5).sin()) as f32, 50.0);
        let true_vel = |t: f64| Vec3::new(600.0, (300.0 * (t * 1.5).cos()) as f32, 0.0);
        let true_rot = |t: f64| Quat::from_axis_angle(Vec3::new(0.0, 0.0, 1.0), (0.3 * (t * 1.5).cos()) as f32);

        // Generate 60 server snapshots (2 seconds at 30 Hz), drop 20% and reorder adjacent packets!
        let mut packets = Vec::new();
        for seq in 0..60u32 {
            let t = seq as f64 / 30.0;
            // Drop every 5th packet (20% loss)
            if seq > 2 && seq % 5 == 0 {
                continue;
            }
            let jitter_ms = rng.range_f32(0.0, 18.0) as f64 * 1e-3;
            packets.push((
                t + jitter_ms,
                NetEntityDelta::full(0, seq, t, true_pos(t), true_vel(t), true_rot(t)),
            ));
        }
        // Swap several pairs to simulate out-of-order UDP delivery
        for i in (1..packets.len().saturating_sub(2)).step_by(4) {
            packets.swap(i, i + 1);
        }

        // Simulate 120 Hz client loop ingesting arriving packets and stepping smoothly
        let mut pkt_idx = 0usize;
        let mut prev_x = f32::NEG_INFINITY;
        let mut max_err = 0.0f32;
        for frame in 12..210u32 {
            let render_t = frame as f64 / 120.0;
            while pkt_idx < packets.len() && packets[pkt_idx].0 <= render_t {
                assert!(ring.try_push(packets[pkt_idx].1));
                pkt_idx += 1;
            }
            interp.ingest_ring(&ring, render_t);
            let out = interp.tick(render_t)[0];
            if out.active {
                // Must NEVER snap backward along X despite out-of-order UDP delivery
                assert!(
                    out.pos.x >= prev_x - 1e-3,
                    "backward snap detected at frame {frame}: prev_x={prev_x}, cur_x={}",
                    out.pos.x
                );
                prev_x = out.pos.x;
                let expected = true_pos(out.sample_time);
                let err = out.pos.sub(expected).length();
                max_err = max_err.max(err);
                assert!(err < 1.5, "frame {frame}: error {err} cm under 20% loss + reorder");
            }
        }
        assert!(max_err < 1.5, "max_err = {max_err}");
    }

    #[test]
    fn net_spsc_ring_multithreaded_integrity() {
        let ring = Arc::new(SnapshotRing::<NetEntityDelta, 1024>::new());
        let prod_ring = Arc::clone(&ring);
        const TOTAL: u32 = 50_000;

        let producer = thread::spawn(move || {
            for seq in 0..TOTAL {
                let d = NetEntityDelta::full(
                    seq % 500,
                    seq,
                    seq as f64 * 0.001,
                    Vec3::new(seq as f32, 0.0, 0.0),
                    Vec3::ZERO,
                    Quat::IDENTITY,
                );
                while !prod_ring.try_push(d) {
                    std::hint::spin_loop();
                }
            }
        });

        let mut received = 0u32;
        while received < TOTAL {
            if let Some(d) = ring.try_pop() {
                assert_eq!(d.seq, received);
                assert_eq!(d.entity_id, received % 500);
                received += 1;
            } else {
                std::hint::spin_loop();
            }
        }
        producer.join().unwrap();
        assert!(ring.is_empty());
    }

    #[test]
    fn net_bench_500_entities_120hz_under_50us() {
        const ENTITIES: usize = 500;
        let ring = SnapshotRing::<NetEntityDelta, 4096>::new();
        let mut interp = NetInterpolator::new(ENTITIES, InterpConfig::default());

        // Seed 6 historical snapshots per entity (30 Hz server stream)
        for snap in 0..6u32 {
            let t = snap as f64 / 30.0;
            for e in 0..ENTITIES as u32 {
                let phase = e as f32 * 0.03;
                let pos = Vec3::new(
                    (t as f32) * 300.0 + phase * 100.0,
                    (phase + t as f32).sin() * 500.0,
                    100.0,
                );
                let vel = Vec3::new(300.0, (phase + t as f32).cos() * 500.0, 0.0);
                let rot = Quat::from_axis_angle(Vec3::new(0.0, 0.0, 1.0), phase + t as f32);
                assert!(ring.try_push(NetEntityDelta::full(e, snap, t, pos, vel, rot)));
            }
            interp.ingest_ring(&ring, t + 0.005);
        }

        // Warmup
        for k in 0..50u32 {
            let _ = interp.tick(0.15 + k as f64 * (1.0 / 120.0));
        }

        // Benchmark 2,000 ticks at 120 Hz (500 entities per tick)
        let ticks = 2_000u32;
        let t0 = Instant::now();
        let mut checksum = 0.0f32;
        for k in 0..ticks {
            let render_t = 0.14 + ((k % 4) as f64) * (1.0 / 120.0);
            let out = interp.tick_at_server_time(render_t);
            checksum += out[(k as usize) % ENTITIES].pos.x;
        }
        let elapsed = t0.elapsed();
        let us_per_tick = elapsed.as_secs_f64() * 1e6 / ticks as f64;
        let ns_per_entity = us_per_tick * 1_000.0 / ENTITIES as f64;

        assert!(checksum.is_finite());
        eprintln!(
            "[BENCH net_interp] 500 entities @ 120Hz (Cubic Hermite + SLERP): {:.2} us/tick ({:.1} ns/entity)",
            us_per_tick, ns_per_entity
        );
        #[cfg(not(debug_assertions))]
        assert!(
            us_per_tick < 50.0,
            "500-entity 120Hz tick took {us_per_tick:.2} us, exceeding < 50 us budget"
        );
    }
}

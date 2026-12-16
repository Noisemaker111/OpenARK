//! Step-by-step movement trace recorder and reference comparison harness.
//!
//! Records deterministic `(time, location, velocity, mode, floor_dist, bad_floor_count)` frames
//! and compares two trajectories with exact `f32` position/velocity tolerances and ULP distances.

use crate::collision::CollisionQuery;
use crate::math::Vec3;
use crate::modes::perform_movement;
use crate::state::{MovementInput, MovementMode, MovementParams, MovementState};

/// Snapshot of movement state after one simulation step.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TraceFrame {
    pub step: usize,
    pub world_time: f64,
    pub location: Vec3,
    pub velocity: Vec3,
    pub mode: MovementMode,
    pub custom_mode: u8,
    pub floor_dist: f32,
    pub bad_floor_penetration_count: i32,
}

/// Recorded sequence of movement frames.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MovementTrace {
    pub frames: Vec<TraceFrame>,
}

/// Summary of differences between two traces.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TraceDiff {
    pub compared_frames: usize,
    pub max_pos_err: f32,
    pub max_vel_err: f32,
    pub max_pos_ulp: u32,
    pub mode_mismatches: usize,
    pub first_mismatch_step: Option<usize>,
}

impl TraceDiff {
    #[inline]
    pub fn is_bit_identical(&self) -> bool {
        self.max_pos_ulp == 0 && self.max_vel_err == 0.0 && self.mode_mismatches == 0
    }
}

/// Runs a fixed-rate simulation of `steps` ticks at `dt` seconds each and returns the recorded trace.
pub fn record_trace(
    initial_state: MovementState,
    params: &MovementParams,
    world: &dyn CollisionQuery,
    dt: f32,
    inputs: &[MovementInput],
) -> (MovementState, MovementTrace) {
    let mut state = initial_state;
    let mut frames = Vec::with_capacity(inputs.len());
    for (step, input) in inputs.iter().enumerate() {
        perform_movement(&mut state, params, input, dt, world);
        frames.push(TraceFrame {
            step,
            world_time: state.world_time,
            location: state.location,
            velocity: state.velocity,
            mode: state.movement_mode,
            custom_mode: state.custom_movement_mode,
            floor_dist: state.current_floor.floor_dist,
            bad_floor_penetration_count: state.bad_floor_penetration_count,
        });
    }
    (state, MovementTrace { frames })
}

/// Computes ULP distance between two finite `f32` values.
#[inline]
pub fn f32_ulp_diff(a: f32, b: f32) -> u32 {
    if a == b {
        return 0;
    }
    let to_ordered = |x: f32| -> i64 {
        let bits = x.to_bits() as i32;
        if bits < 0 {
            0x8000_0000_i64 - i64::from(bits as u32)
        } else {
            i64::from(bits)
        }
    };
    (to_ordered(a) - to_ordered(b)).unsigned_abs() as u32
}

/// Compares two traces of equal length (or aligned by `stride_b` when comparing e.g. 30 Hz vs 120 Hz).
pub fn compare_traces(
    reference: &MovementTrace,
    candidate: &MovementTrace,
    stride_candidate: usize,
) -> TraceDiff {
    let stride = stride_candidate.max(1);
    let mut max_pos_err = 0.0_f32;
    let mut max_vel_err = 0.0_f32;
    let mut max_pos_ulp = 0_u32;
    let mut mode_mismatches = 0_usize;
    let mut first_mismatch_step = None;
    let mut compared = 0_usize;

    for (i, r) in reference.frames.iter().enumerate() {
        let j = (i + 1) * stride - 1;
        let Some(c) = candidate.frames.get(j) else {
            break;
        };
        compared += 1;
        let pos_err = (r.location - c.location).size();
        let vel_err = (r.velocity - c.velocity).size();
        let ulp = f32_ulp_diff(r.location.x, c.location.x)
            .max(f32_ulp_diff(r.location.y, c.location.y))
            .max(f32_ulp_diff(r.location.z, c.location.z));

        if pos_err > max_pos_err {
            max_pos_err = pos_err;
        }
        if vel_err > max_vel_err {
            max_vel_err = vel_err;
        }
        if ulp > max_pos_ulp {
            max_pos_ulp = ulp;
        }
        if r.mode != c.mode || r.custom_mode != c.custom_mode {
            mode_mismatches += 1;
            if first_mismatch_step.is_none() {
                first_mismatch_step = Some(i);
            }
        }
    }

    TraceDiff {
        compared_frames: compared,
        max_pos_err,
        max_vel_err,
        max_pos_ulp,
        mode_mismatches,
        first_mismatch_step,
    }
}

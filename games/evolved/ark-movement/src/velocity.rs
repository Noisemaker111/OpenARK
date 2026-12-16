//! Velocity integration, braking, gravity, terminal velocity, buoyancy, and air-control math.
//!
//! Operation order in every function matches `ShooterGameServer.exe` disassembly instruction-for-instruction:
//! - `get_max_speed`: `UCharacterMovementComponent::GetMaxSpeed` (`0x24bbdc0`) + `UShooterCharacterMovement::GetMaxSpeed` (`0xbb84e0`)
//! - `apply_velocity_braking`: `UCharacterMovementComponent::ApplyVelocityBraking` (`0x24bf880`)
//! - `calc_velocity`: `UCharacterMovementComponent::CalcVelocity` (`0x24be1e0`)
//! - `new_fall_velocity`: `UCharacterMovementComponent::NewFallVelocity` (`0x24bca00`)
//! - `get_falling_lateral_acceleration` / `boost_air_control`: `0x24c5430`, `0x24c5700`

use crate::collision::{CollisionQuery, WaterInfo};
use crate::math::{
    BRAKE_TO_STOP_VELOCITY_SQ, BRAKING_MAX_TIME_STEP, KINDA_SMALL_NUMBER, MIN_TICK_TIME,
    OVER_MAX_SPEED_SQ_SCALE, SMALL_NUMBER, Vec3,
};
use crate::state::{MovementMode, MovementParams, MovementState};

/// `UCharacterMovementComponent::GetSimulationTimeStep` (inlined in `PhysWalking` `0x24cb985`,
/// `PhysFalling` `0x24c588f`, `PhysSwimming` `0x24c33bf`).
#[inline]
pub fn get_simulation_time_step(
    remaining_time: f32,
    iterations_after_inc: i32,
    params: &MovementParams,
) -> f32 {
    let mut time_tick = remaining_time;
    if remaining_time > params.max_simulation_time_step
        && iterations_after_inc < params.max_simulation_iterations
    {
        time_tick = (remaining_time * 0.5_f32).min(params.max_simulation_time_step);
    }
    time_tick.max(MIN_TICK_TIME)
}

/// `UShooterCharacterMovement::GetMaxSpeed` (`0xbb84e0`) over `UCharacterMovementComponent::GetMaxSpeed` (`0x24bbdc0`).
#[inline]
pub fn get_max_speed(state: &MovementState, params: &MovementParams) -> f32 {
    let mut speed = match state.movement_mode {
        MovementMode::Walking => {
            if state.is_prone {
                params.max_walk_speed_prone
            } else if state.is_crouching {
                params.max_walk_speed_crouched
            } else {
                params.max_walk_speed
            }
        }
        MovementMode::Falling => params.max_walk_speed,
        MovementMode::Swimming => params.max_swim_speed,
        MovementMode::Flying => params.max_fly_speed,
        MovementMode::Custom => params.max_custom_movement_speed,
        MovementMode::None => 1.0_f32, // `0x24bbded`: movss xmm0, 1.0f
    };

    if state.is_dragging_character && state.dragging_max_speed < speed {
        speed = state.dragging_max_speed;
    }
    speed *= params.character_speed_modifier;
    speed *= params.max_speed_multiplier;
    speed
}

/// `UShooterCharacterMovement::GetJumpZVelocity` (`0xbb85b0`).
#[inline]
pub fn get_jump_z_velocity(params: &MovementParams) -> f32 {
    params.jump_z_velocity * params.character_jump_z_modifier
}

/// `UShooterCharacterMovement::GetGravityZ` (`0xbc0190`) over `UCharacterMovementComponent::GetGravityZ` (`0x24bbd90`).
#[inline]
pub fn get_gravity_z(params: &MovementParams) -> f32 {
    (params.world_gravity_z * params.gravity_scale) * params.character_gravity_multiplier
}

/// `UMovementComponent::IsExceedingMaxSpeed` (`0x25f01f0`):
/// `vel_sq > (max(0, max_speed)^2 * 1.01f)`.
#[inline]
pub fn is_exceeding_max_speed(velocity: Vec3, max_speed: f32) -> bool {
    let max_s = max_speed.max(0.0_f32);
    let max_sq = (max_s * max_s) * OVER_MAX_SPEED_SQ_SCALE;
    velocity.size_squared() > max_sq
}

/// `UCharacterMovementComponent::ConstrainInputAcceleration` (`0x24d4000`).
#[inline]
pub fn constrain_input_acceleration(state: &MovementState, accel: Vec3) -> Vec3 {
    if state.is_moving_on_ground() || state.is_falling() {
        Vec3::new(accel.x, accel.y, 0.0)
    } else {
        accel
    }
}

/// `UCharacterMovementComponent::ScaleInputAcceleration` (`0x24d4690`).
#[inline]
pub fn scale_input_acceleration(params: &MovementParams, input_accel: Vec3) -> Vec3 {
    input_accel.clamp_max_size_rsqrt(1.0_f32) * params.max_acceleration
}

/// `UCharacterMovementComponent::ComputeAnalogInputModifier` (`0x24d4770`).
#[inline]
pub fn compute_analog_input_modifier(acceleration: Vec3, max_accel: f32) -> f32 {
    if max_accel > 0.0_f32 && !acceleration.is_zero() {
        (acceleration.size() / max_accel).clamp(0.0_f32, 1.0_f32)
    } else {
        0.0_f32
    }
}

/// `UCharacterMovementComponent::ApplyVelocityBraking` (`0x24bf880`..`0x24bfc36`).
///
/// Exact UE 4.5 / ARK operation order:
/// - `Friction = max(0, friction)`, `BrakingDeceleration = max(0, braking_deceleration)`.
/// - `RevAccel = bZeroBraking ? 0 : (-BrakingDeceleration) * Velocity.safe_normal_exact(SMALL_NUMBER)`.
/// - Sub-steps with `MaxTimeStep = 1.0 / 33.0`: when `remaining > MaxTimeStep && !bZeroFriction`,
///   `dt = min(MaxTimeStep, remaining * 0.5)`.
/// - `Velocity = Velocity + ((-2.0 * Friction) * Velocity + RevAccel) * dt`.
/// - Stops immediately if `dot(Velocity, OldVel) <= 0.0`.
/// - After loop, zeroes `Velocity` if `vel_sq <= KINDA_SMALL_NUMBER` or
///   `(!bZeroBraking && vel_sq <= BRAKE_TO_STOP_VELOCITY_SQ)`.
pub fn apply_velocity_braking(
    velocity: &mut Vec3,
    delta_time: f32,
    friction: f32,
    braking_deceleration: f32,
) {
    if velocity.is_zero() || delta_time < MIN_TICK_TIME {
        return;
    }

    let friction = friction.max(0.0_f32);
    let braking_decel = braking_deceleration.max(0.0_f32);
    let zero_friction = friction == 0.0_f32;
    let zero_braking = braking_decel == 0.0_f32;

    if zero_friction && zero_braking {
        return;
    }

    let old_vel = *velocity;
    let rev_accel = if zero_braking {
        Vec3::ZERO
    } else {
        let dir = velocity.safe_normal_exact(SMALL_NUMBER);
        let neg_decel = -braking_decel;
        Vec3::new(dir.x * neg_decel, dir.y * neg_decel, dir.z * neg_decel)
    };

    let neg_two_friction = friction * -2.0_f32;
    let mut remaining = delta_time;

    while remaining >= MIN_TICK_TIME {
        let dt = if remaining > BRAKING_MAX_TIME_STEP && !zero_friction {
            let half = remaining * 0.5_f32;
            if half < BRAKING_MAX_TIME_STEP {
                half
            } else {
                BRAKING_MAX_TIME_STEP
            }
        } else {
            remaining
        };
        remaining -= dt;

        // `0x24bfab1`..`0x24bfb36`: `vel + (rev_accel + (-2*friction)*vel) * dt`
        let ax = rev_accel.x + neg_two_friction * velocity.x;
        let ay = rev_accel.y + neg_two_friction * velocity.y;
        let az = rev_accel.z + neg_two_friction * velocity.z;

        velocity.x += ax * dt;
        velocity.y += ay * dt;
        velocity.z += az * dt;

        // `0x24bfb3c`..`0x24bfb64`: dot(old_vel, velocity) <= 0 => stop.
        let dot = (old_vel.x * velocity.x + old_vel.y * velocity.y) + old_vel.z * velocity.z;
        if dot <= 0.0_f32 {
            *velocity = Vec3::ZERO;
            return;
        }
    }

    // `0x24bfb7d`..`0x24bfbd4`: clamp near-zero velocity to zero.
    let v_sq = velocity.size_squared();
    if v_sq <= KINDA_SMALL_NUMBER || (!zero_braking && v_sq <= BRAKE_TO_STOP_VELOCITY_SQ) {
        *velocity = Vec3::ZERO;
    }
}

/// `UCharacterMovementComponent::ApplyRequestedMove` (`0x24bee90`).
/// Returns `Some((requested_accel, requested_speed))` when path-following / AI requested movement applies.
fn apply_requested_move(
    state: &mut MovementState,
    params: &MovementParams,
    delta_time: f32,
    max_accel: f32,
    max_speed: f32,
    friction: f32,
    braking_deceleration: f32,
) -> Option<(Vec3, f32)> {
    if state.is_falling() || !state.has_requested_velocity {
        return None;
    }
    let req_vel = state.requested_velocity;
    let req_sq = req_vel.size_squared();
    if req_sq < KINDA_SMALL_NUMBER {
        return None;
    }

    let req_mag = req_sq.sqrt();
    let inv_mag = 1.0_f32 / req_mag;
    let req_dir = Vec3::new(req_vel.x * inv_mag, req_vel.y * inv_mag, req_vel.z * inv_mag);
    let requested_speed = if state.requested_move_with_max_speed {
        max_speed
    } else {
        req_mag.min(max_speed)
    };
    let target_vel = req_dir * requested_speed;

    if params.requested_move_use_acceleration {
        let vel_sq = state.velocity.size_squared();
        let over_limit = requested_speed * OVER_MAX_SPEED_SQ_SCALE;
        if vel_sq < over_limit * over_limit {
            // Turn velocity toward requested direction using friction, matching `CalcVelocity` path.
            let vel_size = vel_sq.sqrt();
            let turn_factor = (delta_time * friction).min(1.0_f32);
            let turned = state.velocity - (state.velocity - req_dir * vel_size) * turn_factor;
            state.velocity = turned;
            let needed_accel = (target_vel - state.velocity) / delta_time;
            let clamped = needed_accel.clamp_max_size_rsqrt(max_accel);
            return Some((clamped, requested_speed));
        }
        // Exceeding requested speed: brake down toward target.
        apply_velocity_braking(&mut state.velocity, delta_time, friction, braking_deceleration);
        return Some((Vec3::ZERO, requested_speed));
    }

    // Direct velocity mode (no acceleration smoothing).
    state.velocity = target_vel;
    Some((Vec3::ZERO, requested_speed))
}

/// `UCharacterMovementComponent::CalcVelocity` (`0x24be1e0`..`0x24bee83`).
pub fn calc_velocity(
    state: &mut MovementState,
    params: &MovementParams,
    delta_time: f32,
    friction: f32,
    fluid: bool,
    braking_deceleration: f32,
) {
    if delta_time < MIN_TICK_TIME {
        return;
    }

    let friction = friction.max(0.0_f32);
    let max_accel = params.max_acceleration;
    let mut max_speed = get_max_speed(state, params);

    let (requested_accel, requested_speed, zero_requested_accel) =
        match apply_requested_move(state, params, delta_time, max_accel, max_speed, friction, braking_deceleration) {
            Some((mut ra, rs)) => {
                if max_accel >= KINDA_SMALL_NUMBER {
                    ra = ra.clamp_max_size_rsqrt(max_accel);
                }
                (ra, rs, false)
            }
            None => (Vec3::ZERO, 0.0_f32, true),
        };

    if params.force_max_accel {
        if state.acceleration.size_squared() > SMALL_NUMBER {
            state.acceleration = state.acceleration.safe_normal_exact(SMALL_NUMBER) * max_accel;
        } else {
            let dir = if state.velocity.size_squared() >= SMALL_NUMBER {
                state.velocity.safe_normal_exact(SMALL_NUMBER)
            } else {
                state.rotation.forward()
            };
            state.acceleration = dir * max_accel;
        }
        state.analog_input_modifier = 1.0_f32;
    }

    // `0x24be5f8`..`0x24be610`: `MaxSpeed = Max(MaxSpeed * AnalogInputModifier, RequestedSpeed)`
    max_speed = (max_speed * state.analog_input_modifier).max(requested_speed);

    // `0x24be7be`..`0x24be925`: ARK `bReduceBackwardsMovement`.
    if params.reduce_backwards_movement {
        let forward = state.rotation.forward();
        let accel_2d = state.acceleration.safe_normal_2d_rsqrt(SMALL_NUMBER);
        if accel_2d.dot(forward) < params.backwards_movement_dot_threshold {
            let reduced = max_speed * params.backwards_max_speed_multiplier;
            let cap = params.max_walk_speed * params.backwards_max_speed_multiplier;
            max_speed = reduced.min(cap);
        }
    }

    let zero_accel = state.acceleration.is_zero();
    let velocity_over_max = is_exceeding_max_speed(state.velocity, max_speed);

    // `0x24be978`..`0x24bec19`: friction / braking branch.
    if (zero_accel && zero_requested_accel) || velocity_over_max {
        let old_velocity = state.velocity;
        apply_velocity_braking(&mut state.velocity, delta_time, friction, braking_deceleration);

        // Don't brake below max speed if accelerating in the same direction (`0x24be9bc`..`0x24beac8`).
        if velocity_over_max
            && state.velocity.size_squared() < max_speed * max_speed
            && old_velocity.dot(state.acceleration) > 0.0_f32
        {
            state.velocity = old_velocity.safe_normal_exact(SMALL_NUMBER) * max_speed;
        }
    } else if !zero_accel {
        // `0x24beacd`..`0x24bec19`: friction affects ability to change direction without slowing.
        let accel_dir = state.acceleration.safe_normal_exact(SMALL_NUMBER);
        let vel_size = state.velocity.size();
        let factor = (delta_time * friction).min(1.0_f32);
        state.velocity = state.velocity - (state.velocity - accel_dir * vel_size) * factor;
    }

    // `0x24bec3b`..`0x24bec8e`: fluid drag.
    if fluid {
        state.velocity = state.velocity * (1.0_f32 - (friction * delta_time).min(1.0_f32));
    }

    // `0x24bec8e`..`0x24bedea`: apply input + requested acceleration and clamp.
    let new_max_speed = if is_exceeding_max_speed(state.velocity, max_speed) {
        state.velocity.size()
    } else {
        max_speed
    };

    state.velocity += state.acceleration * delta_time;
    state.velocity += requested_accel * delta_time;
    state.velocity = state.velocity.clamp_max_size_exact(new_max_speed);
}

/// `UCharacterMovementComponent::NewFallVelocity` (`0x24bca00`..`0x24bce12`).
///
/// Handles both normal falling (gravity integration + terminal velocity clamp using `ue_inv_sqrt`)
/// and the `MOVE_Swimming` path (buoyancy + fluid friction via `calc_velocity`).
pub fn new_fall_velocity(
    state: &mut MovementState,
    params: &MovementParams,
    initial_velocity: Vec3,
    gravity: Vec3,
    delta_time: f32,
    water: WaterInfo,
    immersion_depth: f32,
) -> Vec3 {
    let mut result = initial_velocity;

    if state.movement_mode == MovementMode::Swimming {
        // `0x24bcd1a`..`0x24bcdb4`: swimming path inside `NewFallVelocity`.
        let buoy_immersion = immersion_depth * params.buoyancy;
        let fluid_friction =
            ((water.fluid_friction * 0.5_f32) * immersion_depth) * params.character_fluid_friction_multiplier;
        calc_velocity(
            state,
            params,
            delta_time,
            fluid_friction,
            true,
            params.braking_deceleration_swimming,
        );
        result.z += (delta_time * gravity.z) * (1.0_f32 - buoy_immersion);
        return result;
    }

    if !gravity.is_zero() {
        result += gravity * delta_time;

        let gravity_dir = gravity.safe_normal_rsqrt(SMALL_NUMBER);
        let terminal_limit = if params.custom_terminal_velocity > 0.0_f32 {
            params.custom_terminal_velocity.abs()
        } else {
            water.terminal_velocity.abs()
        };

        let dot = result.dot(gravity_dir);
        if dot > terminal_limit {
            result = result.vector_plane_project(gravity_dir) + gravity_dir * terminal_limit;
        }
    }

    result
}

/// `UCharacterMovementComponent::BoostAirControl` (`0x24c5700`..`0x24c5755`).
#[inline]
pub fn boost_air_control(velocity: Vec3, air_control: f32, params: &MovementParams) -> f32 {
    if params.air_control_boost_multiplier > 0.0_f32
        && velocity.size_squared_2d()
            < params.air_control_boost_velocity_threshold * params.air_control_boost_velocity_threshold
    {
        (params.air_control_boost_multiplier * air_control).min(1.0_f32)
    } else {
        air_control
    }
}

/// `UCharacterMovementComponent::GetAirControl` (`0x24c5620`..`0x24c56f2`).
#[inline]
pub fn get_air_control(
    state: &MovementState,
    params: &MovementParams,
    delta_time: f32,
    tick_air_control: f32,
    fall_acceleration: Vec3,
    world: &dyn CollisionQuery,
) -> f32 {
    if tick_air_control <= 0.0_f32 {
        return tick_air_control;
    }
    let boosted = boost_air_control(state.velocity, tick_air_control, params);
    if boosted <= 0.0_f32 {
        return boosted;
    }
    // `FindAirControlImpact` + `LimitAirControl`: if sweeping laterally hits an unwalkable wall
    // while falling into it, zero air control to prevent sticking to walls.
    let lateral_delta = Vec3::new(
        (state.velocity.x + fall_acceleration.x * delta_time) * delta_time,
        (state.velocity.y + fall_acceleration.y * delta_time) * delta_time,
        0.0,
    );
    if !lateral_delta.is_nearly_zero(KINDA_SMALL_NUMBER) {
        if let Some(hit) = world.sweep_capsule(state.location, state.location + lateral_delta, state.capsule) {
            if hit.is_valid_blocking_hit()
                && hit.impact_normal.z < params.walkable_floor_z
                && fall_acceleration.dot(hit.impact_normal) < 0.0_f32
            {
                return 0.0_f32;
            }
        }
    }
    boosted
}

/// `UCharacterMovementComponent::GetFallingLateralAcceleration` (`0x24c5430`..`0x24c5614`).
pub fn get_falling_lateral_acceleration(
    state: &MovementState,
    params: &MovementParams,
    delta_time: f32,
    world: &dyn CollisionQuery,
) -> Vec3 {
    let mut fall_accel = Vec3::new(state.acceleration.x, state.acceleration.y, 0.0);
    if fall_accel.size_squared_2d() > 0.0_f32 {
        let air_ctrl = get_air_control(state, params, delta_time, params.air_control, fall_accel, world);
        fall_accel = fall_accel.clamp_max_size_rsqrt(params.max_acceleration * air_ctrl);
    }
    fall_accel
}

/// Computes immersion depth in `[0.0, 1.0]` for a character capsule relative to a water surface plane
/// (`UCharacterMovementComponent::ImmersionDepth`, `0x24bce20`).
pub fn immersion_depth(state: &MovementState, world: &dyn CollisionQuery) -> f32 {
    let water = world.water_info(state.location);
    if !water.in_water && !water.surface_z.is_finite() {
        return 0.0_f32;
    }
    let hh = state.capsule.half_height;
    if hh <= KINDA_SMALL_NUMBER {
        return if water.in_water { 1.0_f32 } else { 0.0_f32 };
    }
    let top_z = state.location.z + hh;
    let bottom_z = state.location.z - hh;
    if water.surface_z <= bottom_z {
        0.0_f32
    } else if water.surface_z >= top_z {
        1.0_f32
    } else {
        ((water.surface_z - bottom_z) / (2.0_f32 * hh)).clamp(0.0_f32, 1.0_f32)
    }
}

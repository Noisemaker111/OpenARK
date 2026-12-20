//! Velocity integration, braking, acceleration, gravity, and buoyancy math.
//!
//! Every `f32` operation order matches `ShooterGameServer.pdb`:
//! - `GetSimulationTimeStep` (inlined in `PhysFalling` `0x024c5880..0x024c58c7`)
//! - `ApplyVelocityBraking` (`0x024bf880`)
//! - `CalcVelocity` (`0x024be1e0`)
//! - `ApplyRequestedMove` (`0x024bee90`)
//! - `NewFallVelocity` (`0x024bca00`)

use crate::config::MovementConfig;
use crate::math::{
    BRAKE_TO_STOP_VELOCITY_SQ, BRAKING_FRICTION_FACTOR, BRAKING_SUBSTEP_TIME, KINDA_SMALL_NUMBER,
    MIN_TICK_TIME, SMALL_NUMBER, Vec3, stock_inv_sqrt,
};
use crate::types::MovementMode;

/// Exact UE 4.5 `UCharacterMovementComponent::GetSimulationTimeStep`
/// (inlined in `PhysFalling` `0x024c5880..0x024c58c7` and `PhysSwimming` `0x024c33b0..0x024c33fd`).
///
/// NOTE: `iterations` is incremented by the caller BEFORE calling this (1-based inside the loop).
#[inline]
pub fn get_simulation_time_step(
    remaining_time: f32,
    iterations: i32,
    max_simulation_time_step: f32,
    max_simulation_iterations: i32,
) -> f32 {
    let mut step = remaining_time;
    if step > max_simulation_time_step && iterations < max_simulation_iterations {
        // Halve evenly while staying under max_simulation_time_step.
        let half = step * 0.5;
        step = if max_simulation_time_step <= half {
            max_simulation_time_step
        } else {
            half
        };
    }
    if step > MIN_TICK_TIME { step } else { MIN_TICK_TIME }
}

/// Exact UE 4.5 `UCharacterMovementComponent::ApplyVelocityBraking` (`0x024bf880`).
pub fn apply_velocity_braking(
    velocity: &mut Vec3,
    delta_time: f32,
    friction: f32,
    braking_deceleration: f32,
) {
    if velocity.is_zero() || delta_time < MIN_TICK_TIME {
        return;
    }

    let mut friction = if friction > 0.0 { friction } else { 0.0 };
    let braking_decel = if braking_deceleration > 0.0 { braking_deceleration } else { 0.0 };

    let zero_friction = friction == 0.0;
    let zero_braking = braking_decel == 0.0;
    if zero_friction && zero_braking {
        return;
    }

    let old_vel = *velocity;
    let rev_accel = if zero_braking {
        Vec3::ZERO
    } else {
        velocity.safe_normal(SMALL_NUMBER) * (-braking_decel)
    };

    // Substep braking to remain framerate-independent (1/33 s cap, -2.0 * Friction).
    let mut remaining_time = delta_time;
    let max_time_step = BRAKING_SUBSTEP_TIME;
    // Matches `0x024bfa61`: `mulss xmm10, -2.0f`.
    friction *= -BRAKING_FRICTION_FACTOR;

    while remaining_time >= MIN_TICK_TIME {
        let dt = if remaining_time > max_time_step && !zero_friction {
            (remaining_time * 0.5).min(max_time_step)
        } else {
            remaining_time
        };
        remaining_time -= dt;

        // Exact instruction order (`0x024bfac7..0x024bfb17`):
        // Velocity = Velocity + (RevAccel + (-2.0 * Friction) * Velocity) * dt
        let vx = (rev_accel.x + friction * velocity.x) * dt + velocity.x;
        let vy = (rev_accel.y + friction * velocity.y) * dt + velocity.y;
        let vz = (rev_accel.z + friction * velocity.z) * dt + velocity.z;
        *velocity = Vec3::new(vx, vy, vz);

        // Stop if velocity reversed or hit zero (`(OldVel | Velocity) <= 0.0`).
        if old_vel.dot(*velocity) <= 0.0 {
            *velocity = Vec3::ZERO;
            return;
        }
    }

    let vel_sq = velocity.size_squared();
    if vel_sq <= KINDA_SMALL_NUMBER || (!zero_braking && vel_sq <= BRAKE_TO_STOP_VELOCITY_SQ) {
        *velocity = Vec3::ZERO;
    }
}

/// Inputs for `calc_velocity` matching `UCharacterMovementComponent::CalcVelocity` (`0x024be1e0`).
#[derive(Clone, Copy, Debug)]
pub struct CalcVelocityInput {
    pub delta_time: f32,
    pub friction: f32,
    pub fluid: bool,
    pub braking_deceleration: f32,
    pub max_speed: f32,
    pub max_accel: f32,
    pub forward_dir: Vec3,
    pub is_walking_or_falling: bool,
    pub has_requested_velocity: bool,
    pub requested_velocity: Vec3,
    pub requested_move_with_max_speed: bool,
}

/// Additional ARK context for `ApplyRequestedMove` (`0x1424bee90`).
#[derive(Clone, Copy, Debug)]
pub struct RequestedMoveContext {
    pub movement_mode: MovementMode,
    pub forward_dir: Vec3,
    pub world_time_secs: f64,
    pub last_landed_time: f64,
}

impl Default for RequestedMoveContext {
    fn default() -> Self {
        Self {
            movement_mode: MovementMode::Walking,
            forward_dir: Vec3::FORWARD,
            world_time_secs: 0.0,
            last_landed_time: -1000.0,
        }
    }
}

/// Mirrors `UCharacterMovementComponent::ApplyRequestedMove` (`0x1424bee90`), including ARK's
/// `LandedPreventRequestedMoveInterval`, `bAccelerationFollowsRotation`, and swimming Z scaling.
///
/// Returns `Some((requested_accel, requested_speed))` if path-following requested velocity applied.
#[allow(clippy::too_many_arguments)]
pub fn apply_requested_move_ark(
    velocity: &mut Vec3,
    delta_time: f32,
    max_accel: f32,
    max_speed: f32,
    friction: f32,
    requested_velocity: Vec3,
    config: &MovementConfig,
    requested_move_with_max_speed: bool,
    ctx: RequestedMoveContext,
    last_landed_time_out: Option<&mut f64>,
) -> Option<(Vec3, f32)> {
    if ctx.movement_mode == MovementMode::Falling {
        return None;
    }

    // ARK `LandedPreventRequestedMoveInterval` guard (`0x1424bef00..0x1424bef85`).
    if config.landed_prevent_requested_move_interval >= 0.0
        && (ctx.world_time_secs - ctx.last_landed_time)
            < config.landed_prevent_requested_move_interval as f64
    {
        if velocity.size_2d() < config.landed_prevent_requested_move_min_vel {
            if let Some(llt) = last_landed_time_out {
                *llt = -1000.0;
            }
        } else {
            return None;
        }
    }

    let req_sq = requested_velocity.size_squared();
    if req_sq < KINDA_SMALL_NUMBER {
        return None;
    }
    let req_mag = req_sq.sqrt();
    let req_dir = requested_velocity * (1.0 / req_mag);
    let requested_speed = if requested_move_with_max_speed {
        max_speed
    } else {
        req_mag.min(max_speed)
    };
    let target_vel = req_dir * requested_speed;

    let speed_over_target = velocity.size_squared() >= (requested_speed * 1.01) * (requested_speed * 1.01);
    if !config.requested_move_use_acceleration || (!config.acceleration_follows_rotation && speed_over_target) {
        *velocity = target_vel;
        return Some((Vec3::ZERO, requested_speed));
    }

    let mut accel = if config.acceleration_follows_rotation {
        // ARK dino turning (`0x1424bf120..0x1424bf420`): skip lateral velocity redirect and
        // accelerate along forward facing when aligned within `AccelerationFollowsRotationMinDot`.
        let fwd = ctx.forward_dir.safe_normal(SMALL_NUMBER);
        let req_fwd_dot = fwd.dot(req_dir);
        if config.acceleration_follows_rotation_min_dot == 0.0
            || req_fwd_dot > config.acceleration_follows_rotation_min_dot
        {
            let mut dir = fwd;
            let raw_accel_dir = (target_vel - *velocity).safe_normal(SMALL_NUMBER);
            if raw_accel_dir.dot(fwd) < -0.7 {
                dir = -fwd;
            }
            dir * max_accel
        } else {
            Vec3::ZERO
        }
    } else {
        // Stock UE 4.5: apply turning friction toward requested direction, then bounded acceleration.
        let vel_size = velocity.size();
        let blend = (delta_time * friction).min(1.0);
        *velocity -= (*velocity - req_dir * vel_size) * blend;
        ((target_vel - *velocity) * (1.0 / delta_time)).clamped_to_max_size(max_accel)
    };

    // ARK swimming Z acceleration boost (`0x1424bf480..0x1424bf510`).
    if ctx.movement_mode == MovementMode::Swimming {
        let z_mult = if config.is_tamed {
            config.tamed_swimming_accel_z_multiplier
        } else {
            config.swimming_accel_z_multiplier
        };
        accel.z *= z_mult;
    }

    Some((accel, requested_speed))
}

/// Mirrors `UCharacterMovementComponent::ApplyRequestedMove` (`0x1424bee90`).
///
/// Returns `Some((requested_accel, requested_speed))` if path-following requested velocity applied.
#[allow(clippy::too_many_arguments)]
pub fn apply_requested_move(
    velocity: &mut Vec3,
    delta_time: f32,
    max_accel: f32,
    max_speed: f32,
    friction: f32,
    requested_velocity: Vec3,
    use_acceleration: bool,
    requested_move_with_max_speed: bool,
) -> Option<(Vec3, f32)> {
    let cfg = MovementConfig {
        requested_move_use_acceleration: use_acceleration,
        ..MovementConfig::default()
    };
    apply_requested_move_ark(
        velocity,
        delta_time,
        max_accel,
        max_speed,
        friction,
        requested_velocity,
        &cfg,
        requested_move_with_max_speed,
        RequestedMoveContext::default(),
        None,
    )
}

/// Exact UE 4.5 + ARK `UCharacterMovementComponent::CalcVelocity` (`0x1424be1e0`).
pub fn calc_velocity(
    velocity: &mut Vec3,
    acceleration: &mut Vec3,
    analog_input_modifier: &mut f32,
    config: &MovementConfig,
    input: CalcVelocityInput,
) {
    let ctx = RequestedMoveContext {
        movement_mode: if input.fluid {
            MovementMode::Swimming
        } else {
            MovementMode::Walking
        },
        forward_dir: input.forward_dir,
        ..RequestedMoveContext::default()
    };
    calc_velocity_with_context(velocity, acceleration, analog_input_modifier, config, input, ctx, None);
}

/// Full `CalcVelocity` with ARK `RequestedMoveContext` (`0x1424be1e0`).
pub fn calc_velocity_with_context(
    velocity: &mut Vec3,
    acceleration: &mut Vec3,
    analog_input_modifier: &mut f32,
    config: &MovementConfig,
    input: CalcVelocityInput,
    req_ctx: RequestedMoveContext,
    last_landed_time_out: Option<&mut f64>,
) {
    if input.delta_time < MIN_TICK_TIME {
        return;
    }

    let friction = input.friction.max(0.0);
    let max_accel = input.max_accel;
    let max_speed = input.max_speed;

    // 1. Path-following requested move (AI / wild dinos).
    let mut requested_accel = Vec3::ZERO;
    let mut requested_speed = 0.0_f32;
    let mut zero_requested_accel = true;

    if input.has_requested_velocity
        && let Some((req_acc, req_spd)) = apply_requested_move_ark(
            velocity,
            input.delta_time,
            max_accel,
            max_speed,
            friction,
            input.requested_velocity,
            config,
            input.requested_move_with_max_speed,
            req_ctx,
            last_landed_time_out,
        )
    {
        requested_accel = req_acc;
        requested_speed = req_spd;
        zero_requested_accel = false;
    }

    // 2. ForceMaxAccel (`0x1424be3fb..0x1424be5f8`).
    if config.force_max_accel {
        if acceleration.size_squared() > SMALL_NUMBER {
            *acceleration = acceleration.safe_normal(SMALL_NUMBER) * max_accel;
        } else {
            let dir = if velocity.size_squared() < SMALL_NUMBER {
                input.forward_dir
            } else {
                velocity.safe_normal(SMALL_NUMBER)
            };
            *acceleration = dir * max_accel;
        }
        *analog_input_modifier = 1.0;
    }

    // 3. MaxInputSpeed = max(MaxSpeed * AnalogInputModifier, RequestedSpeed) (`0x1424be5f8..0x1424be610`).
    let mut max_input_speed = (max_speed * *analog_input_modifier).max(requested_speed);

    // 4. ARK-specific backwards movement speed reduction (`0x1424be7be..0x1424be925`).
    if config.reduce_backwards_movement && !config.force_allow_backwards_movement {
        let accel_dir_2d = acceleration.safe_normal_2d(SMALL_NUMBER);
        let dot = accel_dir_2d.dot(input.forward_dir);
        if dot < config.backwards_movement_dot_threshold {
            let reduced = max_input_speed * config.backwards_max_speed_multiplier;
            let walk_cap = config.max_walk_speed * config.backwards_max_speed_multiplier;
            max_input_speed = reduced.min(walk_cap);
        }
    }

    let zero_acceleration = acceleration.is_zero();
    // Decompiled `0x1424be960`: compares against `MaxInputSpeed`, not `MaxSpeed`.
    let velocity_over_max = is_exceeding_max_speed(*velocity, max_input_speed);

    // 5. Braking when zero acceleration (and zero requested move) OR exceeding MaxInputSpeed.
    if (zero_acceleration && zero_requested_accel) || velocity_over_max {
        let old_velocity = *velocity;
        apply_velocity_braking(velocity, input.delta_time, friction, input.braking_deceleration);

        // Don't allow braking to drop speed below MaxInputSpeed when accelerating in the same direction.
        if velocity_over_max
            && velocity.size_squared() < max_input_speed * max_input_speed
            && old_velocity.dot(*acceleration) > 0.0
        {
            *velocity = old_velocity.safe_normal(SMALL_NUMBER) * max_input_speed;
        }
    } else if !zero_acceleration {
        // Friction redirects current velocity toward desired acceleration direction (`0x1424beacd..0x1424bec19`).
        let accel_dir = acceleration.safe_normal(SMALL_NUMBER);
        let vel_size = velocity.size();
        let factor = (input.delta_time * friction).min(1.0);
        *velocity -= (*velocity - accel_dir * vel_size) * factor;
    }

    // 6. Fluid drag (`0x1424bec3b..0x1424bec8e`).
    if input.fluid {
        let scale = 1.0 - (input.delta_time * friction).min(1.0);
        *velocity = *velocity * scale;
    }

    // 7. Apply acceleration and clamp (`0x1424bec8e..0x1424bedea`).
    let new_max_speed = if is_exceeding_max_speed(*velocity, max_input_speed) {
        velocity.size()
    } else {
        max_input_speed
    };

    *velocity += *acceleration * input.delta_time;
    *velocity += requested_accel * input.delta_time;
    *velocity = velocity.clamped_to_max_size(new_max_speed);
}

/// Exact UE4 `UMovementComponent::IsExceedingMaxSpeed`.
#[inline]
pub fn is_exceeding_max_speed(velocity: Vec3, max_speed: f32) -> bool {
    let max_speed = max_speed.max(0.0);
    let max_sq = max_speed * max_speed;
    // UE4 adds a 1% tolerance (`1.01`) to avoid float precision thrashing.
    velocity.size_squared() > max_sq * 1.01
}

/// `UCharacterMovementComponent::NewFallVelocity` (`0x1424bca00`).
pub fn new_fall_velocity(
    initial_velocity: Vec3,
    gravity: Vec3,
    delta_time: f32,
    mode: MovementMode,
    config: &MovementConfig,
    immersion_depth: f32,
    water_fluid_friction: f32,
) -> Vec3 {
    let mut result = initial_velocity;

    if mode == MovementMode::Swimming {
        // Swimming buoyancy path (`0x024bcd1a..0x024bcdb4`).
        let buoyancy_effect = immersion_depth * config.buoyancy;
        let _swim_friction =
            water_fluid_friction * 0.5 * immersion_depth * config.character_fluid_friction_scale;
        result.z += delta_time * gravity.z * (1.0 - buoyancy_effect);
        return result;
    }

    if !gravity.is_zero() {
        // Apply gravity (`0x024bcac3..0x024bcb35`).
        result.x += gravity.x * delta_time;
        result.y += gravity.y * delta_time;
        result.z += gravity.z * delta_time;

        let gravity_dir = gravity.safe_normal(SMALL_NUMBER);

        // Terminal velocity: character override (>0) or physics volume (`0x024bcc03..0x024bcc4c`).
        let terminal_limit = if config.character_terminal_velocity > 0.0 {
            config.character_terminal_velocity.abs()
        } else {
            config.terminal_velocity.abs()
        };

        let speed_along_gravity = result.dot(gravity_dir);
        if speed_along_gravity > terminal_limit {
            // Project out gravity component and clamp to terminal_limit (`0x024bcc77..0x024bccf4`).
            let excess = result.dot(gravity_dir);
            result.x = result.x - gravity_dir.x * excess + gravity_dir.x * terminal_limit;
            result.y = result.y - gravity_dir.y * excess + gravity_dir.y * terminal_limit;
            result.z = result.z - gravity_dir.z * excess + gravity_dir.z * terminal_limit;
        }
    }

    result
}

/// Exact UE 4.5 `UCharacterMovementComponent::BoostAirControl` (`0x024c5700`).
#[inline]
pub fn boost_air_control(
    air_control: f32,
    velocity: Vec3,
    config: &MovementConfig,
) -> f32 {
    if config.air_control_boost_multiplier > 0.0
        && velocity.size_squared_2d()
            < config.air_control_boost_velocity_threshold
                * config.air_control_boost_velocity_threshold
    {
        (air_control * config.air_control_boost_multiplier).min(1.0)
    } else {
        air_control
    }
}

/// Clamp used by UCharacterMovementComponent::GetFallingLateralAcceleration (0x1424c5430).
/// The movement component supplies air control after its predictive collision query.
pub fn falling_lateral_acceleration(
    acceleration: Vec3,
    velocity: Vec3,
    delta_time: f32,
    config: &MovementConfig,
    air_control_override: Option<f32>,
) -> Vec3 {
    let mut fall_accel = Vec3::new(acceleration.x, acceleration.y, 0.0);
    if fall_accel.size_squared_2d() > 0.0 {
        let air_control = air_control_override.unwrap_or_else(|| {
            if config.air_control > 0.0 {
                boost_air_control(config.air_control, velocity, config)
            } else {
                0.0
            }
        });
        let _ = delta_time;
        let max_air_accel = config.effective_max_acceleration() * air_control;
        if max_air_accel >= KINDA_SMALL_NUMBER {
            let squared_length = fall_accel.size_squared();
            if squared_length > max_air_accel * max_air_accel {
                fall_accel = fall_accel * (stock_inv_sqrt(squared_length) * max_air_accel);
            }
        } else {
            fall_accel = Vec3::ZERO;
        }
    }
    fall_accel
}

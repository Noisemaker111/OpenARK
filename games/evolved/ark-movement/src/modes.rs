//! UE 4.5 / ARK movement mode implementations:
//! - `perform_movement` (`0x24b9560`) and `start_new_physics` (`0x24bbb10`)
//! - `phys_walking` (`0x24cac60`), `move_along_floor` (`0x24c7ed0`), ledge check (`0x24c7080`),
//!   and `BadFloorPenetrationCount` tracking (`Win 0x24cc506` / `0x24cc6ac`)
//! - `phys_falling` (`0x24c5760`) and `process_landed` (`0x24cd090`)
//! - `phys_swimming` (`0x24c28a0`) and water entry/exit transitions
//! - `phys_flying` (`0x24c0d90`)
//! - `phys_nav_walking` (wild dino nav-walking ground-following mode)
//! - `phys_custom` (`UShooterCharacterMovement::PhysCustom`, climbing target interpolation)

use crate::collision::{CollisionQuery, FindFloorResult, HitResult, StepDownResult};
use crate::floor::{
    adjust_floor_height, compute_ground_movement_delta, find_floor, is_valid_landing_spot,
    is_walkable, maintain_horizontal_ground_velocity,
};
use crate::math::{KINDA_SMALL_NUMBER, MIN_TICK_TIME, SMALL_NUMBER, Vec3};
use crate::slide::{
    can_step_up, resolve_penetration, safe_move_updated_component, slide_along_surface, step_up,
    two_wall_adjust,
};
use crate::state::{
    MovementEvent, MovementInput, MovementMode, MovementParams, MovementState, compressed_flags,
    custom_mode,
};
use crate::velocity::{
    calc_velocity, compute_analog_input_modifier, constrain_input_acceleration,
    get_falling_lateral_acceleration, get_gravity_z, get_jump_z_velocity, get_max_speed,
    get_simulation_time_step, immersion_depth, new_fall_velocity, scale_input_acceleration,
};

/// Applies a single player/AI tick (`PerformMovement`, `0x24b9560`), consuming `input`.
pub fn perform_movement(
    state: &mut MovementState,
    params: &MovementParams,
    input: &MovementInput,
    delta_seconds: f32,
    world: &dyn CollisionQuery,
) {
    if delta_seconds < MIN_TICK_TIME || state.movement_mode == MovementMode::None {
        return;
    }

    state.world_time += f64::from(delta_seconds);

    if let Some(rot) = input.rotation {
        state.rotation = rot;
    }

    state.update_from_compressed_flags(input.compressed_flags);
    apply_stance_changes(state, params, world);

    // Jump press while grounded or swimming.
    if (input.compressed_flags & compressed_flags::JUMP_PRESSED) != 0 {
        do_jump(state, params, world);
    }

    // Input acceleration processing (`ConstrainInputAcceleration` -> `ScaleInputAcceleration`).
    let constrained = constrain_input_acceleration(state, input.acceleration);
    state.acceleration = scale_input_acceleration(params, constrained);
    state.analog_input_modifier = compute_analog_input_modifier(state.acceleration, params.max_acceleration);

    // Optional AI path-following requested velocity.
    if let Some(req) = input.requested_velocity {
        state.has_requested_velocity = true;
        state.requested_velocity = req;
        state.requested_move_with_max_speed = input.requested_move_with_max_speed;
    } else {
        state.has_requested_velocity = false;
        state.requested_velocity = Vec3::ZERO;
        state.requested_move_with_max_speed = false;
    }

    // Apply accumulated forces & impulses (`ApplyAccumulatedForces`, `0x24dc5d0`).
    if !state.pending_impulse.is_zero() || !state.pending_force.is_zero() {
        let force_accel = if params.mass > 0.0_f32 {
            state.pending_force / params.mass
        } else {
            Vec3::ZERO
        };
        state.velocity += state.pending_impulse + force_accel * delta_seconds;
        state.pending_impulse = Vec3::ZERO;
        state.pending_force = Vec3::ZERO;
    }

    // Pending launch (`HandlePendingLaunch`, `0x24b3840`).
    if state.has_pending_launch {
        state.velocity = state.pending_launch;
        state.pending_launch = Vec3::ZERO;
        state.has_pending_launch = false;
        state.set_movement_mode(MovementMode::Falling, 0);
    }

    // Check water volume transition prior to physics dispatch.
    check_water_volume_transition(state, params, world);

    start_new_physics(state, params, delta_seconds, 0, world);

    // Clear one-shot requested velocity after tick.
    state.has_requested_velocity = false;
    state.requested_velocity = Vec3::ZERO;
}

/// `UCharacterMovementComponent::DoJump` (`0x24b35c0`).
pub fn do_jump(state: &mut MovementState, params: &MovementParams, world: &dyn CollisionQuery) -> bool {
    if state.is_moving_on_ground() {
        state.velocity.z = get_jump_z_velocity(params);
        state.set_movement_mode(MovementMode::Falling, 0);
        state.notify_apex = true;
        return true;
    }
    if state.is_swimming() {
        let depth = immersion_depth(state, world);
        if depth <= 0.5_f32 && !params.prevent_exiting_water {
            state.velocity.z = params.out_of_water_z;
            state.set_movement_mode(MovementMode::Falling, 0);
            state.events.push(MovementEvent::ExitedWater {
                surface_z: world.water_info(state.location).surface_z,
            });
            return true;
        }
    }
    false
}

/// Handles crouch / prone capsule half-height adjustments cleanly.
fn apply_stance_changes(
    state: &mut MovementState,
    params: &MovementParams,
    world: &dyn CollisionQuery,
) {
    let target_prone = state.wants_to_prone && state.is_moving_on_ground();
    let target_crouch = !target_prone && state.wants_to_crouch && state.is_moving_on_ground();

    let desired_hh = if target_prone {
        params.prone_half_height
    } else if target_crouch {
        params.crouched_half_height
    } else {
        params.standing_capsule.half_height
    };

    if (desired_hh - state.capsule.half_height).abs() <= KINDA_SMALL_NUMBER {
        state.is_prone = target_prone;
        state.is_crouching = target_crouch;
        return;
    }

    let delta_hh = desired_hh - state.capsule.half_height;
    let new_capsule = crate::collision::Capsule::new(state.capsule.radius, desired_hh);
    let candidate_loc = Vec3::new(state.location.x, state.location.y, state.location.z + delta_hh);

    // Growing requires clearance check; shrinking is always allowed.
    if delta_hh > 0.0_f32 && world.overlap_capsule(candidate_loc, new_capsule) {
        return;
    }
    state.capsule = new_capsule;
    state.location = candidate_loc;
    state.is_prone = target_prone;
    state.is_crouching = target_crouch;
    state.force_next_floor_check = true;
}

/// Checks if the character crossed into a water volume (`PhysicsVolumeChanged`, `0x24cea00`).
fn check_water_volume_transition(
    state: &mut MovementState,
    params: &MovementParams,
    world: &dyn CollisionQuery,
) {
    let water = world.water_info(state.location);
    if water.in_water && !state.is_swimming() && !params.prevent_entering_water {
        let depth = immersion_depth(state, world);
        if depth > 0.5_f32 {
            state.set_movement_mode(params.default_water_mode, 0);
            state.events.push(MovementEvent::EnteredWater {
                surface_z: water.surface_z,
            });
        }
    }
}

/// `UCharacterMovementComponent::StartNewPhysics` (`0x24bbb10`..`0x24bbd6e`).
pub fn start_new_physics(
    state: &mut MovementState,
    params: &MovementParams,
    delta_time: f32,
    iterations: i32,
    world: &dyn CollisionQuery,
) {
    if delta_time < MIN_TICK_TIME || iterations >= params.max_simulation_iterations {
        return;
    }

    match state.movement_mode {
        MovementMode::None => {
            state.pending_impulse = Vec3::ZERO;
        }
        MovementMode::Walking => phys_walking(state, params, delta_time, iterations, world),
        MovementMode::Falling => phys_falling(state, params, delta_time, iterations, world),
        MovementMode::Swimming => phys_swimming(state, params, delta_time, iterations, world),
        MovementMode::Flying => phys_flying(state, params, delta_time, iterations, -1.0_f32, -1.0_f32, world),
        MovementMode::Custom => phys_custom(state, params, delta_time, iterations, world),
    }
}

/// `UCharacterMovementComponent::MoveAlongFloor` (`0x24c7ed0`..`0x24c8425`).
pub fn move_along_floor(
    state: &mut MovementState,
    params: &MovementParams,
    in_velocity: Vec3,
    delta_seconds: f32,
    out_step_down: Option<&mut StepDownResult>,
    world: &dyn CollisionQuery,
) {
    if !state.current_floor.is_walkable_floor() {
        return;
    }

    let delta = Vec3::new(in_velocity.x * delta_seconds, in_velocity.y * delta_seconds, 0.0);
    let mut hit = HitResult::default();
    let ramp_vector = compute_ground_movement_delta(
        params,
        delta,
        &state.current_floor.hit_result,
        state.current_floor.line_trace,
    );
    safe_move_updated_component(state, ramp_vector, true, &mut hit, world);

    if hit.start_penetrating {
        state.just_teleported = true;
    }

    if !hit.is_valid_blocking_hit() {
        return;
    }

    let mut percent_time_applied = hit.time;
    let mut time_tick = delta_seconds;

    // If we hit a walkable ramp while moving along the floor, re-project remaining delta onto it
    // (`0x24c80b8`..`0x24c81bd`).
    if hit.time > 0.0_f32 && hit.normal.z > KINDA_SMALL_NUMBER && is_walkable(params, &hit) {
        let initial_percent_remaining = 1.0_f32 - percent_time_applied;
        let rem_delta = delta * initial_percent_remaining;
        let ramp2 = compute_ground_movement_delta(params, rem_delta, &hit, false);
        time_tick *= initial_percent_remaining;
        safe_move_updated_component(state, ramp2, true, &mut hit, world);
        let second_hit_percent = hit.time * initial_percent_remaining;
        percent_time_applied = (percent_time_applied + second_hit_percent).clamp(0.0_f32, 1.0_f32);
    }

    if !hit.is_valid_blocking_hit() {
        return;
    }

    // Attempt StepUp before falling back to SlideAlongSurface (`0x24c81d1`..`0x24c83e6`).
    let remaining_frac = 1.0_f32 - percent_time_applied;
    if can_step_up(&hit) {
        let step_delta = delta * remaining_frac;
        let stepped = step_up(
            state,
            params,
            Vec3::DOWN,
            step_delta,
            &hit,
            out_step_down,
            world,
        );
        if stepped {
            if !params.maintain_horizontal_ground_velocity {
                state.just_teleported = true;
            }
            return;
        }
    }

    let slide_normal = hit.normal;
    let _ = time_tick;
    slide_along_surface(state, params, delta, remaining_frac, slide_normal, &mut hit, world);
}

/// `UCharacterMovementComponent::CheckLedgeDirection` (`0x24c7080`):
/// probes downward ahead of the character by `LedgeCheckThreshold` to decide if a move steps off a ledge.
fn check_ledge_direction(
    state: &MovementState,
    params: &MovementParams,
    old_location: Vec3,
    side_step: Vec3,
    world: &dyn CollisionQuery,
) -> bool {
    let test_loc = old_location + side_step;
    let check_dist = params.max_step_height + params.ledge_check_threshold;
    let end = Vec3::new(test_loc.x, test_loc.y, test_loc.z - check_dist);
    match world.sweep_capsule(test_loc, end, state.capsule) {
        Some(hit) => hit.is_valid_blocking_hit() && is_walkable(params, &hit),
        None => false,
    }
}

/// `UCharacterMovementComponent::CanWalkOffLedges` (`0x24c7750`).
#[inline]
fn can_walk_off_ledges(state: &MovementState, params: &MovementParams) -> bool {
    if !params.can_walk_off_ledges {
        return false;
    }
    if state.is_crouching && !params.can_walk_off_ledges_when_crouching {
        return false;
    }
    true
}

/// `UCharacterMovementComponent::PhysWalking` (`0x24cac60`..`0x24ccc60`).
pub fn phys_walking(
    state: &mut MovementState,
    params: &MovementParams,
    delta_time: f32,
    mut iterations: i32,
    world: &dyn CollisionQuery,
) {
    if delta_time < MIN_TICK_TIME {
        return;
    }

    state.just_teleported = false;
    let mut checked_fall = false;
    let mut tried_ledge_move = false;
    let mut remaining_time = delta_time;

    while remaining_time >= MIN_TICK_TIME && iterations < params.max_simulation_iterations {
        iterations += 1;
        state.just_teleported = false;

        let time_tick = get_simulation_time_step(remaining_time, iterations, params);
        remaining_time -= time_tick;

        let old_location = state.location;
        let old_floor = state.current_floor;

        maintain_horizontal_ground_velocity(state, params);
        let old_velocity = state.velocity;
        state.acceleration.z = 0.0_f32;

        calc_velocity(
            state,
            params,
            time_tick,
            params.ground_friction,
            false,
            params.braking_deceleration_walking,
        );

        // Ensure current floor is valid before moving if forced (`bForceNextFloorCheck`).
        if state.force_next_floor_check || !state.current_floor.is_walkable_floor() {
            state.current_floor = find_floor(state, params, state.location, false, None, world);
            state.force_next_floor_check = false;
        }

        let move_velocity = state.velocity;
        let delta = move_velocity * time_tick;
        let zero_delta = delta.is_nearly_zero(SMALL_NUMBER);
        let mut step_down_result = StepDownResult::default();

        if zero_delta {
            remaining_time = 0.0_f32;
        } else {
            move_along_floor(
                state,
                params,
                move_velocity,
                time_tick,
                Some(&mut step_down_result),
                world,
            );

            // Water transition check while walking.
            let water = world.water_info(state.location);
            if water.in_water && !params.prevent_entering_water && immersion_depth(state, world) > 0.5_f32 {
                state.set_movement_mode(MovementMode::Swimming, 0);
                state.events.push(MovementEvent::EnteredWater {
                    surface_z: water.surface_z,
                });
                start_new_physics(state, params, remaining_time, iterations, world);
                return;
            }
        }

        // Update floor (`0x24cc4b0`..`0x24cc730`).
        if step_down_result.computed_floor {
            state.current_floor = step_down_result.floor_result;
        } else {
            state.current_floor = find_floor(state, params, state.location, zero_delta, None, world);
        }

        // Ledge check when `CanWalkOffLedges` is false (`0x24cc420`).
        let check_ledges = !can_walk_off_ledges(state, params);
        if check_ledges && !state.current_floor.is_walkable_floor() {
            let new_delta = if tried_ledge_move {
                Vec3::ZERO
            } else {
                // Probe perpendicular directions along the ledge.
                let side_a = Vec3::new(-delta.y, delta.x, 0.0);
                let side_b = Vec3::new(delta.y, -delta.x, 0.0);
                if check_ledge_direction(state, params, old_location, side_a, world) {
                    side_a
                } else if check_ledge_direction(state, params, old_location, side_b, world) {
                    side_b
                } else {
                    Vec3::ZERO
                }
            };

            state.location = old_location;
            state.current_floor = old_floor;
            if !new_delta.is_zero() {
                tried_ledge_move = true;
                state.velocity = new_delta / time_tick;
                remaining_time += time_tick;
                continue;
            } else {
                state.velocity = Vec3::ZERO;
                break;
            }
        }

        // Floor validity & `BadFloorPenetrationCount` tracking (`Win 0x24cc506` / `0x24cc6ac`).
        if state.current_floor.is_walkable_floor() {
            state.bad_floor_penetration_count = 0;
            adjust_floor_height(state, params, world);
            state.movement_base_id = state.current_floor.hit_result.actor_id;
            state.based_on_dynamic_base = state.current_floor.hit_result.is_dynamic_base;
        } else if state.current_floor.hit_result.start_penetrating {
            // Character is penetrating its floor: attempt penetration resolution and increment counter.
            let floor_hit = state.current_floor.hit_result;
            let adj = world.penetration_adjustment(&floor_hit);
            resolve_penetration(state, adj, &floor_hit, world);
            state.bad_floor_penetration_count += 1;
            if state.destroyed_by_bad_floor {
                return;
            }
            if !state.is_moving_on_ground() {
                return;
            }
        }

        // Re-check if we still lack a walkable floor -> transition to falling (`CheckFall` / `StartFalling`).
        if !state.current_floor.is_walkable_floor() {
            if !checked_fall && !zero_delta {
                // Retry once without moving if initial move stepped over a sharp edge.
                checked_fall = true;
            }
            state.velocity = Vec3::new(state.velocity.x, state.velocity.y, 0.0);
            state.set_movement_mode(MovementMode::Falling, 0);
            state.force_next_floor_check = true;
            start_new_physics(state, params, remaining_time, iterations, world);
            return;
        }

        // Recompute actual velocity from movement delta when not teleported (`0x24cc900`).
        if !state.just_teleported && !zero_delta {
            let actual_vel = (state.location - old_location) / time_tick;
            if params.maintain_horizontal_ground_velocity {
                state.velocity = Vec3::new(actual_vel.x, actual_vel.y, 0.0);
            } else {
                state.velocity = actual_vel;
            }
        }

        // If we made no progress at all, stop iterating this frame.
        if (state.location - old_location).size_squared() < KINDA_SMALL_NUMBER && old_velocity.is_zero() {
            break;
        }
    }

    maintain_horizontal_ground_velocity(state, params);
}

/// `UCharacterMovementComponent::ProcessLanded` (`0x24cd090`).
fn process_landed(
    state: &mut MovementState,
    params: &MovementParams,
    hit: &HitResult,
    remaining_time: f32,
    iterations: i32,
    world: &dyn CollisionQuery,
) {
    state.last_landed_time = state.world_time;
    state.notify_apex = false;
    state.events.push(MovementEvent::Landed {
        impact_z: hit.impact_point.z,
    });

    let water = world.water_info(state.location);
    if water.in_water && !params.prevent_entering_water && immersion_depth(state, world) > 0.5_f32 {
        state.set_movement_mode(MovementMode::Swimming, 0);
    } else {
        state.set_movement_mode(params.default_land_mode, 0);
    }
    state.force_next_floor_check = true;
    start_new_physics(state, params, remaining_time, iterations, world);
}

/// `UCharacterMovementComponent::PhysFalling` (`0x24c5760`..`0x24c6989`).
pub fn phys_falling(
    state: &mut MovementState,
    params: &MovementParams,
    delta_time: f32,
    mut iterations: i32,
    world: &dyn CollisionQuery,
) {
    if delta_time < MIN_TICK_TIME {
        return;
    }

    let mut fall_acceleration = get_falling_lateral_acceleration(state, params, delta_time, world);
    fall_acceleration.z = 0.0_f32;
    let has_air_control = fall_acceleration.size_squared_2d() > 0.0_f32;
    let mut remaining_time = delta_time;

    while remaining_time >= MIN_TICK_TIME && iterations < params.max_simulation_iterations {
        iterations += 1;
        let time_tick = get_simulation_time_step(remaining_time, iterations, params);
        remaining_time -= time_tick;

        let old_location = state.location;
        state.just_teleported = false;
        let old_velocity = state.velocity;

        // Lateral velocity update via `CalcVelocity` with Z isolated (`0x24c598a`..`0x24c5a18`).
        let saved_accel = state.acceleration;
        state.acceleration = fall_acceleration;
        let saved_z = state.velocity.z;
        state.velocity.z = 0.0_f32;
        let lateral_friction = params.falling_lateral_friction * params.character_fluid_friction_multiplier;
        calc_velocity(
            state,
            params,
            time_tick,
            lateral_friction,
            false,
            params.braking_deceleration_falling,
        );
        state.velocity.z = saved_z;
        state.acceleration = saved_accel;

        // Gravity integration (`NewFallVelocity`, `0x24c5a30`).
        let gravity = Vec3::new(0.0, 0.0, get_gravity_z(params));
        let water = world.water_info(state.location);
        let depth = immersion_depth(state, world);
        state.velocity = new_fall_velocity(state, params, state.velocity, gravity, time_tick, water, depth);

        // Jump apex detection (`NotifyJumpApex`, `0x24c5410`).
        if state.notify_apex && state.velocity.z <= 0.0_f32 {
            state.notify_apex = false;
            state.events.push(MovementEvent::JumpApex {
                location_z: state.location.z,
            });
        }

        // Trapezoidal displacement: `0.5 * (OldVelocity + Velocity) * timeTick` (UE4.5 exact!).
        let adjusted = (old_velocity + state.velocity) * (0.5_f32 * time_tick);
        let mut hit = HitResult::default();
        safe_move_updated_component(state, adjusted, true, &mut hit, world);

        if !state.is_falling() {
            return;
        }

        // Water entry check (`StartSwimming`, `0x24c6984`).
        let post_water = world.water_info(state.location);
        if post_water.in_water && !params.prevent_entering_water && immersion_depth(state, world) > 0.5_f32 {
            let sub_time = time_tick * (1.0_f32 - hit.time);
            state.set_movement_mode(MovementMode::Swimming, 0);
            state.events.push(MovementEvent::EnteredWater {
                surface_z: post_water.surface_z,
            });
            start_new_physics(state, params, remaining_time + sub_time, iterations, world);
            return;
        }

        if hit.blocking_hit {
            let mut sub_time_tick_remaining = time_tick * (1.0_f32 - hit.time);

            if is_valid_landing_spot(state, params, state.location, &hit, world) {
                remaining_time += sub_time_tick_remaining;
                process_landed(state, params, &hit, remaining_time, iterations, world);
                return;
            }

            // Compute deflection / slide along unwalkable surface (`0x24c6100`..`0x24c6642`).
            let old_hit_normal = hit.normal;
            let mut delta = adjusted;
            let mut velocity_no_air_control = old_velocity;
            if has_air_control {
                let g = Vec3::new(0.0, 0.0, get_gravity_z(params));
                velocity_no_air_control =
                    new_fall_velocity(state, params, old_velocity, g, time_tick, water, depth);
                delta = (old_velocity + velocity_no_air_control) * (0.5_f32 * time_tick);
            }

            let slide_frac = slide_along_surface(
                state,
                params,
                delta,
                1.0_f32 - hit.time,
                old_hit_normal,
                &mut hit,
                world,
            );
            sub_time_tick_remaining *= 1.0_f32 - slide_frac;

            // Check if the slide landed on a walkable spot.
            if hit.blocking_hit && is_valid_landing_spot(state, params, state.location, &hit, world) {
                remaining_time += sub_time_tick_remaining;
                process_landed(state, params, &hit, remaining_time, iterations, world);
                return;
            }

            // Update falling velocity along the slide direction without losing gravity.
            if !state.just_teleported {
                let new_vel = (state.location - old_location) / time_tick;
                if new_vel.z < state.velocity.z || old_hit_normal.z < -KINDA_SMALL_NUMBER {
                    state.velocity = new_vel;
                } else {
                    state.velocity.x = new_vel.x;
                    state.velocity.y = new_vel.y;
                }
            }

            // If we hit a second wall during slide, resolve two-wall crease cleanly.
            if hit.is_valid_blocking_hit() && sub_time_tick_remaining > MIN_TICK_TIME {
                let mut crease_delta = state.velocity * sub_time_tick_remaining;
                two_wall_adjust(state, params, &mut crease_delta, &hit, old_hit_normal);
                if !crease_delta.is_nearly_zero(1e-3_f32) {
                    let mut hit2 = HitResult::default();
                    safe_move_updated_component(state, crease_delta, true, &mut hit2, world);
                    if hit2.blocking_hit && is_valid_landing_spot(state, params, state.location, &hit2, world) {
                        process_landed(state, params, &hit2, remaining_time, iterations, world);
                        return;
                    }
                }
            }
        }
    }
}

/// `UCharacterMovementComponent::PhysSwimming` (`0x24c28a0`..`0x24c3be3`).
pub fn phys_swimming(
    state: &mut MovementState,
    params: &MovementParams,
    delta_time: f32,
    mut iterations: i32,
    world: &dyn CollisionQuery,
) {
    if delta_time < MIN_TICK_TIME {
        return;
    }

    let depth = immersion_depth(state, world);
    let net_buoyancy = params.buoyancy * depth;

    // `0x24c334a`..`0x24c3378`: dampen upward velocity near surface if exceeding 0.5 * MaxSpeed.
    let max_speed = get_max_speed(state, params);
    if state.velocity.z > max_speed * 0.5_f32 && net_buoyancy != 0.0_f32 {
        state.velocity.z *= depth;
    }

    let mut remaining_time = delta_time;

    while remaining_time >= MIN_TICK_TIME && iterations < params.max_simulation_iterations {
        iterations += 1;
        state.just_teleported = false;

        let time_tick = get_simulation_time_step(remaining_time, iterations, params);
        remaining_time -= time_tick;

        let old_location = state.location;
        let water = world.water_info(state.location);
        let cur_depth = immersion_depth(state, world);
        let cur_net_buoyancy = params.buoyancy * cur_depth;

        // `0x24c346a`..`0x24c34d6`: `Friction = 0.5 * FluidFriction * Immersion * CharacterFluidFrictionMultiplier`.
        let friction = ((water.fluid_friction * 0.5_f32) * cur_depth) * params.character_fluid_friction_multiplier;
        calc_velocity(
            state,
            params,
            time_tick,
            friction,
            true,
            params.braking_deceleration_swimming,
        );

        // `0x24c35d7`..`0x24c35f7`: buoyancy-adjusted gravity `Velocity.Z += GravityZ * dt * (1.0 - NetBuoyancy)`.
        let grav_z = get_gravity_z(params);
        state.velocity.z += (grav_z * time_tick) * (1.0_f32 - cur_net_buoyancy);

        // Prevent water surface hopping / water-only creatures (`bPreventExitingWater`).
        let mut adjusted = state.velocity * time_tick;
        if params.prevent_exiting_water && water.surface_z.is_finite() {
            let max_z = water.surface_z - state.capsule.half_height * 0.1_f32;
            if state.location.z + adjusted.z > max_z {
                adjusted.z = (max_z - state.location.z).max(0.0_f32);
                if state.velocity.z > 0.0_f32 {
                    state.velocity.z = 0.0_f32;
                }
            }
        }

        let mut hit = HitResult::default();
        safe_move_updated_component(state, adjusted, true, &mut hit, world);

        if hit.is_valid_blocking_hit() {
            let slide_normal = hit.normal;
            slide_along_surface(state, params, adjusted, 1.0_f32 - hit.time, slide_normal, &mut hit, world);
        }

        // Check if character left the water volume (`0x24c3710`..`0x24c3a17`).
        let post_water = world.water_info(state.location);
        let post_depth = immersion_depth(state, world);
        if !post_water.in_water && post_depth < 0.5_f32 && !params.prevent_exiting_water {
            let floor = find_floor(state, params, state.location, false, None, world);
            state.events.push(MovementEvent::ExitedWater {
                surface_z: post_water.surface_z,
            });
            if floor.is_walkable_floor() && floor.floor_dist <= params.max_out_of_water_step_height {
                state.current_floor = floor;
                state.set_movement_mode(params.default_land_mode, 0);
            } else {
                state.set_movement_mode(MovementMode::Falling, 0);
            }
            start_new_physics(state, params, remaining_time, iterations, world);
            return;
        }

        if !state.just_teleported {
            let actual_vel = (state.location - old_location) / time_tick;
            if hit.blocking_hit {
                state.velocity = actual_vel;
            }
        }
    }
}

/// `UCharacterMovementComponent::PhysFlying` (`0x24c0d90`..`0x24c2890`).
pub fn phys_flying(
    state: &mut MovementState,
    params: &MovementParams,
    delta_time: f32,
    mut iterations: i32,
    friction_override: f32,
    braking_override: f32,
    world: &dyn CollisionQuery,
) {
    if delta_time < MIN_TICK_TIME {
        return;
    }

    let mut remaining_time = delta_time;

    while remaining_time >= MIN_TICK_TIME && iterations < params.max_simulation_iterations {
        iterations += 1;
        state.just_teleported = false;

        let time_tick = get_simulation_time_step(remaining_time, iterations, params);
        remaining_time -= time_tick;

        let old_location = state.location;
        let water = world.water_info(state.location);

        // `0x24c197a`..`0x24c19d1`: when `friction_override < 0`, uses `0.5 * FluidFriction * CharacterFluidFrictionMultiplier`.
        let friction = if friction_override < 0.0_f32 {
            (water.fluid_friction * 0.5_f32) * params.character_fluid_friction_multiplier
        } else {
            friction_override * params.character_fluid_friction_multiplier
        };
        let braking = if braking_override < 0.0_f32 {
            params.braking_deceleration_flying
        } else {
            braking_override
        };

        calc_velocity(state, params, time_tick, friction, true, braking);

        let adjusted = state.velocity * time_tick;
        let mut hit = HitResult::default();
        safe_move_updated_component(state, adjusted, true, &mut hit, world);

        if hit.is_valid_blocking_hit() {
            let slide_normal = hit.normal;
            slide_along_surface(state, params, adjusted, 1.0_f32 - hit.time, slide_normal, &mut hit, world);
            if !state.just_teleported {
                state.velocity = (state.location - old_location) / time_tick;
            }
        }
    }
}

/// Wild dino nav-walking mode (`MovementMode::Custom` with `custom_mode::NAV_WALKING`).
///
/// Uses `CalcVelocity` (via `ApplyRequestedMove` or direct acceleration) with ground friction,
/// sweeps horizontally, snaps Z to the navmesh (`CollisionQuery::nav_floor_z`) or falls back to
/// `FindFloor` + `AdjustFloorHeight`, and transitions cleanly to `Falling` if floor is lost.
pub fn phys_nav_walking(
    state: &mut MovementState,
    params: &MovementParams,
    delta_time: f32,
    mut iterations: i32,
    world: &dyn CollisionQuery,
) {
    if delta_time < MIN_TICK_TIME {
        return;
    }

    let mut remaining_time = delta_time;

    while remaining_time >= MIN_TICK_TIME && iterations < params.max_simulation_iterations {
        iterations += 1;
        state.just_teleported = false;

        let time_tick = get_simulation_time_step(remaining_time, iterations, params);
        remaining_time -= time_tick;

        let old_location = state.location;
        state.acceleration.z = 0.0_f32;
        maintain_horizontal_ground_velocity(state, params);

        calc_velocity(
            state,
            params,
            time_tick,
            params.ground_friction,
            false,
            params.braking_deceleration_walking,
        );

        let delta = Vec3::new(state.velocity.x * time_tick, state.velocity.y * time_tick, 0.0);
        if !delta.is_nearly_zero(SMALL_NUMBER) {
            let mut hit = HitResult::default();
            safe_move_updated_component(state, delta, true, &mut hit, world);
            if hit.is_valid_blocking_hit() {
                if !step_up(state, params, Vec3::DOWN, delta * (1.0_f32 - hit.time), &hit, None, world) {
                    let n = hit.normal;
                    slide_along_surface(state, params, delta, 1.0_f32 - hit.time, n, &mut hit, world);
                }
            }
        }

        // Project onto navmesh floor if supplied, else full `FindFloor`.
        if let Some(nav_z) = world.nav_floor_z(state.location) {
            let target_z = nav_z + state.capsule.half_height + crate::math::AVG_FLOOR_DIST;
            state.location.z = target_z;
            state.bad_floor_penetration_count = 0;
            state.current_floor = FindFloorResult {
                blocking_hit: true,
                walkable_floor: true,
                floor_dist: crate::math::AVG_FLOOR_DIST,
                ..FindFloorResult::default()
            };
        } else {
            let floor = find_floor(state, params, state.location, false, None, world);
            state.current_floor = floor;
            if floor.is_walkable_floor() {
                state.bad_floor_penetration_count = 0;
                adjust_floor_height(state, params, world);
            } else if floor.hit_result.start_penetrating {
                let fh = floor.hit_result;
                let adj = world.penetration_adjustment(&fh);
                resolve_penetration(state, adj, &fh, world);
                state.bad_floor_penetration_count += 1;
                if state.destroyed_by_bad_floor {
                    return;
                }
            } else {
                state.set_movement_mode(MovementMode::Falling, 0);
                start_new_physics(state, params, remaining_time, iterations, world);
                return;
            }
        }

        if !state.just_teleported {
            let actual = (state.location - old_location) / time_tick;
            state.velocity = Vec3::new(actual.x, actual.y, 0.0);
        }
    }
}

/// `UShooterCharacterMovement::PhysCustom` (`0xbb8fb0`).
pub fn phys_custom(
    state: &mut MovementState,
    params: &MovementParams,
    delta_time: f32,
    iterations: i32,
    world: &dyn CollisionQuery,
) {
    match state.custom_movement_mode {
        custom_mode::NAV_WALKING => phys_nav_walking(state, params, delta_time, iterations, world),
        custom_mode::CLIMBING => {
            // Interpolates toward `MovementModeCustomClimbing_TargetPosition` at up to `MaxCustomMovementSpeed`.
            let to_target = state.climbing_target_position - state.location;
            let max_step = get_max_speed(state, params) * delta_time;
            let dist = to_target.size();
            let delta = if dist <= max_step || dist < SMALL_NUMBER {
                to_target
            } else {
                to_target * (max_step / dist)
            };
            let mut hit = HitResult::default();
            safe_move_updated_component(state, delta, true, &mut hit, world);
            state.velocity = if delta_time >= MIN_TICK_TIME {
                delta / delta_time
            } else {
                Vec3::ZERO
            };
        }
        _ => {}
    }
}

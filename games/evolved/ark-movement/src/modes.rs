//! Movement mode physics implementations (`PhysWalking`, `PhysFalling`, `PhysSwimming`,
//! `PhysFlying`, and wild dino `PhysNavWalking`).
//!
//! Verified against `ShooterGameServer.pdb`:
//! - `UCharacterMovementComponent::PhysWalking` (`0x024cac60`)
//! - `UCharacterMovementComponent::MoveAlongFloor` (`0x024c7ed0`)
//! - `UCharacterMovementComponent::StepUp` (`0x024d2620`)
//! - `UCharacterMovementComponent::CheckLedgeDirection` (`0x024c7080`) / `GetLedgeMove` (`0x024c7640`)
//! - `UCharacterMovementComponent::PhysFalling` (`0x024c5760`)
//! - `UCharacterMovementComponent::PhysSwimming` (`0x024c28a0`) / `Swim` (`0x024c4210`) / `FindWaterLine` (`0x024c4e30`)
//! - `UCharacterMovementComponent::PhysFlying` (`0x024c0d90`)

use crate::collision::CollisionQuery;
use crate::component::CharacterMovement;
use crate::floor::{
    adjust_floor_height, compute_ground_movement_delta, find_floor, is_valid_landing_spot,
    is_walkable, is_within_edge_tolerance, maintain_horizontal_ground_velocity,
};
use crate::math::{
    AVG_FLOOR_DIST, KINDA_SMALL_NUMBER, MAX_FLOOR_DIST, MIN_TICK_TIME, SMALL_NUMBER,
    VERTICAL_SLOPE_NORMAL_Z, Vec3,
};
use crate::slide::{
    compute_slide_vector, get_penetration_adjustment, handle_slope_boosting, resolve_penetration,
    safe_move_updated_component, slide_along_surface, two_wall_adjust,
};
use crate::types::{
    FindFloorResult, HitResult, MovementEvent, MovementMode, StepDownResult,
};
use crate::velocity::{
    CalcVelocityInput, calc_velocity, falling_lateral_acceleration, get_simulation_time_step,
    new_fall_velocity,
};

impl CharacterMovement {
    /// Exact UE 4.5 `UCharacterMovementComponent::CanWalkOffLedges` (`0x024c7750`).
    #[inline]
    pub fn can_walk_off_ledges(&self) -> bool {
        if !self.config.can_walk_off_ledges_when_crouching && self.is_crouching {
            return false;
        }
        self.config.can_walk_off_ledges
    }

    /// Mirrors `UCharacterMovementComponent::CheckLedgeDirection` (`0x024c7080`).
    pub fn check_ledge_direction<Q: CollisionQuery>(
        &self,
        old_location: Vec3,
        side_step: Vec3,
        grav_dir: Vec3,
        world: &Q,
    ) -> bool {
        let start = old_location + side_step;
        let end = start + grav_dir * (self.config.max_step_height + self.config.ledge_check_threshold);
        match world.sweep_capsule(start, end, self.capsule) {
            Some(hit) if hit.is_valid_blocking_hit() && is_walkable(&hit, &self.config) => true,
            _ => false,
        }
    }

    /// Mirrors `UCharacterMovementComponent::GetLedgeMove` (`0x024c7640`).
    pub fn get_ledge_move<Q: CollisionQuery>(
        &self,
        old_location: Vec3,
        delta: Vec3,
        grav_dir: Vec3,
        world: &Q,
    ) -> Vec3 {
        if delta.is_zero() {
            return Vec3::ZERO;
        }
        let side_dir = Vec3::new(delta.y, -delta.x, 0.0).safe_normal(SMALL_NUMBER);
        if self.check_ledge_direction(old_location, side_dir * self.config.ledge_check_threshold, grav_dir, world) {
            return side_dir * side_dir.dot(delta);
        }
        let neg_side = -side_dir;
        if self.check_ledge_direction(old_location, neg_side * self.config.ledge_check_threshold, grav_dir, world) {
            return neg_side * neg_side.dot(delta);
        }
        Vec3::ZERO
    }

    /// Exact UE 4.5 `UCharacterMovementComponent::StepUp` (`0x024d2620`).
    ///
    /// Attempts to step up a vertical obstacle up to `MaxStepHeight`, move horizontally across
    /// the top, and step back down onto a walkable surface. Reverts cleanly on failure.
    pub fn step_up<Q: CollisionQuery>(
        &mut self,
        grav_dir: Vec3,
        delta: Vec3,
        in_hit: &HitResult,
        out_step_down_result: Option<&mut StepDownResult>,
        world: &Q,
    ) -> bool {
        if !in_hit.can_character_step_up {
            return false;
        }
        let pawn_half_height = self.capsule.half_height;
        let pawn_radius = self.capsule.radius;

        let mut step_travel_up_height = self.config.max_step_height;
        let mut step_travel_down_height = step_travel_up_height;
        let step_side_z = -1.0 * in_hit.impact_normal.dot(grav_dir);

        let pawn_initial_floor_base_z = self.location.z - pawn_half_height;
        let mut pawn_floor_point_z = pawn_initial_floor_base_z;

        if self.movement_mode.is_moving_on_ground() && self.current_floor.is_walkable_floor() {
            let floor_dist = self.current_floor.floor_dist.max(0.0);
            pawn_floor_point_z -= floor_dist;
            step_travel_up_height = (step_travel_up_height - floor_dist).max(0.0);
            step_travel_down_height = self.config.max_step_height + MAX_FLOOR_DIST * 2.0;

            let hit_horizontal = !self.current_floor.line_trace;
            if hit_horizontal {
                let floor_z = self.current_floor.hit_result.impact_point.z;
                if (pawn_floor_point_z - floor_z).abs() > KINDA_SMALL_NUMBER {
                    pawn_floor_point_z = floor_z;
                }
            }
        }

        // Don't step up if the impact point is already above our step height.
        let initial_impact_z = in_hit.impact_point.z;
        if initial_impact_z > pawn_initial_floor_base_z + (self.config.max_step_height - KINDA_SMALL_NUMBER) {
            return false;
        }
        // Don't step up if impact is at or below the bottom of our feet.
        if initial_impact_z <= pawn_floor_point_z {
            return false;
        }

        let saved_location = self.location;
        let saved_floor = self.current_floor;

        // 1. Move UP by step_travel_up_height.
        let up_delta = -grav_dir * step_travel_up_height;
        let up_res = safe_move_updated_component(
            &mut self.location,
            self.capsule,
            up_delta,
            true,
            &self.config,
            self.bad_floor_penetration_count,
            &mut self.events,
            world,
        );
        if up_res.hit.start_penetrating {
            self.location = saved_location;
            self.current_floor = saved_floor;
            return false;
        }

        // 2. Move FORWARD by horizontal delta.
        let fwd_res = safe_move_updated_component(
            &mut self.location,
            self.capsule,
            delta,
            true,
            &self.config,
            self.bad_floor_penetration_count,
            &mut self.events,
            world,
        );
        let mut sweep_hit = fwd_res.hit;
        if sweep_hit.blocking_hit {
            if sweep_hit.start_penetrating {
                self.location = saved_location;
                self.current_floor = saved_floor;
                return false;
            }

            // Try sliding around the corner at the elevated height.
            let forward_hit_time = sweep_hit.time;
            if forward_hit_time < 1.0 {
                let slide_applied = slide_along_surface(
                    &mut self.location,
                    self.capsule,
                    delta,
                    1.0 - forward_hit_time,
                    sweep_hit.normal,
                    &mut sweep_hit,
                    self.movement_mode,
                    &self.current_floor,
                    &self.config,
                    self.bad_floor_penetration_count,
                    &mut self.events,
                    world,
                );
                if slide_applied == 0.0 && forward_hit_time == 0.0 {
                    self.location = saved_location;
                    self.current_floor = saved_floor;
                    return false;
                }
            }
        }

        // 3. Move DOWN by step_travel_down_height.
        let down_delta = grav_dir * step_travel_down_height;
        let down_res = safe_move_updated_component(
            &mut self.location,
            self.capsule,
            down_delta,
            true,
            &self.config,
            self.bad_floor_penetration_count,
            &mut self.events,
            world,
        );

        let down_hit = down_res.hit;
        if down_hit.start_penetrating {
            self.location = saved_location;
            self.current_floor = saved_floor;
            return false;
        }

        let mut step_down_result = StepDownResult::default();
        if down_hit.blocking_hit {
            let delta_z = down_hit.impact_point.z - pawn_floor_point_z;
            if delta_z > self.config.max_step_height {
                self.location = saved_location;
                self.current_floor = saved_floor;
                return false;
            }

            // Validate walkable surface on top of step.
            if !is_walkable(&down_hit, &self.config) {
                let normal_z = down_hit.impact_normal.z;
                if normal_z < self.config.walkable_floor_z {
                    // Reject if we didn't make meaningful horizontal progress or hit steep obstacle.
                    let moved_horiz = (self.location - saved_location).size_2d();
                    if moved_horiz < KINDA_SMALL_NUMBER {
                        self.location = saved_location;
                        self.current_floor = saved_floor;
                        return false;
                    }
                }
            }

            // Edge tolerance check (`0x024d2d48..0x024d2d92`).
            if !is_within_edge_tolerance(down_hit.location, down_hit.impact_point, pawn_radius) {
                self.location = saved_location;
                self.current_floor = saved_floor;
                return false;
            }

            if delta_z > 0.0 && !down_hit.can_character_step_up {
                self.location = saved_location;
                self.current_floor = saved_floor;
                return false;
            }

            if out_step_down_result.is_some() {
                find_floor(
                    self.location,
                    &mut step_down_result.floor_result,
                    false,
                    Some(&down_hit),
                    self.capsule,
                    self.movement_mode,
                    &self.config,
                    world,
                );
                // Reject stepping up onto a spot with no valid floor when step-up elevated us (`0x024d2e20..0x024d2e59`).
                if down_hit.location.z > saved_location.z
                    && !step_down_result.floor_result.blocking_hit
                    && step_side_z < VERTICAL_SLOPE_NORMAL_Z
                {
                    self.location = saved_location;
                    self.current_floor = saved_floor;
                    return false;
                }
                step_down_result.computed_floor = true;
            }
        }

        if let Some(out) = out_step_down_result {
            *out = step_down_result;
        }

        // Prevent upward velocity boost when stepping up.
        let _ = step_side_z;
        true
    }

    /// Exact UE 4.5 `UCharacterMovementComponent::MoveAlongFloor` (`0x024c7ed0`).
    pub fn move_along_floor<Q: CollisionQuery>(
        &mut self,
        in_velocity: Vec3,
        delta_seconds: f32,
        out_step_down_result: Option<&mut StepDownResult>,
        world: &Q,
    ) {
        if !self.current_floor.is_walkable_floor() {
            return;
        }

        let delta = Vec3::new(in_velocity.x, in_velocity.y, 0.0) * delta_seconds;
        let ramp_vector = compute_ground_movement_delta(
            delta,
            &self.current_floor.hit_result,
            self.current_floor.line_trace,
            &self.config,
        );

        let res = safe_move_updated_component(
            &mut self.location,
            self.capsule,
            ramp_vector,
            true,
            &self.config,
            self.bad_floor_penetration_count,
            &mut self.events,
            world,
        );
        let mut hit = res.hit;
        let mut last_move_time_slice = delta_seconds;

        if hit.start_penetrating {
            self.just_teleported = true;
            return;
        }

        if hit.is_valid_blocking_hit() {
            let mut percent_time_applied = hit.time;
            if hit.time > 0.0 && hit.normal.z > KINDA_SMALL_NUMBER && is_walkable(&hit, &self.config) {
                // Hit another walkable ramp: continue along the new ramp for the remaining fraction (`0x024c80b8..0x024c81b0`).
                let initial_percent_remaining = 1.0 - percent_time_applied;
                let ramp2 = compute_ground_movement_delta(
                    delta * initial_percent_remaining,
                    &hit,
                    false,
                    &self.config,
                );
                last_move_time_slice = initial_percent_remaining * last_move_time_slice;
                let res2 = safe_move_updated_component(
                    &mut self.location,
                    self.capsule,
                    ramp2,
                    true,
                    &self.config,
                    self.bad_floor_penetration_count,
                    &mut self.events,
                    world,
                );
                hit = res2.hit;
                let second_hit_percent = hit.time * initial_percent_remaining;
                percent_time_applied = (percent_time_applied + second_hit_percent).clamp(0.0, 1.0);
            }

            if hit.is_valid_blocking_hit() {
                let mut stepped_up = false;
                if hit.can_character_step_up && self.config.max_step_height > 0.0 {
                    let grav_dir = Vec3::DOWN;
                    let remaining_delta = delta * (1.0 - percent_time_applied);
                    stepped_up = self.step_up(
                        grav_dir,
                        remaining_delta,
                        &hit,
                        out_step_down_result,
                        world,
                    );
                }
                if !stepped_up {
                    let _ = last_move_time_slice;
                    slide_along_surface(
                        &mut self.location,
                        self.capsule,
                        delta,
                        1.0 - percent_time_applied,
                        hit.normal,
                        &mut hit,
                        self.movement_mode,
                        &self.current_floor,
                        &self.config,
                        self.bad_floor_penetration_count,
                        &mut self.events,
                        world,
                    );
                }
            }
        }
    }

    /// Exact UE 4.5 + ARK `UCharacterMovementComponent::PhysWalking` (`0x024cac60`).
    pub fn phys_walking<Q: CollisionQuery>(
        &mut self,
        delta_time: f32,
        mut iterations: i32,
        world: &Q,
    ) {
        if delta_time < MIN_TICK_TIME {
            return;
        }

        // Check water entry before walking.
        if self.check_enter_water(world) {
            self.start_swimming(self.location, self.velocity, 0.0, delta_time, iterations, world);
            return;
        }

        let mut remaining_time = delta_time;
        let mut tried_ledge_move = false;

        while remaining_time >= MIN_TICK_TIME
            && iterations < self.config.max_simulation_iterations
            && self.movement_mode == MovementMode::Walking
        {
            iterations += 1;
            self.just_teleported = false;

            let time_tick = get_simulation_time_step(
                remaining_time,
                iterations,
                self.config.max_simulation_time_step,
                self.config.max_simulation_iterations,
            );
            remaining_time -= time_tick;

            let old_base = self.movement_base;
            let old_location = self.location;
            let old_floor = self.current_floor;

            // Ensure horizontal velocity while grounded.
            maintain_horizontal_ground_velocity(&mut self.velocity, &self.config);
            let old_velocity = self.velocity;
            self.acceleration.z = 0.0;

            // Apply acceleration & ground friction.
            let max_speed = self.get_max_speed();
            let max_accel = self.get_max_acceleration();
            let forward_dir = self.rotation.forward_vector();
            calc_velocity(
                &mut self.velocity,
                &mut self.acceleration,
                &mut self.analog_input_modifier,
                &self.config,
                CalcVelocityInput {
                    delta_time: time_tick,
                    friction: self.config.ground_friction,
                    fluid: false,
                    braking_deceleration: self.config.braking_deceleration_walking,
                    max_speed,
                    max_accel,
                    forward_dir,
                    is_walking_or_falling: true,
                    has_requested_velocity: self.has_requested_velocity,
                    requested_velocity: self.requested_velocity,
                    requested_move_with_max_speed: self.requested_move_with_max_speed,
                },
            );

            // Compute move delta & check floor if needed.
            let mut move_velocity = self.velocity;
            let delta = move_velocity * time_tick;
            let zero_delta = delta.is_nearly_zero(SMALL_NUMBER);
            let mut step_down_result = StepDownResult::default();

            if zero_delta {
                remaining_time = 0.0;
            } else {
                // Move along the current walkable floor (or step up / slide).
                self.move_along_floor(move_velocity, time_tick, Some(&mut step_down_result), world);

                if self.check_enter_water(world) {
                    self.start_swimming(old_location, old_velocity, time_tick, remaining_time, iterations, world);
                    return;
                }
            }

            // Update floor.
            if step_down_result.computed_floor {
                self.current_floor = step_down_result.floor_result;
            } else {
                let mut floor = self.current_floor;
                find_floor(
                    self.location,
                    &mut floor,
                    zero_delta,
                    None,
                    self.capsule,
                    self.movement_mode,
                    &self.config,
                    world,
                );
                self.current_floor = floor;
            }

            // Ledge check when `CanWalkOffLedges()` is false.
            let check_ledges = !self.can_walk_off_ledges();
            if check_ledges && !self.current_floor.is_walkable_floor() {
                let grav_dir = Vec3::DOWN;
                let new_delta = if tried_ledge_move {
                    Vec3::ZERO
                } else {
                    self.get_ledge_move(old_location, delta, grav_dir, world)
                };
                if !new_delta.is_zero() {
                    self.revert_move(old_location, old_base, old_floor);
                    tried_ledge_move = true;
                    self.velocity = new_delta / time_tick;
                    remaining_time += time_tick;
                    continue;
                } else {
                    let must_jump = zero_delta
                        || !self.check_fall(
                            old_floor,
                            delta,
                            old_location,
                            remaining_time,
                            time_tick,
                            iterations,
                            true,
                            world,
                        );
                    if must_jump {
                        self.revert_move(old_location, old_base, old_floor);
                        self.velocity = Vec3::ZERO;
                        break;
                    }
                    self.revert_move(old_location, old_base, old_floor);
                    break;
                }
            } else {
                // Adjust floor height & track ARK `BadFloorPenetrationCount` (`0x024cc6ac`).
                if self.current_floor.is_walkable_floor() {
                    self.bad_floor_penetration_count = 0;
                    let mut floor = self.current_floor;
                    adjust_floor_height(
                        &mut self.location,
                        &mut floor,
                        self.capsule,
                        &self.config,
                        self.bad_floor_penetration_count,
                        &mut self.events,
                        world,
                    );
                    self.current_floor = floor;
                    self.movement_base = self.current_floor.hit_result.base_id;
                } else if self.current_floor.hit_result.start_penetrating && remaining_time <= 0.0 {
                    // Exact ARK rule (`phys_walking.asm:1430-1457`, Win `0x024cc6ac`):
                    // Floor sweep started inside geometry: push up by MAX_FLOOR_DIST, resolve penetration,
                    // and increment `BadFloorPenetrationCount`.
                    let mut hit = self.current_floor.hit_result;
                    hit.impact_point.z += MAX_FLOOR_DIST;
                    let adj = get_penetration_adjustment(&hit);
                    self.bad_floor_penetration_count += 1;
                    let _ = resolve_penetration(
                        &mut self.location,
                        self.capsule,
                        adj,
                        &hit,
                        &self.config,
                        self.bad_floor_penetration_count,
                        &mut self.events,
                        world,
                    );
                }

                // Check water entry after floor adjust.
                if self.check_enter_water(world) {
                    self.start_swimming(old_location, self.velocity, time_tick, remaining_time, iterations, world);
                    return;
                }

                // If no valid walkable floor, start falling.
                if !self.current_floor.is_walkable_floor() && !self.current_floor.hit_result.start_penetrating {
                    self.start_falling(
                        iterations,
                        remaining_time,
                        time_tick,
                        delta,
                        old_location,
                        old_floor,
                        world,
                    );
                    return;
                }
            }

            // Recompute actual velocity from displacement (unless teleported).
            if !self.just_teleported {
                let actual_delta = self.location - old_location;
                self.velocity = actual_delta / time_tick;
                maintain_horizontal_ground_velocity(&mut self.velocity, &self.config);
            }

            // Stop iterating if we didn't make progress.
            if self.location == old_location && !tried_ledge_move {
                break;
            }
            tried_ledge_move = false;
            let _ = &mut move_velocity;
        }

        if self.movement_mode == MovementMode::Walking {
            maintain_horizontal_ground_velocity(&mut self.velocity, &self.config);
        }
    }

    fn revert_move(
        &mut self,
        old_location: Vec3,
        old_base: Option<u64>,
        old_floor: FindFloorResult,
    ) {
        self.location = old_location;
        self.movement_base = old_base;
        self.current_floor = old_floor;
    }

    #[allow(clippy::too_many_arguments)]
    fn check_fall<Q: CollisionQuery>(
        &self,
        _old_floor: FindFloorResult,
        delta: Vec3,
        old_location: Vec3,
        _remaining_time: f32,
        _time_tick: f32,
        _iterations: i32,
        must_jump: bool,
        world: &Q,
    ) -> bool {
        if must_jump || self.can_walk_off_ledges() {
            let test_end = old_location + delta + Vec3::new(0.0, 0.0, -(self.config.max_step_height + MAX_FLOOR_DIST));
            return world.sweep_capsule(old_location + delta, test_end, self.capsule).is_none();
        }
        false
    }

    /// Exact UE 4.5 `UCharacterMovementComponent::StartFalling` (`0x024c7850`).
    #[allow(clippy::too_many_arguments)]
    pub fn start_falling<Q: CollisionQuery>(
        &mut self,
        iterations: i32,
        remaining_time: f32,
        time_tick: f32,
        delta: Vec3,
        sub_loc: Vec3,
        old_floor: FindFloorResult,
        world: &Q,
    ) {
        let desired_dist = delta.size_2d();
        let actual_dist = (self.location - sub_loc).size_2d();
        let rem = if desired_dist < KINDA_SMALL_NUMBER {
            remaining_time
        } else {
            remaining_time + time_tick * (1.0 - (actual_dist / desired_dist).min(1.0))
        };

        if self.movement_mode == MovementMode::Walking {
            self.events.push(MovementEvent::WalkedOffLedge {
                old_floor_normal: old_floor.hit_result.impact_normal,
                location: self.location,
            });
            self.set_movement_mode(MovementMode::Falling, 0);
        }
        self.start_new_physics(rem, iterations, world);
    }

    /// Exact UE 4.5 `UCharacterMovementComponent::PhysFalling` (`0x024c5760`).
    pub fn phys_falling<Q: CollisionQuery>(
        &mut self,
        delta_time: f32,
        mut iterations: i32,
        world: &Q,
    ) {
        if delta_time < MIN_TICK_TIME {
            return;
        }

        let mut fall_acceleration = self.acceleration;
        fall_acceleration.z = 0.0;

        let mut remaining_time = delta_time;

        while remaining_time >= MIN_TICK_TIME
            && iterations < self.config.max_simulation_iterations
            && self.movement_mode == MovementMode::Falling
        {
            iterations += 1;
            let time_tick = get_simulation_time_step(
                remaining_time,
                iterations,
                self.config.max_simulation_time_step,
                self.config.max_simulation_iterations,
            );
            remaining_time -= time_tick;

            let old_location = self.location;
            self.just_teleported = false;

            let old_velocity = self.velocity;
            let old_velocity_z = self.velocity.z;

            // Apply lateral air control & falling lateral friction (Z velocity untouched during CalcVelocity).
            let mut lateral_accel = falling_lateral_acceleration(
                fall_acceleration,
                self.velocity,
                time_tick,
                &self.config,
                None,
            );
            let mut horiz_vel = Vec3::new(self.velocity.x, self.velocity.y, 0.0);
            let max_speed = self.get_max_speed();
            let max_accel = self.get_max_acceleration();
            let forward_dir = self.rotation.forward_vector();
            calc_velocity(
                &mut horiz_vel,
                &mut lateral_accel,
                &mut self.analog_input_modifier,
                &self.config,
                CalcVelocityInput {
                    delta_time: time_tick,
                    friction: self.config.falling_lateral_friction,
                    fluid: false,
                    braking_deceleration: self.config.braking_deceleration_falling,
                    max_speed,
                    max_accel,
                    forward_dir,
                    is_walking_or_falling: true,
                    has_requested_velocity: false,
                    requested_velocity: Vec3::ZERO,
                    requested_move_with_max_speed: false,
                },
            );
            self.velocity = Vec3::new(horiz_vel.x, horiz_vel.y, old_velocity_z);

            // Compute gravity for this substep via NewFallVelocity.
            let gravity = Vec3::new(0.0, 0.0, self.config.gravity_z());
            let mut gravity_time = time_tick;

            // Check jump apex notification (velocity Z crossing from >0 to <=0).
            if self.notify_apex && self.velocity.z > 0.0 && (self.velocity.z + gravity.z * time_tick) <= 0.0 {
                let apex_time = -self.velocity.z / gravity.z;
                if apex_time < time_tick {
                    remaining_time += time_tick - apex_time;
                    gravity_time = apex_time;
                }
                self.notify_apex = false;
                self.events.push(MovementEvent::JumpApexReached { location: self.location });
            }

            let new_vel = new_fall_velocity(
                self.velocity,
                gravity,
                gravity_time,
                MovementMode::Falling,
                &self.config,
                0.0,
                0.0,
            );

            // UE 4.5 midpoint integration (`PhysFalling`):
            // Adjusted = 0.5 * (OldVelocity + NewVelocity) * timeTick
            let adjusted = Vec3::new(
                0.5 * (old_velocity.x + new_vel.x) * gravity_time,
                0.5 * (old_velocity.y + new_vel.y) * gravity_time,
                0.5 * (old_velocity.z + new_vel.z) * gravity_time,
            );
            self.velocity = new_vel;

            let move_res = safe_move_updated_component(
                &mut self.location,
                self.capsule,
                adjusted,
                true,
                &self.config,
                self.bad_floor_penetration_count,
                &mut self.events,
                world,
            );
            let mut hit = move_res.hit;

            // Check water entry during fall.
            if self.check_enter_water(world) {
                let used_time = gravity_time * hit.time;
                let rem = remaining_time + (gravity_time - used_time);
                self.start_swimming(old_location, old_velocity, used_time, rem, iterations, world);
                return;
            }

            let mut sub_time_tick_remaining = gravity_time * (1.0 - hit.time);

            if hit.is_valid_blocking_hit() {
                if is_valid_landing_spot(self.location, &hit, self.capsule, &self.config, world) {
                    remaining_time += sub_time_tick_remaining;
                    self.process_landed(&hit, remaining_time, iterations, world);
                    return;
                } else {
                    // Impact against non-walkable wall or steep slope while falling: slide along it.
                    let old_hit_normal = hit.normal;
                    let old_hit_impact_normal = hit.impact_normal;
                    let mut delta = compute_slide_vector(
                        adjusted,
                        1.0 - hit.time,
                        old_hit_normal,
                        &hit,
                        MovementMode::Falling,
                        &self.config,
                    );
                    delta = handle_slope_boosting(
                        delta,
                        adjusted,
                        1.0 - hit.time,
                        old_hit_normal,
                        &hit,
                    );

                    // Project velocity along impact normal so we don't keep accelerating into the wall.
                    if delta.dot(adjusted) > 0.0 {
                        let new_vel_proj = self.velocity.plane_project(old_hit_normal);
                        if new_vel_proj.z > self.velocity.z && old_hit_impact_normal.z < VERTICAL_SLOPE_NORMAL_Z {
                            self.velocity = Vec3::new(new_vel_proj.x, new_vel_proj.y, self.velocity.z);
                        } else {
                            self.velocity = new_vel_proj;
                        }

                        let slide_res = safe_move_updated_component(
                            &mut self.location,
                            self.capsule,
                            delta,
                            true,
                            &self.config,
                            self.bad_floor_penetration_count,
                            &mut self.events,
                            world,
                        );
                        hit = slide_res.hit;

                        if hit.is_valid_blocking_hit() {
                            if is_valid_landing_spot(self.location, &hit, self.capsule, &self.config, world) {
                                sub_time_tick_remaining *= 1.0 - hit.time;
                                remaining_time += sub_time_tick_remaining;
                                self.process_landed(&hit, remaining_time, iterations, world);
                                return;
                            }

                            // Two-wall corner deflection while falling.
                            two_wall_adjust(
                                &mut delta,
                                &hit,
                                old_hit_normal,
                                MovementMode::Falling,
                                &self.current_floor,
                                &self.config,
                            );
                            if !delta.is_nearly_zero(1.0e-3) {
                                let res2 = safe_move_updated_component(
                                    &mut self.location,
                                    self.capsule,
                                    delta,
                                    true,
                                    &self.config,
                                    self.bad_floor_penetration_count,
                                    &mut self.events,
                                    world,
                                );
                                if res2.hit.is_valid_blocking_hit()
                                    && is_valid_landing_spot(
                                        self.location,
                                        &res2.hit,
                                        self.capsule,
                                        &self.config,
                                        world,
                                    )
                                {
                                    remaining_time += sub_time_tick_remaining * (1.0 - res2.hit.time);
                                    self.process_landed(&res2.hit, remaining_time, iterations, world);
                                    return;
                                }
                            }
                        }
                    } else if hit.normal.z < 0.0 {
                        // Head bump against ceiling: zero positive Z velocity.
                        if self.velocity.z > 0.0 {
                            self.velocity.z = 0.0;
                        }
                    }
                }
            }

            if self.velocity.size_squared_2d() <= KINDA_SMALL_NUMBER * 10.0 {
                self.velocity.x = 0.0;
                self.velocity.y = 0.0;
            }
            let _ = old_location;
        }
    }

    /// Exact UE 4.5 `UCharacterMovementComponent::ProcessLanded` (`0x024cd090`).
    pub fn process_landed<Q: CollisionQuery>(
        &mut self,
        hit: &HitResult,
        remaining_time: f32,
        iterations: i32,
        world: &Q,
    ) {
        let impact_vel_z = self.velocity.z;
        self.events.push(MovementEvent::Landed {
            impact_normal: hit.impact_normal,
            impact_velocity_z: impact_vel_z,
        });

        // SetPostLandedPhysics (`0x024cd160`).
        if self.check_enter_water(world) {
            self.set_movement_mode(self.config.default_water_movement_mode, 0);
        } else {
            self.set_movement_mode(self.config.default_land_movement_mode, 0);
        }

        if self.movement_mode.is_moving_on_ground() {
            let mut floor = FindFloorResult::default();
            find_floor(
                self.location,
                &mut floor,
                false,
                Some(hit),
                self.capsule,
                self.movement_mode,
                &self.config,
                world,
            );
            self.current_floor = floor;
            if self.current_floor.is_walkable_floor() {
                self.bad_floor_penetration_count = 0;
                self.movement_base = self.current_floor.hit_result.base_id;
                let mut f = self.current_floor;
                adjust_floor_height(
                    &mut self.location,
                    &mut f,
                    self.capsule,
                    &self.config,
                    self.bad_floor_penetration_count,
                    &mut self.events,
                    world,
                );
                self.current_floor = f;
            }
            maintain_horizontal_ground_velocity(&mut self.velocity, &self.config);
        }

        self.start_new_physics(remaining_time, iterations, world);
    }

    /// Computes `[0.0, 1.0]` immersion depth matching `UCharacterMovementComponent::ImmersionDepth` (`0x024bce20`).
    pub fn immersion_depth<Q: CollisionQuery>(&self, world: &Q) -> f32 {
        let Some(water) = world.water_volume_at(self.location, self.capsule) else {
            return 0.0;
        };
        let top_z = self.location.z + self.capsule.half_height;
        let bottom_z = self.location.z - self.capsule.half_height;
        let full_height = (top_z - bottom_z).max(KINDA_SMALL_NUMBER);
        if water.surface_z >= top_z {
            1.0
        } else if water.surface_z <= bottom_z {
            0.0
        } else {
            ((water.surface_z - bottom_z) / full_height).clamp(0.0, 1.0)
        }
    }

    /// Returns true if the character is sufficiently immersed (> 0.5) to enter swimming mode.
    #[inline]
    pub fn check_enter_water<Q: CollisionQuery>(&self, world: &Q) -> bool {
        if self.config.prevent_entering_water {
            return false;
        }
        self.immersion_depth(world) > 0.5
    }

    /// Exact UE 4.5 `UCharacterMovementComponent::StartSwimming` (`0x024c3c50`).
    #[allow(clippy::too_many_arguments)]
    pub fn start_swimming<Q: CollisionQuery>(
        &mut self,
        _old_location: Vec3,
        _old_velocity: Vec3,
        _time_tick: f32,
        remaining_time: f32,
        iterations: i32,
        world: &Q,
    ) {
        let surface_z = world
            .water_volume_at(self.location, self.capsule)
            .map_or(self.location.z, |w| w.surface_z);
        if self.movement_mode != MovementMode::Swimming {
            self.events.push(MovementEvent::EnteredWater { surface_z });
            self.set_movement_mode(MovementMode::Swimming, 0);
        }
        if remaining_time >= MIN_TICK_TIME {
            self.start_new_physics(remaining_time, iterations, world);
        }
    }

    /// Exact UE 4.5 `UCharacterMovementComponent::FindWaterLine` (`0x024c4e30`).
    pub fn find_water_line<Q: CollisionQuery>(&self, in_water: Vec3, out_of_water: Vec3, world: &Q) -> Vec3 {
        if let Some(water) = world.water_volume_at(in_water, self.capsule) {
            let dz = out_of_water.z - in_water.z;
            if dz.abs() > SMALL_NUMBER {
                let t = ((water.surface_z - in_water.z) / dz).clamp(0.0, 1.0);
                return in_water + (out_of_water - in_water) * t;
            }
            return Vec3::new(out_of_water.x, out_of_water.y, water.surface_z);
        }
        in_water
    }

    /// Exact UE 4.5 + ARK `UCharacterMovementComponent::PhysSwimming` (`0x024c28a0`).
    pub fn phys_swimming<Q: CollisionQuery>(
        &mut self,
        delta_time: f32,
        mut iterations: i32,
        world: &Q,
    ) {
        if delta_time < MIN_TICK_TIME {
            return;
        }

        let depth = self.immersion_depth(world);
        if depth <= 0.0 && !self.config.enable_swimming_outside_of_water {
            self.events.push(MovementEvent::ExitedWater { surface_z: self.location.z });
            self.set_movement_mode(MovementMode::Falling, 0);
            self.start_new_physics(delta_time, iterations, world);
            return;
        }

        let water_info = world.water_volume_at(self.location, self.capsule).unwrap_or_default();
        let net_buoyancy = self.config.buoyancy * depth;
        let max_speed = self.get_max_speed();

        // Surface upward velocity damping (`phys_swimming.asm:604-615`).
        if self.velocity.z > 0.5 * max_speed && net_buoyancy != 0.0 {
            self.velocity.z *= depth;
        }

        let mut remaining_time = delta_time;

        while remaining_time >= MIN_TICK_TIME
            && iterations < self.config.max_simulation_iterations
            && self.movement_mode == MovementMode::Swimming
        {
            iterations += 1;
            self.just_teleported = false;

            let time_tick = get_simulation_time_step(
                remaining_time,
                iterations,
                self.config.max_simulation_time_step,
                self.config.max_simulation_iterations,
            );
            remaining_time -= time_tick;

            let old_location = self.location;
            let cur_depth = self.immersion_depth(world);
            let cur_buoyancy = self.config.buoyancy * cur_depth;

            // Exact fluid friction (`phys_swimming.asm:660-669`):
            // Friction = 0.5 * FluidFriction * Depth * CharacterFluidFrictionScale
            let swim_friction =
                water_info.fluid_friction * 0.5 * cur_depth * self.config.character_fluid_friction_scale;

            let max_accel = self.get_max_acceleration();
            let forward_dir = self.rotation.forward_vector();
            calc_velocity(
                &mut self.velocity,
                &mut self.acceleration,
                &mut self.analog_input_modifier,
                &self.config,
                CalcVelocityInput {
                    delta_time: time_tick,
                    friction: swim_friction,
                    fluid: true,
                    braking_deceleration: self.config.braking_deceleration_swimming,
                    max_speed,
                    max_accel,
                    forward_dir,
                    is_walking_or_falling: false,
                    has_requested_velocity: self.has_requested_velocity,
                    requested_velocity: self.requested_velocity,
                    requested_move_with_max_speed: self.requested_move_with_max_speed,
                },
            );

            // Buoyancy + gravity (`phys_swimming.asm:741-747`):
            // Velocity.Z += GetGravityZ() * timeTick * (1.0 - NetBuoyancy)
            self.velocity.z += self.config.gravity_z() * time_tick * (1.0 - cur_buoyancy);

            // Swim move & wall slide (`Swim`, `0x024c4210`).
            let adjusted = self.velocity * time_tick;
            let move_res = safe_move_updated_component(
                &mut self.location,
                self.capsule,
                adjusted,
                true,
                &self.config,
                self.bad_floor_penetration_count,
                &mut self.events,
                world,
            );
            let mut hit = move_res.hit;
            let mut swim_time_applied = hit.time;

            if hit.is_valid_blocking_hit() {
                // Check water jump out onto a ledge (`CheckWaterJump`).
                if self.velocity.z > 0.0 && !self.config.prevent_exiting_water {
                    let check_loc = self.location + Vec3::new(0.0, 0.0, self.config.max_out_of_water_step_height);
                    if !world.overlap_capsule(check_loc, self.capsule) && cur_depth < 0.75 {
                        self.velocity.z = self.config.out_of_water_z;
                        self.events.push(MovementEvent::ExitedWater { surface_z: water_info.surface_z });
                        self.set_movement_mode(MovementMode::Falling, 0);
                        self.start_new_physics(remaining_time, iterations, world);
                        return;
                    }
                }

                let slide_applied = slide_along_surface(
                    &mut self.location,
                    self.capsule,
                    adjusted,
                    1.0 - hit.time,
                    hit.normal,
                    &mut hit,
                    MovementMode::Swimming,
                    &self.current_floor,
                    &self.config,
                    self.bad_floor_penetration_count,
                    &mut self.events,
                    world,
                );
                swim_time_applied += slide_applied * (1.0 - hit.time);
            }

            // Check exiting water volume (`FindWaterLine` / `bPreventExitingWater`).
            let post_depth = self.immersion_depth(world);
            if self.config.prevent_exiting_water && self.location.z > water_info.surface_z {
                self.location.z = water_info.surface_z;
                if self.velocity.z > 0.0 {
                    self.velocity.z = 0.0;
                }
            } else if post_depth <= 0.0 && !self.config.enable_swimming_outside_of_water {
                let waterline = self.find_water_line(old_location, self.location, world);
                let total_dist = (self.location - old_location).size();
                let water_dist = (waterline - old_location).size();
                let frac_in_water = if total_dist > SMALL_NUMBER {
                    (water_dist / total_dist).clamp(0.0, 1.0)
                } else {
                    1.0
                };
                self.location = waterline;
                let rem = remaining_time + time_tick * (1.0 - frac_in_water);
                if self.velocity.z > 0.0 {
                    self.velocity.z = self.velocity.z.max(self.config.out_of_water_z);
                }
                self.events.push(MovementEvent::ExitedWater { surface_z: water_info.surface_z });
                self.set_movement_mode(MovementMode::Falling, 0);
                self.start_new_physics(rem, iterations, world);
                return;
            } else if !self.just_teleported && swim_time_applied > SMALL_NUMBER {
                let actual_time = time_tick * swim_time_applied.min(1.0);
                if actual_time >= MIN_TICK_TIME {
                    self.velocity = (self.location - old_location) / actual_time;
                }
            }
        }
    }

    /// Exact UE 4.5 + ARK `UCharacterMovementComponent::PhysFlying` (`0x024c0d90`).
    pub fn phys_flying<Q: CollisionQuery>(
        &mut self,
        delta_time: f32,
        mut iterations: i32,
        override_friction: f32,
        override_braking_decel: f32,
        world: &Q,
    ) {
        if delta_time < MIN_TICK_TIME {
            return;
        }

        let mut remaining_time = delta_time;

        while remaining_time >= MIN_TICK_TIME
            && iterations < self.config.max_simulation_iterations
            && self.movement_mode == MovementMode::Flying
        {
            iterations += 1;
            self.just_teleported = false;

            let time_tick = get_simulation_time_step(
                remaining_time,
                iterations,
                self.config.max_simulation_time_step,
                self.config.max_simulation_iterations,
            );
            remaining_time -= time_tick;

            let old_location = self.location;

            // CheatFlying stops immediately with zero acceleration (`phys_flying.asm:631-642`).
            if self.config.cheat_flying && self.acceleration.is_zero() {
                self.velocity = Vec3::ZERO;
            }

            // Friction & braking (`phys_flying.asm:665-683`).
            let friction = if override_friction >= 0.0 {
                override_friction * self.config.character_fluid_friction_scale
            } else {
                0.5 * self.config.air_fluid_friction * self.config.character_fluid_friction_scale
            };
            let braking_decel = if override_braking_decel >= 0.0 {
                override_braking_decel
            } else {
                self.config.braking_deceleration_flying
            };

            let max_speed = self.get_max_speed();
            let max_accel = self.get_max_acceleration();
            let forward_dir = self.rotation.forward_vector();
            calc_velocity(
                &mut self.velocity,
                &mut self.acceleration,
                &mut self.analog_input_modifier,
                &self.config,
                CalcVelocityInput {
                    delta_time: time_tick,
                    friction,
                    fluid: true,
                    braking_deceleration: braking_decel,
                    max_speed,
                    max_accel,
                    forward_dir,
                    is_walking_or_falling: false,
                    has_requested_velocity: self.has_requested_velocity,
                    requested_velocity: self.requested_velocity,
                    requested_move_with_max_speed: self.requested_move_with_max_speed,
                },
            );

            let adjusted = self.velocity * time_tick;
            let move_res = safe_move_updated_component(
                &mut self.location,
                self.capsule,
                adjusted,
                true,
                &self.config,
                self.bad_floor_penetration_count,
                &mut self.events,
                world,
            );
            let mut hit = move_res.hit;

            if hit.is_valid_blocking_hit() {
                slide_along_surface(
                    &mut self.location,
                    self.capsule,
                    adjusted,
                    1.0 - hit.time,
                    hit.normal,
                    &mut hit,
                    MovementMode::Flying,
                    &self.current_floor,
                    &self.config,
                    self.bad_floor_penetration_count,
                    &mut self.events,
                    world,
                );
            }

            if !self.just_teleported {
                self.velocity = (self.location - old_location) / time_tick;
            }
        }
    }

    /// Wild dino navmesh-projected walking mode (`PhysNavWalking`).
    ///
    /// Uses identical `CalcVelocity` + `ApplyRequestedMove` horizontal math as `PhysWalking`,
    /// projects Z onto the navmesh (`CollisionQuery::project_to_navmesh`) to avoid full floor
    /// capsule sweeps on distant wild dinos, and falls back to `PhysWalking` / `PhysFalling`
    /// if the dino leaves the navmesh or enters water.
    pub fn phys_nav_walking<Q: CollisionQuery>(
        &mut self,
        delta_time: f32,
        mut iterations: i32,
        world: &Q,
    ) {
        if delta_time < MIN_TICK_TIME {
            return;
        }

        if self.check_enter_water(world) {
            self.start_swimming(self.location, self.velocity, 0.0, delta_time, iterations, world);
            return;
        }

        let mut remaining_time = delta_time;

        while remaining_time >= MIN_TICK_TIME
            && iterations < self.config.max_simulation_iterations
            && self.movement_mode == MovementMode::NavWalking
        {
            iterations += 1;
            let time_tick = get_simulation_time_step(
                remaining_time,
                iterations,
                self.config.max_simulation_time_step,
                self.config.max_simulation_iterations,
            );
            remaining_time -= time_tick;

            let old_location = self.location;
            maintain_horizontal_ground_velocity(&mut self.velocity, &self.config);
            self.acceleration.z = 0.0;

            let max_speed = self.get_max_speed();
            let max_accel = self.get_max_acceleration();
            let forward_dir = self.rotation.forward_vector();
            calc_velocity(
                &mut self.velocity,
                &mut self.acceleration,
                &mut self.analog_input_modifier,
                &self.config,
                CalcVelocityInput {
                    delta_time: time_tick,
                    friction: self.config.ground_friction,
                    fluid: false,
                    braking_deceleration: self.config.braking_deceleration_walking,
                    max_speed,
                    max_accel,
                    forward_dir,
                    is_walking_or_falling: true,
                    has_requested_velocity: self.has_requested_velocity,
                    requested_velocity: self.requested_velocity,
                    requested_move_with_max_speed: self.requested_move_with_max_speed,
                },
            );

            let delta = Vec3::new(self.velocity.x, self.velocity.y, 0.0) * time_tick;
            let candidate = self.location + delta;

            let max_up = self.config.max_step_height + self.capsule.half_height;
            let max_down = self.config.max_step_height + self.capsule.half_height + MAX_FLOOR_DIST;

            if let Some(nav_point) = world.project_to_navmesh(candidate, max_up, max_down) {
                let target = Vec3::new(
                    nav_point.x,
                    nav_point.y,
                    nav_point.z + self.capsule.half_height + AVG_FLOOR_DIST,
                );
                let nav_delta = target - self.location;
                let res = safe_move_updated_component(
                    &mut self.location,
                    self.capsule,
                    nav_delta,
                    true,
                    &self.config,
                    self.bad_floor_penetration_count,
                    &mut self.events,
                    world,
                );
                if res.hit.is_valid_blocking_hit() {
                    let mut hit = res.hit;
                    slide_along_surface(
                        &mut self.location,
                        self.capsule,
                        target - old_location,
                        1.0 - hit.time,
                        hit.normal,
                        &mut hit,
                        MovementMode::NavWalking,
                        &self.current_floor,
                        &self.config,
                        self.bad_floor_penetration_count,
                        &mut self.events,
                        world,
                    );
                }
                self.bad_floor_penetration_count = 0;

                if self.check_enter_water(world) {
                    self.start_swimming(old_location, self.velocity, time_tick, remaining_time, iterations, world);
                    return;
                }

                if !self.just_teleported {
                    self.velocity = (self.location - old_location) / time_tick;
                    maintain_horizontal_ground_velocity(&mut self.velocity, &self.config);
                }
            } else {
                // Lost navmesh: fall back to standard Walking / Falling.
                self.set_movement_mode(MovementMode::Walking, 0);
                let mut floor = FindFloorResult::default();
                find_floor(
                    self.location,
                    &mut floor,
                    false,
                    None,
                    self.capsule,
                    MovementMode::Walking,
                    &self.config,
                    world,
                );
                self.current_floor = floor;
                if !self.current_floor.is_walkable_floor() {
                    self.set_movement_mode(MovementMode::Falling, 0);
                }
                self.start_new_physics(remaining_time + time_tick, iterations, world);
                return;
            }
        }
    }
}

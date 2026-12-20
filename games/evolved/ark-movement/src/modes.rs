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

use crate::types::BoneName;
use crate::collision::CollisionQuery;
use crate::component::CharacterMovement;
use crate::floor::{
    adjust_floor_height, compute_ground_movement_delta, find_floor, is_valid_landing_spot,
    is_walkable, is_walkable_with_volume_z, is_within_edge_tolerance, maintain_horizontal_ground_velocity,
};
use crate::math::{
    AVG_FLOOR_DIST, KINDA_SMALL_NUMBER, MAX_FLOOR_DIST, MIN_TICK_TIME, Rotator, SMALL_NUMBER,
    VERTICAL_SLOPE_NORMAL_Z, Vec3,
};
use crate::slide::{
    apply_impact_physics_forces, compute_slide_vector, get_penetration_adjustment, handle_slope_boosting, resolve_penetration,
    safe_move_updated_component, safe_move_updated_component_with_hit, slide_along_surface, two_wall_adjust,
};
use crate::types::{
    CUSTOM_MOVE_CLIMBING, CUSTOM_MOVE_LADDER, CapsuleShape, FindFloorResult, HitActorKind, HitResult,
    MovementEvent, MovementMode, StepDownResult, WaterVolumeInfo,
};
use crate::velocity::{
    CalcVelocityInput, RequestedMoveContext, boost_air_control, calc_velocity, calc_velocity_with_context,
    falling_lateral_acceleration, get_simulation_time_step, new_fall_velocity,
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
        let side_location = old_location + side_step;
        let sweep = |start, end| {
            if self.capsule.radius > KINDA_SMALL_NUMBER {
                world.sweep_capsule(start, end, self.capsule)
            } else {
                world.line_trace(start, end)
            }
        };
        let hit = sweep(old_location, side_location)
            .filter(|hit| hit.blocking_hit)
            .or_else(|| {
                let down = grav_dir * (self.config.max_step_height + self.config.ledge_check_threshold);
                sweep(side_location, side_location + down)
            });
        hit.is_some_and(|hit| hit.time < 1.0 && is_walkable(&hit, &self.config))
    }

    /// Exact UE 4.5 `UCharacterMovementComponent::GetLedgeMove` (`0x1424c7640` lines 9200-9225).
    ///
    /// Tests the two horizontal vectors perpendicular to `delta` and returns the unnormalized
    /// perpendicular vector `(+delta.y, -delta.x, 0)` or `(-delta.y, +delta.x, 0)` that stays
    /// over a walkable ledge.
    pub fn get_ledge_move<Q: CollisionQuery>(
        &self,
        old_location: Vec3,
        delta: Vec3,
        grav_dir: Vec3,
        world: &Q,
    ) -> Vec3 {
        if delta.size_squared() <= 0.0 {
            return Vec3::ZERO;
        }
        let side = Vec3::new(delta.y, -delta.x, 0.0);
        if self.check_ledge_direction(old_location, side, grav_dir, world) {
            return side;
        }
        let neg_side = -side;
        if self.check_ledge_direction(old_location, neg_side, grav_dir, world) {
            return neg_side;
        }
        Vec3::ZERO
    }

    /// UCharacterMovementComponent::CanStepUp (0x1424d24a0).
    /// Stock `UCharacterMovementComponent::CanStepUp`
    fn can_step_up(&mut self, hit: &HitResult) -> bool {
        hit.is_valid_blocking_hit()
            && self.has_valid_movement_data()
            && self.movement_mode != MovementMode::Falling
            && hit.can_character_step_up
    }

    /// Exact UE 4.5 `UCharacterMovementComponent::StepUp` (`0x1424d2620`).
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
        if !self.can_step_up(in_hit) || self.config.max_step_height <= 0.0 {
            return false;
        }
        let pawn_half_height = self.capsule.half_height;
        let pawn_radius = self.capsule.radius;

        let pawn_initial_floor_base_z = self.location.z - pawn_half_height;
        let initial_impact_z = in_hit.impact_point.z;
        if initial_impact_z > self.location.z + (pawn_half_height - pawn_radius)
            || initial_impact_z <= pawn_initial_floor_base_z
        {
            return false;
        }
        let max_step_height = world.step_height_override(in_hit)
            .filter(|height| *height > 0.0)
            .unwrap_or(self.config.max_step_height);
        let mut step_travel_up_height = max_step_height;
        // StepUp (0x1424d2b09) adds 4.8 to the component's effective step height.
        let step_travel_down_height = max_step_height + MAX_FLOOR_DIST * 2.0;
        let step_side_z = -in_hit.impact_normal.dot(grav_dir);
        let mut pawn_floor_point_z = pawn_initial_floor_base_z;

        if self.movement_mode.is_moving_on_ground(self.config.has_updated_component) && self.current_floor.is_walkable_floor() {
            let floor_dist = self.current_floor.floor_dist;
            step_travel_up_height = (step_travel_up_height - floor_dist.max(0.0)).max(0.0);

            if !self.current_floor.line_trace
                && is_within_edge_tolerance(in_hit.location, in_hit.impact_point, pawn_radius)
            {
                pawn_floor_point_z = self.current_floor.hit_result.impact_point.z;
            } else {
                pawn_floor_point_z -= floor_dist;
            }
        }

        let saved_location = self.location;
        let saved_floor = self.current_floor;

        // 1. Move UP by step_travel_up_height.
        let up_delta = -grav_dir * step_travel_up_height;
        let up_hit = safe_move_updated_component(
            &mut self.location,
            self.capsule,
            up_delta,
            true,
            &self.config,
            self.bad_floor_penetration_count,
            &mut self.events,
            world,
        ).hit;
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
            if up_hit.blocking_hit {
                self.events.push(MovementEvent::SweepHit { stage: "step up impact", hit: up_hit });
                world.on_floor_move_impact(self, &up_hit);
            }

            if sweep_hit.start_penetrating {
                self.location = saved_location;
                self.current_floor = saved_floor;
                return false;
            }

            self.events.push(MovementEvent::SweepHit { stage: "step forward impact", hit: sweep_hit });
            world.on_floor_move_impact(self, &sweep_hit);
            if self.movement_mode == MovementMode::Falling {
                return true;
            }

            let forward_hit_time = sweep_hit.time;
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
            if self.movement_mode == MovementMode::Falling
                || (forward_hit_time == 0.0 && slide_applied == 0.0)
            {
                self.location = saved_location;
                self.current_floor = saved_floor;
                return false;
            }
        }

        // 3. Move DOWN by step_travel_down_height.
        let down_delta = grav_dir * step_travel_down_height;
        let down_res = safe_move_updated_component_with_hit(
            &mut self.location,
            self.capsule,
            down_delta,
            true,
            sweep_hit,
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
            if delta_z > max_step_height {
                self.location = saved_location;
                self.current_floor = saved_floor;
                return false;
            }

            // Exact UE 4.5 (`0x1424d2620` lines 25620-25655): an unwalkable step-down surface
            // is allowed ONLY when moving away from its normal AND not elevated above saved_location.
            if !is_walkable(&down_hit, &self.config) {
                let can_step_on_unwalkable = down_hit.impact_normal.dot(delta) >= 0.0
                    && down_hit.location.z <= saved_location.z;
                if !can_step_on_unwalkable {
                    self.location = saved_location;
                    self.current_floor = saved_floor;
                    return false;
                }
            }

            // Edge tolerance check (`0x1424d2d48..0x1424d2d92`).
            if !is_within_edge_tolerance(down_hit.location, down_hit.impact_point, pawn_radius) {
                self.location = saved_location;
                self.current_floor = saved_floor;
                return false;
            }

            if delta_z > 0.0 && !self.can_step_up(&down_hit) {
                self.location = saved_location;
                self.current_floor = saved_floor;
                return false;
            }

            if out_step_down_result.is_some() {
                step_down_result.floor_result =
                    self.query_walking_floor(step_down_result.floor_result, false, world);
                // Reject stepping up onto a spot with no valid floor when step-up elevated us (`0x1424d2e20..0x1424d2e59`).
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

        self.just_teleported |= !self.config.maintain_horizontal_ground_velocity;
        self.last_step_up_time = self.world_time_secs;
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

        if hit.start_penetrating {
            self.just_teleported = true;
        }
        if !hit.is_valid_blocking_hit() {
            return;
        }

        let mut percent_time_applied = hit.time;
        if hit.time > 0.0 && hit.normal.z > KINDA_SMALL_NUMBER && is_walkable(&hit, &self.config) {
            let initial_percent_remaining = 1.0 - percent_time_applied;
            let ramp = compute_ground_movement_delta(
                delta * initial_percent_remaining,
                &hit,
                false,
                &self.config,
            );
            hit = safe_move_updated_component_with_hit(
                &mut self.location,
                self.capsule,
                ramp,
                true,
                hit,
                &self.config,
                self.bad_floor_penetration_count,
                &mut self.events,
                world,
            ).hit;
            percent_time_applied = (percent_time_applied + hit.time * initial_percent_remaining)
                .clamp(0.0, 1.0);
        }

        if !hit.is_valid_blocking_hit() {
            return;
        }
        let remaining_fraction = 1.0 - percent_time_applied;
        if self.can_step_up(&hit)
            || self.movement_base.is_some_and(|base| world.floor_hit_is_owned_by_base(base, &hit))
        {
            if self.step_up(Vec3::DOWN, delta * remaining_fraction, &hit, out_step_down_result, world) {
                self.just_teleported |= !self.config.maintain_horizontal_ground_velocity;
                return;
            }
        } else if !world.floor_hit_has_component(&hit)
            || world.floor_hit_component_allows_step_up(&hit)
        {
            return;
        }

        self.events.push(MovementEvent::SweepHit { stage: "move along floor impact", hit });
        world.on_floor_move_impact(self, &hit);
        slide_along_surface(
            &mut self.location,
            self.capsule,
            delta,
            remaining_fraction,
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

    /// Exact UE 4.5 + ARK `UCharacterMovementComponent::PhysWalking` (`0x024cac60`).
    /// `APrimalDinoCharacter::WalkingAllowCheckFall` (`0x1406db3d0`) is unported.
    /// The dino path here only reaches the fall check through the independent invalid-floor branch.
    pub fn phys_walking<Q: CollisionQuery>(
        &mut self,
        delta_time: f32,
        mut iterations: i32,
        world: &Q,
    ) {
        if delta_time < MIN_TICK_TIME {
            return;
        }

        if !self.velocity.is_finite() {
            self.velocity = Vec3::ZERO;
        }

        let mut remaining_time = delta_time;
        let mut tried_ledge_move = false;
        // PhysWalking (0x1424cc7e9, 0x1424cc859, 0x1424cc9e6) stores this flag across iterations.
        let mut checked_fall = false;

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
            let old_base_transform = old_base.and_then(|base| world.base_transform(base));
            let old_location = self.location;
            let old_floor = self.current_floor;

            // Ensure horizontal velocity while grounded.
            maintain_horizontal_ground_velocity(&mut self.velocity, &self.config);
            let old_velocity = self.velocity;
            self.acceleration.z = 0.0;

            // Apply acceleration & ground friction (`ExtraFrictionModifier` scale, `0x1424cac60` line 17358).
            let max_speed = self.get_max_speed();
            let max_accel = self.get_max_acceleration();
            let forward_dir = self.rotation.forward_vector();
            let req_ctx = RequestedMoveContext {
                movement_mode: self.movement_mode,
                forward_dir,
                world_time_secs: self.world_time_secs,
                last_landed_time: self.last_landed_time,
            };
            let mut llt = self.last_landed_time;
            calc_velocity_with_context(
                &mut self.velocity,
                &mut self.acceleration,
                &mut self.analog_input_modifier,
                &self.config,
                CalcVelocityInput {
                    delta_time: time_tick,
                    friction: self.config.ground_friction * self.config.character_fluid_friction_scale,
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
                req_ctx,
                Some(&mut llt),
            );
            self.last_landed_time = llt;
            if !self.velocity.is_finite() {
                self.velocity = Vec3::ZERO;
            }

            // ARK `bSlipOffLedges` (`0x1424cac60` lines 17389-17535): push off precarious ledge edges.
            if self.config.slip_off_ledges
                && self.current_floor.blocking_hit
                && self.current_floor.should_slide
                && (self.world_time_secs - self.last_step_up_time) > 0.33
                && (self.world_time_secs - self.last_swim_time) > 1.5
            {
                let push_max = self.config.ledge_slip_push_velocity;
                self.current_ledge_slip_push_velocity = (self.current_ledge_slip_push_velocity
                    + push_max * self.config.ledge_slip_velocity_buildup_multiplier * delta_time)
                    .min(push_max);
                let push_dir = (self.location - self.current_floor.hit_result.impact_point)
                    .safe_normal_2d(SMALL_NUMBER);
                self.velocity += (push_dir * self.current_ledge_slip_push_velocity) * delta_time;
            } else {
                self.current_ledge_slip_push_velocity = 0.0;
            }

            // Compute move delta & check floor if needed (`0x1424cac60` line 17542: `KINDA_SMALL_NUMBER`).
            let move_velocity = self.velocity;
            let delta = move_velocity * time_tick;
            let zero_delta = delta.is_nearly_zero(KINDA_SMALL_NUMBER);
            let mut step_down_result = StepDownResult::default();

            if zero_delta {
                remaining_time = 0.0;
            } else {
                // Move along the current walkable floor (or step up / slide).
                self.move_along_floor(move_velocity, time_tick, Some(&mut step_down_result), world);

                if self.movement_mode == MovementMode::Swimming {
                    if remaining_time >= MIN_TICK_TIME {
                        self.start_swimming(old_location, old_velocity, time_tick, remaining_time, iterations, world);
                    }
                    return;
                }
            }

            // Update floor.
            if step_down_result.computed_floor {
                self.current_floor = step_down_result.floor_result;
            } else {
                self.current_floor = self.query_walking_floor(self.current_floor, zero_delta, world);
            }

            // Ledge check when `CanWalkOffLedges()` is false.
            let check_ledges = !self.can_walk_off_ledges();
            if check_ledges && !self.current_floor.is_walkable_floor() {
                let grav_dir = Vec3::DOWN;
                let new_delta = if tried_ledge_move || !self.has_valid_movement_data() {
                    Vec3::ZERO
                } else {
                    self.get_ledge_move(old_location, delta, grav_dir, world)
                };
                if !new_delta.is_zero() {
                    self.revert_walking_move(old_location, old_base, old_base_transform, old_floor, false, world);
                    tried_ledge_move = true;
                    self.velocity = new_delta / time_tick;
                    remaining_time += time_tick;
                    continue;
                }
                let must_jump = zero_delta || old_base.is_none_or(|base| {
                    !world.movement_base_collision_enabled(base) && world.is_dynamic_base(base)
                });
                if (must_jump || !checked_fall)
                    && self.has_valid_movement_data()
                    && self.check_fall(old_floor, delta, old_location, remaining_time, time_tick, iterations, must_jump, world)
                {
                    return;
                }
                self.revert_walking_move(old_location, old_base, old_base_transform, old_floor, true, world);
                break;
            } else {
                // Adjust floor height & track ARK `BadFloorPenetrationCount` (`0x1424cac60` lines 17712-17726).
                if self.current_floor.is_walkable_floor() {
                    self.bad_floor_penetration_count = 0;
                    if world.should_fall_from_walkable_floor(self, &old_floor) {
                        self.notify_walking_off_ledge(old_floor, world);
                        if self.movement_mode.is_moving_on_ground(self.config.has_updated_component) {
                            self.start_falling(iterations, remaining_time, time_tick, delta, old_location, world);
                        }
                        return;
                    }
                    self.adjust_current_floor_height(world);
                    let floor_base = self.current_floor.hit_result.base_id;
                    if self.movement_base != floor_base {
                        self.set_base(floor_base, BoneName::NONE);
                    }
                } else if self.current_floor.hit_result.start_penetrating && remaining_time <= 0.0 {
                    // Exact ARK order (`0x1424cac60` lines 17712-17726):
                    // resolve penetration FIRST (checking existing `BadFloorPenetrationCount > 10`),
                    // then increment `BadFloorPenetrationCount += 1`.
                    let mut hit = self.current_floor.hit_result;
                    hit.impact_point.z += MAX_FLOOR_DIST;
                    let adj = get_penetration_adjustment(&hit);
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
                    self.bad_floor_penetration_count += 1;
                }

                // Stock `PhysWalking` checks only `IsSwimming()` (`0x024cc6b8`).
                if self.movement_mode == MovementMode::Swimming {
                    if remaining_time >= MIN_TICK_TIME {
                        self.start_swimming(old_location, self.velocity, time_tick, remaining_time, iterations, world);
                    }
                    return;
                }

                // PhysWalking (0x1424cc6c6) also checks a walkable result with a missing component.
                let walkable_floor = self.current_floor.is_walkable_floor();
                let invalid_floor = self.config.always_check_for_invalid_floor
                    && walkable_floor
                    && !world.floor_hit_has_component(&self.current_floor.hit_result)
                    && self.owner_net_role == 3;
                // AShooterCharacter's owner slot +0xd10 returns true (0x1401b65f0).
                // See the PhysWalking port note for the dino owner override.
                if (!walkable_floor || invalid_floor)
                    && !self.current_floor.hit_result.start_penetrating
                    && (!self.config.is_dino || invalid_floor)
                {
                    let must_jump = self.just_teleported || zero_delta || old_base.is_none_or(|base| {
                        !world.movement_base_collision_enabled(base) && world.is_dynamic_base(base)
                    });
                    if (must_jump || !checked_fall)
                        && self.has_valid_movement_data()
                        && self.check_fall(old_floor, delta, old_location, remaining_time, time_tick, iterations, must_jump, world)
                    {
                        return;
                    }
                    checked_fall = true;
                }
            }

            // Recompute actual velocity from displacement (unless teleported).
            if self.movement_mode.is_moving_on_ground(self.config.has_updated_component) && !self.just_teleported && time_tick >= MIN_TICK_TIME {
                let actual_delta = self.location - old_location;
                self.velocity = actual_delta / time_tick;
            }

            // Stop iterating if we didn't make progress.
            if self.location == old_location {
                break;
            }
        }

        if self.movement_mode.is_moving_on_ground(self.config.has_updated_component) {
            maintain_horizontal_ground_velocity(&mut self.velocity, &self.config);
        }
    }

    /// Stock `UCharacterMovementComponent::RevertMove`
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

    /// UCharacterMovementComponent::RevertMove (0x1424c7990).
    fn revert_walking_move<Q: CollisionQuery>(
        &mut self,
        old_location: Vec3,
        old_base: Option<u64>,
        old_base_transform: Option<crate::types::BaseTransform>,
        old_floor: FindFloorResult,
        fail_move: bool,
        world: &Q,
    ) {
        self.location = old_location;
        self.just_teleported = false;
        let base = old_base.filter(|&base| {
            world.base_transform(base).is_some_and(|current| {
                !current.is_dynamic
                    || old_base_transform.is_some_and(|old| current.location == old.location)
            })
        });
        if base.is_some() {
            self.current_floor = old_floor;
        }
        self.set_base(base, BoneName::NONE);
        if fail_move {
            self.velocity = Vec3::ZERO;
            self.acceleration = Vec3::ZERO;
        }
    }

    /// UCharacterMovementComponent::CheckFall (0x1424c7790).
    #[allow(clippy::too_many_arguments)]
    /// Stock `UCharacterMovementComponent::CheckFall`
    fn check_fall<Q: CollisionQuery>(
        &mut self,
        old_floor: FindFloorResult,
        delta: Vec3,
        old_location: Vec3,
        remaining_time: f32,
        time_tick: f32,
        iterations: i32,
        must_jump: bool,
        world: &Q,
    ) -> bool {
        if !must_jump && !self.can_walk_off_ledges() {
            return false;
        }
        self.notify_walking_off_ledge(old_floor, world);
        if self.movement_mode.is_moving_on_ground(self.config.has_updated_component) {
            self.start_falling(iterations, remaining_time, time_tick, delta, old_location, world);
        }
        true
    }

    fn notify_walking_off_ledge<Q: CollisionQuery>(&mut self, old_floor: FindFloorResult, world: &Q) {
        self.events.push(MovementEvent::WalkedOffLedge {
            old_floor_normal: old_floor.hit_result.impact_normal,
            location: self.location,
        });
        world.on_walking_off_ledge(self);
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
        world: &Q,
    ) {
        // Exact UE 4.5 `StartFalling` (`0x1424c7850` lines 24690-24715):
        // uses 3D `delta.size()`, zeroes remaining time when `< KINDA_SMALL_NUMBER`, and zeroes `velocity.z`.
        let desired_dist = delta.size();
        let actual_dist = (self.location - sub_loc).size_2d();
        let rem = if desired_dist < KINDA_SMALL_NUMBER {
            0.0
        } else {
            remaining_time + time_tick * (1.0 - (actual_dist / desired_dist).min(1.0))
        };

        self.velocity.z = 0.0;
        if self.movement_mode.is_moving_on_ground(self.config.has_updated_component) {
            self.set_movement_mode(MovementMode::Falling, 0, world);
        }
        self.start_new_physics(rem, iterations, world);
    }

    /// Exact UE 4.5 + ARK `UCharacterMovementComponent::PhysFalling` (`0x1424c5760`).
    pub fn phys_falling<Q: CollisionQuery>(
        &mut self,
        delta_time: f32,
        mut iterations: i32,
        world: &Q,
    ) {
        if delta_time < MIN_TICK_TIME {
            return;
        }
        // ARK (`0x1424c5760` line 13568): dino with zero gravity skips PhysFalling.
        if self.config.is_dino && self.config.gravity_z() == 0.0 {
            return;
        }

        let fall_acceleration = self.get_falling_lateral_acceleration(delta_time, world);

        let mut remaining_time = delta_time;

        while remaining_time >= MIN_TICK_TIME && iterations < self.config.max_simulation_iterations {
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

            if !self.has_animation_root_motion {
                let mut lateral_accel = fall_acceleration;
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
                        friction: self.config.falling_lateral_friction
                            * self.config.character_fluid_friction_scale,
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
            }

            // Compute gravity for full substep via NewFallVelocity (`0x1424c5760` line 13649:
            // NotifyJumpApex checks `velocity.z <= 0.0` AFTER NewFallVelocity, without splitting dt).
            let gravity = Vec3::new(0.0, 0.0, self.config.gravity_z());
            let new_vel = new_fall_velocity(
                self.velocity,
                gravity,
                time_tick,
                MovementMode::Falling,
                &self.config,
                0.0,
                0.0,
            );

            if self.notify_apex && new_vel.z <= 0.0 {
                self.notify_apex = false;
                self.notify_jump_apex();
            }

            // UE 4.5 midpoint integration (`PhysFalling`):
            // Adjusted = 0.5 * (OldVelocity + NewVelocity) * timeTick
            let adjusted = Vec3::new(
                0.5 * (old_velocity.x + new_vel.x) * time_tick,
                0.5 * (old_velocity.y + new_vel.y) * time_tick,
                0.5 * (old_velocity.z + new_vel.z) * time_tick,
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
            self.just_teleported |= move_res.depenetrated;
            let mut hit = move_res.hit;

            // PhysFalling (0x1424c5760) exempts autonomous bases that allow based characters.
            if hit.time == 0.0 && !hit.start_penetrating
                && !self.movement_base.and_then(|id| world.base_transform(id))
                    .is_some_and(|base| base.is_autonomous_proxy && base.allow_based_characters)
            {
                hit.start_penetrating = true;
                let adj = get_penetration_adjustment(&hit);
                self.just_teleported |= resolve_penetration(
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
            if hit.blocking_hit {
                self.events.push(MovementEvent::SweepHit { stage: "move", hit });
            }
            if !self.config.has_updated_component {
                return;
            }

            let mut sub_time_remaining = (1.0 - hit.time) * time_tick;
            if self.is_swimming() {
                remaining_time += sub_time_remaining;
                if remaining_time >= MIN_TICK_TIME {
                    self.start_swimming(old_location, old_velocity, time_tick, remaining_time, iterations, world);
                }
                return;
            }

            if hit.time < 1.0 {
                if self.is_falling_landing_spot(&hit, world) {
                    self.process_landed(&hit, remaining_time + sub_time_remaining, iterations, world);
                    return;
                }

                // PhysFalling (0x024c5d56): ARK's optional impact deflection.
                if self.config.allow_impact_deflection
                    && self.velocity.size_2d() < 0.001
                    && self.velocity.z < 0.0
                {
                    self.velocity.x = 200.0;
                    self.velocity.z = 120.0;
                }

                let impact_delta = self.velocity * time_tick;
                if !hit.start_penetrating && self.should_check_falling_edge_landing(&hit) {
                    let mut floor = FindFloorResult::default();
                    find_floor(
                        self.location,
                        &mut floor,
                        false,
                        None,
                        self.capsule,
                        MovementMode::Falling,
                        &self.config,
                        world,
                    );
                    if floor.blocking_hit {
                        self.events.push(MovementEvent::SweepHit { stage: "edge floor", hit: floor.hit_result });
                    }
                    if floor.is_walkable_floor() && self.is_falling_landing_spot(&floor.hit_result, world) {
                        self.process_landed(&floor.hit_result, remaining_time + sub_time_remaining, iterations, world);
                        return;
                    }
                }

                self.handle_impact(&hit, world);
                if self.movement_mode != MovementMode::Falling {
                    return;
                }
                let old_hit_normal = hit.normal;
                let old_impact_normal = hit.impact_normal;
                let mut delta = compute_slide_vector(
                    impact_delta,
                    1.0 - hit.time,
                    old_hit_normal,
                    &hit,
                    MovementMode::Falling,
                    self.location,
                    self.capsule,
                    &self.config,
                );
                // PhysFalling writes velocity before testing direction and bPreventSlidingWhileFalling.
                if sub_time_remaining > KINDA_SMALL_NUMBER {
                    self.set_falling_slide_velocity(delta * sub_time_remaining.recip());
                }

                if delta.dot(impact_delta) > 0.0
                    && !self.config.prevent_sliding_while_falling
                    && self.config.has_updated_component
                {
                    hit = self.sweep_falling_slide(delta, "slide", hit, world);
                    if hit.time < 1.0 {
                        sub_time_remaining *= 1.0 - hit.time;
                        if self.is_falling_landing_spot(&hit, world) {
                            self.process_landed(&hit, remaining_time + sub_time_remaining, iterations, world);
                            return;
                        }

                        self.handle_impact(&hit, world);
                        if self.movement_mode != MovementMode::Falling {
                            return;
                        }
                        let first_slide_delta = delta;
                        two_wall_adjust(
                            &mut delta,
                            &hit,
                            old_hit_normal,
                            MovementMode::Falling,
                            &self.current_floor,
                            &self.config,
                        );
                        if delta.z > 0.0 {
                            delta = handle_slope_boosting(
                                delta, first_slide_delta, 1.0 - hit.time, hit.normal, &hit,
                            );
                        }
                        if sub_time_remaining > KINDA_SMALL_NUMBER {
                            self.set_falling_slide_velocity(delta * sub_time_remaining.recip());
                        }

                        let ditch = old_impact_normal.z > 0.0
                            && hit.impact_normal.z > 0.0
                            && delta.z.abs() <= KINDA_SMALL_NUMBER
                            && old_impact_normal.dot(hit.impact_normal) < 0.0;

                        hit = self.sweep_falling_slide(delta, "slide2", hit, world);
                        if hit.time == 0.0 {
                            let mut side = (old_hit_normal + hit.impact_normal).safe_normal_2d(SMALL_NUMBER);
                            if side.x.abs() < KINDA_SMALL_NUMBER && side.y.abs() < KINDA_SMALL_NUMBER {
                                side = Vec3::new(old_hit_normal.y, -old_hit_normal.x, 0.0)
                                    .safe_normal(SMALL_NUMBER);
                            }
                            hit = self.sweep_falling_slide(side, "side step", hit, world);
                        }
                        // PhysFalling (0x024c66bd): the final landing checks walkability
                        // and gives ProcessLanded zero remaining time.
                        if (ditch || self.is_falling_landing_spot(&hit, world) || hit.time == 0.0)
                            && is_walkable(&hit, &self.config)
                        {
                            self.process_landed(&hit, 0.0, iterations, world);
                            return;
                        }

                        // PhysFalling (0x024c66da): escape a virtual ditch on a walkable surface.
                        if self.get_perch_radius_threshold() > 0.0
                            && hit.time == 1.0
                            && old_impact_normal.z >= self.config.walkable_floor_z
                        {
                            let moved = self.location - old_location;
                            if moved.z.abs() <= time_tick * 0.2 && moved.size_squared_2d() <= time_tick * 4.0 {
                                use crate::slide::stock_rand_fraction;
                                let random_x = stock_rand_fraction();
                                self.velocity.x += self.get_max_speed() * 0.25 * (random_x - 0.5);
                                let random_y = stock_rand_fraction();
                                self.velocity.y += self.get_max_speed() * 0.25 * (random_y - 0.5);
                                self.velocity.z = (self.config.jump_z_velocity * 0.25).max(1.0);
                                self.sweep_falling_slide(self.velocity * time_tick, "perch nudge", hit, world);
                            }
                        }
                    }
                }
            }

            // PhysFalling (0x024c6890): clear very small horizontal velocity.
            if self.velocity.size_squared_2d() <= 0.0009999999 {
                self.velocity.x = 0.0;
                self.velocity.y = 0.0;
            }
        }
    }

    /// `UCharacterMovementComponent::GetPerchRadiusThreshold` (`0x1424d2250`).
    fn get_perch_radius_threshold(&self) -> f32 {
        let threshold = self.config.perch_radius_threshold;
        if threshold <= 0.0 { 0.0 } else { threshold }
    }

    /// `UCharacterMovementComponent::GetFallingLateralAcceleration` (`0x1424c5430`).
    fn get_falling_lateral_acceleration<Q: CollisionQuery>(&self, delta_time: f32, world: &Q) -> Vec3 {
        let lateral = Vec3::new(self.acceleration.x, self.acceleration.y, 0.0);
        if !self.has_animation_root_motion && lateral.size_squared_2d() > 0.0 {
            // AShooterCharacter::ModifyAirControl returns the input when unmounted.
            let air_control = self.get_air_control(delta_time, lateral, world);
            return falling_lateral_acceleration(
                lateral, self.velocity, delta_time, &self.config, Some(air_control),
            );
        }
        lateral
    }

    /// `UCharacterMovementComponent::GetAirControl` (`0x1424c5620`).
    fn get_air_control<Q: CollisionQuery>(&self, delta_time: f32, lateral: Vec3, world: &Q) -> f32 {
        let mut air_control = self.config.air_control;
        if air_control > 0.0 {
            air_control = boost_air_control(air_control, self.velocity, &self.config);
            if air_control > 0.0
                && let Some(hit) = self.find_air_control_impact(delta_time, air_control, lateral, world)
            {
                return self.limit_air_control(air_control, &hit, world);
            }
        }
        air_control
    }

    /// `UCharacterMovementComponent::FindAirControlImpact` (`0x1424c69f0`).
    fn find_air_control_impact<Q: CollisionQuery>(
        &self, delta_time: f32, air_control: f32, lateral: Vec3, world: &Q,
    ) -> Option<HitResult> {
        let time = delta_time.max(0.05);
        let mut acceleration = lateral.safe_normal(SMALL_NUMBER) * (self.get_max_acceleration() * air_control);
        acceleration.z += self.config.gravity_z();
        let delta = (acceleration * time + self.velocity) * time;
        if delta.is_zero() {
            return None;
        }
        let end = self.location + delta;
        if self.capsule.radius > KINDA_SMALL_NUMBER {
            world.sweep_capsule(self.location, end, self.capsule)
        } else {
            world.penetration_line_trace(self.location, end)
        }
    }

    /// `UCharacterMovementComponent::LimitAirControl` (`0x1424c7030`).
    fn limit_air_control<Q: CollisionQuery>(&self, air_control: f32, hit: &HitResult, world: &Q) -> f32 {
        if hit.blocking_hit && !is_valid_landing_spot(hit.location, hit, self.capsule, &self.config, world) {
            return 0.0;
        }
        air_control
    }

    /// UCharacterMovementComponent::IsSwimming (0x1424be170).
    /// Stock `UCharacterMovementComponent::IsSwimming`
    pub fn is_swimming(&self) -> bool {
        self.config.has_updated_component && self.movement_mode == MovementMode::Swimming
    }

    fn set_falling_slide_velocity(&mut self, slide_velocity: Vec3) {
        if self.has_animation_root_motion {
            self.velocity.z = slide_velocity.z;
        } else {
            self.velocity = slide_velocity;
        }
    }

    /// `UCharacterMovementComponent::NotifyJumpApex` (`0x1424c5410`).
    fn notify_jump_apex(&mut self) {
        // AShooterCharacter slot +0xd40 is the empty function at 0x1401bcbb0.
        // Record its dispatch for offline observers.
        self.events.push(MovementEvent::JumpApexReached { location: self.location });
    }

    /// `UShooterCharacterMovement::HandleImpact` (`0x140bb8710`).
    fn handle_impact<Q: CollisionQuery>(&mut self, hit: &HitResult, world: &Q) {
        // The offline survivor has no dino AI controller.
        self.character_movement_handle_impact(hit, world);
    }

    /// `UCharacterMovementComponent::HandleImpact` (`0x1424d2fb0`).
    fn character_movement_handle_impact<Q: CollisionQuery>(&mut self, hit: &HitResult, world: &Q) {
        // The survivor's MoveBlocked callback folds to the empty function at 0x1401bcbb0.
        if hit.actor_kind == HitActorKind::Character {
            self.notify_bumped_pawn();
        }
        if self.config.enable_physics_interaction {
            let mut impact_acceleration = self.acceleration;
            if self.movement_mode == MovementMode::Falling {
                impact_acceleration.z += self.config.gravity_z();
            }
            apply_impact_physics_forces(
                hit, impact_acceleration, self.velocity, self.get_max_speed(), &self.config, world,
            );
        }
    }

    /// `UCharacterMovementComponent::NotifyBumpedPawn` (`0x1424bf770`).
    fn notify_bumped_pawn(&mut self) {
        self.avoidance_lock_timer = 0.0;
    }

    /// UCharacterMovementComponent::ShouldCheckForValidLandingSpot (0x1424d20c0).
    /// The owner AllowMovementMode(Walking) veto is unported.
    fn should_check_falling_edge_landing(&self, hit: &HitResult) -> bool {
        let normal_difference = hit.normal - hit.impact_normal;
        hit.normal.z > KINDA_SMALL_NUMBER
            && (normal_difference.x.abs() >= KINDA_SMALL_NUMBER
                || normal_difference.y.abs() >= KINDA_SMALL_NUMBER
                || normal_difference.z.abs() >= KINDA_SMALL_NUMBER)
            && is_within_edge_tolerance(self.location, hit.impact_point, self.capsule.radius)
    }

    fn is_falling_landing_spot<Q: CollisionQuery>(&self, hit: &HitResult, world: &Q) -> bool {
        // IsValidLandingSpot re-tests IsWalkable on the original hit after FindFloor.
        is_valid_landing_spot(self.location, hit, self.capsule, &self.config, world)
    }

    fn sweep_falling_slide<Q: CollisionQuery>(
        &mut self,
        delta: Vec3,
        stage: &'static str,
        incoming_hit: HitResult,
        world: &Q,
    ) -> HitResult {
        let swept = safe_move_updated_component_with_hit(
            &mut self.location,
            self.capsule,
            delta,
            true,
            incoming_hit,
            &self.config,
            self.bad_floor_penetration_count,
            &mut self.events,
            world,
        );
        self.just_teleported |= swept.depenetrated;
        let hit = swept.hit;
        if hit.blocking_hit {
            self.events.push(MovementEvent::SweepHit { stage, hit });
        }
        hit
    }

    /// UCharacterMovementComponent::OnMovementModeChanged (0x1424b4030).
    pub(crate) fn on_movement_mode_changed<Q: CollisionQuery>(&mut self, world: &Q) {
        if self.movement_mode == MovementMode::Walking {
            self.crouch_maintains_base_location = true;
            self.velocity.z = 0.0;
            // The comparison at 0x1424b40de reads CharacterOwner->Role (+0x130).
            // It does not read the previous movement mode held in r15.
            if self.owner_creation_time.is_none_or(|created| created < self.world_time_secs)
                && (self.owner_net_role > 1 || !self.velocity.is_zero())
            {
                if self.owner_net_role == 1 {
                    self.prevent_physics_mode_change = true;
                }
                self.current_floor = self.query_walking_floor(self.current_floor, false, world);
                self.adjust_current_floor_height(world);
                self.set_base(self.current_floor.hit_result.base_id, BoneName::NONE);
                self.prevent_physics_mode_change = false;
            }
        } else {
            self.current_floor.clear();
            self.crouch_maintains_base_location = false;
            if self.movement_mode == MovementMode::Falling {
                if let Some(base) = self.movement_base {
                    self.velocity += world.imparted_movement_base_velocity(base);
                }
            }
            self.set_base(None, BoneName::NONE);
            if self.movement_mode == MovementMode::None {
                self.velocity = Vec3::ZERO;
                self.acceleration = Vec3::ZERO;
            }
        }
    }

    fn adjust_current_floor_height<Q: CollisionQuery>(&mut self, world: &Q) {
        if let Some(just_teleported) = adjust_floor_height(
            &mut self.location,
            &mut self.current_floor,
            self.capsule,
            &self.config,
            self.bad_floor_penetration_count,
            &mut self.events,
            world,
        ) {
            self.just_teleported = just_teleported;
        }
    }

    /// `UCharacterMovementComponent::ProcessLanded` (`0x1424cd090`).
    /// The owner AllowMovementMode(Walking) veto is unported.
    pub fn process_landed<Q: CollisionQuery>(
        &mut self,
        hit: &HitResult,
        remaining_time: f32,
        iterations: i32,
        world: &Q,
    ) {
        let impact_vel_z = self.velocity.z;
        self.events.push(MovementEvent::Landed {
            hit: *hit,
            impact_velocity_z: impact_vel_z,
        });

        if self.movement_mode == MovementMode::Falling {
            self.last_landed_time = self.world_time_secs;
            self.set_post_landed_physics(hit, world);
        }
        self.start_new_physics(remaining_time, iterations, world);
    }

    /// `UCharacterMovementComponent::SetPostLandedPhysics` (`0x1424cd160`).
    fn set_post_landed_physics<Q: CollisionQuery>(&mut self, hit: &HitResult, world: &Q) {
        if world.water_volume_at(self.location, self.capsule).is_some()
            && self.config.can_swim
            && self.check_enter_water(world)
        {
            self.set_movement_mode(self.config.default_water_movement_mode, 0, world);
            return;
        }
        let impact_velocity = self.velocity;
        let impact_acceleration = self.acceleration + Vec3::new(0.0, 0.0, self.config.gravity_z());
        // SetMovementMode dispatches OnMovementModeChanged, which finds the walking floor.
        self.set_movement_mode(MovementMode::Walking, 0, world);
        apply_impact_physics_forces(
            hit, impact_acceleration, impact_velocity, self.get_max_speed(), &self.config, world,
        );
    }

    /// Stock `UCharacterMovementComponent::ImmersionDepth`
    pub fn immersion_depth<Q: CollisionQuery>(&self, world: &Q) -> f32 {
        self.immersion_depth_with_trace(false, world)
    }

    /// `UCharacterMovementComponent::ImmersionDepth` (`0x1424bce20`).
    fn immersion_depth_with_trace<Q: CollisionQuery>(&self, trace_volume: bool, world: &Q) -> f32 {
        let Some(mut water) = world.water_volume_at(self.location, self.capsule) else {
            return 0.0;
        };
        let half_height = self.capsule.half_height;
        if let Some((center, component_radius, volume_radius)) = water.sphere {
            let distance = (self.location - center).size();
            if distance <= component_radius {
                if distance <= half_height * 2.0 {
                    return 1.0;
                }
                if distance > volume_radius {
                    return 0.0;
                }
                return 1.0 - ((distance - 30.0) * 0.05) / (volume_radius - 30.0);
            }
        }
        if water.passthrough_immersion_depth
            && let Some(underlying) = world.underlying_water_volume(water.volume_id, self.location)
        {
            water = underlying;
        }
        if half_height == 0.0 || self.config.buoyancy == 0.0 {
            return 1.0;
        }

        let mut plane_offset = 0.0;
        if self.config.prevent_water_surface_hopping {
            plane_offset = self.config.prevent_water_hopping_plane_offset;
            if plane_offset < 0.0 {
                plane_offset = 0.0;
            }
        }
        if !trace_volume && !water.dynamic_water_volume {
            let water_top = water.surface_z + plane_offset;
            let capsule_bottom = self.location.z - half_height;
            if water_top < capsule_bottom {
                return 0.0;
            }
            return (water_top - capsule_bottom) / (half_height * 2.0);
        }

        let start = self.location + Vec3::UP * (half_height - plane_offset);
        let end = self.location - Vec3::UP * (half_height + plane_offset);
        if water.physics_on_contact {
            let high = self.location + Vec3::UP * 5000.0;
            let low = self.location - Vec3::UP * 5000.0;
            let probe = CapsuleShape::new(self.capsule.radius * 1.2, half_height);
            let inward = world.sweep_water_brush(water.volume_id, high, low, probe)
                .map_or(Vec3::ZERO, |hit| (hit - self.location).safe_normal_2d(SMALL_NUMBER));
            for distance in [1.0, 5.0, 200.0] {
                let offset = inward * distance;
                if let Some(time) = world.trace_water_brush(water.volume_id, start + offset, end + offset) {
                    return 1.0 - time;
                }
            }
            return 0.0;
        }

        1.0 - world.trace_water_brush(water.volume_id, start, end).unwrap_or(1.0)
    }

    /// APrimalCharacter::IsSubmerged compares immersion strictly against
    /// the pawn threshold. A survivor can wade with its centre underwater.
    #[inline]
    pub fn check_enter_water<Q: CollisionQuery>(&self, world: &Q) -> bool {
        if self.config.prevent_entering_water {
            return false;
        }
        self.immersion_depth(world) > self.config.water_submerged_depth_threshold
    }

    /// `UCharacterMovementComponent::PhysicsVolumeChanged` (`0x1424cea00`).
    fn physics_volume_changed<Q: CollisionQuery>(
        &mut self,
        previous: Option<WaterVolumeInfo>,
        current: Option<WaterVolumeInfo>,
        world: &Q,
    ) {
        // CharacterMovement represents an existing owner. Simulated proxies skip this callback.
        if !self.has_valid_swim_data() || self.owner_net_role <= 1 {
            return;
        }

        if let Some(water) = current {
            if !self.is_swimming() && self.is_owner_submerged(water, false, world) {
                self.set_movement_mode(self.config.default_water_movement_mode, 0, world);
                self.events.push(MovementEvent::EnteredWater { surface_z: water.surface_z });
            }
        } else if self.is_swimming()
            && !self.prevents_exiting_water()
        {
            self.set_movement_mode(MovementMode::Falling, 0, world);
            self.events.push(MovementEvent::ExitedWater {
                surface_z: previous.map(|water| water.surface_z),
            });
            if self.acceleration.z > 0.0
                && let Some(view) = self.should_jump_out_of_water()
                && view.dot(self.acceleration) > 0.0
                && let Some(jump_direction) = self.check_water_jump(view, world)
            {
                self.do_water_jump(jump_direction, 0, world);
                self.velocity.z = self.config.out_of_water_z;
            }
        }
    }

    /// Swimming subset of UCharacterMovementComponent::HasValidData (0x1424b3090).
    /// The character owner exists by construction. Native component transform diagnostics are unported.
    fn has_valid_swim_data(&mut self) -> bool {
        if !self.config.has_updated_component {
            return false;
        }
        if !self.velocity.is_finite() {
            self.velocity = Vec3::ZERO;
            return false;
        }
        true
    }

    fn prevents_exiting_water(&self) -> bool {
        // AShooterCharacter's +0xe68 virtual returns false (0x1401b5330).
        self.config.prevent_exiting_water || self.config.force_prevent_exiting_water
    }

    /// `UCharacterMovementComponent::ShouldJumpOutOfWater` (`0x1424cec10`).
    fn should_jump_out_of_water(&self) -> Option<Vec3> {
        if self.velocity.z > 0.0
            && Rotator::normalize_axis(self.rotation.pitch) > self.config.jump_out_of_water_pitch
        {
            Some(self.rotation.forward_vector())
        } else {
            None
        }
    }

    /// `AShooterCharacter::IsUsingClimbingPick` (`0x140b9fc10`).
    fn is_using_climbing_pick(&self) -> bool {
        self.swimming_owner.current_weapon_is_climbing_pick == Some(true)
    }

    /// `AShooterCharacter::UpdateSwimmingState` (`0x140b859f0`).
    pub fn update_swimming_state<Q: CollisionQuery>(&mut self, world: &Q) {
        if !self.swimming_owner.is_riding
            && !self.swimming_owner.is_on_seating_structure
            && !self.swimming_owner.is_climbing
            && !self.is_using_climbing_pick()
        {
            self.update_primal_swimming_state(world);
        }
    }

    /// `APrimalCharacter::UpdateSwimmingState` (`0x1404ebb30`).
    fn update_primal_swimming_state<Q: CollisionQuery>(&mut self, world: &Q) {
        let submerged_mode = self.config.submerged_water_movement_mode;
        let unsubmerged_mode = self.config.unsubmerged_water_movement_mode;
        if unsubmerged_mode == submerged_mode || !self.swimming_owner.conscious {
            return;
        }
        let Some(water) = world.water_volume_at(self.location, self.capsule) else {
            if self.swimming_owner.use_zero_gravity_wander {
                self.swimming_owner.last_time_submerged = self.world_time_secs;
                self.swimming_owner.last_submerged_check_location = self.location;
                self.swimming_owner.last_checked_submerged_full = true;
            }
            return;
        };
        if !self.is_owner_submerged(water, true, world) {
            if self.movement_mode == submerged_mode {
                self.set_movement_mode(unsubmerged_mode, 0, world);
                self.events.push(MovementEvent::ExitedWater { surface_z: Some(water.surface_z) });
                if self.swimming_owner.is_locally_controlled
                    && self.acceleration.z > 0.0
                    && let Some(view) = self.should_jump_out_of_water()
                    && view.dot(self.acceleration) > 0.0
                    && let Some(direction) = self.check_water_jump(view, world)
                {
                    let flags = if self.last_water_check_is_raft { 3 } else { 1 };
                    self.do_water_jump(direction, flags, world);
                }
            }
        } else {
            self.swimming_owner.last_time_submerged = self.world_time_secs;
            if self.underwater_walking_toggled() && self.movement_mode == submerged_mode {
                self.set_movement_mode(unsubmerged_mode, 0, world);
            } else if self.movement_mode != submerged_mode {
                // AShooterCharacter's virtual at +0x860 returns false (0x1401b5330).
                self.set_movement_mode(submerged_mode, 0, world);
                self.events.push(MovementEvent::EnteredWater { surface_z: water.surface_z });
            }
        }
    }

    fn underwater_walking_toggled(&self) -> bool {
        self.swimming_owner.can_underwater_walk && self.swimming_owner.underwater_walking_enabled
            && self.swimming_owner.underwater_walking_toggled_on
    }

    fn is_owner_submerged<Q: CollisionQuery>(&self, water: WaterVolumeInfo, full: bool, world: &Q) -> bool {
        // The on-foot survivor does not use the flyer's fast/full selection or a passenger's location.
        if self.swimming_owner.can_ignore_water {
            return false;
        }
        if water.prevent_water_submersion {
            return false;
        }
        if !self.swimming_owner.allow_full_submerged_check || !full {
            if self.movement_mode == self.config.submerged_water_movement_mode {
                return true;
            }
            if !self.underwater_walking_toggled() || !self.swimming_owner.allow_full_submerged_check {
                return false;
            }
        }
        let threshold = if self.is_prone {
            self.config.prone_water_submerged_depth_threshold
        } else {
            self.config.water_submerged_depth_threshold
        };
        self.immersion_depth(world) > threshold && !self.swimming_owner.inside_vacuum_sealed_space
    }

    /// `UCharacterMovementComponent::StartSwimming` (`0x1424c3c50`).
    #[allow(clippy::too_many_arguments)]
    pub fn start_swimming<Q: CollisionQuery>(
        &mut self,
        old_location: Vec3,
        old_velocity: Vec3,
        time_tick: f32,
        mut remaining_time: f32,
        iterations: i32,
        world: &Q,
    ) {
        if time_tick < MIN_TICK_TIME {
            return;
        }
        if !self.has_root_motion && !self.just_teleported {
            self.velocity = (self.location - old_location) * time_tick.recip() * 2.0 - old_velocity;
            // The stock terminal-speed path computes an inverse square root
            // and never writes a scaled result back (0x1424c3e83..0x1424c3ea3).
        }

        let water_line = self.find_water_line(self.location, old_location, world);
        if water_line != self.location {
            let total_distance = (self.location - old_location).size();
            let pull_delta = water_line - self.location;
            if total_distance > KINDA_SMALL_NUMBER {
                remaining_time += pull_delta.size() * time_tick / total_distance;
            }
            self.safe_swim_move(pull_delta, world);
        }

        if !self.has_root_motion && self.velocity.z > -160.0 && self.velocity.z < 0.0 {
            self.velocity.z = -80.0 - self.velocity.size_2d() * 0.7;
        }

        if remaining_time >= MIN_TICK_TIME && iterations < self.config.max_simulation_iterations {
            self.phys_swimming(remaining_time, iterations, world);
        }
    }

    /// `UShooterCharacterMovement::CheckWaterJump` (`0x140bbed40`).
    pub fn check_water_jump<Q: CollisionQuery>(&mut self, check_dir: Vec3, world: &Q) -> Option<Vec3> {
        self.last_water_check_is_raft = false;
        // The AShooterCharacter owner virtual at +0x870 returns true (0x1401e84f0).
        if let Some((eyes, view_rotation)) = self.water_jump_view {
            let view = view_rotation.forward_vector();
            if let Some(raft_location) = world.sweep_water_jump_raft(eyes, eyes + view * 100.0, 100.0, 0x12002000) {
                let mut direction = self.location - raft_location;
                direction.z = 0.0;
                if direction.size_squared() > SMALL_NUMBER {
                    direction = direction.safe_normal(SMALL_NUMBER);
                }
                let mut approach = if self.velocity.size_2d() > 0.1 { self.velocity } else { view };
                approach.z = 0.0;
                if approach.size_squared() > SMALL_NUMBER {
                    approach = approach.safe_normal(SMALL_NUMBER);
                }
                if direction.dot(-approach) > 0.0 {
                    self.last_water_check_is_raft = true;
                    return Some(direction);
                }
            }
        }
        self.check_water_jump_base(check_dir, world)
    }

    /// `UCharacterMovementComponent::CheckWaterJump` (`0x1424ceda0`).
    fn check_water_jump_base<Q: CollisionQuery>(&mut self, check_dir: Vec3, world: &Q) -> Option<Vec3> {
        if !self.has_valid_swim_data() {
            return None;
        }
        let direction = check_dir.safe_normal_2d(SMALL_NUMBER);
        let check_end = self.location + direction * (self.capsule.radius * 1.2);
        let first_hit = if self.capsule.radius > KINDA_SMALL_NUMBER {
            world.sweep_capsule(self.location, check_end, self.capsule)
        } else {
            world.water_jump_line_trace(check_end, self.location)
        }?;
        if first_hit.actor_kind == HitActorKind::Character {
            return None;
        }
        let wall_normal = -first_hit.impact_normal;
        let elevated_z = self
            .capsule
            .half_height
            .max(self.config.max_out_of_water_step_height);
        let start = self.location + Vec3::new(0.0, 0.0, elevated_z);
        let end = start + wall_normal * (self.capsule.radius * 3.2);
        match world.water_jump_line_trace(start, end) {
            None => Some(wall_normal),
            Some(top_hit) if is_walkable_with_volume_z(
                &top_hit, &self.config, world.physics_volume_walkable_floor_z(self.location),
            ) => Some(wall_normal),
            Some(_) => None,
        }
    }

    /// `UCharacterMovementComponent::FindWaterLine` (`0x1424c4e30`).
    pub fn find_water_line<Q: CollisionQuery>(&self, in_water: Vec3, out_of_water: Vec3, world: &Q) -> Vec3 {
        let Some((hit, volume_id)) = world.first_water_volume_hit(out_of_water, in_water) else {
            return out_of_water;
        };
        let direction = (in_water - out_of_water).safe_normal(SMALL_NUMBER);
        let current = world.water_volume_at(self.location, self.capsule);
        if current.is_some_and(|water| water.volume_id == volume_id) {
            hit + direction * 0.1
        } else {
            hit - direction * 0.1
        }
    }

    /// `UCharacterMovementComponent::Swim` (`0x1424c4210`).
    fn swim<Q: CollisionQuery>(&mut self, delta: Vec3, world: &Q) -> (HitResult, f32) {
        if !self.config.prevent_water_surface_hopping && delta.x == 0.0 && delta.y == 0.0 {
            return (HitResult::default(), 0.0);
        }

        let old_location = self.location;
        let old_base = self.movement_base;
        // RevertMove (0x1424c7990) restores against the base's saved location.
        let old_base_transform = old_base.and_then(|base| world.base_transform(base));
        let old_floor = self.current_floor;
        let mut adjusted = delta;
        if self.config.prevent_water_surface_hopping && adjusted.z > 0.0
            && let Some(water) = world.water_volume_at(old_location, self.capsule)
            && !water.passthrough_immersion_depth
        {
            let half_height = self.capsule.half_height;
            let threshold = self.config.water_submerged_depth_threshold;
            let mut start = old_location;
            start.z += (threshold * half_height * 2.0 - half_height)
                - self.config.prevent_water_hopping_plane_offset;
            let end = start + adjusted;
            let probe = end + Vec3::UP * (half_height * 0.2);
            if !world.water_volume_contains(water.volume_id, probe) {
                let distance_to_surface = water.surface_z - start.z;
                if distance_to_surface > 0.0 && end.z > water.surface_z {
                    let time = distance_to_surface / (end.z - start.z);
                    let direction = delta.safe_normal(SMALL_NUMBER);
                    let intersection = start + (end - start) * time - direction * 0.1;
                    let remaining = delta.size() - (intersection - start).size();
                    let along_surface = direction * remaining;
                    adjusted = intersection + Vec3::new(along_surface.x, along_surface.y, 0.0) - start;
                    if water.dynamic_water_volume {
                        adjusted.z = 0.0;
                    }
                    self.prevent_water_hopping_last_time_at_surface = self.world_time_secs;
                }
                if distance_to_surface < 0.0 {
                    if adjusted.z > 0.0 {
                        adjusted.z = -adjusted.z;
                    }
                    if adjusted.z > -9.8 {
                        adjusted.z = -9.8;
                    }
                    if water.dynamic_water_volume {
                        adjusted.z = 0.0;
                    }
                    self.prevent_water_hopping_last_time_at_surface = self.world_time_secs;
                }
            }
        }

        let (mut hit, current_water) = self.safe_swim_move(adjusted, world);
        if hit.blocking_hit {
            self.events.push(MovementEvent::SweepHit { stage: "swim", hit });
        }
        let mut air_fraction = 0.0;
        if current_water.is_none() {
            if self.prevents_exiting_water() {
                self.revert_walking_move(old_location, old_base, old_base_transform, old_floor, true, world);
                return (hit, 0.0);
            }
            let water_line = self.find_water_line(old_location, self.location, world);
            let delta_length = delta.size();
            if water_line != self.location && delta_length > KINDA_SMALL_NUMBER {
                let return_delta = water_line - self.location;
                air_fraction = return_delta.size() / delta_length;
                if (self.location - old_location).dot(return_delta) > 0.0 {
                    air_fraction = 0.0;
                }
                (hit, _) = self.safe_swim_move(return_delta, world);
            }
        }
        (hit, air_fraction)
    }

    fn safe_swim_move<Q: CollisionQuery>(&mut self, delta: Vec3, world: &Q) -> (HitResult, Option<WaterVolumeInfo>) {
        let previous = world.water_volume_at(self.location, self.capsule);
        let hit = safe_move_updated_component(
            &mut self.location,
            self.capsule,
            delta,
            true,
            &self.config,
            self.bad_floor_penetration_count,
            &mut self.events,
            world,
        ).hit;
        let current = self.update_swim_physics_volume(previous, world);
        (hit, current)
    }

    fn update_swim_physics_volume<Q: CollisionQuery>(
        &mut self, previous: Option<WaterVolumeInfo>, world: &Q,
    ) -> Option<WaterVolumeInfo> {
        let current = world.water_volume_at(self.location, self.capsule);
        if previous.map(|volume| volume.volume_id) != current.map(|volume| volume.volume_id) {
            self.physics_volume_changed(previous, current, world);
        }
        current
    }

    // PhysSwimming's authority-only overlap and push block at 0x1424c28f8..0x1424c331c.
    fn apply_swimming_push<Q: CollisionQuery>(&mut self, delta_time: f32, world: &Q) {
        let owner = &self.swimming_owner;
        if (!owner.can_be_pushed || !owner.allows_character_push)
            && owner.force_big_pushing_time <= self.world_time_secs
        {
            return;
        }
        if self.movement_base.and_then(|id| world.base_transform(id)).is_some_and(|base| base.is_dynamic) {
            return;
        }

        let shape = CapsuleShape::new(self.capsule.radius - 0.15, self.capsule.half_height - 0.15);
        let location = self.location;
        for pusher in world.swim_push_overlaps(location, shape) {
            if !pusher.can_push_others || (!self.swimming_owner.can_be_pushed && !pusher.is_big_pusher)
                || pusher.is_ignored || !pusher.allows_push
            {
                continue;
            }
            self.events.push(MovementEvent::SwimmingBumped { actor: pusher.actor });
            let mut away = pusher.location - location;
            away.z = 0.0;
            if away.size_squared() > SMALL_NUMBER {
                away = away.safe_normal(SMALL_NUMBER);
            }
            let direction = Vec3::new(-away.x, -away.y, 10.0);
            let Some(spot) = world.find_swim_push_spot(location, direction, shape) else {
                continue;
            };
            let offset = spot - location;
            let distance = offset.size();
            let mut push = offset.safe_normal(SMALL_NUMBER) * (self.config.max_walk_speed * 2.0 * delta_time);
            if distance < KINDA_SMALL_NUMBER {
                push = Vec3::ZERO;
            } else if push.size_squared() > distance * distance {
                push = push.safe_normal(SMALL_NUMBER) * distance;
            }
            let previous = world.water_volume_at(self.location, self.capsule);
            self.location += push;
            self.update_swim_physics_volume(previous, world);
            self.safe_swim_move(Vec3::DOWN * 10.0, world);
            self.events.push(MovementEvent::SwimmingPushed { actor: pusher.actor });
            break;
        }
    }

    /// `UCharacterMovementComponent::PhysSwimming` (`0x1424c28a0`).
    /// Friction from a non-water physics volume is unported.
    pub fn phys_swimming<Q: CollisionQuery>(
        &mut self,
        delta_time: f32,
        mut iterations: i32,
        world: &Q,
    ) {
        if delta_time < MIN_TICK_TIME {
            return;
        }

        self.apply_swimming_push(delta_time, world);
        let depth = self.immersion_depth_with_trace(true, world);
        let mut net_buoyancy = self.config.buoyancy * depth;
        if !self.has_root_motion && self.velocity.z > 0.5 * self.get_max_speed() && net_buoyancy != 0.0 {
            self.velocity.z *= depth;
        }

        let mut remaining_time = delta_time;

        loop {
            if remaining_time < MIN_TICK_TIME || iterations >= self.config.max_simulation_iterations {
                return;
            }
            iterations += 1;
            self.just_teleported = false;
            let time_tick = get_simulation_time_step(
                remaining_time,
                iterations,
                self.config.max_simulation_time_step,
                self.config.max_simulation_iterations,
            );
            remaining_time -= time_tick;

            let mut old_location = self.location;
            let step_water = world.water_volume_at(old_location, self.capsule);
            if !self.has_root_motion {
                let Some(volume) = step_water else {
                    return;
                };
                let friction = volume.fluid_friction * 0.5 * depth * self.config.character_fluid_friction_scale;
                if let Some(override_acceleration) = self.swimming_owner.override_swimming_acceleration {
                    override_acceleration(&mut self.acceleration, time_tick);
                }

                let max_speed = self.get_max_speed();
                let max_accel = self.get_max_acceleration();
                let forward_dir = self.rotation.forward_vector();
                let req_ctx = RequestedMoveContext {
                    movement_mode: MovementMode::Swimming,
                    forward_dir,
                    world_time_secs: self.world_time_secs,
                    last_landed_time: self.last_landed_time,
                };
                calc_velocity_with_context(
                    &mut self.velocity,
                    &mut self.acceleration,
                    &mut self.analog_input_modifier,
                    &self.config,
                    CalcVelocityInput {
                        delta_time: time_tick,
                        friction,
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
                    req_ctx,
                    Some(&mut self.last_landed_time),
                );
                if let Some(override_buoyancy) = self.swimming_owner.override_swimming_buoyancy {
                    let mut buoyancy = self.config.buoyancy;
                    override_buoyancy(&mut buoyancy, depth, time_tick);
                    net_buoyancy = buoyancy * depth;
                }
                let gravity = Vec3::UP * self.config.gravity_z();
                if let Some(override_velocity) = self.swimming_owner.override_swimming_velocity {
                    override_velocity(&mut self.velocity, gravity, friction, net_buoyancy, time_tick);
                } else if let Some(override_fall) = self.swimming_owner.override_new_fall_velocity {
                    override_fall(&mut self.velocity, gravity, time_tick);
                } else {
                    self.velocity.z += gravity.z * time_tick * (1.0 - net_buoyancy);
                }
            }

            // `PhysSwimming` applies bPreventEnteringWater after gravity on each step.
            if self.config.prevent_entering_water && step_water.is_some() {
                if depth < 0.3 && self.velocity.z < 0.0 {
                    self.velocity.z = 0.0;
                } else if depth > 0.3 {
                    self.velocity.z = self.get_max_speed() * depth;
                }
            }

            let delta = self.velocity * time_tick;
            let (mut hit, air_fraction) = self.swim(delta, world);
            let air_time = air_fraction * time_tick;
            self.last_swim_time = self.world_time_secs;

            if !self.is_swimming() {
                self.start_new_physics(air_time, iterations, world);
                return;
            }

            if hit.time < 1.0 {
                // Swim `StepUp` onto shallow shore (`0x1424c28a0` lines 16595-16632).
                let mut stepped_up = false;
                if hit.impact_normal.z.abs() < 0.2 && hit.can_character_step_up {
                    let vel_dir = self.velocity.safe_normal(SMALL_NUMBER);
                    let neg_vz = -vel_dir.z;
                    if neg_vz > -0.2 && neg_vz < 0.5 {
                        let pre_step_z = self.location.z;
                        let pre_step_velocity = self.velocity;
                        self.velocity.z = 1.0;
                        let previous_water = world.water_volume_at(self.location, self.capsule);
                        stepped_up = self.step_up(
                            Vec3::DOWN,
                            delta * (1.0 - hit.time),
                            &hit,
                            None,
                            world,
                        );
                        self.update_swim_physics_volume(previous_water, world);
                        if stepped_up {
                            if !self.is_swimming() {
                                self.start_new_physics(air_time, iterations, world);
                                return;
                            }
                            // `UCharacterMovementComponent::PhysSwimming` (`0x1424c28a0` line 16627):
                            // shift `OldLocation.Z` by the step-up delta so recomputed velocity
                            // doesn't turn a shore step into an upward launch.
                            old_location.z = (old_location.z - pre_step_z) + self.location.z;
                        }
                        self.velocity = pre_step_velocity;
                    }
                }

                if !stepped_up {
                    let prev_hit_time = hit.time;
                    let previous_water = world.water_volume_at(self.location, self.capsule);
                    slide_along_surface(
                        &mut self.location,
                        self.capsule,
                        delta,
                        1.0 - prev_hit_time,
                        hit.normal,
                        &mut hit,
                        MovementMode::Swimming,
                        &self.current_floor,
                        &self.config,
                        self.bad_floor_penetration_count,
                        &mut self.events,
                        world,
                    );
                    self.update_swim_physics_volume(previous_water, world);
                }
            }

            let outside_water = !self.config.enable_swimming_outside_of_water
                && world.water_volume_at(self.location, self.capsule).is_none();
            let water_time = time_tick - air_time;
            if !self.has_root_motion && !self.just_teleported && water_time > KINDA_SMALL_NUMBER {
                let old_vel_z = self.velocity.z;
                self.velocity = (self.location - old_location) * water_time.recip();
                // PhysSwimming preserves Z outside water or immediately after a surface-hop correction.
                if outside_water || (self.config.prevent_water_hop_correction_vel_change
                    && (self.world_time_secs - self.prevent_water_hopping_last_time_at_surface)
                        < 1.0e-4_f32 as f64)
                {
                    self.velocity.z = old_vel_z;
                }
            }
            if outside_water && self.is_swimming() {
                self.set_movement_mode(MovementMode::Falling, 0, world);
                self.events.push(MovementEvent::ExitedWater {
                    surface_z: step_water.map(|water| water.surface_z),
                });
            }
            if !self.is_swimming() {
                self.start_new_physics(air_time, iterations, world);
                return;
            }
        }
    }

    /// Exact UE 4.5 + ARK `UCharacterMovementComponent::PhysFlying` (`0x1424c0d90`).
    ///
    /// Executes a single step of `delta_time` (no substepping loop), supports flying `StepUp`,
    /// `OverrideFlyingVelocity`, and ARK underwater-flying `bPreventExitingWater`.
    pub fn phys_flying<Q: CollisionQuery>(
        &mut self,
        delta_time: f32,
        _iterations: i32,
        override_friction: f32,
        override_braking_decel: f32,
        world: &Q,
    ) {
        if delta_time < MIN_TICK_TIME {
            return;
        }

        self.just_teleported = false;
        let old_location = self.location;
        let old_base = self.movement_base;
        let old_floor = self.current_floor;
        let started_in_water = world.water_volume_at(old_location, self.capsule);

        // CheatFlying stops immediately with zero acceleration (`0x1424c0d90`).
        if self.config.cheat_flying && self.acceleration.is_zero() {
            self.velocity = Vec3::ZERO;
        }

        // Friction & braking (`0x1424c0d90`).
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
        let req_ctx = RequestedMoveContext {
            movement_mode: MovementMode::Flying,
            forward_dir,
            world_time_secs: self.world_time_secs,
            last_landed_time: self.last_landed_time,
        };
        let mut llt = self.last_landed_time;
        calc_velocity_with_context(
            &mut self.velocity,
            &mut self.acceleration,
            &mut self.analog_input_modifier,
            &self.config,
            CalcVelocityInput {
                delta_time,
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
            req_ctx,
            Some(&mut llt),
        );
        self.last_landed_time = llt;

        if let Some(ov) = self.override_flying_velocity {
            self.velocity = ov;
        }

        let mut adjusted = self.velocity * delta_time;
        let prevent_exit =
            self.config.prevent_exiting_water || self.config.force_prevent_exiting_water;

        // ARK underwater-flying water-exit clamp (`0x1424c0d90` lines 14501-14718).
        if prevent_exit && let Some(water) = started_in_water {
            let top_after = old_location.z + adjusted.z;
            if adjusted.z > 0.0 && top_after > water.surface_z {
                adjusted.z = (water.surface_z - old_location.z).max(0.0);
            }
        }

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
            // Flying `StepUp` (`0x1424c0d90` lines 14744-14837).
            let mut stepped_up = false;
            if hit.impact_normal.z.abs() < 0.2
                && hit.can_character_step_up
                && self.config.max_step_height > 0.0
            {
                stepped_up = self.step_up(
                    Vec3::DOWN,
                    adjusted * (1.0 - hit.time),
                    &hit,
                    None,
                    world,
                );
            }
            if !stepped_up {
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
        }

        // ARK underwater-flying revert if exited water (`0x1424c0d90` lines 14840-14953).
        if prevent_exit && started_in_water.is_some() && self.immersion_depth(world) <= 0.0 {
            self.revert_move(old_location, old_base, old_floor);
            self.velocity = Vec3::ZERO;
            return;
        }

        if !self.just_teleported {
            self.velocity = (self.location - old_location) / delta_time;
        }
    }

    /// Exact ARK `UShooterCharacterMovement::PhysCustom` (`0x140bb8fb0`).
    ///
    /// - `CUSTOM_MOVE_LADDER` (`0`): projects input acceleration onto vertical ladder travel,
    ///   delegates to `PhysFlying(dt, iter, 8.2, BrakingDecelerationWalking)`, and zeroes XY velocity.
    /// - `CUSTOM_MOVE_CLIMBING` (`1`): moves directly to `climbing_target_position` and sets
    ///   `climbing_target_rotation`.
    pub fn phys_custom<Q: CollisionQuery>(
        &mut self,
        delta_time: f32,
        iterations: i32,
        world: &Q,
    ) {
        if delta_time < MIN_TICK_TIME {
            return;
        }
        match self.custom_movement_mode {
            CUSTOM_MOVE_LADDER => {
                let fwd = self.rotation.forward_vector();
                let accel_mag = self.acceleration.size();
                let sign = if accel_mag > KINDA_SMALL_NUMBER {
                    let dot = self.acceleration.dot(fwd);
                    if dot.abs() > KINDA_SMALL_NUMBER {
                        dot.signum()
                    } else if self.acceleration.z.abs() > KINDA_SMALL_NUMBER {
                        self.acceleration.z.signum()
                    } else {
                        0.0
                    }
                } else {
                    0.0
                };
                self.acceleration = Vec3::new(0.0, 0.0, sign * accel_mag);
                // Exact `0x41033333` = `8.2` friction constant from `UShooterCharacterMovement::PhysCustom`.
                const LADDER_FRICTION: f32 = 8.2;
                let braking = self.config.braking_deceleration_walking;
                self.phys_flying(delta_time, iterations, LADDER_FRICTION, braking, world);
                self.velocity.x = 0.0;
                self.velocity.y = 0.0;
            }
            CUSTOM_MOVE_CLIMBING => {
                let old_location = self.location;
                let delta = self.climbing_target_position - old_location;
                let _ = safe_move_updated_component(
                    &mut self.location,
                    self.capsule,
                    delta,
                    true,
                    &self.config,
                    self.bad_floor_penetration_count,
                    &mut self.events,
                    world,
                );
                self.rotation = self.climbing_target_rotation;
                if !self.just_teleported {
                    self.velocity = (self.location - old_location) / delta_time;
                }
            }
            _ => {}
        }
    }

    /// Exact UE 4.5 + ARK `UCharacterMovementComponent::PhysicsRotation` (`0x1424cd950`).
    ///
    /// Rotates `self.rotation` toward movement direction (`bOrientRotationToMovement`) or
    /// `desired_control_rotation` (`bUseControllerDesiredRotation`) using `RotationRate` and
    /// ARK's dino turning `bUseRotationAcceleration` / `RotationBraking` / `AngleToStartRotationBraking`.
    pub fn physics_rotation(&mut self, delta_time: f32, desired_control_rotation: Rotator) {
        if delta_time < MIN_TICK_TIME
            || (!self.config.orient_rotation_to_movement
                && !self.config.use_controller_desired_rotation)
        {
            return;
        }

        let current_rot = self.rotation;
        let mut desired_rot = current_rot;

        if self.config.orient_rotation_to_movement {
            if self.acceleration.size_squared() > KINDA_SMALL_NUMBER {
                let dir = self.acceleration.safe_normal(SMALL_NUMBER);
                let yaw = dir.y.atan2(dir.x).to_degrees();
                let pitch = if self.movement_mode == MovementMode::Swimming
                    || self.movement_mode == MovementMode::Flying
                {
                    dir.z.atan2(dir.size_2d()).to_degrees()
                } else {
                    0.0
                };
                desired_rot = Rotator::new(pitch, yaw, 0.0);
            } else if self.config.zero_pitch_when_no_acceleration {
                desired_rot.pitch = 0.0;
            }
        } else if self.config.use_controller_desired_rotation {
            desired_rot = desired_control_rotation;
        }

        if self.movement_mode.is_moving_on_ground(self.config.has_updated_component)
            || (self.movement_mode == MovementMode::Falling
                && !self.config.prevent_zero_pitch_and_roll_while_falling)
        {
            desired_rot.pitch = 0.0;
            desired_rot.roll = 0.0;
        }

        let use_rot_accel = self.config.use_rotation_acceleration
            && !(self.config.ignore_rotation_acceleration_when_swimming
                && self.movement_mode == MovementMode::Swimming);

        let yaw_rate = if use_rot_accel {
            let yaw_diff = Rotator::normalize_axis(desired_rot.yaw - current_rot.yaw).abs();
            let max_rate = self.config.rotation_rate.yaw.abs();
            if yaw_diff < KINDA_SMALL_NUMBER {
                self.current_rotation_speed = 0.0;
            } else if yaw_diff <= self.config.angle_to_start_rotation_braking {
                let target_rate = if self.config.angle_to_start_rotation_braking > KINDA_SMALL_NUMBER {
                    max_rate * (yaw_diff / self.config.angle_to_start_rotation_braking)
                } else {
                    0.0
                };
                if self.current_rotation_speed > target_rate {
                    self.current_rotation_speed = (self.current_rotation_speed
                        - self.config.rotation_braking * delta_time)
                        .max(target_rate);
                } else {
                    self.current_rotation_speed = (self.current_rotation_speed
                        + self.config.rotation_acceleration * delta_time)
                        .min(target_rate);
                }
            } else {
                self.current_rotation_speed = (self.current_rotation_speed
                    + self.config.rotation_acceleration * delta_time)
                    .min(max_rate);
            }
            self.current_rotation_speed * delta_time
        } else {
            self.current_rotation_speed = self.config.rotation_rate.yaw;
            self.config.rotation_rate.yaw * delta_time
        };

        let pitch_rate = self.config.rotation_rate.pitch * delta_time;
        let roll_rate = self.config.rotation_rate.roll * delta_time;

        self.rotation = Rotator::new(
            Rotator::fixed_turn(current_rot.pitch, desired_rot.pitch, pitch_rate),
            Rotator::fixed_turn(current_rot.yaw, desired_rot.yaw, yaw_rate),
            Rotator::fixed_turn(current_rot.roll, desired_rot.roll, roll_rate),
        );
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

        if self.movement_mode == MovementMode::Swimming {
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

                if self.movement_mode == MovementMode::Swimming {
                    self.start_swimming(old_location, self.velocity, time_tick, remaining_time, iterations, world);
                    return;
                }

                if !self.just_teleported {
                    self.velocity = (self.location - old_location) / time_tick;
                    maintain_horizontal_ground_velocity(&mut self.velocity, &self.config);
                }
            } else {
                // Lost navmesh: fall back to standard Walking / Falling.
                self.set_movement_mode(MovementMode::Walking, 0, world);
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
                    self.set_movement_mode(MovementMode::Falling, 0, world);
                }
                self.start_new_physics(remaining_time + time_tick, iterations, world);
                return;
            }
        }
    }
}

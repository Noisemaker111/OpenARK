//! Floor detection, perch checks, walkability, floor height adjustment, and ground movement delta.
//!
//! Verified against `ShooterGameServer.pdb`:
//! - `UCharacterMovementComponent::IsWalkable` (`0x024d0350`)
//! - `UCharacterMovementComponent::IsWithinEdgeTolerance` (`0x024d0620`)
//! - `UCharacterMovementComponent::GetValidPerchRadius` (`0x024d2270`)
//! - `UCharacterMovementComponent::ShouldComputePerchResult` (`0x024d2300`)
//! - `UCharacterMovementComponent::ComputeFloorDist` (`0x024d0670`)
//! - `UCharacterMovementComponent::FindFloor` (`0x024d1500`)
//! - `UCharacterMovementComponent::AdjustFloorHeight` (`0x024ccc90`)
//! - `UCharacterMovementComponent::ComputeGroundMovementDelta` (`0x024c7b10`)
//! - `UCharacterMovementComponent::MaintainHorizontalGroundVelocity` (`0x024c8430`)
//! - `UCharacterMovementComponent::IsValidLandingSpot` (`0x024d1f20`)

use std::cell::Cell;

use crate::collision::CollisionQuery;
use crate::component::CharacterMovement;
use crate::config::MovementConfig;
use crate::math::{
    AVG_FLOOR_DIST, KINDA_SMALL_NUMBER, MAX_FLOOR_DIST, MIN_FLOOR_DIST, MIN_PERCH_RADIUS,
    ONE_MINUS_KINDA_SMALL, SMALL_NUMBER, SWEEP_EDGE_REJECT_DISTANCE, Vec3,
};
use crate::slide::safe_move_updated_component;
use crate::types::{
    CapsuleShape, FindFloorResult, HitActorKind, HitResult, MovementEvent, MovementMode,
};

/// Exact UE 4.5 + ARK `UCharacterMovementComponent::IsWalkable` (`0x1424d0350`) and
/// `UShooterCharacterMovement::IsWalkable` (`0x140bbe8a0`).
#[inline]
pub fn is_walkable(hit: &HitResult, config: &MovementConfig) -> bool {
    is_walkable_with_volume_z(hit, config, None)
}

/// `IsWalkable` with optional `APhysicsVolume` walkable-floor Z override (`0x1424d0350`).
#[inline]
pub fn is_walkable_with_volume_z(
    hit: &HitResult,
    config: &MovementConfig,
    volume_walkable_z: Option<f32>,
) -> bool {
    if !hit.is_valid_blocking_hit() {
        return false;
    }
    // `UShooterCharacterMovement::IsWalkable` (`0x140bbe8a0`): `bWaterBaseOnly` restricts
    // walkable floors strictly to water surfaces (rafts/water-striders).
    if config.water_base_only && hit.actor_kind != HitActorKind::WaterSurface {
        return false;
    }
    if hit.impact_normal.z < KINDA_SMALL_NUMBER {
        return false;
    }
    if matches!(hit.walkable_slope, crate::types::WalkableSlopeBehavior::Override(z) if z >= 2.0) {
        return false;
    }
    let mut test_walkable_z = hit
        .walkable_slope
        .modify_walkable_floor_z(config.walkable_floor_z);
    if let Some(vol_z) = volume_walkable_z
        && vol_z > 0.0
    {
        test_walkable_z = test_walkable_z.min(vol_z);
    }
    hit.impact_normal.z >= test_walkable_z
}

/// Exact UE 4.5 `UCharacterMovementComponent::IsWithinEdgeTolerance` (`0x024d0620`).
#[inline]
pub fn is_within_edge_tolerance(
    capsule_location: Vec3,
    test_impact_point: Vec3,
    capsule_radius: f32,
) -> bool {
    let dx = test_impact_point.x - capsule_location.x;
    let dy = test_impact_point.y - capsule_location.y;
    let dist_from_center_sq = dx * dx + dy * dy;
    let reduced_radius = (capsule_radius - SWEEP_EDGE_REJECT_DISTANCE).max(KINDA_SMALL_NUMBER);
    dist_from_center_sq < reduced_radius * reduced_radius
}

/// Exact UE 4.5 `UCharacterMovementComponent::GetValidPerchRadius` (`0x024d2270`).
#[inline]
pub fn get_valid_perch_radius(capsule_radius: f32, config: &MovementConfig) -> f32 {
    let threshold = config.perch_radius_threshold.max(0.0);
    let radius = capsule_radius - threshold;
    if radius < MIN_PERCH_RADIUS {
        MIN_PERCH_RADIUS
    } else {
        radius.min(capsule_radius)
    }
}

/// Exact UE 4.5 `UCharacterMovementComponent::ShouldComputePerchResult` (`0x024d2300`).
#[inline]
pub fn should_compute_perch_result(
    hit: &HitResult,
    capsule_radius: f32,
    config: &MovementConfig,
    check_radius: bool,
) -> bool {
    if !hit.is_valid_blocking_hit() {
        return false;
    }
    if !(config.perch_radius_threshold > SWEEP_EDGE_REJECT_DISTANCE) {
        return false;
    }
    if check_radius {
        let dx = hit.impact_point.x - hit.location.x;
        let dy = hit.impact_point.y - hit.location.y;
        let dist_sq = dx * dx + dy * dy;
        let max_perch_radius = get_valid_perch_radius(capsule_radius, config);
        if dist_sq <= max_perch_radius * max_perch_radius {
            return false;
        }
    }
    true
}

/// Mirrors `UCharacterMovementComponent::ComputePerchResult` (`0x024d2370`).
pub fn compute_perch_result<Q: CollisionQuery>(
    test_radius: f32,
    in_hit: &HitResult,
    in_max_floor_dist: f32,
    capsule: CapsuleShape,
    config: &MovementConfig,
    world: &Q,
) -> Option<FindFloorResult> {
    compute_perch_result_at(
        test_radius, in_hit, in_max_floor_dist, capsule, config, world,
        None,
    )
}

fn compute_perch_result_at<Q: CollisionQuery>(
    test_radius: f32,
    in_hit: &HitResult,
    in_max_floor_dist: f32,
    capsule: CapsuleShape,
    config: &MovementConfig,
    world: &Q,
    water_walking: Option<&WaterWalkingFloor>,
) -> Option<FindFloorResult> {
    if in_max_floor_dist <= 0.0 {
        return None;
    }
    let in_hit_above_base = (in_hit.impact_point.z - (in_hit.location.z - capsule.half_height)).max(0.0);
    let perch_line_dist = (in_max_floor_dist - in_hit_above_base).max(0.0);
    // ComputePerchResult (0x1424d2370) extends only the sweep by the full capsule radius.
    let perch_sweep_dist = in_max_floor_dist + capsule.radius;

    let mut out_perch_floor = FindFloorResult::default();
    compute_floor_dist_at(
        in_hit.location,
        perch_line_dist,
        perch_sweep_dist,
        &mut out_perch_floor,
        test_radius,
        None,
        capsule,
        config,
        world,
        water_walking,
    );

    if !out_perch_floor.is_walkable_floor() {
        return None;
    }
    // Check if perch floor is too far below the initial hit impact point.
    if in_hit_above_base + out_perch_floor.floor_dist > in_max_floor_dist {
        return None;
    }
    Some(out_perch_floor)
}

/// Exact UE 4.5 `UCharacterMovementComponent::ComputeFloorDist` (`0x024d0670`).
#[allow(clippy::too_many_arguments)]
pub fn compute_floor_dist<Q: CollisionQuery>(
    capsule_location: Vec3,
    line_distance: f32,
    sweep_distance: f32,
    out_floor_result: &mut FindFloorResult,
    sweep_radius: f32,
    downward_sweep_result: Option<&HitResult>,
    capsule: CapsuleShape,
    config: &MovementConfig,
    world: &Q,
) {
    compute_floor_dist_at(
        capsule_location, line_distance, sweep_distance, out_floor_result, sweep_radius,
        downward_sweep_result, capsule, config, world,
        None,
    );
}

#[allow(clippy::too_many_arguments)]
fn compute_floor_dist_at<Q: CollisionQuery>(
    capsule_location: Vec3,
    line_distance: f32,
    sweep_distance: f32,
    out_floor_result: &mut FindFloorResult,
    sweep_radius: f32,
    downward_sweep_result: Option<&HitResult>,
    capsule: CapsuleShape,
    config: &MovementConfig,
    world: &Q,
    water_walking: Option<&WaterWalkingFloor>,
) {
    out_floor_result.clear();

    let pawn_radius = capsule.radius;
    let pawn_half_height = capsule.half_height;
    let vol_walkable_z = world.physics_volume_walkable_floor_z(capsule_location);

    let mut skip_sweep = false;
    if let Some(down_hit) = downward_sweep_result
        && down_hit.is_valid_blocking_hit()
        && down_hit.impact_normal.z > KINDA_SMALL_NUMBER
        && is_within_edge_tolerance(down_hit.location, down_hit.impact_point, pawn_radius)
    {
        let walkable = is_walkable_with_volume_z(down_hit, config, vol_walkable_z);
        let floor_dist = (capsule_location.z - down_hit.location.z).max(0.0);
        out_floor_result.set_from_sweep(*down_hit, floor_dist, walkable);
        if walkable {
            return;
        }
        skip_sweep = true;
    }

    // Require sweep_distance >= line_distance when sweeping.
    if sweep_distance < line_distance {
        return;
    }

    let floor_sweep = |start, end, shape| {
        shooter_floor_sweep_test(start, end, shape, config, world, water_walking)
    };

    // 1. Capsule sweep downward (plus `UShooterCharacterMovement::FloorSweepTest` water-walk trace).
    if !skip_sweep && sweep_distance > 0.0 && sweep_radius > 0.0 {
        let shrink_scale = 0.9_f32;
        let shrink_scale_overlap = 0.1_f32;
        let mut shrink_height = (pawn_half_height - pawn_radius) * (1.0 - shrink_scale);
        let mut trace_dist = sweep_distance + shrink_height;
        let mut query_capsule = CapsuleShape::new(sweep_radius, pawn_half_height - shrink_height);

        let initial_hit = floor_sweep(
            capsule_location,
            capsule_location - Vec3::new(0.0, 0.0, trace_dist),
            query_capsule,
        );

        if let Some(mut hit) = initial_hit {
            // If we started penetrating or hit outside edge tolerance, shrink more and retry
            // (`0x1424d0670` lines 4886-4896: retry radius clamps to `0.0`).
            if hit.start_penetrating
                || !is_within_edge_tolerance(capsule_location, hit.impact_point, query_capsule.radius)
            {
                let new_radius = (sweep_radius - SWEEP_EDGE_REJECT_DISTANCE - KINDA_SMALL_NUMBER).max(0.0);
                shrink_height = (pawn_half_height - pawn_radius) * (1.0 - shrink_scale_overlap);
                trace_dist = sweep_distance + shrink_height;
                query_capsule = CapsuleShape::new(
                    new_radius,
                    (pawn_half_height - shrink_height).max(new_radius),
                );
                hit = floor_sweep(
                    capsule_location,
                    capsule_location - Vec3::new(0.0, 0.0, trace_dist),
                    query_capsule,
                )
                .unwrap_or_default();
            }

            if hit.blocking_hit || hit.start_penetrating {
                let max_pen_adjust = MAX_FLOOR_DIST.max(pawn_radius);
                let sweep_result_dist = (hit.time * trace_dist - shrink_height).max(-max_pen_adjust);
                // Stock keeps the sweep even when only the later line hit can supply a walkable normal.
                out_floor_result.set_from_sweep(hit, sweep_result_dist, false);

                if hit.is_valid_blocking_hit()
                    && is_walkable_with_volume_z(&hit, config, vol_walkable_z)
                    && sweep_result_dist <= sweep_distance
                {
                    out_floor_result.walkable_floor = true;

                    // ARK `bSlipOffLedges` (`0x1424d0670` lines 4914-5039): test a narrowed
                    // capsule at the center and offset away from the contact point to flag
                    // precarious ledge edges with `should_slide = true`.
                    if config.slip_off_ledges && hit.actor_kind != HitActorKind::Character {
                        let slip_r = (pawn_radius * config.ledge_slip_capsule_radius_multiplier)
                            .max(KINDA_SMALL_NUMBER);
                        let slip_half_h = (pawn_half_height - shrink_height).max(slip_r);
                        let slip_capsule = CapsuleShape::new(slip_r, slip_half_h);
                        let slip_dist = trace_dist * 0.5;
                        let center_clear = floor_sweep(
                            capsule_location,
                            capsule_location - Vec3::new(0.0, 0.0, slip_dist),
                            slip_capsule,
                        )
                        .is_none();
                        if center_clear {
                            let away_dir = (capsule_location - hit.impact_point)
                                .safe_normal_2d(SMALL_NUMBER);
                            let offset_start = capsule_location + away_dir * sweep_radius;
                            let offset_clear = floor_sweep(
                                offset_start,
                                offset_start - Vec3::new(0.0, 0.0, slip_dist),
                                slip_capsule,
                            )
                            .is_none();
                            if offset_clear {
                                out_floor_result.should_slide = true;
                            }
                        }
                    }

                    return;
                }
            }
        }
    }

    // A clear sweep provides no line fallback. Initial penetration does.
    if !out_floor_result.blocking_hit && !out_floor_result.hit_result.start_penetrating {
        out_floor_result.floor_dist = sweep_distance;
        return;
    }

    // 2. Fallback line trace down the capsule axis (`ComputeFloorDist` line-trace path, line 5161).
    if line_distance > 0.0 {
        let shrink_height = pawn_half_height;
        let line_start = capsule_location;
        let trace_dist = line_distance + shrink_height;
        let line_end = line_start - Vec3::new(0.0, 0.0, trace_dist);

        if let Some(line_hit) = world.line_trace(line_start, line_end)
            && line_hit.blocking_hit
            && line_hit.time > 0.0
        {
            let max_pen_adjust = MAX_FLOOR_DIST.max(pawn_radius);
            let line_result_dist =
                (line_hit.time * trace_dist - shrink_height).max(-max_pen_adjust);
            out_floor_result.blocking_hit = true;
            if line_result_dist <= line_distance
                && is_walkable_with_volume_z(&line_hit, config, vol_walkable_z)
            {
                if out_floor_result.hit_result.blocking_hit {
                    out_floor_result.set_from_line_trace(line_hit, line_result_dist);
                }
                return;
            }
        }
    }

    // No walkable floor found; record the blocking hit (if any) and sweep_distance (`0x1424d0670`).
    out_floor_result.walkable_floor = false;
    out_floor_result.floor_dist = sweep_distance;
}

struct WaterWalkingFloor {
    capsule_location: Vec3,
    capsule_down: Vec3,
    hit_water: Cell<bool>,
}

/// UShooterCharacterMovement::FloorSweepTest (0x140bc20e0).
fn shooter_floor_sweep_test(
    start: Vec3,
    end: Vec3,
    shape: CapsuleShape,
    config: &MovementConfig,
    world: &impl CollisionQuery,
    water_walking: Option<&WaterWalkingFloor>,
) -> Option<HitResult> {
    if let Some(water_walking) = water_walking {
        let feet = water_walking.capsule_location + water_walking.capsule_down;
        if let Some(hit) = world.water_surface_line_trace(feet, feet + water_walking.capsule_down)
            && hit.blocking_hit
            && hit.actor_kind == HitActorKind::WaterSurface
        {
            water_walking.hit_water.set(true);
            return Some(hit);
        }
    }
    floor_sweep_test(start, end, shape, config, world)
}

/// UCharacterMovementComponent::FloorSweepTest (0x1424d1d20).
fn floor_sweep_test(
    start: Vec3,
    end: Vec3,
    capsule: CapsuleShape,
    config: &MovementConfig,
    world: &impl CollisionQuery,
) -> Option<HitResult> {
    if !config.use_flat_base_for_floor_checks {
        return world.sweep_capsule(start, end, capsule);
    }

    let half_width = capsule.radius * 0.707;
    let half_extents = Vec3::new(half_width, half_width, capsule.half_height);
    // Stock builds the quaternion using -sin(0.3926991) and cos(0.3926991).
    let yaw = -0.3926991 * 2.0;
    world.sweep_floor_box(start, end, half_extents, yaw)
        .filter(|hit| hit.blocking_hit)
        .or_else(|| world.sweep_floor_box(start, end, half_extents, 0.0))
}

/// Exact UE 4.5 `UCharacterMovementComponent::FindFloor` (`0x1424d1500`).
#[allow(clippy::too_many_arguments)]
pub fn find_floor<Q: CollisionQuery>(
    capsule_location: Vec3,
    out_floor_result: &mut FindFloorResult,
    zero_delta: bool,
    downward_sweep_result: Option<&HitResult>,
    capsule: CapsuleShape,
    mode: MovementMode,
    config: &MovementConfig,
    world: &Q,
) {
    // A standalone floor query has a valid, upright owner capsule.
    let water_walking = (config.allow_water_walking && mode == MovementMode::Walking).then(|| {
        WaterWalkingFloor {
            capsule_location,
            capsule_down: Vec3::DOWN * capsule.half_height,
            hit_water: Cell::new(false),
        }
    });
    find_floor_at(
        capsule_location, out_floor_result, zero_delta, downward_sweep_result,
        capsule, mode, config, world, water_walking.as_ref(),
    );
}

#[allow(clippy::too_many_arguments)]
fn find_floor_at<Q: CollisionQuery>(
    capsule_location: Vec3,
    out_floor_result: &mut FindFloorResult,
    zero_delta: bool,
    downward_sweep_result: Option<&HitResult>,
    capsule: CapsuleShape,
    mode: MovementMode,
    config: &MovementConfig,
    world: &Q,
    water_walking: Option<&WaterWalkingFloor>,
) {
    let height_check_adjust = if mode.is_moving_on_ground() {
        MAX_FLOOR_DIST + KINDA_SMALL_NUMBER
    } else {
        -MAX_FLOOR_DIST
    };

    // Exact UE 4.5 `FindFloor` (`0x1424d1500` lines 7394-7405): `max(MAX_FLOOR_DIST, MaxStepHeight + HeightCheckAdjust)`.
    let floor_sweep_trace_dist = MAX_FLOOR_DIST.max(config.max_step_height + height_check_adjust);
    let floor_line_trace_dist = floor_sweep_trace_dist;

    let mut need_to_validate_floor = true;

    if floor_line_trace_dist > 0.0 || floor_sweep_trace_dist > 0.0 {
        if config.always_check_floor || !zero_delta {
            compute_floor_dist_at(
                capsule_location,
                floor_line_trace_dist,
                floor_sweep_trace_dist,
                out_floor_result,
                capsule.radius,
                downward_sweep_result,
                capsule,
                config,
                world,
                water_walking,
            );
        } else {
            need_to_validate_floor = false;
        }
    }

    // Perch check (`0x024d1a60..0x024d1b6a`).
    if need_to_validate_floor && out_floor_result.blocking_hit && !out_floor_result.line_trace {
        let check_radius = true;
        if should_compute_perch_result(&out_floor_result.hit_result, capsule.radius, config, check_radius) {
            // Exact UE 4.5 (`0x1424d1500` lines 7543-7555): includes `height_check_adjust`.
            let mut max_perch_floor_dist =
                MAX_FLOOR_DIST.max(config.max_step_height + height_check_adjust);
            if mode.is_moving_on_ground() {
                max_perch_floor_dist += config.perch_additional_height.max(0.0);
            }

            let valid_perch_radius = get_valid_perch_radius(capsule.radius, config);
            if let Some(perch_floor) = compute_perch_result_at(
                valid_perch_radius,
                &out_floor_result.hit_result,
                max_perch_floor_dist,
                capsule,
                config,
                world,
                water_walking,
            ) {
                let avg_floor_dist = AVG_FLOOR_DIST;
                let move_up_dist = avg_floor_dist - out_floor_result.floor_dist;
                if move_up_dist + perch_floor.floor_dist >= max_perch_floor_dist {
                    out_floor_result.floor_dist = avg_floor_dist;
                }
                if !out_floor_result.walkable_floor && out_floor_result.hit_result.blocking_hit {
                    out_floor_result.set_from_line_trace(
                        perch_floor.hit_result,
                        perch_floor.floor_dist.min(perch_floor.line_dist),
                    );
                }
            } else {
                // Failed perch check: floor is not walkable.
                out_floor_result.walkable_floor = false;
            }
        }
    }
}

impl CharacterMovement {
    pub(crate) fn query_walking_floor(
        &mut self,
        mut floor: FindFloorResult,
        zero_delta: bool,
        world: &impl CollisionQuery,
    ) -> FindFloorResult {
        // FindFloor (0x1424d1500) reuses the current floor only on a valid static base.
        if !self.config.always_check_floor
            && zero_delta
            && !self.force_next_floor_check
            && !self.just_teleported
            && self.movement_base.is_some_and(|base| world.can_reuse_movement_base_floor(base))
        {
            floor = self.current_floor;
            floor.hit_result.start_penetrating = false;
            return floor;
        }
        self.force_next_floor_check = false;

        // Owner CapsuleComponent (+0x518) is present for a standalone movement pawn.
        // The byte at +0x180 is MovementMode.
        let water_walking =
            (self.config.allow_water_walking && self.movement_mode == MovementMode::Walking)
                .then(|| WaterWalkingFloor {
                    capsule_location: self.location,
                    capsule_down: Vec3::DOWN * self.capsule.half_height,
                    hit_water: Cell::new(false),
                });
        find_floor_at(
            self.location,
            &mut floor,
            false,
            None,
            self.capsule,
            self.movement_mode,
            &self.config,
            world,
            water_walking.as_ref(),
        );
        if water_walking.is_some_and(|query| query.hit_water.get()) {
            // AShooterGameState::NetworkTime is published from the world simulation clock.
            self.last_water_walking_network_time = self.world_time_secs;
        }
        floor
    }

    /// UCharacterMovementComponent::UpdateFloorFromAdjustment (0x1424dacd0).
    pub fn update_floor_from_adjustment(&mut self, world: &impl CollisionQuery) {
        if !self.has_valid_movement_data()
            || (self.owner_net_role == 2
                && self.movement_base.is_some_and(|base| world.is_dynamic_base(base)))
        {
            return;
        }
        if self.movement_base.is_some() {
            self.current_floor = self.query_walking_floor(self.current_floor, false, world);
        } else {
            self.current_floor.clear();
        }
        self.force_next_floor_check = true;
    }
}

/// Exact UE 4.5 `UCharacterMovementComponent::AdjustFloorHeight` (`0x1424ccc90`).
///
/// Returns `true` when `bJustTeleported` should be set (so `PhysWalking` does not convert
/// floor-snap Z delta into velocity).
pub fn adjust_floor_height<Q: CollisionQuery>(
    location: &mut Vec3,
    current_floor: &mut FindFloorResult,
    capsule: CapsuleShape,
    config: &MovementConfig,
    bad_floor_penetration_count: i32,
    events: &mut Vec<MovementEvent>,
    world: &Q,
) -> bool {
    if !current_floor.blocking_hit {
        return false;
    }

    let old_floor_dist = current_floor.floor_dist;
    if current_floor.line_trace && old_floor_dist < MIN_FLOOR_DIST {
        // Line trace hit too close; don't push upward off a ledge.
        return false;
    }

    if !(MIN_FLOOR_DIST..=MAX_FLOOR_DIST).contains(&old_floor_dist) {
        let initial_z = location.z;
        let avg_floor_dist = AVG_FLOOR_DIST;
        let move_dist = avg_floor_dist - old_floor_dist;

        let res = safe_move_updated_component(
            location,
            capsule,
            Vec3::new(0.0, 0.0, move_dist),
            true,
            config,
            bad_floor_penetration_count,
            events,
            world,
        );

        if !res.hit.is_valid_blocking_hit() {
            current_floor.floor_dist += move_dist;
        } else if move_dist > 0.0 {
            let current_z = location.z;
            current_floor.floor_dist += current_z - initial_z;
        } else {
            let current_z = location.z;
            current_floor.floor_dist = current_z - res.hit.location.z;
            if is_walkable(&res.hit, config) {
                current_floor.set_from_sweep(res.hit, current_floor.floor_dist, true);
            }
        }

        // `0x1424ccc90` lines 554-558: mark teleported when not maintaining horizontal velocity
        // or when pulling out of negative floor distance.
        return !config.maintain_horizontal_ground_velocity || old_floor_dist < 0.0;
    }
    false
}

/// Exact UE 4.5 + ARK `UCharacterMovementComponent::ComputeGroundMovementDelta` (`0x024c7b10`).
pub fn compute_ground_movement_delta(
    delta: Vec3,
    ramp_hit: &HitResult,
    hit_from_line_trace: bool,
    config: &MovementConfig,
) -> Vec3 {
    let floor_normal = ramp_hit.impact_normal;
    let contact_normal = ramp_hit.normal;

    if floor_normal.z < ONE_MINUS_KINDA_SMALL
        && floor_normal.z > KINDA_SMALL_NUMBER
        && contact_normal.z > KINDA_SMALL_NUMBER
        && !hit_from_line_trace
        && is_walkable(ramp_hit, config)
    {
        // Exact instruction order (`0x024c7bd5..0x024c7c0d`):
        // RampZ = -(Delta.Y * FloorNormal.Y + Delta.X * FloorNormal.X + Delta.Z * FloorNormal.Z) / FloorNormal.Z
        let mut ramp_z = -(delta.y * floor_normal.y
            + delta.x * floor_normal.x
            + delta.z * floor_normal.z)
            / floor_normal.z;

        if config.maintain_horizontal_ground_velocity {
            // ARK override (`0x024c7cf2..0x024c7d4f`): when walking on a Character, clamp |RampZ| <= Delta.Size().
            if ramp_hit.actor_kind == HitActorKind::Character {
                let sign = if ramp_z > 0.0 {
                    1.0
                } else if ramp_z < 0.0 {
                    -1.0
                } else {
                    0.0
                };
                ramp_z = ramp_z.abs().min(delta.size()) * sign;
            }
            return Vec3::new(delta.x, delta.y, ramp_z);
        } else {
            let ramp_vec = Vec3::new(delta.x, delta.y, ramp_z);
            return ramp_vec.safe_normal(SMALL_NUMBER) * delta.size();
        }
    }

    delta
}

/// Exact UE 4.5 `UCharacterMovementComponent::MaintainHorizontalGroundVelocity` (`0x024c8430`).
#[inline]
pub fn maintain_horizontal_ground_velocity(velocity: &mut Vec3, config: &MovementConfig) {
    if velocity.z != 0.0 {
        if config.maintain_horizontal_ground_velocity {
            velocity.z = 0.0;
        } else {
            let mag = velocity.size();
            *velocity = velocity.safe_normal_2d(SMALL_NUMBER) * mag;
        }
    }
}

/// Exact UE 4.5 `UCharacterMovementComponent::ShouldCheckForValidLandingSpot` (`0x1424d20c0`).
#[inline]
pub fn should_check_for_valid_landing_spot(capsule: CapsuleShape, hit: &HitResult) -> bool {
    !hit.start_penetrating
        && hit.normal.z > KINDA_SMALL_NUMBER
        && (hit.normal - hit.impact_normal).size_squared() > SMALL_NUMBER
        && is_within_edge_tolerance(hit.location, hit.impact_point, capsule.radius)
}

/// Exact UE 4.5 `UCharacterMovementComponent::IsValidLandingSpot` (`0x1424d1f20`).
pub fn is_valid_landing_spot<Q: CollisionQuery>(
    capsule_location: Vec3,
    hit: &HitResult,
    capsule: CapsuleShape,
    config: &MovementConfig,
    world: &Q,
) -> bool {
    if !hit.blocking_hit {
        return false;
    }
    if !hit.start_penetrating {
        if !is_walkable(hit, config) {
            return false;
        }
        let lower_hemisphere_z = hit.location.z - capsule.hemisphere_offset();
        if hit.impact_point.z >= lower_hemisphere_z {
            return false;
        }
        if !is_within_edge_tolerance(hit.location, hit.impact_point, capsule.radius) {
            return false;
        }
    }

    let mut floor_result = FindFloorResult::default();
    find_floor(
        capsule_location,
        &mut floor_result,
        false,
        Some(hit),
        capsule,
        MovementMode::Falling,
        config,
        world,
    );
    floor_result.is_walkable_floor() && is_walkable(hit, config)
}

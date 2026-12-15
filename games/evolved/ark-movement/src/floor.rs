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

use crate::collision::CollisionQuery;
use crate::config::MovementConfig;
use crate::math::{
    AVG_FLOOR_DIST, KINDA_SMALL_NUMBER, MAX_FLOOR_DIST, MIN_FLOOR_DIST, MIN_PERCH_RADIUS,
    ONE_MINUS_KINDA_SMALL, SMALL_NUMBER, SWEEP_EDGE_REJECT_DISTANCE, Vec3,
};
use crate::slide::safe_move_updated_component;
use crate::types::{
    CapsuleShape, FindFloorResult, HitActorKind, HitResult, MovementEvent, MovementMode,
};

/// Exact UE 4.5 `UCharacterMovementComponent::IsWalkable` (`0x024d0350`).
#[inline]
pub fn is_walkable(hit: &HitResult, config: &MovementConfig) -> bool {
    if !hit.is_valid_blocking_hit() {
        return false;
    }
    if hit.impact_normal.z < KINDA_SMALL_NUMBER {
        return false;
    }
    let test_walkable_z = hit
        .walkable_slope
        .modify_walkable_floor_z(config.walkable_floor_z);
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
    (capsule_radius - threshold).clamp(MIN_PERCH_RADIUS, capsule_radius)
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
    if config.perch_radius_threshold <= SWEEP_EDGE_REJECT_DISTANCE {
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
    if in_max_floor_dist <= 0.0 {
        return None;
    }
    let in_hit_above_base = (in_hit.impact_point.z - (in_hit.location.z - capsule.half_height)).max(0.0);
    let perch_line_dist = (in_max_floor_dist - in_hit_above_base).max(0.0);
    let perch_sweep_dist = in_max_floor_dist;

    let mut out_perch_floor = FindFloorResult::default();
    compute_floor_dist(
        in_hit.location,
        perch_line_dist,
        perch_sweep_dist,
        &mut out_perch_floor,
        test_radius,
        None,
        capsule,
        config,
        world,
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
    out_floor_result.clear();

    let pawn_radius = capsule.radius;
    let pawn_half_height = capsule.half_height;

    let mut skip_sweep = false;
    if let Some(down_hit) = downward_sweep_result {
        if down_hit.is_valid_blocking_hit() && down_hit.impact_normal.z > 0.0 {
            let dot = down_hit.impact_normal.z;
            if dot > KINDA_SMALL_NUMBER {
                let walkable = is_walkable(down_hit, config);
                let floor_dist = (capsule_location.z - down_hit.location.z).max(0.0);
                out_floor_result.set_from_sweep(*down_hit, floor_dist, walkable);
                if walkable {
                    return;
                }
                skip_sweep = true;
            }
        }
    }

    // Require sweep_distance >= line_distance when sweeping.
    if sweep_distance < line_distance {
        return;
    }

    let mut blocking_hit = false;
    let mut hit = HitResult::default();

    // 1. Capsule sweep downward.
    if !skip_sweep && sweep_distance > 0.0 && sweep_radius > 0.0 {
        let shrink_scale = 0.9_f32;
        let shrink_scale_overlap = 0.1_f32;
        let mut shrink_height = (pawn_half_height - pawn_radius) * (1.0 - shrink_scale);
        let mut trace_dist = sweep_distance + shrink_height;
        let mut query_capsule = CapsuleShape::new(sweep_radius, pawn_half_height - shrink_height);

        if let Some(mut sweep_hit) = world.sweep_capsule(
            capsule_location,
            capsule_location - Vec3::new(0.0, 0.0, trace_dist),
            query_capsule,
        ) {
            blocking_hit = sweep_hit.blocking_hit;

            // If we started penetrating or hit outside edge tolerance, shrink more and retry.
            if sweep_hit.start_penetrating
                || !is_within_edge_tolerance(capsule_location, sweep_hit.impact_point, query_capsule.radius)
            {
                let shrink_radius = (pawn_radius - sweep_radius).max(0.0);
                let new_radius = (sweep_radius - SWEEP_EDGE_REJECT_DISTANCE - KINDA_SMALL_NUMBER)
                    .max(KINDA_SMALL_NUMBER);
                shrink_height = (pawn_half_height - pawn_radius) * (1.0 - shrink_scale_overlap);
                trace_dist = sweep_distance + shrink_height;
                query_capsule = CapsuleShape::new(
                    new_radius.min(pawn_radius - shrink_radius).max(KINDA_SMALL_NUMBER),
                    (pawn_half_height - shrink_height).max(new_radius),
                );
                if let Some(retry_hit) = world.sweep_capsule(
                    capsule_location,
                    capsule_location - Vec3::new(0.0, 0.0, trace_dist),
                    query_capsule,
                ) {
                    sweep_hit = retry_hit;
                    blocking_hit = sweep_hit.blocking_hit;
                } else {
                    blocking_hit = false;
                }
            }

            if blocking_hit {
                let max_pen_adjust = MAX_FLOOR_DIST.max(pawn_radius);
                let sweep_result_dist = (sweep_hit.time * trace_dist - shrink_height).max(-max_pen_adjust);
                hit = sweep_hit;

                if hit.is_valid_blocking_hit() && is_walkable(&hit, config) {
                    if sweep_result_dist <= sweep_distance {
                        out_floor_result.set_from_sweep(hit, sweep_result_dist, true);
                        return;
                    }
                }
            }
        }
    }

    // If sweep hit nothing and line_distance == 0, nothing more to test.
    if !blocking_hit && downward_sweep_result.is_none() {
        out_floor_result.hit_result = hit;
        return;
    }

    // 2. Fallback line trace down the capsule axis (`ComputeFloorDist` line-trace path).
    if line_distance > 0.0 {
        let shrink_height = pawn_half_height;
        let line_start = capsule_location;
        let trace_dist = line_distance + shrink_height;
        let line_end = line_start - Vec3::new(0.0, 0.0, trace_dist);

        if let Some(line_hit) = world.line_trace(line_start, line_end) {
            if line_hit.is_valid_blocking_hit() {
                let line_result_dist = line_hit.time * trace_dist - shrink_height;
                if line_result_dist <= line_distance && is_walkable(&line_hit, config) {
                    let sweep_dist = if out_floor_result.hit_result.blocking_hit {
                        out_floor_result.floor_dist
                    } else {
                        line_result_dist
                    };
                    if !out_floor_result.hit_result.blocking_hit {
                        out_floor_result.hit_result = hit;
                        out_floor_result.hit_result.blocking_hit = true;
                    }
                    out_floor_result.set_from_line_trace(line_hit, sweep_dist, line_result_dist, true);
                    return;
                }
            }
        }
    }

    // No walkable floor found; record the blocking hit (if any) so caller sees penetration/steep slope.
    out_floor_result.blocking_hit = hit.is_valid_blocking_hit();
    out_floor_result.walkable_floor = false;
    out_floor_result.hit_result = hit;
}

/// Exact UE 4.5 `UCharacterMovementComponent::FindFloor` (`0x024d1500`).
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
    let height_check_adjust = if mode.is_moving_on_ground() {
        MAX_FLOOR_DIST + KINDA_SMALL_NUMBER
    } else {
        -MAX_FLOOR_DIST
    };

    let floor_sweep_trace_dist = (MAX_FLOOR_DIST + config.max_step_height + height_check_adjust).max(0.0);
    let floor_line_trace_dist = floor_sweep_trace_dist;

    let mut need_to_validate_floor = true;

    if floor_line_trace_dist > 0.0 || floor_sweep_trace_dist > 0.0 {
        if config.always_check_floor || !zero_delta {
            compute_floor_dist(
                capsule_location,
                floor_line_trace_dist,
                floor_sweep_trace_dist,
                out_floor_result,
                capsule.radius,
                downward_sweep_result,
                capsule,
                config,
                world,
            );
        } else {
            need_to_validate_floor = false;
        }
    }

    // Perch check (`0x024d1a60..0x024d1b6a`).
    if need_to_validate_floor && out_floor_result.blocking_hit && !out_floor_result.line_trace {
        let check_radius = true;
        if should_compute_perch_result(&out_floor_result.hit_result, capsule.radius, config, check_radius) {
            let mut max_perch_floor_dist = MAX_FLOOR_DIST.max(config.max_step_height);
            if mode.is_moving_on_ground() {
                max_perch_floor_dist += config.perch_additional_height.max(0.0);
            }

            let valid_perch_radius = get_valid_perch_radius(capsule.radius, config);
            if let Some(perch_floor) = compute_perch_result(
                valid_perch_radius,
                &out_floor_result.hit_result,
                max_perch_floor_dist,
                capsule,
                config,
                world,
            ) {
                let avg_floor_dist = AVG_FLOOR_DIST;
                let move_up_dist = avg_floor_dist - out_floor_result.floor_dist;
                if move_up_dist + perch_floor.floor_dist >= max_perch_floor_dist {
                    out_floor_result.floor_dist = avg_floor_dist;
                }
                if !out_floor_result.walkable_floor {
                    out_floor_result.set_from_line_trace(
                        perch_floor.hit_result,
                        out_floor_result.floor_dist,
                        perch_floor.floor_dist.min(perch_floor.line_dist),
                        true,
                    );
                }
            } else {
                // Failed perch check: floor is not walkable.
                out_floor_result.walkable_floor = false;
            }
        }
    }
}

/// Exact UE 4.5 `UCharacterMovementComponent::AdjustFloorHeight` (`0x024ccc90`).
pub fn adjust_floor_height<Q: CollisionQuery>(
    location: &mut Vec3,
    current_floor: &mut FindFloorResult,
    capsule: CapsuleShape,
    config: &MovementConfig,
    bad_floor_penetration_count: i32,
    events: &mut Vec<MovementEvent>,
    world: &Q,
) {
    if !current_floor.blocking_hit {
        return;
    }

    let old_floor_dist = current_floor.floor_dist;
    if current_floor.line_trace && old_floor_dist < MIN_FLOOR_DIST {
        // Line trace hit too close; don't push upward off a ledge.
        return;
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
    }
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

/// Exact UE 4.5 `UCharacterMovementComponent::IsValidLandingSpot` (`0x024d1f20`).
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
        if hit.impact_point.z >= lower_hemisphere_z + KINDA_SMALL_NUMBER {
            return false;
        }
        if !is_within_edge_tolerance(hit.location, hit.impact_point, capsule.radius) {
            return false;
        }
    } else if hit.normal.z < KINDA_SMALL_NUMBER {
        return false;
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
    floor_result.is_walkable_floor()
}

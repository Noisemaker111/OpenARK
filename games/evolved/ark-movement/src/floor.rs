//! Floor detection, walkability, perch checks, floor height adjustment, and ground slope delta.
//!
//! Verified against `ShooterGameServer.exe`:
//! - `IsWalkable` (`0x24d0350` + `UShooterCharacterMovement::IsWalkable` `0xbbe8a0`)
//! - `IsWithinEdgeTolerance` (`0x24d0620`)
//! - `ComputeFloorDist` (`0x24d0670`)
//! - `FindFloor` (`0x24d1500`)
//! - `ShouldComputePerchResult` / `ComputePerchResult` (`0x24d2300`, `0x24d2370`)
//! - `AdjustFloorHeight` (`0x24ccc90`)
//! - `ComputeGroundMovementDelta` (`0x24c7b10`)
//! - `MaintainHorizontalGroundVelocity` (`0x24c8430`)

use crate::collision::{Capsule, CollisionQuery, FindFloorResult, HitResult};
use crate::math::{
    AVG_FLOOR_DIST, FLOOR_RETRY_SHRINK_FACTOR, FLOOR_SWEEP_SHRINK_FACTOR,
    FLOOR_WALKING_HEIGHT_ADJUST, KINDA_SMALL_NUMBER, MAX_FLOOR_DIST, MIN_FLOOR_DIST,
    ONE_MINUS_KINDA_SMALL, SMALL_NUMBER, SWEEP_EDGE_REJECT_DISTANCE, Vec3,
};
use crate::slide::safe_move_updated_component;
use crate::state::{MovementParams, MovementState};

/// `UCharacterMovementComponent::IsWalkable` (`0x24d0350`).
#[inline]
pub fn is_walkable(params: &MovementParams, hit: &HitResult) -> bool {
    if !hit.is_valid_blocking_hit() {
        return false;
    }
    if hit.impact_normal.z < KINDA_SMALL_NUMBER {
        return false;
    }
    let test_walkable_z = hit
        .walkable_slope_override
        .modify_walkable_floor_z(params.walkable_floor_z);
    if test_walkable_z >= 2.0_f32 {
        return false;
    }
    hit.impact_normal.z >= test_walkable_z
}

/// `UCharacterMovementComponent::IsWithinEdgeTolerance` (`0x24d0620`, inlined at `0x24d07f4` and `0x24d2d48`).
#[inline]
pub fn is_within_edge_tolerance(
    capsule_location: Vec3,
    test_impact_point: Vec3,
    capsule_radius: f32,
) -> bool {
    let dx = test_impact_point.x - capsule_location.x;
    let dy = test_impact_point.y - capsule_location.y;
    let dist_sq = dx * dx + dy * dy;
    let reduced_radius = (capsule_radius - SWEEP_EDGE_REJECT_DISTANCE).max(KINDA_SMALL_NUMBER);
    dist_sq < reduced_radius * reduced_radius
}

/// `UCharacterMovementComponent::GetValidPerchRadius` (`0x24d2270`).
#[inline]
pub fn get_valid_perch_radius(capsule_radius: f32, params: &MovementParams) -> f32 {
    (capsule_radius - params.perch_radius_threshold.max(0.0_f32)).clamp(0.11_f32, capsule_radius)
}

/// `UCharacterMovementComponent::ShouldComputePerchResult` (`0x24d2300`..`0x24d2367`).
#[inline]
pub fn should_compute_perch_result(
    capsule_radius: f32,
    params: &MovementParams,
    hit: &HitResult,
    check_radius: bool,
) -> bool {
    if !hit.is_valid_blocking_hit() {
        return false;
    }
    if params.perch_radius_threshold <= SWEEP_EDGE_REJECT_DISTANCE {
        return false;
    }
    if check_radius {
        let dx = hit.impact_point.x - hit.location.x;
        let dy = hit.impact_point.y - hit.location.y;
        let dist_sq = dx * dx + dy * dy;
        let valid_r = get_valid_perch_radius(capsule_radius, params);
        if dist_sq <= valid_r * valid_r {
            return false;
        }
    }
    true
}

/// `UCharacterMovementComponent::ComputeFloorDist` (`0x24d0670`..`0x24d1499`).
///
/// Exact UE 4.5 / ARK sequence:
/// 1. If `downward_sweep_result` is a valid downward blocking sweep within edge tolerance,
///    populate from it directly (early out if walkable).
/// 2. Primary capsule sweep using `ShrinkHeight = (HalfHeight - Radius) * (1.0f - 0.9f)` (`0x3dccccd0`)
///    and `TraceDist = sweep_distance + ShrinkHeight`.
/// 3. If primary sweep started penetrating or hit outside edge tolerance, retry with
///    `ShrinkHeight = (HalfHeight - Radius) * 0.9f` (`0x3f666666`) and
///    `ShrinkRadius = max(0, sweep_radius - 0.15f - 1e-4f)`.
/// 4. If sweep did not find a walkable floor and `line_distance > 0`, perform center-line trace fallback.
pub fn compute_floor_dist(
    capsule: Capsule,
    params: &MovementParams,
    capsule_location: Vec3,
    line_distance: f32,
    sweep_distance: f32,
    sweep_radius: f32,
    downward_sweep_result: Option<&HitResult>,
    world: &dyn CollisionQuery,
) -> FindFloorResult {
    let mut out = FindFloorResult::default();

    let pawn_radius = capsule.radius;
    let pawn_half_height = capsule.half_height;
    let mut skip_sweep = false;

    if let Some(hit) = downward_sweep_result {
        if hit.is_valid_blocking_hit() {
            let dz_down = hit.trace_end.z < hit.trace_start.z;
            let dx = hit.trace_start.x - hit.trace_end.x;
            let dy = hit.trace_start.y - hit.trace_end.y;
            if dz_down
                && (dx * dx + dy * dy) <= KINDA_SMALL_NUMBER
                && is_within_edge_tolerance(hit.location, hit.impact_point, pawn_radius)
            {
                skip_sweep = true;
                let walkable = is_walkable(params, hit);
                let floor_dist = capsule_location.z - hit.location.z;
                out.set_from_sweep(*hit, floor_dist, walkable);
                if walkable {
                    return out;
                }
            }
        }
    }

    if sweep_distance < line_distance {
        return out;
    }

    let mut blocking_hit = false;

    if !skip_sweep && sweep_distance > 0.0_f32 && sweep_radius > 0.0_f32 {
        let hemisphere_offset = pawn_half_height - pawn_radius;
        let mut shrink_height = hemisphere_offset * FLOOR_SWEEP_SHRINK_FACTOR;
        let mut trace_dist = sweep_distance + shrink_height;
        let mut shape = Capsule::new(sweep_radius, pawn_half_height - shrink_height);

        let end = Vec3::new(capsule_location.x, capsule_location.y, capsule_location.z - trace_dist);
        let mut hit = world.sweep_capsule(capsule_location, end, shape);

        if let Some(h) = hit {
            blocking_hit = h.blocking_hit;
            // Retry with a shrunk capsule if penetrating or outside edge tolerance (`0x24d0b8f`..`0x24d0c91`).
            if h.start_penetrating || !is_within_edge_tolerance(capsule_location, h.impact_point, shape.radius) {
                shrink_height = hemisphere_offset * FLOOR_RETRY_SHRINK_FACTOR;
                trace_dist = sweep_distance + shrink_height;
                let shrink_radius = (shape.radius - SWEEP_EDGE_REJECT_DISTANCE - KINDA_SMALL_NUMBER).max(0.0_f32);
                let shrink_hh = (pawn_half_height - shrink_height).max(shrink_radius);
                shape = Capsule::new(shrink_radius, shrink_hh);
                let retry_end = Vec3::new(capsule_location.x, capsule_location.y, capsule_location.z - trace_dist);
                hit = world.sweep_capsule(capsule_location, retry_end, shape);
                blocking_hit = hit.is_some_and(|rh| rh.blocking_hit);
            }

            if let Some(final_hit) = hit {
                let min_dist = -MAX_FLOOR_DIST.max(pawn_radius);
                let sweep_floor_dist = (final_hit.time * trace_dist - shrink_height).max(min_dist);
                if final_hit.is_valid_blocking_hit() {
                    if is_walkable(params, &final_hit) {
                        out.set_from_sweep(final_hit, sweep_floor_dist, true);
                        return out;
                    } else {
                        out.set_from_sweep(final_hit, sweep_floor_dist, false);
                    }
                } else if final_hit.start_penetrating {
                    out.blocking_hit = false;
                    out.walkable_floor = false;
                    out.floor_dist = 0.0;
                    out.hit_result = final_hit;
                }
            }
        }
    }

    // If sweep hit nothing at all, line trace won't hit anything closer either (when sweep covered line).
    if !out.blocking_hit && !blocking_hit && !out.hit_result.start_penetrating {
        return out;
    }

    // Line trace fallback (`0x24d11de`..`0x24d1499`).
    if line_distance > 0.0_f32 {
        let shrink_height = pawn_half_height;
        let line_end = Vec3::new(
            capsule_location.x,
            capsule_location.y,
            capsule_location.z - (line_distance + shrink_height),
        );
        if let Some(line_hit) = world.line_trace(capsule_location, line_end) {
            if line_hit.is_valid_blocking_hit() && line_hit.time > 0.0_f32 {
                let line_dist = line_hit.time * (line_distance + shrink_height) - shrink_height;
                if line_dist <= line_distance && is_walkable(params, &line_hit) {
                    out.set_from_line_trace(line_hit, out.floor_dist, line_dist, true);
                    return out;
                }
            }
        }
    }

    out.walkable_floor = false;
    out
}

/// `UCharacterMovementComponent::ComputePerchResult` (`0x24d2370`..`0x24d249c`).
pub fn compute_perch_result(
    capsule: Capsule,
    params: &MovementParams,
    test_radius: f32,
    in_hit: &HitResult,
    in_max_floor_dist: f32,
    world: &dyn CollisionQuery,
) -> Option<FindFloorResult> {
    if in_max_floor_dist <= 0.0_f32 {
        return None;
    }
    let capsule_bottom = in_hit.location.z - capsule.half_height;
    let in_hit_above_base = (in_hit.impact_point.z - capsule_bottom).max(0.0_f32);
    let perch_line_dist = (in_max_floor_dist - in_hit_above_base).max(0.0_f32);
    let perch_sweep_dist = in_max_floor_dist.max(0.0_f32) + capsule.radius;

    let mut perch_floor = compute_floor_dist(
        capsule,
        params,
        in_hit.location,
        perch_line_dist,
        perch_sweep_dist,
        test_radius,
        None,
        world,
    );

    if perch_floor.is_walkable_floor() {
        if in_hit_above_base + perch_floor.floor_dist > in_max_floor_dist {
            perch_floor.walkable_floor = false;
            return None;
        }
        return Some(perch_floor);
    }
    None
}

/// `UCharacterMovementComponent::FindFloor` (`0x24d1500`..`0x24d1cfd`).
pub fn find_floor(
    state: &MovementState,
    params: &MovementParams,
    capsule_location: Vec3,
    zero_delta: bool,
    downward_sweep_result: Option<&HitResult>,
    world: &dyn CollisionQuery,
) -> FindFloorResult {
    let height_check_adjust = if state.is_moving_on_ground() {
        FLOOR_WALKING_HEIGHT_ADJUST
    } else {
        -MAX_FLOOR_DIST
    };
    let floor_sweep_trace_dist = MAX_FLOOR_DIST.max(params.max_step_height + height_check_adjust);
    let floor_line_trace_dist = floor_sweep_trace_dist;

    if zero_delta
        && !state.force_next_floor_check
        && !state.just_teleported
        && state.current_floor.is_walkable_floor()
        && !state.based_on_dynamic_base
    {
        let mut cached = state.current_floor;
        cached.hit_result.start_penetrating = false;
        return cached;
    }

    let mut out = if floor_line_trace_dist > 0.0_f32 || floor_sweep_trace_dist > 0.0_f32 {
        compute_floor_dist(
            state.capsule,
            params,
            capsule_location,
            floor_line_trace_dist,
            floor_sweep_trace_dist,
            state.capsule.radius,
            downward_sweep_result,
            world,
        )
    } else {
        FindFloorResult::default()
    };

    // Perch radius check when standing near a ledge (`0x24d1a37`..`0x24d1b6a`).
    if out.blocking_hit && !out.line_trace && should_compute_perch_result(state.capsule.radius, params, &out.hit_result, true) {
        let mut max_perch_floor_dist = MAX_FLOOR_DIST.max(params.max_step_height + height_check_adjust);
        if state.is_moving_on_ground() {
            max_perch_floor_dist += params.perch_additional_height.max(0.0_f32);
        }
        let valid_perch_r = get_valid_perch_radius(state.capsule.radius, params);
        if let Some(perch_floor) = compute_perch_result(
            state.capsule,
            params,
            valid_perch_r,
            &out.hit_result,
            max_perch_floor_dist,
            world,
        ) {
            if !out.is_walkable_floor() {
                out.set_from_line_trace(
                    perch_floor.hit_result,
                    out.floor_dist,
                    out.floor_dist.min(perch_floor.floor_dist),
                    true,
                );
            }
        } else {
            out.walkable_floor = false;
        }
    }

    out
}

/// `UCharacterMovementComponent::AdjustFloorHeight` (`0x24ccc90`..`0x24cd04f`).
pub fn adjust_floor_height(
    state: &mut MovementState,
    params: &MovementParams,
    world: &dyn CollisionQuery,
) {
    if !state.current_floor.blocking_hit {
        return;
    }

    let old_floor_dist = state.current_floor.floor_dist;
    if state.current_floor.line_trace && old_floor_dist < MIN_FLOOR_DIST {
        return;
    }

    if old_floor_dist < MIN_FLOOR_DIST || old_floor_dist > MAX_FLOOR_DIST {
        let initial_z = state.location.z;
        let move_dist = AVG_FLOOR_DIST - old_floor_dist;
        let mut hit = HitResult::default();
        safe_move_updated_component(
            state,
            Vec3::new(0.0, 0.0, move_dist),
            true,
            &mut hit,
            world,
        );

        if !hit.is_valid_blocking_hit() {
            state.current_floor.floor_dist += move_dist;
        } else if move_dist > 0.0_f32 {
            let current_z = state.location.z;
            state.current_floor.floor_dist += current_z - initial_z;
        } else {
            let current_z = state.location.z;
            state.current_floor.floor_dist = current_z - hit.location.z;
            if is_walkable(params, &hit) {
                let d = state.current_floor.floor_dist;
                state.current_floor.set_from_sweep(hit, d, true);
            }
        }

        if !params.maintain_horizontal_ground_velocity || old_floor_dist < 0.0_f32 {
            state.just_teleported = true;
        }
    }
}

/// `UCharacterMovementComponent::ComputeGroundMovementDelta` (`0x24c7b10`..`0x24c7ec2`).
pub fn compute_ground_movement_delta(
    params: &MovementParams,
    delta: Vec3,
    ramp_hit: &HitResult,
    hit_from_line_trace: bool,
) -> Vec3 {
    let floor_normal = ramp_hit.impact_normal;
    let contact_normal = ramp_hit.normal;

    if floor_normal.z < ONE_MINUS_KINDA_SMALL
        && floor_normal.z > KINDA_SMALL_NUMBER
        && contact_normal.z > KINDA_SMALL_NUMBER
        && !hit_from_line_trace
        && is_walkable(params, ramp_hit)
    {
        // `0x24c7bec`..`0x24c7c0d`: exact dot order `(y*ny + x*nx) + z*nz`, divide by nz, negate.
        let floor_dot_delta =
            (delta.y * floor_normal.y + delta.x * floor_normal.x) + delta.z * floor_normal.z;
        let mut ramp_movement = Vec3::new(delta.x, delta.y, -(floor_dot_delta / floor_normal.z));

        if params.maintain_horizontal_ground_velocity {
            // ARK pawn-floor Z clamp (`0x24c7cf2`..`0x24c7d4a`).
            if ramp_hit.is_pawn {
                let sign = if ramp_movement.z > 0.0_f32 {
                    1.0_f32
                } else if ramp_movement.z < 0.0_f32 {
                    -1.0_f32
                } else {
                    0.0_f32
                };
                ramp_movement.z = ramp_movement.z.abs().min(delta.size()) * sign;
            }
            return ramp_movement;
        } else {
            return ramp_movement.safe_normal_rsqrt(SMALL_NUMBER) * delta.size();
        }
    }

    delta
}

/// `UCharacterMovementComponent::MaintainHorizontalGroundVelocity` (`0x24c8430`).
#[inline]
pub fn maintain_horizontal_ground_velocity(state: &mut MovementState, params: &MovementParams) {
    if state.velocity.z != 0.0_f32 {
        if params.maintain_horizontal_ground_velocity {
            state.velocity.z = 0.0_f32;
        } else {
            let speed = state.velocity.size();
            let dir_2d = state.velocity.safe_normal_2d_rsqrt(SMALL_NUMBER);
            state.velocity = dir_2d * speed;
        }
    }
}

/// `UCharacterMovementComponent::IsValidLandingSpot` (`0x24d1f20`).
pub fn is_valid_landing_spot(
    state: &MovementState,
    params: &MovementParams,
    capsule_location: Vec3,
    hit: &HitResult,
    world: &dyn CollisionQuery,
) -> bool {
    if !hit.blocking_hit {
        return false;
    }
    if !hit.start_penetrating {
        if !is_walkable(params, hit) {
            return false;
        }
        let lower_hemisphere_z = hit.location.z - state.capsule.hemisphere_offset();
        if hit.impact_point.z >= lower_hemisphere_z {
            return false;
        }
        if !is_within_edge_tolerance(hit.location, hit.impact_point, state.capsule.radius) {
            return false;
        }
    } else if hit.normal.z < KINDA_SMALL_NUMBER {
        return false;
    }

    let floor = find_floor(state, params, capsule_location, false, Some(hit), world);
    floor.is_walkable_floor()
}

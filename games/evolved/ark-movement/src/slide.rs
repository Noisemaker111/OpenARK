//! Safe swept movement, penetration resolution, surface sliding, two-wall adjust, and step-up.
//!
//! Verified against `ShooterGameServer.exe`:
//! - `UMovementComponent::SlideAlongSurface` (`0x25f1070`) + `UCharacterMovementComponent::SlideAlongSurface` (`0x24bbeb0`)
//! - `UMovementComponent::TwoWallAdjust` (`0x25f12b0`) + `UCharacterMovementComponent::TwoWallAdjust` (`0x24bc230`)
//! - `UCharacterMovementComponent::ComputeSlideVector` (`0x24bc490`)
//! - `UCharacterMovementComponent::HandleSlopeBoosting` (`0x24bc700`)
//! - `UCharacterMovementComponent::StepUp` (`0x24d2620`)
//! - `UShooterCharacterMovement::ResolvePenetrationImpl` (`Win 0xbbc2b0`, `Linux 0xd8a590`)

use crate::collision::{CollisionQuery, HitResult, StepDownResult};
use crate::floor::{find_floor, is_walkable, is_within_edge_tolerance};
use crate::math::{
    BAD_FLOOR_PENETRATION_LIMIT, FLAT_FLOOR_NORMAL_Z, KINDA_SMALL_NUMBER, MIN_FLOOR_DIST,
    SLOPE_BOOST_MIN_NORMAL_Z, SMALL_NUMBER, STEP_DOWN_EXTRA_HEIGHT, Vec3,
};
use crate::state::{MovementEvent, MovementParams, MovementState};

/// `UShooterCharacterMovement::ResolvePenetrationImpl` (`Win 0xbbc2b0`, `Linux 0xd8a590`).
///
/// Attempts to resolve an overlapping capsule by sweeping/moving out by `adjustment`.
/// Also enforces ARK's stock awake wild-dino stuck-in-floor rule: when `BadFloorPenetrationCount > 10`
/// and the hit obstacle is neither a character nor a structure, marks the wild dino destroyed.
pub fn resolve_penetration(
    state: &mut MovementState,
    adjustment: Vec3,
    hit: &HitResult,
    world: &dyn CollisionQuery,
) -> bool {
    if state.is_awake_wild_dino
        && state.bad_floor_penetration_count > BAD_FLOOR_PENETRATION_LIMIT
        && !hit.is_pawn
        && !hit.is_structure
    {
        state.destroyed_by_bad_floor = true;
        state.events.push(MovementEvent::WildDinoDestroyedInFloor {
            count: state.bad_floor_penetration_count,
        });
        return false;
    }

    if adjustment.is_zero() {
        return false;
    }

    let candidate = state.location + adjustment;
    if !world.overlap_capsule(candidate, state.capsule) {
        state.location = candidate;
        return true;
    }

    // Try nudging slightly further along adjustment normal (`UMovementComponent::ResolvePenetrationImpl`).
    let extra = candidate + adjustment.safe_normal_rsqrt(SMALL_NUMBER) * 0.25_f32;
    if !world.overlap_capsule(extra, state.capsule) {
        state.location = extra;
        return true;
    }

    false
}

/// `UMovementComponent::SafeMoveUpdatedComponent` (`0x25f08e0`).
///
/// Moves the capsule by `delta`. If `sweep` is true, sweeps against `world`; on start-penetrating
/// hits, resolves penetration and retries once.
pub fn safe_move_updated_component(
    state: &mut MovementState,
    delta: Vec3,
    sweep: bool,
    out_hit: &mut HitResult,
    world: &dyn CollisionQuery,
) -> bool {
    *out_hit = HitResult::default();
    if delta.is_zero() {
        return true;
    }

    if !sweep {
        state.location += delta;
        return true;
    }

    let start = state.location;
    let end = start + delta;
    if let Some(hit) = world.sweep_capsule(start, end, state.capsule) {
        *out_hit = hit;
        if hit.start_penetrating {
            let adj = world.penetration_adjustment(&hit);
            if resolve_penetration(state, adj, &hit, world) {
                // Retry the sweep from the resolved location.
                let retry_start = state.location;
                let retry_end = retry_start + delta;
                if let Some(retry_hit) = world.sweep_capsule(retry_start, retry_end, state.capsule) {
                    *out_hit = retry_hit;
                    if !retry_hit.start_penetrating {
                        state.location = retry_hit.location;
                        return true;
                    }
                    return false;
                } else {
                    *out_hit = HitResult::default();
                    state.location = retry_end;
                    return true;
                }
            }
            return false;
        }
        state.location = hit.location;
        return true;
    }

    state.location = end;
    true
}

/// `UCharacterMovementComponent::AdjustUpperHemisphereImpact` (`0x24bc9a0`).
#[inline]
pub fn adjust_upper_hemisphere_impact(
    params: &MovementParams,
    delta: Vec3,
    hit: &HitResult,
) -> Vec3 {
    let mut normal = hit.normal;
    normal.z *= params.upper_impact_normal_scale;
    let n = normal.safe_normal_rsqrt(SMALL_NUMBER);
    if n.is_zero() {
        delta
    } else {
        delta.vector_plane_project(n)
    }
}

/// `UCharacterMovementComponent::HandleSlopeBoosting` (`0x24bc700`..`0x24bc994`).
pub fn handle_slope_boosting(
    slide_result: Vec3,
    delta: Vec3,
    time: f32,
    normal: Vec3,
    hit: &HitResult,
) -> Vec3 {
    let mut result = slide_result;
    if result.z > 0.0_f32 {
        // `0x24bc728`..`0x24bc76a`: falling down into a steep wall (`ImpactNormal.Z < 0.08f`)
        // must not bounce the character upward.
        if delta.z < 0.0_f32 && hit.impact_normal.z < SLOPE_BOOST_MIN_NORMAL_Z {
            return Vec3::new(0.0, 0.0, delta.z);
        }

        let z_limit = delta.z * time;
        if result.z - z_limit > KINDA_SMALL_NUMBER && z_limit > KINDA_SMALL_NUMBER {
            let scale = z_limit / result.z;
            result = result * scale;
            let remainder = slide_result - result;
            let flat_normal = Vec3::new(normal.x, normal.y, 0.0).safe_normal_2d_rsqrt(SMALL_NUMBER);
            let projected_rem = Vec3::new(remainder.x, remainder.y, 0.0).vector_plane_project(flat_normal);
            result += projected_rem;
        }
    }
    result
}

/// `UCharacterMovementComponent::ComputeSlideVector` (`0x24bc490`..`0x24bc6f7`).
pub fn compute_slide_vector(
    state: &MovementState,
    params: &MovementParams,
    delta: Vec3,
    time: f32,
    normal: Vec3,
    hit: &HitResult,
) -> Vec3 {
    let mut adj_delta = delta;
    let falling = state.is_falling();
    if falling && adj_delta.z > 0.0_f32 && hit.normal.z < KINDA_SMALL_NUMBER {
        let upper_hemisphere_z =
            state.location.z + state.capsule.hemisphere_offset() + KINDA_SMALL_NUMBER;
        if hit.impact_point.z > upper_hemisphere_z
            && is_within_edge_tolerance(hit.location, hit.impact_point, state.capsule.radius)
        {
            adj_delta = adjust_upper_hemisphere_impact(params, adj_delta, hit);
        }
    }

    let mut result = adj_delta.vector_plane_project(normal) * time;
    if falling && result.z > 0.0_f32 {
        result = handle_slope_boosting(result, adj_delta, time, normal, hit);
    }
    result
}

/// `UMovementComponent::TwoWallAdjust` (`0x25f12b0`..`0x25f1684`) +
/// `UCharacterMovementComponent::TwoWallAdjust` (`0x24bc230`..`0x24bc48f`).
pub fn two_wall_adjust(
    state: &MovementState,
    params: &MovementParams,
    delta: &mut Vec3,
    hit: &HitResult,
    old_hit_normal: Vec3,
) {
    let in_delta = *delta;
    let hit_normal = hit.normal;

    // Base `UMovementComponent::TwoWallAdjust`:
    let dot_normals = old_hit_normal.dot(hit_normal);
    if dot_normals <= 0.0_f32 {
        // Crease between opposing walls: move along their cross product (`0x24f135b`..`0x25f1526`).
        let new_dir = hit_normal.cross(old_hit_normal).safe_normal_rsqrt(SMALL_NUMBER);
        let mut adjusted = new_dir * (in_delta.dot(new_dir) * (1.0_f32 - hit.time));
        if adjusted.dot(in_delta) < 0.0_f32 {
            adjusted = -adjusted;
        }
        *delta = adjusted;
    } else {
        // Walls face a similar direction: project along the new wall normal (`0x25f152b`..`0x25f1652`).
        let mut adjusted = in_delta.vector_plane_project(hit_normal) * (1.0_f32 - hit.time);
        if adjusted.dot(in_delta) <= 0.0_f32 {
            *delta = Vec3::ZERO;
        } else {
            // Nearly parallel normals: nudge slightly off the wall (`0.1f`, `0x25f1604`).
            if (dot_normals - 1.0_f32).abs() < KINDA_SMALL_NUMBER {
                adjusted += hit_normal * 0.1_f32;
            }
            *delta = adjusted;
        }
    }

    // `UCharacterMovementComponent::TwoWallAdjust` (`0x24bc25e`..`0x24bc47e`): walking Z rules.
    if state.is_moving_on_ground() {
        if delta.z > 0.0_f32 {
            if (hit.normal.z >= params.walkable_floor_z || is_walkable(params, hit))
                && hit.normal.z > KINDA_SMALL_NUMBER
            {
                // Maintain horizontal delta while climbing walkable ramp crease.
                let time = 1.0_f32 - hit.time;
                let dir_z = delta.safe_normal_rsqrt(SMALL_NUMBER).z;
                let scaled_z = (dir_z * in_delta.size()) / hit.normal.z * time;
                *delta = Vec3::new(in_delta.x * time, in_delta.y * time, scaled_z);
            } else {
                delta.z = 0.0_f32;
            }
        } else if delta.z < 0.0_f32
            && state.current_floor.floor_dist < MIN_FLOOR_DIST
            && state.current_floor.blocking_hit
        {
            delta.z = 0.0_f32;
        }
    }
}

/// `UCharacterMovementComponent::SlideAlongSurface` (`0x24bbeb0`..`0x24bc220`) calling
/// `UMovementComponent::SlideAlongSurface` (`0x25f1070`..`0x25f12a4`).
pub fn slide_along_surface(
    state: &mut MovementState,
    params: &MovementParams,
    delta: Vec3,
    time: f32,
    in_normal: Vec3,
    hit: &mut HitResult,
    world: &dyn CollisionQuery,
) -> f32 {
    if !hit.blocking_hit || !params.can_slide {
        return 0.0_f32;
    }

    let mut normal = in_normal;
    if state.is_moving_on_ground() {
        if normal.z > 0.0_f32 {
            if !is_walkable(params, hit) {
                normal = normal.safe_normal_2d_rsqrt(SMALL_NUMBER);
            }
        } else if normal.z < -KINDA_SMALL_NUMBER
            && state.current_floor.floor_dist < MIN_FLOOR_DIST
            && state.current_floor.blocking_hit
        {
            let floor_normal = state.current_floor.hit_result.normal;
            if floor_normal.dot(delta) < 0.0_f32 && floor_normal.z < FLAT_FLOOR_NORMAL_Z {
                normal = floor_normal;
            }
            normal = normal.safe_normal_2d_rsqrt(SMALL_NUMBER);
        }
    }

    // `UMovementComponent::SlideAlongSurface`:
    let mut percent_time_applied = 0.0_f32;
    let old_hit_normal = normal;
    let mut slide_delta = compute_slide_vector(state, params, delta, time, normal, hit);

    if slide_delta.dot(delta) > 0.0_f32 {
        safe_move_updated_component(state, slide_delta, true, hit, world);
        let first_hit_percent = hit.time;
        percent_time_applied = first_hit_percent;

        if hit.is_valid_blocking_hit() {
            two_wall_adjust(state, params, &mut slide_delta, hit, old_hit_normal);
            if !slide_delta.is_nearly_zero(1e-3_f32) {
                safe_move_updated_component(state, slide_delta, true, hit, world);
                let second_hit_percent = hit.time * (1.0_f32 - first_hit_percent);
                percent_time_applied += second_hit_percent;
            }
        }
        return percent_time_applied.clamp(0.0_f32, 1.0_f32);
    }

    percent_time_applied
}

/// `UCharacterMovementComponent::CanStepUp` (`0x24d24a0`).
#[inline]
pub fn can_step_up(hit: &HitResult) -> bool {
    hit.is_valid_blocking_hit() && hit.can_character_step_up
}

/// `UCharacterMovementComponent::StepUp` (`0x24d2620`..`0x24d2fa5`).
///
/// Exact 3-stage UE 4.5 step-up:
/// 1. Step up by `StepTravelUpHeight = Max(0, MaxStepHeight - Max(0, FloorDist))` (if grounded).
/// 2. Step forward by `delta` (sliding if partially blocked while grounded).
/// 3. Step down by `StepTravelDownHeight = MaxStepHeight + 2.0f * MAX_FLOOR_DIST` (`+ 4.8f`).
/// Reverts the capsule position cleanly if the landing spot is too high, unwalkable, outside edge
/// tolerance, or fails the `FindFloor` verification.
pub fn step_up(
    state: &mut MovementState,
    params: &MovementParams,
    grav_dir: Vec3,
    delta: Vec3,
    in_hit: &HitResult,
    out_step_down: Option<&mut StepDownResult>,
    world: &dyn CollisionQuery,
) -> bool {
    if !can_step_up(in_hit) || params.max_step_height <= 0.0_f32 {
        return false;
    }

    let old_location = state.location;
    let pawn_radius = state.capsule.radius;
    let pawn_half_height = state.capsule.half_height;

    // Impact must be on the lower hemisphere (`0x24d2786`..`0x24d27a7`).
    let upper_limit = old_location.z + (pawn_half_height - pawn_radius);
    let lower_limit = old_location.z - pawn_half_height;
    if in_hit.impact_point.z > upper_limit || in_hit.impact_point.z <= lower_limit {
        return false;
    }

    let max_step_height = if in_hit.step_height_override > 0.0_f32 {
        in_hit.step_height_override
    } else {
        params.max_step_height
    };

    let mut step_travel_up_height = max_step_height;
    let mut step_travel_down_height = max_step_height;
    let initial_impact_z = -(in_hit.impact_normal.dot(grav_dir));

    let mut pawn_initial_floor_base_z = old_location.z - pawn_half_height;
    let mut pawn_floor_point_z = pawn_initial_floor_base_z;

    if state.is_moving_on_ground() && state.current_floor.is_walkable_floor() {
        let floor_dist = state.current_floor.floor_dist.max(0.0_f32);
        step_travel_up_height = (max_step_height - floor_dist).max(0.0_f32);

        let hit_within_edge = is_within_edge_tolerance(in_hit.location, in_hit.impact_point, pawn_radius);
        if !state.current_floor.line_trace && hit_within_edge {
            pawn_floor_point_z = state.current_floor.hit_result.impact_point.z;
        } else {
            pawn_floor_point_z -= state.current_floor.floor_dist;
        }
        pawn_initial_floor_base_z = pawn_floor_point_z;
    }

    // Save state for scoped revert on failure.
    let saved_location = state.location;

    // Stage 1: step up (`0x24d2988`..`0x24d29e6`).
    let mut sweep_up_hit = HitResult::default();
    let step_up_delta = -grav_dir * step_travel_up_height;
    safe_move_updated_component(state, step_up_delta, true, &mut sweep_up_hit, world);

    // Stage 2: step forward (`0x24d29eb`..`0x24d2b04`).
    let mut hit = HitResult::default();
    safe_move_updated_component(state, delta, true, &mut hit, world);

    if hit.blocking_hit {
        if hit.start_penetrating {
            state.location = saved_location;
            return false;
        }
        if state.is_falling() {
            state.last_step_up_time = state.world_time;
            return true;
        }
        let forward_hit_time = hit.time;
        let slide_normal = hit.normal;
        let slide_time = slide_along_surface(
            state,
            params,
            delta,
            1.0_f32 - forward_hit_time,
            slide_normal,
            &mut hit,
            world,
        );
        if state.is_falling() || (forward_hit_time == 0.0_f32 && slide_time == 0.0_f32) {
            state.location = saved_location;
            return false;
        }
    }

    // Stage 3: step down (`0x24d2b1e`..`0x24d2e85`): `StepTravelDownHeight + 2 * MAX_FLOOR_DIST` (`4.8f`).
    step_travel_down_height += STEP_DOWN_EXTRA_HEIGHT;
    let step_down_delta = grav_dir * step_travel_down_height;
    safe_move_updated_component(state, step_down_delta, true, &mut hit, world);

    if hit.start_penetrating {
        state.location = saved_location;
        return false;
    }

    let mut step_down_result = StepDownResult::default();
    if hit.blocking_hit {
        let step_height = hit.impact_point.z - pawn_initial_floor_base_z;
        if step_height > max_step_height {
            state.location = saved_location;
            return false;
        }

        if !is_walkable(params, &hit) {
            let moving_into = hit.impact_normal.dot(delta) < 0.0_f32;
            if moving_into || hit.location.z > old_location.z {
                state.location = saved_location;
                return false;
            }
        }

        if !is_within_edge_tolerance(hit.location, hit.impact_point, pawn_radius) {
            state.location = saved_location;
            return false;
        }

        if step_height > 0.0_f32 && !can_step_up(&hit) {
            state.location = saved_location;
            return false;
        }

        if out_step_down.is_some() {
            let floor = find_floor(state, params, state.location, false, Some(&hit), world);
            if hit.location.z > old_location.z
                && !floor.blocking_hit
                && initial_impact_z < SLOPE_BOOST_MIN_NORMAL_Z
            {
                state.location = saved_location;
                return false;
            }
            step_down_result.computed_floor = true;
            step_down_result.floor_result = floor;
        }
    }

    if let Some(out) = out_step_down {
        *out = step_down_result;
    }

    if !params.maintain_horizontal_ground_velocity {
        state.just_teleported = true;
    }
    state.last_step_up_time = state.world_time;
    state.events.push(MovementEvent::SteppedUp {
        delta_z: state.location.z - old_location.z,
    });
    true
}

//! Surface sliding, slope-boost clamping, two-wall corner adjust, and penetration resolution.
//!
//! Verified against `ShooterGameServer.pdb`:
//! - `UCharacterMovementComponent::ComputeSlideVector` (`0x024bc490`)
//! - `UCharacterMovementComponent::HandleSlopeBoosting` (`0x024bc700`)
//! - `UCharacterMovementComponent::SlideAlongSurface` (`0x024bbeb0`)
//! - `UShooterCharacterMovement::SlideAlongSurface` (`0x00bc0aa0`)
//! - `UCharacterMovementComponent::TwoWallAdjust` (`0x024bc230`)
//! - `UShooterCharacterMovement::ResolvePenetrationImpl` (`0x00bbc2b0`, Linux `0xd8a590`)

use crate::collision::CollisionQuery;
use crate::config::{BAD_FLOOR_PENETRATION_LIMIT, MovementConfig};
use crate::floor::{is_walkable, is_within_edge_tolerance};
use crate::math::{
    KINDA_SMALL_NUMBER, MIN_FLOOR_DIST, SMALL_NUMBER,
    VERTICAL_SLOPE_NORMAL_Z, Vec3,
};
use crate::types::{
    CapsuleShape, FindFloorResult, HitActorKind, HitResult, MovementEvent, MovementMode,
};

// PhysFalling and ResolvePenetrationImpl consume the platform C runtime's rand stream.
unsafe extern "C" {
    fn rand() -> std::ffi::c_int;
}

pub(crate) fn stock_rand_fraction() -> f32 {
    // UShooterCharacterMovement::ResolvePenetrationImpl divides by the CRT RAND_MAX.
    #[cfg(windows)]
    const RAND_MAX: std::ffi::c_int = 32_767;
    #[cfg(not(windows))]
    const RAND_MAX: std::ffi::c_int = std::ffi::c_int::MAX;

    // SAFETY: rand takes no arguments and returns a value in 0..=RAND_MAX.
    unsafe { rand() as f32 / RAND_MAX as f32 }
}

/// Result of moving the updated capsule with sweep & penetration resolution.
#[derive(Clone, Copy, Debug, Default)]
pub struct SafeMoveResult {
    pub moved: bool,
    pub hit: HitResult,
    pub(crate) trace_start: Vec3,
    pub(crate) trace_end: Vec3,
    pub(crate) depenetrated: bool,
}

/// Exact UE 4.5 `UMovementComponent::GetPenetrationAdjustment` (push out along normal by depth + 0.125 cm).
#[inline]
pub fn get_penetration_adjustment(hit: &HitResult) -> Vec3 {
    if !hit.start_penetrating {
        return Vec3::ZERO;
    }
    // UMovementComponent::GetPenetrationAdjustment uses the default p.PenetrationPullbackDistance.
    const PENETRATION_PULLBACK_DISTANCE: f32 = 0.125;
    let depth = if hit.penetration_depth > 0.0 {
        hit.penetration_depth
    } else {
        PENETRATION_PULLBACK_DISTANCE
    };
    hit.normal * (depth + PENETRATION_PULLBACK_DISTANCE)
}

/// Mirrors `UShooterCharacterMovement::ResolvePenetrationImpl` (`0x00bbc2b0`) and
/// `UMovementComponent::ResolvePenetrationImpl`.
///
/// Emits `MovementEvent::BadFloorPenetrationDestroy` if an awake wild dino exceeds
/// `BAD_FLOOR_PENETRATION_LIMIT` (10) against non-character, non-structure geometry.
#[allow(clippy::too_many_arguments)]
pub fn resolve_penetration<Q: CollisionQuery>(
    location: &mut Vec3,
    capsule: CapsuleShape,
    adjustment: Vec3,
    hit: &HitResult,
    config: &MovementConfig,
    bad_floor_penetration_count: i32,
    events: &mut Vec<MovementEvent>,
    world: &Q,
) -> bool {
    // Floor-query hits have a location but carry no TraceEnd through HitResult.
    resolve_sweep_penetration(
        location, capsule, adjustment, hit, hit.location, None, config,
        bad_floor_penetration_count, events, world,
    )
}

/// UShooterCharacterMovement::ResolvePenetrationImpl (0x00bbc2b0).
#[allow(clippy::too_many_arguments)]
pub(crate) fn resolve_sweep_penetration<Q: CollisionQuery>(
    location: &mut Vec3,
    capsule: CapsuleShape,
    mut adjustment: Vec3,
    hit: &HitResult,
    trace_start: Vec3,
    trace_end: Option<Vec3>,
    config: &MovementConfig,
    bad_floor_penetration_count: i32,
    events: &mut Vec<MovementEvent>,
    world: &Q,
) -> bool {
    // Stock compares character root positions. The reported movement-base location
    // supplies the hit capsule center when the collision backend exposes it.
    if hit.actor_kind == HitActorKind::Character
        && let Some(other) = hit.base_id.and_then(|id| world.base_transform(id))
    {
        let separation = *location - other.location;
        if separation.x.abs() < 4.0 && separation.y.abs() < 4.0 && separation.z.abs() < 4.0 {
            let y = stock_rand_fraction() * 2.0 - 1.0;
            let x = stock_rand_fraction() * 2.0 - 1.0;
            adjustment = Vec3::new(x, y, 0.0).safe_normal(SMALL_NUMBER) * 10.0;
        }
    }

    if config.is_awake_wild_dino
        && bad_floor_penetration_count > BAD_FLOOR_PENETRATION_LIMIT
        && !matches!(hit.actor_kind, HitActorKind::Character | HitActorKind::Structure)
    {
        events.push(MovementEvent::BadFloorPenetrationDestroy {
            count: bad_floor_penetration_count,
            location: *location,
        });
        return false;
    }

    if adjustment.size_squared_2d() < SMALL_NUMBER {
        adjustment.x += 0.8;
    }
    if adjustment.is_zero() {
        return false;
    }

    // GetCollisionShape(0.1) inflates both the radius and half height.
    let inflated = CapsuleShape::new(capsule.radius + 0.1, capsule.half_height + 0.1);
    if !world.overlap_capsule(trace_start + adjustment, inflated) {
        *location += adjustment;
        return true;
    }

    if move_with_sweep(location, capsule, adjustment, world).moved {
        return true;
    }

    // The supported movement modes have no plane constraint.
    if let Some(trace_end) = trace_end {
        let attempted_delta = trace_end - trace_start;
        if !attempted_delta.is_zero() {
            return move_with_sweep(location, capsule, adjustment + attempted_delta, world).moved;
        }
    }
    false
}

// UPrimitiveComponent::MoveComponentImpl (0x142641070) pulls the move time
// back after ComponentSweepMulti. Leave the geometric contact intact for
// floor and impact queries. The gap lets the next slide clear the same face.
fn swept_destination(start: Vec3, delta: Vec3, hit: &mut HitResult) -> Vec3 {
    let distance = delta.size();
    if distance <= SMALL_NUMBER {
        return start;
    }
    let inv = distance.recip();
    let back = 0.1_f32.clamp(0.1 * inv, inv) + 0.001;
    hit.time = (hit.time - back).clamp(0., 1.);
    start + delta * hit.time
}

/// Mirrors `UMovementComponent::SafeMoveUpdatedComponent`: sweeps capsule from `*location`
/// by `delta`; if initially penetrating, resolves penetration and retries once.
#[allow(clippy::too_many_arguments)]
pub fn safe_move_updated_component<Q: CollisionQuery>(
    location: &mut Vec3,
    capsule: CapsuleShape,
    delta: Vec3,
    sweep: bool,
    config: &MovementConfig,
    bad_floor_penetration_count: i32,
    events: &mut Vec<MovementEvent>,
    world: &Q,
) -> SafeMoveResult {
    if !sweep {
        *location += delta;
        return SafeMoveResult { moved: true, ..Default::default() };
    }

    let mut result = move_with_sweep(location, capsule, delta, world);
    if result.hit.start_penetrating {
        let hit = result.hit;
        let adj = get_penetration_adjustment(&hit);
        if resolve_sweep_penetration(
            location,
            capsule,
            adj,
            &hit,
            result.trace_start,
            Some(result.trace_end),
            config,
            bad_floor_penetration_count,
            events,
            world,
        ) {
            result = move_with_sweep(location, capsule, delta, world);
            result.depenetrated = true;
        }
    }
    result
}

fn move_with_sweep<Q: CollisionQuery>(
    location: &mut Vec3,
    capsule: CapsuleShape,
    delta: Vec3,
    world: &Q,
) -> SafeMoveResult {
    let start = *location;
    let end = start + delta;
    let mut result = SafeMoveResult {
        trace_start: start,
        trace_end: end,
        ..Default::default()
    };
    // UPrimitiveComponent::MoveComponentImpl (0x02641070) skips tiny sweeps
    // when the component's rotation is unchanged.
    if delta.size_squared() <= 1.5999998e-07 {
        result.moved = true;
        return result;
    }
    if let Some(mut hit) = world.sweep_capsule(start, end, capsule) {
        if !hit.start_penetrating {
            *location = swept_destination(start, delta, &mut hit);
        }
        result.hit = hit;
        result.moved = *location != start;
    } else {
        *location = end;
        result.moved = true;
    }
    result
}

/// Exact UE 4.5 `UCharacterMovementComponent::HandleSlopeBoosting` (`0x024bc700`).
///
/// Prevents a character moving downward or horizontally into a steep/vertical wall from being
/// boosted upward along the wall normal.
pub fn handle_slope_boosting(
    slide_result: Vec3,
    delta: Vec3,
    time: f32,
    normal: Vec3,
    hit: &HitResult,
) -> Vec3 {
    let mut result = slide_result;
    if result.z > 0.0 {
        // Don't move any higher than we originally intended.
        let z_limit = delta.z * time;
        if delta.z < 0.0 && hit.impact_normal.z < VERTICAL_SLOPE_NORMAL_Z {
            // Moving downward into a nearly vertical wall: disallow upward deflection (`0x024bc728..0x024bc76a`).
            return Vec3::new(0.0, 0.0, delta.z);
        }
        if result.z - z_limit > KINDA_SMALL_NUMBER && z_limit > KINDA_SMALL_NUMBER {
            // Rescale slide so Z matches z_limit, then project remaining horizontal delta onto 2D wall normal.
            let scale = z_limit / result.z;
            let scaled = result * scale;
            let remainder = result - scaled;
            let normal_2d = normal.safe_normal_2d(SMALL_NUMBER);
            let horiz_rem = Vec3::new(remainder.x, remainder.y, 0.0).plane_project(normal_2d);
            result = scaled + horiz_rem;
        }
    }
    result
}

/// `UCharacterMovementComponent::ComputeSlideVector` (0x024bc490).
pub fn compute_slide_vector(
    mut delta: Vec3,
    time: f32,
    normal: Vec3,
    hit: &HitResult,
    mode: MovementMode,
    location: Vec3,
    capsule: CapsuleShape,
) -> Vec3 {
    if mode == MovementMode::Falling {
        // AdjustUpperHemisphereImpact (0x024bc9a0). Stock uses the current capsule
        // center for height and the sweep hit's location for its edge check.
        if delta.z > 0.0
            && hit.normal.z < KINDA_SMALL_NUMBER
            && hit.impact_point.z > location.z + capsule.hemisphere_offset() + KINDA_SMALL_NUMBER
            && is_within_edge_tolerance(hit.location, hit.impact_point, capsule.radius)
        {
            // UCharacterMovementComponent constructor (0x024b2700), UpperImpactNormalScale.
            const UPPER_IMPACT_NORMAL_SCALE: f32 = 0.5;
            delta.z *= (1.0 - hit.normal.z.abs() * UPPER_IMPACT_NORMAL_SCALE).clamp(0.0, 1.0);
        }
        let result = delta.plane_project(normal) * time;
        if result.z > 0.0 {
            return handle_slope_boosting(result, delta, time, normal, hit);
        }
        return result;
    }
    delta.plane_project(normal) * time
}

/// Exact UE 4.5 `UMovementComponent::TwoWallAdjust` + `UCharacterMovementComponent::TwoWallAdjust` (`0x024bc230`).
pub fn two_wall_adjust(
    delta: &mut Vec3,
    hit: &HitResult,
    old_hit_normal: Vec3,
    mode: MovementMode,
    current_floor: &FindFloorResult,
    config: &MovementConfig,
) {
    let in_delta = *delta;

    // UMovementComponent::TwoWallAdjust (0x1425f12b0). Both projections
    // consume only what remains after the first slide hit the second face.
    let hit_normal = hit.normal;
    let alignment = old_hit_normal.dot(hit_normal);
    let remaining = 1.0 - hit.time;
    if alignment <= 0.0 {
        // Acute corner (90 degrees or sharper): slide along crease = cross(hit_normal, old_hit_normal).
        let new_dir = hit_normal.cross(old_hit_normal).safe_normal(SMALL_NUMBER);
        *delta = new_dir * (in_delta.dot(new_dir) * remaining);
        if delta.dot(in_delta) < 0.0 {
            *delta = *delta * -1.0;
        }
    } else {
        // Obtuse corner: project onto new hit normal; stop if it reverses direction.
        *delta = delta.plane_project(hit_normal) * remaining;
        if delta.dot(in_delta) <= 0.0 {
            *delta = Vec3::ZERO;
        } else if (alignment - 1.0).abs() < KINDA_SMALL_NUMBER {
            *delta += hit_normal * 0.1;
        }
    }

    // `UCharacterMovementComponent::TwoWallAdjust` (`0x024bc25e..0x024bc48f`):
    if mode.is_moving_on_ground() {
        if delta.z > 0.0 {
            if (hit.normal.z >= config.walkable_floor_z || is_walkable(hit, config))
                && hit.normal.z > KINDA_SMALL_NUMBER
            {
                // Maintain horizontal velocity up a walkable ramp (`0x024bc2ba..0x024bc446`).
                let time = 1.0 - hit.time;
                let scaled_delta = delta.safe_normal(SMALL_NUMBER) * in_delta.size();
                *delta = Vec3::new(
                    in_delta.x * time,
                    in_delta.y * time,
                    (scaled_delta.z / hit.normal.z) * time,
                );
            } else {
                delta.z = 0.0;
            }
        } else if delta.z < 0.0
            && current_floor.floor_dist < MIN_FLOOR_DIST
            && current_floor.blocking_hit
        {
            // Don't push downward into the floor (`0x024bc45d..0x024bc477`).
            delta.z = 0.0;
        }
    }
}

/// Exact UE 4.5 + ARK `UCharacterMovementComponent::SlideAlongSurface` (`0x024bbeb0`) /
/// `UShooterCharacterMovement::SlideAlongSurface` (`0x00bc0aa0`).
///
/// Returns fraction of `time` actually applied (0.0..=1.0).
#[allow(clippy::too_many_arguments)]
pub fn slide_along_surface<Q: CollisionQuery>(
    location: &mut Vec3,
    capsule: CapsuleShape,
    delta: Vec3,
    time: f32,
    in_normal: Vec3,
    hit: &mut HitResult,
    mode: MovementMode,
    current_floor: &FindFloorResult,
    config: &MovementConfig,
    bad_floor_penetration_count: i32,
    events: &mut Vec<MovementEvent>,
    world: &Q,
) -> f32 {
    if !hit.blocking_hit || !config.can_slide {
        return 0.0;
    }

    let mut normal = in_normal;
    // `UShooterCharacterMovement::SlideAlongSurface` (`0x140bc0aa0`): apply horizontal normal
    // projection both while moving on ground AND when swimming with water-exit prevention active.
    // UCharacterMovementComponent::SlideAlongSurface / UShooterCharacterMovement::SlideAlongSurface.
    const NEAR_UPWARD_FLOOR_NORMAL_Z: f32 = 0.99999;
    let horizontal_slide_mode = mode.is_moving_on_ground()
        || (mode == MovementMode::Swimming
            && (config.prevent_exiting_water || config.force_prevent_exiting_water));
    if horizontal_slide_mode {
        // Do not slide up/down steep walls (`0x1424bbef0` / `0x140bc0aa0`).
        if normal.z > 0.0 {
            if !is_walkable(hit, config) {
                normal = normal.safe_normal_2d(SMALL_NUMBER);
            }
        } else if normal.z < -KINDA_SMALL_NUMBER {
            // Ceiling / overhang hit while grounded (`0x1424bbeb0` lines 24545-24570):
            // substitute floor normal if moving into a sloped floor, then unconditionally
            // project to 2D so we do not push downward into the floor.
            if current_floor.floor_dist < MIN_FLOOR_DIST && current_floor.blocking_hit {
                let floor_normal = current_floor.hit_result.normal;
                if floor_normal.dot(delta) < 0.0 && floor_normal.z < NEAR_UPWARD_FLOOR_NORMAL_Z {
                    normal = floor_normal;
                }
                normal = normal.safe_normal_2d(SMALL_NUMBER);
            }
        }
    }

    let mut slide_delta = compute_slide_vector(delta, time, normal, hit, mode, *location, capsule);
    // UMovementComponent::SlideAlongSurface has this direction check for the first sweep.
    if slide_delta.dot(delta) <= 0.0 {
        return 0.0;
    }

    *hit = safe_move_updated_component(
        location,
        capsule,
        slide_delta,
        true,
        config,
        bad_floor_penetration_count,
        events,
        world,
    ).hit;
    let first_hit_time = hit.time;
    if !hit.is_valid_blocking_hit() {
        return first_hit_time.clamp(0.0, 1.0);
    }

    // Record where the stock function dispatches HandleImpact.
    events.push(MovementEvent::SweepHit { stage: "surface slide impact", hit: *hit });
    two_wall_adjust(&mut slide_delta, hit, normal, mode, current_floor, config);
    // UMovementComponent::SlideAlongSurface (0x025f1070): a component with magnitude
    // at least 0.001 is sufficient for the second sweep.
    const MIN_SECOND_SLIDE_COMPONENT: f32 = 0.001;
    if slide_delta.x.abs() < MIN_SECOND_SLIDE_COMPONENT
        && slide_delta.y.abs() < MIN_SECOND_SLIDE_COMPONENT
        && slide_delta.z.abs() < MIN_SECOND_SLIDE_COMPONENT
    {
        return first_hit_time.clamp(0.0, 1.0);
    }

    *hit = safe_move_updated_component(
        location,
        capsule,
        slide_delta,
        true,
        config,
        bad_floor_penetration_count,
        events,
        world,
    ).hit;
    if hit.blocking_hit {
        events.push(MovementEvent::SweepHit { stage: "second surface slide impact", hit: *hit });
    }
    (first_hit_time + (1.0 - first_hit_time) * hit.time).clamp(0.0, 1.0)
}

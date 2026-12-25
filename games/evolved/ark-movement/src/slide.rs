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
    VERTICAL_SLOPE_NORMAL_Z, Vec3, stock_inv_sqrt,
};
use crate::types::{
    CapsuleShape, FindFloorResult, HitActorKind, HitResult, MovementEvent, MovementMode,
};

// PhysFalling and ResolvePenetrationImpl use the CRT stream. Its seed and prior
// draws are absent from movement recordings, so replays cannot restore its state.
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
    pub(crate) depenetrated: bool,
}

/// `UMovementComponent::GetPenetrationAdjustment` (`0x1425f0a10`) with the default pullback and no plane constraint.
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

/// `UShooterCharacterMovement::ResolvePenetrationImpl` (`0x140bbc2b0`).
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
    let mut adjustment = adjustment;
    // Stock compares character root positions. The reported movement-base location
    // supplies the hit capsule center when the collision backend exposes it.
    // Owner and hit-actor slot +0x878 both return true for survivors and dinos.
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
        && !config.dino_has_rider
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
    if adjustment.is_zero() || !config.has_updated_component {
        return false;
    }

    // GetCollisionShape(0.1) inflates both the radius and half height.
    let inflated = CapsuleShape::new(capsule.radius + 0.1, capsule.half_height + 0.1);
    let adjusted_start = hit.trace_start + adjustment;
    let check_line = config.use_additional_line_penetration_checks
        || (config.is_dino && config.dino_has_rider);
    if (!check_line
        || !world.penetration_line_trace(hit.trace_start, adjusted_start).is_some_and(|hit| hit.blocking_hit))
        && !world.overlap_capsule(adjusted_start, inflated)
    {
        *location += adjustment;
        return true;
    }

    if move_with_sweep(location, capsule, adjustment, world).moved {
        return true;
    }

    // The +0x4c8 virtual constrains the trace delta to a plane. The supported
    // movement model has no plane constraint.
    let attempted_delta = hit.trace_end - hit.trace_start;
    if !attempted_delta.is_zero() {
        return move_with_sweep(location, capsule, adjustment + attempted_delta, world).moved;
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

/// `UMovementComponent::SafeMoveUpdatedComponent` (`0x1425f08e0`) sweeps the capsule from `*location`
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
    safe_move_updated_component_with_hit(
        location, capsule, delta, sweep, HitResult::default(), config,
        bad_floor_penetration_count, events, world,
    )
}

/// `UMovementComponent::SafeMoveUpdatedComponent` (`0x1425f08e0`) with a reused hit result.
#[allow(clippy::too_many_arguments)]
pub(crate) fn safe_move_updated_component_with_hit<Q: CollisionQuery>(
    location: &mut Vec3,
    capsule: CapsuleShape,
    delta: Vec3,
    sweep: bool,
    incoming_hit: HitResult,
    config: &MovementConfig,
    bad_floor_penetration_count: i32,
    events: &mut Vec<MovementEvent>,
    world: &Q,
) -> SafeMoveResult {
    if !config.has_updated_component {
        return SafeMoveResult {
            hit: HitResult {
                trace_start: incoming_hit.trace_start,
                trace_end: incoming_hit.trace_end,
                ..Default::default()
            },
            ..Default::default()
        };
    }
    if !sweep {
        *location += delta;
        return SafeMoveResult { moved: true, ..Default::default() };
    }

    let mut result = move_with_sweep(location, capsule, delta, world);
    if result.hit.start_penetrating {
        let hit = result.hit;
        let adj = get_penetration_adjustment(&hit);
        if resolve_penetration(
            location,
            capsule,
            adj,
            &hit,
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
        hit: HitResult { trace_start: start, trace_end: end, ..Default::default() },
        ..Default::default()
    };
    // UPrimitiveComponent::MoveComponentImpl (0x02641070) skips tiny sweeps
    // when the component's rotation is unchanged.
    if delta.size_squared() <= 1.5999998e-07 {
        result.moved = true;
        return result;
    }
    if let Some(mut hit) = world.sweep_capsule(start, end, capsule) {
        hit.trace_start = start;
        hit.trace_end = end;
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

/// `UCharacterMovementComponent::HandleSlopeBoosting` (`0x1424bc700`).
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
            let squared_xy = normal.x * normal.x + normal.y * normal.y;
            let normal_2d = if squared_xy == 1.0 || squared_xy.is_nan() {
                normal.xy()
            } else if squared_xy < SMALL_NUMBER {
                Vec3::ZERO
            } else {
                normal.xy() * stock_inv_sqrt(squared_xy)
            };
            let horiz_rem = Vec3::new(remainder.x, remainder.y, 0.0).plane_project(normal_2d);
            result = scaled + horiz_rem;
        }
    }
    result
}

/// `UCharacterMovementComponent::ApplyImpactPhysicsForces` (`0x1424d30f0`).
pub(crate) fn apply_impact_physics_forces<Q: CollisionQuery>(
    hit: &HitResult,
    impact_acceleration: Vec3,
    impact_velocity: Vec3,
    max_speed: f32,
    config: &MovementConfig,
    world: &Q,
) {
    if !config.enable_physics_interaction || !hit.blocking_hit || hit.component_id.is_none() {
        return;
    }
    let Some(body) = world.impact_body(hit) else {
        return;
    };

    let mut point = hit.impact_point;
    let mut body_mass = 1.0;
    if let Some((mass, bounds_min, bounds_max)) = body.hit_body_mass_and_bounds {
        body_mass = mass.max(1.0);
        let extent = (bounds_max - bounds_min) * 0.5;
        if extent.x.abs() >= KINDA_SMALL_NUMBER
            || extent.y.abs() >= KINDA_SMALL_NUMBER
            || extent.z.abs() >= KINDA_SMALL_NUMBER
        {
            point.z = extent.z * config.push_force_point_z_offset_factor + extent.z + bounds_min.z;
        }
    }

    let target_velocity = if impact_acceleration.is_zero() {
        impact_velocity
    } else {
        impact_acceleration.safe_normal(SMALL_NUMBER) * max_speed
    };
    let body_moving = body.velocity.x.abs() >= KINDA_SMALL_NUMBER
        || body.velocity.y.abs() >= KINDA_SMALL_NUMBER
        || body.velocity.z.abs() >= KINDA_SMALL_NUMBER;
    let mut force_scale = 1.0;
    if config.scale_push_force_to_velocity && body_moving {
        let dot = target_velocity.dot(body.velocity);
        if 0.0 < dot && dot < 1.0 {
            force_scale = dot;
        }
    }
    if config.push_force_scaled_to_mass {
        force_scale *= body_mass;
    }
    let mut force = -hit.impact_normal * force_scale;
    if body_moving {
        force = force * config.push_force_factor;
    } else {
        force = force * config.initial_push_force_factor;
    }
    world.apply_impact_force(hit, force, point, !body_moving);
}

/// `UCharacterMovementComponent::AdjustUpperHemisphereImpact` (`0x1424bc9a0`).
pub fn adjust_upper_hemisphere_impact(mut delta: Vec3, hit: &HitResult, normal_scale: f32) -> Vec3 {
    let scale = 1.0 - hit.normal.z.abs() * normal_scale;
    let scale = if scale >= 0.0 { scale.min(1.0) } else { 0.0 };
    delta.z = scale * delta.z;
    delta
}

/// `UCharacterMovementComponent::ComputeSlideVector` (`0x1424bc490`).
#[allow(clippy::too_many_arguments)]
pub fn compute_slide_vector(
    mut delta: Vec3,
    time: f32,
    normal: Vec3,
    hit: &HitResult,
    mode: MovementMode,
    location: Vec3,
    capsule: CapsuleShape,
    config: &MovementConfig,
) -> Vec3 {
    if mode == MovementMode::Falling {
        // AdjustUpperHemisphereImpact (0x024bc9a0). Stock uses the current capsule
        // center for height and the sweep hit's location for its edge check.
        if delta.z > 0.0
            && hit.normal.z < KINDA_SMALL_NUMBER
            && hit.impact_point.z
                > (location.z + capsule.half_height) - capsule.radius + KINDA_SMALL_NUMBER
            && is_within_edge_tolerance(hit.location, hit.impact_point, capsule.radius)
        {
            delta = adjust_upper_hemisphere_impact(delta, hit, config.upper_impact_normal_scale);
        }
        let result = delta.plane_project(normal) * time;
        if result.z > 0.0 {
            return handle_slope_boosting(result, delta, time, normal, hit);
        }
        return result;
    }
    delta.plane_project(normal) * time
}

/// `UMovementComponent::TwoWallAdjust` (`0x1425f12b0`).
fn movement_two_wall_adjust(delta: &mut Vec3, hit: &HitResult, old_hit_normal: Vec3) {
    let in_delta = *delta;
    let hit_normal = hit.normal;
    let alignment = old_hit_normal.dot(hit_normal);
    let remaining = 1.0 - hit.time;
    if alignment > 0.0 {
        *delta = in_delta.plane_project(hit_normal) * remaining;
        if delta.dot(in_delta) > 0.0 {
            if (alignment - 1.0).abs() < KINDA_SMALL_NUMBER {
                *delta += hit_normal * 0.1;
            }
        } else {
            *delta = Vec3::ZERO;
        }
    } else {
        let cross = hit_normal.cross(old_hit_normal);
        let squared_length = cross.y * cross.y + cross.x * cross.x + cross.z * cross.z;
        let new_dir = if squared_length == 1.0 || squared_length.is_nan() {
            cross
        } else if squared_length < SMALL_NUMBER {
            Vec3::ZERO
        } else {
            cross * stock_inv_sqrt(squared_length)
        };
        *delta = new_dir * (in_delta.dot(new_dir) * remaining);
        if delta.dot(in_delta) < 0.0 {
            *delta = *delta * -1.0;
        }
    }
}

/// `UCharacterMovementComponent::TwoWallAdjust` (`0x1424bc230`).
pub fn two_wall_adjust(
    delta: &mut Vec3,
    hit: &HitResult,
    old_hit_normal: Vec3,
    mode: MovementMode,
    current_floor: &FindFloorResult,
    config: &MovementConfig,
) {
    let in_delta = *delta;

    movement_two_wall_adjust(delta, hit, old_hit_normal);

    // `UCharacterMovementComponent::TwoWallAdjust` (`0x024bc25e..0x024bc48f`):
    if mode.is_moving_on_ground(config.has_updated_component) {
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

/// `UShooterCharacterMovement::SlideAlongSurface` (`0x140bc0aa0`).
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
    if !hit.blocking_hit {
        return 0.0;
    }
    if !config.can_slide
        && (hit.actor_kind != HitActorKind::Structure || !world.is_linked_slide_structure(hit))
    {
        return 0.0;
    }

    let mut normal = in_normal;
    // The survivor's owner virtual at +0xe68 returns false (0x1401b5330).
    const NEAR_UPWARD_FLOOR_NORMAL_Z: f32 = 0.99999;
    let horizontal_slide_mode = mode.is_moving_on_ground(config.has_updated_component)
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

    movement_slide_along_surface(
        location, capsule, delta, time, normal, hit, mode, current_floor, config,
        bad_floor_penetration_count, events, world, true,
        |hit, _, _, stage, events| events.push(MovementEvent::SweepHit { stage, hit: *hit }),
    )
}

/// `UMovementComponent::SlideAlongSurface` (`0x1425f1070`).
#[allow(clippy::too_many_arguments)]
fn movement_slide_along_surface<Q: CollisionQuery>(
    location: &mut Vec3,
    capsule: CapsuleShape,
    delta: Vec3,
    time: f32,
    normal: Vec3,
    hit: &mut HitResult,
    mode: MovementMode,
    current_floor: &FindFloorResult,
    config: &MovementConfig,
    bad_floor_penetration_count: i32,
    events: &mut Vec<MovementEvent>,
    world: &Q,
    handle_impact: bool,
    mut impact: impl FnMut(&HitResult, f32, Vec3, &'static str, &mut Vec<MovementEvent>),
) -> f32 {
    if !hit.blocking_hit {
        return 0.0;
    }
    let mut slide_delta = compute_slide_vector(delta, time, normal, hit, mode, *location, capsule, config);
    // UMovementComponent::SlideAlongSurface has this direction check for the first sweep.
    if slide_delta.dot(delta) <= 0.0 {
        return 0.0;
    }

    *hit = safe_move_updated_component_with_hit(
        location,
        capsule,
        slide_delta,
        true,
        *hit,
        config,
        bad_floor_penetration_count,
        events,
        world,
    ).hit;
    let first_hit_time = hit.time;
    if !hit.is_valid_blocking_hit() {
        return first_hit_time.clamp(0.0, 1.0);
    }

    if handle_impact {
        impact(hit, first_hit_time * time, slide_delta, "surface slide impact", events);
    }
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

    *hit = safe_move_updated_component_with_hit(
        location,
        capsule,
        slide_delta,
        true,
        *hit,
        config,
        bad_floor_penetration_count,
        events,
        world,
    ).hit;
    let second_hit_time = (1.0 - first_hit_time) * hit.time;
    if handle_impact && hit.blocking_hit {
        impact(hit, second_hit_time * time, slide_delta, "second surface slide impact", events);
    }
    (first_hit_time + second_hit_time).clamp(0.0, 1.0)
}
// try

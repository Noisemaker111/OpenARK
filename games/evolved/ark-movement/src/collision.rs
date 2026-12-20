//! Collision query abstraction (`CollisionQuery`) and analytical geometry helpers.
//!
//! `ark-physics` plugs directly into `CollisionQuery` with zero circular dependency.

use crate::component::CharacterMovement;
use crate::math::{KINDA_SMALL_NUMBER, SMALL_NUMBER, Vec3};
use crate::types::{
    BaseId, BaseTransform, CapsuleShape, HitActorKind, HitComponentId, HitResult, ImpactBody, WalkableSlopeBehavior,
    WaterVolumeInfo,
};

/// Actor data from the swimming capsule overlap.
#[derive(Clone, Copy, Debug)]
pub struct SwimPushOverlap {
    pub actor: u64,
    pub location: Vec3,
    pub can_push_others: bool,
    pub is_big_pusher: bool,
    pub is_ignored: bool,
    pub allows_push: bool,
}

/// World geometry and volume query interface required by UE 4.5 / ARK character movement.
pub trait CollisionQuery {
    /// Sweeps a vertical capsule from `start` to `end`.
    /// Returns `Some(HitResult)` on blocking hit (or initial penetration), `None` if clear.
    fn sweep_capsule(
        &self,
        start: Vec3,
        end: Vec3,
        capsule: CapsuleShape,
    ) -> Option<HitResult>;

    /// Sweeps the flat base box used by FloorSweepTest (0x1424d1d20).
    fn sweep_floor_box(&self, _start: Vec3, _end: Vec3, _half_extents: Vec3, _yaw: f32) -> Option<HitResult> {
        None
    }

    /// Casts a single segment line trace from `start` to `end`.
    fn line_trace(&self, start: Vec3, end: Vec3) -> Option<HitResult>;

    /// Penetration line checks use the moving capsule's collision channel.
    fn penetration_line_trace(&self, start: Vec3, end: Vec3) -> Option<HitResult> {
        self.line_trace(start, end)
    }

    fn impact_body(&self, _hit: &HitResult) -> Option<ImpactBody> {
        None
    }

    fn apply_impact_force(&self, _hit: &HitResult, _force: Vec3, _point: Vec3, _impulse: bool) {}

    /// Structure exception in UShooterCharacterMovement::SlideAlongSurface (0x140bc0aa0).
    /// The backend must resolve owner slot +0x870 and the controller's linked structures.
    /// This data is unported in the server, so the default grants no exception.
    fn is_linked_slide_structure(&self, _hit: &HitResult) -> bool {
        false
    }

    /// Returns `true` if `capsule` centered at `location` overlaps blocking geometry.
    fn overlap_capsule(&self, location: Vec3, capsule: CapsuleShape) -> bool;

    /// Returns the highest-priority water volume overlapping the capsule at `location`, if any.
    fn water_volume_at(&self, location: Vec3, capsule: CapsuleShape) -> Option<WaterVolumeInfo>;

    /// Projects `location` onto the navmesh within `[location.z - max_down, location.z + max_up]`.
    /// Used by wild-dino `NavWalking` mode; returns `None` when off-navmesh or unsupported.
    fn project_to_navmesh(&self, _location: Vec3, _max_up: f32, _max_down: f32) -> Option<Vec3> {
        None
    }

    /// Resolves the current world transform of a movement base component (`UPrimitiveComponent`).
    fn base_transform(&self, _base_id: BaseId) -> Option<BaseTransform> {
        None
    }

    /// MovementBaseUtility::IsDynamicBase (0x1424ad210).
    fn is_dynamic_base(&self, base: BaseId) -> bool {
        self.base_transform(base).is_some_and(|transform| transform.is_dynamic)
    }

    /// GetCollisionEnabled for a resolved movement base component.
    fn movement_base_collision_enabled(&self, _base: BaseId) -> bool {
        true
    }

    /// Whether a base still blocks the pawn and is eligible for cached floor reuse.
    fn can_reuse_movement_base_floor(&self, base: BaseId) -> bool {
        self.movement_base_collision_enabled(base) && !self.is_dynamic_base(base)
    }

    /// Positive component step-height override used by StepUp (0x1424d287f).
    fn step_height_override(&self, _hit: &HitResult) -> Option<f32> {
        None
    }

    /// HandleImpact dispatch during StepUp (0x1424d2620) or MoveAlongFloor (0x1424c7ed0).
    fn on_floor_move_impact(&self, _movement: &mut CharacterMovement, _hit: &HitResult) {}

    /// Whether the hit actor owns the current movement base.
    fn floor_hit_is_owned_by_base(&self, base: BaseId, hit: &HitResult) -> bool {
        hit.base_id == Some(base)
    }

    /// Component-level step-up permission, independent from its owner's permission.
    fn floor_hit_component_allows_step_up(&self, hit: &HitResult) -> bool {
        hit.can_character_step_up
    }

    /// Whether the floor hit resolves to a primitive component.
    fn floor_hit_has_component(&self, hit: &HitResult) -> bool {
        hit.blocking_hit
    }

    /// Walking-floor callback at slot 0x660 in PhysWalking (0x1424cc520).
    fn should_fall_from_walkable_floor(
        &self,
        _movement: &CharacterMovement,
        _old_floor: &crate::types::FindFloorResult,
    ) -> bool {
        false
    }

    /// Owner dispatch of ACharacter::OnWalkingOffLedge (0x142a0d370).
    fn on_walking_off_ledge(&self, _movement: &mut CharacterMovement) {}

    /// Velocity contributed by the current base when the owner starts falling.
    fn imparted_movement_base_velocity(&self, _base_id: BaseId) -> Vec3 {
        Vec3::ZERO
    }

    /// `ProcessClientTimeStamp` (`0x1424d9180`) skips the speed-hack margin when the base's
    /// owner is a dino (`AActor` vtable `0x860`) with `TargetingTeam < 50001` tagged `Kaiju`.
    /// Only a world containing dino bodies can answer `true`.
    fn base_owner_is_wild_kaiju_dino(&self, _base_id: BaseId) -> bool {
        false
    }

    /// Returns water volume containing a single world point (used by `Swim` surface-plane checks
    /// and `FindWaterLine`). Defaults to querying `water_volume_at` with a zero-size capsule.
    fn is_point_in_water(&self, point: Vec3) -> Option<WaterVolumeInfo> {
        self.water_volume_at(point, CapsuleShape::new(0.0, 0.0))
    }

    /// UVictoryCore::GetNetworkTimeInSeconds (0x14128c660) returns zero without a game state.
    fn network_time_seconds(&self) -> f64 {
        0.0
    }

    /// Water-walking object trace. WaterSurface identifies an APhysicsVolume with bWaterVolume.
    fn water_surface_line_trace(&self, _start: Vec3, _end: Vec3) -> Option<HitResult> {
        None
    }

    /// Tests the current volume's brush, independently of the priority of other volumes.
    fn water_volume_contains(&self, volume_id: usize, point: Vec3) -> bool {
        self.is_point_in_water(point).is_some_and(|water| water.volume_id == volume_id)
    }

    /// First eligible water brush hit from the movement channel's multi raycast.
    fn first_water_volume_hit(&self, _start: Vec3, _end: Vec3) -> Option<(Vec3, usize)> {
        None
    }

    /// Water-jump raycast on the updated component's collision channel.
    fn water_jump_line_trace(&self, start: Vec3, end: Vec3) -> Option<HitResult> {
        self.line_trace(start, end)
    }

    /// Line trace directly against the volume's primitive component.
    fn trace_water_brush(&self, _volume_id: usize, _start: Vec3, _end: Vec3) -> Option<f32> {
        None
    }

    fn sweep_water_brush(&self, _volume_id: usize, _start: Vec3, _end: Vec3, _shape: CapsuleShape) -> Option<Vec3> {
        None
    }

    fn underlying_water_volume(&self, _volume_id: usize, _location: Vec3) -> Option<WaterVolumeInfo> {
        None
    }

    /// Object-type sphere sweep returning the first hit actor's origin if it is a raft.
    fn sweep_water_jump_raft(&self, _start: Vec3, _end: Vec3, _radius: f32, _object_mask: u32) -> Option<Vec3> {
        None
    }

    fn swim_push_overlaps(&self, _location: Vec3, _capsule: CapsuleShape) -> Vec<SwimPushOverlap> {
        Vec::new()
    }

    /// The swimming call to FindGoodSpot searches with iteration limit 4,
    /// structure channels 3 and 10, zero preferred point and the initial sweep enabled.
    fn find_swim_push_spot(&self, _location: Vec3, _direction: Vec3, _capsule: CapsuleShape) -> Option<Vec3> {
        None
    }

    /// Optional `APhysicsVolume` walkable-floor Z override (`UCharacterMovementComponent::IsWalkable`).
    fn physics_volume_walkable_floor_z(&self, _location: Vec3) -> Option<f32> {
        None
    }
}

/// Analytical solid primitive used for deterministic offline tests and trace harnesses.
#[derive(Clone, Debug)]
pub enum Primitive {
    /// Infinite half-space: points with `(p - origin) . normal <= 0` are solid.
    Plane {
        origin: Vec3,
        normal: Vec3,
        actor_kind: HitActorKind,
        walkable_slope: WalkableSlopeBehavior,
        can_step_up: bool,
    },
    /// Axis-aligned bounding box `[min, max]`.
    Aabb {
        min: Vec3,
        max: Vec3,
        actor_kind: HitActorKind,
        base_id: Option<BaseId>,
        walkable_slope: WalkableSlopeBehavior,
        can_step_up: bool,
    },
}

/// Water volume defined by an optional XY/Z AABB (or infinite below `surface_z`).
#[derive(Clone, Debug)]
pub struct WaterRegion {
    pub min: Vec3,
    pub max: Vec3,
    pub info: WaterVolumeInfo,
}

/// Deterministic analytical collision world implementing [`CollisionQuery`] for offline proofs.
#[derive(Clone, Debug, Default)]
pub struct AnalyticalWorld {
    pub primitives: Vec<Primitive>,
    pub water_regions: Vec<WaterRegion>,
    pub navmesh_z: Option<f32>,
    pub bases: Vec<(BaseId, BaseTransform)>,
    pub physics_volume_walkable_floor_z: Option<f32>,
}

impl AnalyticalWorld {
    pub fn flat_floor(floor_z: f32) -> Self {
        let mut w = Self::default();
        w.add_plane(Vec3::new(0.0, 0.0, floor_z), Vec3::UP);
        w
    }

    pub fn add_plane(&mut self, origin: Vec3, normal: Vec3) -> &mut Self {
        self.primitives.push(Primitive::Plane {
            origin,
            normal: normal.safe_normal(SMALL_NUMBER),
            actor_kind: HitActorKind::WorldStatic,
            walkable_slope: WalkableSlopeBehavior::Default,
            can_step_up: true,
        });
        self
    }

    pub fn add_aabb(&mut self, min: Vec3, max: Vec3) -> &mut Self {
        self.primitives.push(Primitive::Aabb {
            min,
            max,
            actor_kind: HitActorKind::WorldStatic,
            base_id: None,
            walkable_slope: WalkableSlopeBehavior::Default,
            can_step_up: true,
        });
        self
    }

    pub fn add_water(&mut self, min: Vec3, max: Vec3, fluid_friction: f32) -> &mut Self {
        self.water_regions.push(WaterRegion {
            min,
            max,
            info: WaterVolumeInfo {
                volume_id: self.water_regions.len(),
                surface_z: max.z,
                fluid_friction,
                terminal_velocity: 4000.0,
                priority: 0,
                ..WaterVolumeInfo::default()
            },
        });
        self
    }
}

/// Signed distance from a vertical capsule centered at `c` to a plane `(origin, normal)`.
///
/// The support point of the capsule in direction `-normal` is:
/// `bottom_or_top_sphere_center - normal * radius`.
fn capsule_plane_signed_dist(c: Vec3, capsule: CapsuleShape, origin: Vec3, normal: Vec3) -> (f32, Vec3) {
    let hemi = capsule.hemisphere_offset();
    let sphere_z = if normal.z >= 0.0 { c.z - hemi } else { c.z + hemi };
    let sphere_center = Vec3::new(c.x, c.y, sphere_z);
    let dist_center = (sphere_center - origin).dot(normal);
    let signed_dist = dist_center - capsule.radius;
    let contact = sphere_center - normal * dist_center;
    (signed_dist, contact)
}

#[allow(clippy::too_many_arguments)]
fn sweep_capsule_plane(
    start: Vec3,
    end: Vec3,
    capsule: CapsuleShape,
    origin: Vec3,
    normal: Vec3,
    actor_kind: HitActorKind,
    walkable_slope: WalkableSlopeBehavior,
    can_step_up: bool,
) -> Option<HitResult> {
    let delta = end - start;
    let (d0, contact0) = capsule_plane_signed_dist(start, capsule, origin, normal);
    if d0 < -KINDA_SMALL_NUMBER {
        return Some(HitResult {
            blocking_hit: true,
            start_penetrating: true,
            time: 0.0,
            distance: 0.0,
            location: start,
            impact_point: contact0,
            normal,
            trace_start: start,
            trace_end: end,
            impact_normal: normal,
            penetration_depth: -d0,
            actor_kind,
            base_id: None,
            component_id: None,
            walkable_slope,
            can_character_step_up: can_step_up,
        });
    }
    let vel_dot = delta.dot(normal);
    if vel_dot >= 0.0 {
        return None;
    }
    let d1 = d0 + vel_dot;
    if d1 > KINDA_SMALL_NUMBER {
        return None;
    }
    // Pull back slightly to avoid numerical re-penetration on exact contact.
    let t = (d0 / -vel_dot).clamp(0.0, 1.0);
    let loc = start + delta * t;
    let (_, contact) = capsule_plane_signed_dist(loc, capsule, origin, normal);
    Some(HitResult {
        blocking_hit: true,
        start_penetrating: false,
        time: t,
        distance: delta.size() * t,
        location: loc,
        impact_point: contact,
        normal,
        trace_start: start,
        trace_end: end,
        impact_normal: normal,
        penetration_depth: 0.0,
        actor_kind,
        base_id: None,
        component_id: None,
        walkable_slope,
        can_character_step_up: can_step_up,
    })
}

/// Sweeps a capsule against an AABB using Minkowski expansion (exact on top/bottom/sides,
/// conservative on corners — exact for vertical walls, steps, ledges, and boxes).
#[allow(clippy::too_many_arguments)]
fn sweep_capsule_aabb(
    start: Vec3,
    end: Vec3,
    capsule: CapsuleShape,
    min: Vec3,
    max: Vec3,
    actor_kind: HitActorKind,
    base_id: Option<BaseId>,
    walkable_slope: WalkableSlopeBehavior,
    can_step_up: bool,
) -> Option<HitResult> {
    let ex_min = Vec3::new(min.x - capsule.radius, min.y - capsule.radius, min.z - capsule.half_height);
    let ex_max = Vec3::new(max.x + capsule.radius, max.y + capsule.radius, max.z + capsule.half_height);

    // Check initial penetration.
    let inside = start.x > ex_min.x + KINDA_SMALL_NUMBER
        && start.x < ex_max.x - KINDA_SMALL_NUMBER
        && start.y > ex_min.y + KINDA_SMALL_NUMBER
        && start.y < ex_max.y - KINDA_SMALL_NUMBER
        && start.z > ex_min.z + KINDA_SMALL_NUMBER
        && start.z < ex_max.z - KINDA_SMALL_NUMBER;
    if inside {
        let faces = [
            (ex_max.z - start.z, Vec3::UP, Vec3::new(start.x.clamp(min.x, max.x), start.y.clamp(min.y, max.y), max.z)),
            (start.z - ex_min.z, Vec3::DOWN, Vec3::new(start.x.clamp(min.x, max.x), start.y.clamp(min.y, max.y), min.z)),
            (ex_max.x - start.x, Vec3::new(1.0, 0.0, 0.0), Vec3::new(max.x, start.y.clamp(min.y, max.y), start.z.clamp(min.z, max.z))),
            (start.x - ex_min.x, Vec3::new(-1.0, 0.0, 0.0), Vec3::new(min.x, start.y.clamp(min.y, max.y), start.z.clamp(min.z, max.z))),
            (ex_max.y - start.y, Vec3::new(0.0, 1.0, 0.0), Vec3::new(start.x.clamp(min.x, max.x), max.y, start.z.clamp(min.z, max.z))),
            (start.y - ex_min.y, Vec3::new(0.0, -1.0, 0.0), Vec3::new(start.x.clamp(min.x, max.x), min.y, start.z.clamp(min.z, max.z))),
        ];
        let (depth, normal, impact_point) = faces
            .into_iter()
            .min_by(|a, b| a.0.total_cmp(&b.0))
            .unwrap();
        return Some(HitResult {
            blocking_hit: true,
            start_penetrating: true,
            time: 0.0,
            distance: 0.0,
            location: start,
            impact_point,
            normal,
            trace_start: start,
            trace_end: end,
            impact_normal: normal,
            penetration_depth: depth,
            actor_kind,
            base_id,
            component_id: base_id.map(HitComponentId::AnalyticalBase),
            walkable_slope,
            can_character_step_up: can_step_up,
        });
    }

    let delta = end - start;
    let mut t_enter = 0.0_f32;
    let mut t_exit = 1.0_f32;
    let mut hit_normal = Vec3::ZERO;

    let axes = [
        (start.x, delta.x, ex_min.x, ex_max.x, Vec3::new(-1.0, 0.0, 0.0), Vec3::new(1.0, 0.0, 0.0)),
        (start.y, delta.y, ex_min.y, ex_max.y, Vec3::new(0.0, -1.0, 0.0), Vec3::new(0.0, 1.0, 0.0)),
        (start.z, delta.z, ex_min.z, ex_max.z, Vec3::new(0.0, 0.0, -1.0), Vec3::new(0.0, 0.0, 1.0)),
    ];

    for (s, d, lo, hi, n_lo, n_hi) in axes {
        if d.abs() < SMALL_NUMBER {
            if s < lo || s > hi {
                return None;
            }
        } else {
            let inv = 1.0 / d;
            let mut t1 = (lo - s) * inv;
            let mut t2 = (hi - s) * inv;
            let mut n = n_lo;
            if t1 > t2 {
                std::mem::swap(&mut t1, &mut t2);
                n = n_hi;
            }
            if t1 > t_enter || (t1 == t_enter && hit_normal.is_zero()) {
                t_enter = t1;
                hit_normal = n;
            }
            t_exit = t_exit.min(t2);
            if t_enter > t_exit {
                return None;
            }
        }
    }

    if t_enter > 1.0 || t_exit < 0.0 {
        return None;
    }
    if hit_normal.is_zero() {
        // Already touching boundary while moving inward.
        if (start.z - ex_max.z).abs() <= KINDA_SMALL_NUMBER && delta.z < 0.0 {
            hit_normal = Vec3::UP;
        } else if (start.z - ex_min.z).abs() <= KINDA_SMALL_NUMBER && delta.z > 0.0 {
            hit_normal = Vec3::DOWN;
        } else if (start.x - ex_max.x).abs() <= KINDA_SMALL_NUMBER && delta.x < 0.0 {
            hit_normal = Vec3::new(1.0, 0.0, 0.0);
        } else if (start.x - ex_min.x).abs() <= KINDA_SMALL_NUMBER && delta.x > 0.0 {
            hit_normal = Vec3::new(-1.0, 0.0, 0.0);
        } else if (start.y - ex_max.y).abs() <= KINDA_SMALL_NUMBER && delta.y < 0.0 {
            hit_normal = Vec3::new(0.0, 1.0, 0.0);
        } else if (start.y - ex_min.y).abs() <= KINDA_SMALL_NUMBER && delta.y > 0.0 {
            hit_normal = Vec3::new(0.0, -1.0, 0.0);
        } else {
            return None;
        }
    }
    if delta.dot(hit_normal) >= 0.0 {
        return None;
    }

    let loc = start + delta * t_enter;
    let impact_point = Vec3::new(
        loc.x.clamp(min.x, max.x),
        loc.y.clamp(min.y, max.y),
        (loc.z - capsule.half_height).clamp(min.z, max.z),
    );
    // For horizontal wall hits, clamp impact Z to the capsule segment overlap with the box.
    let impact_point = if hit_normal.z == 0.0 {
        Vec3::new(
            if hit_normal.x > 0.0 { max.x } else if hit_normal.x < 0.0 { min.x } else { loc.x.clamp(min.x, max.x) },
            if hit_normal.y > 0.0 { max.y } else if hit_normal.y < 0.0 { min.y } else { loc.y.clamp(min.y, max.y) },
            loc.z.clamp(min.z, max.z),
        )
    } else {
        impact_point
    };

    Some(HitResult {
        blocking_hit: true,
        start_penetrating: false,
        time: t_enter,
        distance: delta.size() * t_enter,
        location: loc,
        impact_point,
        normal: hit_normal,
        trace_start: start,
        trace_end: end,
        impact_normal: hit_normal,
        penetration_depth: 0.0,
        actor_kind,
        base_id,
        component_id: base_id.map(HitComponentId::AnalyticalBase),
        walkable_slope,
        can_character_step_up: can_step_up,
    })
}

fn line_trace_primitive(start: Vec3, end: Vec3, prim: &Primitive) -> Option<HitResult> {
    let point_capsule = CapsuleShape::new(0.0, 0.0);
    match *prim {
        Primitive::Plane { origin, normal, actor_kind, walkable_slope, can_step_up } => {
            sweep_capsule_plane(start, end, point_capsule, origin, normal, actor_kind, walkable_slope, can_step_up)
        }
        Primitive::Aabb { min, max, actor_kind, base_id, walkable_slope, can_step_up } => {
            sweep_capsule_aabb(start, end, point_capsule, min, max, actor_kind, base_id, walkable_slope, can_step_up)
        }
    }
}

impl CollisionQuery for AnalyticalWorld {
    fn sweep_capsule(&self, start: Vec3, end: Vec3, capsule: CapsuleShape) -> Option<HitResult> {
        let mut best: Option<HitResult> = None;
        for prim in &self.primitives {
            let hit = match *prim {
                Primitive::Plane { origin, normal, actor_kind, walkable_slope, can_step_up } => {
                    sweep_capsule_plane(start, end, capsule, origin, normal, actor_kind, walkable_slope, can_step_up)
                }
                Primitive::Aabb { min, max, actor_kind, base_id, walkable_slope, can_step_up } => {
                    sweep_capsule_aabb(start, end, capsule, min, max, actor_kind, base_id, walkable_slope, can_step_up)
                }
            };
            if let Some(h) = hit {
                let replace = match &best {
                    None => true,
                    Some(b) => {
                        if h.start_penetrating && !b.start_penetrating {
                            true
                        } else if !h.start_penetrating && b.start_penetrating {
                            false
                        } else {
                            h.time < b.time
                        }
                    }
                };
                if replace {
                    best = Some(h);
                }
            }
        }
        best
    }

    fn line_trace(&self, start: Vec3, end: Vec3) -> Option<HitResult> {
        let mut best: Option<HitResult> = None;
        for prim in &self.primitives {
            if let Some(h) = line_trace_primitive(start, end, prim)
                && best.is_none_or(|b| h.time < b.time)
            {
                best = Some(h);
            }
        }
        best
    }

    fn overlap_capsule(&self, location: Vec3, capsule: CapsuleShape) -> bool {
        self.sweep_capsule(location, location, capsule)
            .is_some_and(|h| h.start_penetrating)
    }

    fn water_volume_at(&self, location: Vec3, _capsule: CapsuleShape) -> Option<WaterVolumeInfo> {
        let mut best: Option<WaterVolumeInfo> = None;
        for region in &self.water_regions {
            let contains = location.x >= region.min.x
                && location.x <= region.max.x
                && location.y >= region.min.y
                && location.y <= region.max.y
                && location.z >= region.min.z
                && location.z <= region.max.z;
            if contains && best.is_none_or(|b| region.info.priority >= b.priority) {
                best = Some(region.info);
            }
        }
        best
    }

    fn project_to_navmesh(&self, location: Vec3, max_up: f32, max_down: f32) -> Option<Vec3> {
        let z = self.navmesh_z?;
        if z >= location.z - max_down && z <= location.z + max_up {
            Some(Vec3::new(location.x, location.y, z))
        } else {
            None
        }
    }

    fn base_transform(&self, base_id: BaseId) -> Option<BaseTransform> {
        self.bases.iter().find(|(id, _)| *id == base_id).map(|(_, t)| *t)
    }

    fn water_surface_line_trace(&self, start: Vec3, end: Vec3) -> Option<HitResult> {
        let dz = end.z - start.z;
        if dz >= -SMALL_NUMBER {
            return None;
        }
        let mut best: Option<HitResult> = None;
        for region in &self.water_regions {
            let surf_z = region.info.surface_z;
            if start.z >= surf_z - KINDA_SMALL_NUMBER && end.z <= surf_z + KINDA_SMALL_NUMBER {
                let t = ((start.z - surf_z) / -dz).clamp(0.0, 1.0);
                let pt = start + (end - start) * t;
                if pt.x >= region.min.x
                    && pt.x <= region.max.x
                    && pt.y >= region.min.y
                    && pt.y <= region.max.y
                {
                    let hit = HitResult {
                        blocking_hit: true,
                        start_penetrating: false,
                        time: t,
                        distance: (end - start).size() * t,
                        location: pt,
                        impact_point: Vec3::new(pt.x, pt.y, surf_z),
                        normal: Vec3::UP,
                        trace_start: start,
                        trace_end: end,
                        impact_normal: Vec3::UP,
                        penetration_depth: 0.0,
                        actor_kind: HitActorKind::WaterSurface,
                        base_id: None,
                        component_id: None,
                        walkable_slope: WalkableSlopeBehavior::Default,
                        can_character_step_up: true,
                    };
                    if best.is_none_or(|b| hit.time < b.time) {
                        best = Some(hit);
                    }
                }
            }
        }
        best
    }

    fn water_volume_contains(&self, volume_id: usize, point: Vec3) -> bool {
        self.water_regions.get(volume_id).is_some_and(|region| {
            point.x >= region.min.x && point.x <= region.max.x
                && point.y >= region.min.y && point.y <= region.max.y
                && point.z >= region.min.z && point.z <= region.max.z
        })
    }

    fn first_water_volume_hit(&self, start: Vec3, end: Vec3) -> Option<(Vec3, usize)> {
        let blocking_time = self.line_trace(start, end).map_or(1.0, |hit| hit.time);
        self.water_regions.iter()
            .filter_map(|region| {
                let time = self.trace_water_brush(region.info.volume_id, start, end)?;
                (time <= blocking_time).then_some((time, region.info.volume_id))
            })
            .min_by(|a, b| a.0.total_cmp(&b.0))
            .map(|(time, id)| (start + (end - start) * time, id))
    }

    fn trace_water_brush(&self, volume_id: usize, start: Vec3, end: Vec3) -> Option<f32> {
        let region = self.water_regions.get(volume_id)?;
        let hit = sweep_capsule_aabb(
            start, end, CapsuleShape::new(0.0, 0.0), region.min, region.max,
            HitActorKind::WaterSurface, None, WalkableSlopeBehavior::Default, false,
        )?;
        Some(hit.time)
    }

    fn sweep_water_brush(&self, volume_id: usize, start: Vec3, end: Vec3, shape: CapsuleShape) -> Option<Vec3> {
        let region = self.water_regions.get(volume_id)?;
        let hit = sweep_capsule_aabb(
            start, end, shape, region.min, region.max,
            HitActorKind::WaterSurface, None, WalkableSlopeBehavior::Default, false,
        )?;
        Some(hit.impact_point)
    }

    fn underlying_water_volume(&self, volume_id: usize, location: Vec3) -> Option<WaterVolumeInfo> {
        self.water_regions.iter()
            .map(|region| region.info)
            .filter(|water| water.priority > -1 && water.volume_id != volume_id
                && self.water_volume_contains(water.volume_id, location))
            .max_by_key(|water| water.priority)
    }

    fn physics_volume_walkable_floor_z(&self, _location: Vec3) -> Option<f32> {
        self.physics_volume_walkable_floor_z
    }
}

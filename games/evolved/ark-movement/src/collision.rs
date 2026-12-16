//! Collision query trait and deterministic analytical worlds.
//!
//! Zero circular dependency: `ark-physics` (PhysX 3.4 scene wrapper) implements `CollisionQuery`
//! directly without `ark-movement` depending on `ark-physics` or any engine crate.

use crate::math::{DEFAULT_FLUID_FRICTION, DEFAULT_TERMINAL_VELOCITY, SMALL_NUMBER, Vec3};

/// Vertical capsule centered at a character's `UpdatedComponent` location.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Capsule {
    pub radius: f32,
    pub half_height: f32,
}

impl Capsule {
    /// Standard human survivor standing capsule in ARK / UE4 (`R=42`, `HH=96`).
    pub const STANDARD_PLAYER: Self = Self { radius: 42.0, half_height: 96.0 };

    #[inline]
    pub const fn new(radius: f32, half_height: f32) -> Self {
        Self { radius, half_height }
    }

    /// Distance from capsule center to the center of its lower hemisphere (`max(0, half_height - radius)`).
    #[inline]
    pub fn hemisphere_offset(self) -> f32 {
        (self.half_height - self.radius).max(0.0)
    }
}

/// Walkable slope override matching UE4 `FWalkableSlopeOverride`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum WalkableSlopeBehavior {
    #[default]
    Default,
    IncreaseWalkableSlope(f32),
    DecreaseWalkableSlope(f32),
    Unwalkable,
}

impl WalkableSlopeBehavior {
    /// Applies `FWalkableSlopeOverride::ModifyWalkableFloorZ` (`0x24e4470`).
    #[inline]
    pub fn modify_walkable_floor_z(self, current_z: f32) -> f32 {
        match self {
            Self::Default => current_z,
            Self::IncreaseWalkableSlope(angle_deg) => {
                let z = crate::math::walkable_floor_z_from_angle(angle_deg);
                current_z.min(z)
            }
            Self::DecreaseWalkableSlope(angle_deg) => {
                let z = crate::math::walkable_floor_z_from_angle(angle_deg);
                current_z.max(z)
            }
            Self::Unwalkable => 2.0_f32,
        }
    }
}

/// Sweep / trace hit result matching the movement-relevant subset of UE4 `FHitResult`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HitResult {
    pub blocking_hit: bool,
    pub start_penetrating: bool,
    /// Fraction along the sweep `[0.0, 1.0]`; `1.0` when no blocking hit occurred.
    pub time: f32,
    /// Shape center location at time of impact.
    pub location: Vec3,
    /// Contact point on the hit surface.
    pub impact_point: Vec3,
    /// Sweep separation normal (unit vector pointing out of obstacle at contact).
    pub normal: Vec3,
    /// Surface face normal at `impact_point`.
    pub impact_normal: Vec3,
    /// Trace start / end recorded for `ComputeFloorDist` cache validation.
    pub trace_start: Vec3,
    pub trace_end: Vec3,
    /// Penetration depth when `start_penetrating` is true.
    pub penetration_depth: f32,
    /// Hit actor/component classification flags used by ARK overrides (`IsWalkable`,
    /// `ComputeGroundMovementDelta`, `ResolvePenetrationImpl`, `StepUp`).
    pub actor_id: u64,
    pub is_pawn: bool,
    pub is_structure: bool,
    pub is_dynamic_base: bool,
    pub can_character_step_up: bool,
    pub walkable_slope_override: WalkableSlopeBehavior,
    /// Optional per-component step height override (`> 0` overrides `MaxStepHeight`, `StepUp` `0x24d2870`).
    pub step_height_override: f32,
}

impl Default for HitResult {
    fn default() -> Self {
        Self {
            blocking_hit: false,
            start_penetrating: false,
            time: 1.0,
            location: Vec3::ZERO,
            impact_point: Vec3::ZERO,
            normal: Vec3::UP,
            impact_normal: Vec3::UP,
            trace_start: Vec3::ZERO,
            trace_end: Vec3::ZERO,
            penetration_depth: 0.0,
            actor_id: 0,
            is_pawn: false,
            is_structure: false,
            is_dynamic_base: false,
            can_character_step_up: true,
            walkable_slope_override: WalkableSlopeBehavior::Default,
            step_height_override: 0.0,
        }
    }
}

impl HitResult {
    #[inline]
    pub fn is_valid_blocking_hit(&self) -> bool {
        self.blocking_hit && !self.start_penetrating
    }
}

/// Floor query outcome matching UE4 `FFindFloorResult` (`0x2f8`, 152 bytes).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct FindFloorResult {
    pub blocking_hit: bool,
    pub should_slide: bool,
    pub walkable_floor: bool,
    pub line_trace: bool,
    pub floor_dist: f32,
    pub line_dist: f32,
    pub hit_result: HitResult,
}

impl FindFloorResult {
    #[inline]
    pub fn clear(&mut self) {
        *self = Self::default();
    }

    #[inline]
    pub fn is_walkable_floor(&self) -> bool {
        self.blocking_hit && self.walkable_floor
    }

    #[inline]
    pub fn set_from_sweep(&mut self, hit: HitResult, sweep_floor_dist: f32, is_walkable: bool) {
        self.blocking_hit = hit.is_valid_blocking_hit();
        self.walkable_floor = is_walkable;
        self.line_trace = false;
        self.floor_dist = sweep_floor_dist;
        self.line_dist = 0.0;
        self.hit_result = hit;
    }

    #[inline]
    pub fn set_from_line_trace(
        &mut self,
        hit: HitResult,
        sweep_floor_dist: f32,
        line_dist: f32,
        is_walkable: bool,
    ) {
        if hit.blocking_hit && hit.time > 0.0 {
            self.blocking_hit = true;
            self.walkable_floor = is_walkable;
            self.line_trace = true;
            self.floor_dist = sweep_floor_dist;
            self.line_dist = line_dist;
            self.hit_result = hit;
        }
    }

    #[inline]
    pub fn get_distance_to_floor(&self) -> f32 {
        if self.line_trace {
            self.line_dist
        } else {
            self.floor_dist
        }
    }
}

/// Out-parameter from `StepUp` / `MoveAlongFloor` matching `UCharacterMovementComponent::FStepDownResult`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct StepDownResult {
    pub computed_floor: bool,
    pub floor_result: FindFloorResult,
}

/// Physics volume / water properties at a world point.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WaterInfo {
    /// True when the query point is inside a water `APhysicsVolume`.
    pub in_water: bool,
    /// Z coordinate of the water surface plane.
    pub surface_z: f32,
    /// `APhysicsVolume::FluidFriction` (default `0.3f`).
    pub fluid_friction: f32,
    /// `APhysicsVolume::TerminalVelocity` (default `4000.0f`).
    pub terminal_velocity: f32,
}

impl Default for WaterInfo {
    fn default() -> Self {
        Self {
            in_water: false,
            surface_z: f32::NEG_INFINITY,
            fluid_friction: DEFAULT_FLUID_FRICTION,
            terminal_velocity: DEFAULT_TERMINAL_VELOCITY,
        }
    }
}

/// World collision interface consumed by character movement.
///
/// Implementations (such as `ark-physics` wrapping PhysX 3.4 or the analytical test worlds below)
/// provide capsule sweeps, line traces, overlaps, and water queries.
pub trait CollisionQuery {
    /// Sweeps an upright capsule from `start` to `end`. Returns `Some(hit)` on blocking contact.
    fn sweep_capsule(&self, start: Vec3, end: Vec3, capsule: Capsule) -> Option<HitResult>;

    /// Casts a ray from `start` to `end`. Returns `Some(hit)` on blocking contact.
    fn line_trace(&self, start: Vec3, end: Vec3) -> Option<HitResult>;

    /// Returns true if an upright capsule at `center` overlaps blocking geometry.
    fn overlap_capsule(&self, center: Vec3, capsule: Capsule) -> bool;

    /// Returns physics-volume / water state at `point`.
    fn water_info(&self, point: Vec3) -> WaterInfo {
        let _ = point;
        WaterInfo::default()
    }

    /// Optional navmesh floor height query for wild dino nav-walking (`None` falls back to `FindFloor`).
    fn nav_floor_z(&self, _location: Vec3) -> Option<f32> {
        None
    }

    /// Computes UE4 `UMovementComponent::GetPenetrationAdjustment`: pushes out along `hit.normal`
    /// by `hit.penetration_depth + 0.125f` (`PullBackDistance`).
    fn penetration_adjustment(&self, hit: &HitResult) -> Vec3 {
        if !hit.start_penetrating {
            return Vec3::ZERO;
        }
        let pull_back = 0.125_f32;
        let depth = if hit.penetration_depth > 0.0 {
            hit.penetration_depth + pull_back
        } else {
            pull_back
        };
        hit.normal * depth
    }
}

// ---------------------------------------------------------------------------
// Deterministic analytical worlds for unit, property, and trace tests
// ---------------------------------------------------------------------------

/// Axis-aligned solid box for deterministic collision testing.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Aabb {
    pub min: Vec3,
    pub max: Vec3,
    pub actor_id: u64,
    pub is_pawn: bool,
    pub is_structure: bool,
    pub can_step_up: bool,
}

impl Aabb {
    #[inline]
    pub const fn new(min: Vec3, max: Vec3) -> Self {
        Self {
            min,
            max,
            actor_id: 1,
            is_pawn: false,
            is_structure: false,
            can_step_up: true,
        }
    }
}

/// Analytical infinite plane `dot(p, normal) = d`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HalfSpace {
    pub normal: Vec3,
    pub d: f32,
    pub actor_id: u64,
    pub is_structure: bool,
    pub can_step_up: bool,
}

impl HalfSpace {
    pub fn from_point_normal(point: Vec3, normal: Vec3) -> Self {
        let n = normal.safe_normal_exact(SMALL_NUMBER);
        Self {
            normal: n,
            d: point.dot(n),
            actor_id: 1,
            is_structure: false,
            can_step_up: true,
        }
    }

    /// Signed distance from an upright capsule centered at `center` to this plane.
    /// Negative means penetrating.
    #[inline]
    fn capsule_signed_dist(&self, center: Vec3, cap: Capsule) -> (f32, Vec3) {
        let h = cap.hemisphere_offset();
        // Lowest point on capsule axis in direction `-normal` is top or bottom hemisphere center.
        let axis_z = if self.normal.z >= 0.0 { -h } else { h };
        let sphere_center = Vec3::new(center.x, center.y, center.z + axis_z);
        let dist = sphere_center.dot(self.normal) - self.d - cap.radius;
        let contact = sphere_center - self.normal * cap.radius;
        (dist, contact)
    }
}

/// Analytical collision world supporting planes, AABBs, and an optional water plane.
#[derive(Clone, Debug, Default)]
pub struct AnalyticalWorld {
    pub planes: Vec<HalfSpace>,
    pub boxes: Vec<Aabb>,
    pub water_surface_z: Option<f32>,
    pub fluid_friction: f32,
    pub terminal_velocity: f32,
}

impl AnalyticalWorld {
    pub fn flat_floor(z: f32) -> Self {
        Self {
            planes: vec![HalfSpace::from_point_normal(Vec3::new(0.0, 0.0, z), Vec3::UP)],
            boxes: Vec::new(),
            water_surface_z: None,
            fluid_friction: DEFAULT_FLUID_FRICTION,
            terminal_velocity: DEFAULT_TERMINAL_VELOCITY,
        }
    }

    pub fn sloped_floor(angle_deg: f32, z_at_origin: f32) -> Self {
        let rad = angle_deg * (std::f32::consts::PI / 180.0_f32);
        // Slope rises along +X: normal tilts toward -X and +Z.
        let normal = Vec3::new(-rad.sin(), 0.0, rad.cos());
        Self {
            planes: vec![HalfSpace::from_point_normal(Vec3::new(0.0, 0.0, z_at_origin), normal)],
            boxes: Vec::new(),
            water_surface_z: None,
            fluid_friction: DEFAULT_FLUID_FRICTION,
            terminal_velocity: DEFAULT_TERMINAL_VELOCITY,
        }
    }

    pub fn with_water(mut self, surface_z: f32) -> Self {
        self.water_surface_z = Some(surface_z);
        self
    }

    pub fn with_box(mut self, b: Aabb) -> Self {
        self.boxes.push(b);
        self
    }

    pub fn with_plane(mut self, p: HalfSpace) -> Self {
        self.planes.push(p);
        self
    }

    fn sweep_plane(plane: &HalfSpace, start: Vec3, end: Vec3, cap: Capsule) -> Option<HitResult> {
        let delta = end - start;
        let (d0, contact0) = plane.capsule_signed_dist(start, cap);
        let denom = delta.dot(plane.normal);
        if d0 < -1e-4_f32 {
            // Already penetrating plane.
            return Some(HitResult {
                blocking_hit: true,
                start_penetrating: true,
                time: 0.0,
                location: start,
                impact_point: contact0,
                normal: plane.normal,
                impact_normal: plane.normal,
                trace_start: start,
                trace_end: end,
                penetration_depth: -d0,
                actor_id: plane.actor_id,
                is_structure: plane.is_structure,
                can_character_step_up: plane.can_step_up,
                ..HitResult::default()
            });
        }
        if denom >= -SMALL_NUMBER {
            return None;
        }
        let t = (d0 / -denom).clamp(0.0, 1.0);
        if d0 + denom > 1e-4_f32 {
            return None;
        }
        let loc = start + delta * t;
        let (_, impact_pt) = plane.capsule_signed_dist(loc, cap);
        Some(HitResult {
            blocking_hit: true,
            start_penetrating: false,
            time: t,
            location: loc,
            impact_point: impact_pt,
            normal: plane.normal,
            impact_normal: plane.normal,
            trace_start: start,
            trace_end: end,
            penetration_depth: 0.0,
            actor_id: plane.actor_id,
            is_structure: plane.is_structure,
            can_character_step_up: plane.can_step_up,
            ..HitResult::default()
        })
    }

    fn sweep_aabb(b: &Aabb, start: Vec3, end: Vec3, cap: Capsule) -> Option<HitResult> {
        // Minkowski sum of AABB with capsule bounding extents (conservative upright cylinder/box
        // sweep, exact on axis-aligned walls, steps, ledges, and floors).
        let ex_min = Vec3::new(b.min.x - cap.radius, b.min.y - cap.radius, b.min.z - cap.half_height);
        let ex_max = Vec3::new(b.max.x + cap.radius, b.max.y + cap.radius, b.max.z + cap.half_height);
        let delta = end - start;

        // Check start penetrating (strictly inside expanded box).
        if start.x > ex_min.x + 1e-4
            && start.x < ex_max.x - 1e-4
            && start.y > ex_min.y + 1e-4
            && start.y < ex_max.y - 1e-4
            && start.z > ex_min.z + 1e-4
            && start.z < ex_max.z - 1e-4
        {
            let dx_lo = start.x - ex_min.x;
            let dx_hi = ex_max.x - start.x;
            let dy_lo = start.y - ex_min.y;
            let dy_hi = ex_max.y - start.y;
            let dz_lo = start.z - ex_min.z;
            let dz_hi = ex_max.z - start.z;
            let candidates = [
                (dx_lo, Vec3::new(-1.0, 0.0, 0.0)),
                (dx_hi, Vec3::new(1.0, 0.0, 0.0)),
                (dy_lo, Vec3::new(0.0, -1.0, 0.0)),
                (dy_hi, Vec3::new(0.0, 1.0, 0.0)),
                (dz_lo, Vec3::new(0.0, 0.0, -1.0)),
                (dz_hi, Vec3::new(0.0, 0.0, 1.0)),
            ];
            let (depth, normal) = candidates
                .into_iter()
                .min_by(|a, b| a.0.total_cmp(&b.0))
                .unwrap();
            let impact_pt = Vec3::new(
                start.x.clamp(b.min.x, b.max.x),
                start.y.clamp(b.min.y, b.max.y),
                start.z.clamp(b.min.z, b.max.z),
            );
            return Some(HitResult {
                blocking_hit: true,
                start_penetrating: true,
                time: 0.0,
                location: start,
                impact_point: impact_pt,
                normal,
                impact_normal: normal,
                trace_start: start,
                trace_end: end,
                penetration_depth: depth,
                actor_id: b.actor_id,
                is_pawn: b.is_pawn,
                is_structure: b.is_structure,
                can_character_step_up: b.can_step_up,
                ..HitResult::default()
            });
        }

        // Slab intersection for ray `start + t * delta`, `t in [0, 1]`.
        let mut t_enter = f32::NEG_INFINITY;
        let mut t_exit = f32::INFINITY;
        let mut hit_normal = Vec3::UP;

        let axes = [
            (start.x, delta.x, ex_min.x, ex_max.x, Vec3::new(-1.0, 0.0, 0.0), Vec3::new(1.0, 0.0, 0.0)),
            (start.y, delta.y, ex_min.y, ex_max.y, Vec3::new(0.0, -1.0, 0.0), Vec3::new(0.0, 1.0, 0.0)),
            (start.z, delta.z, ex_min.z, ex_max.z, Vec3::new(0.0, 0.0, -1.0), Vec3::new(0.0, 0.0, 1.0)),
        ];
        for (s, d, lo, hi, n_lo, n_hi) in axes {
            if d.abs() < SMALL_NUMBER {
                if s <= lo + 1e-5 || s >= hi - 1e-5 {
                    return None;
                }
            } else {
                let inv = 1.0_f32 / d;
                let mut t1 = (lo - s) * inv;
                let mut t2 = (hi - s) * inv;
                let mut n = n_lo;
                if t1 > t2 {
                    std::mem::swap(&mut t1, &mut t2);
                    n = n_hi;
                }
                if t1 > t_enter {
                    t_enter = t1;
                    hit_normal = n;
                }
                if t2 < t_exit {
                    t_exit = t2;
                }
                if t_enter > t_exit {
                    return None;
                }
            }
        }

        if t_enter < -1e-4_f32 || t_enter > 1.0_f32 {
            return None;
        }
        // Moving away from the hit face does not block.
        if delta.dot(hit_normal) >= 0.0_f32 {
            return None;
        }
        let t = t_enter.clamp(0.0, 1.0);
        let loc = start + delta * t;
        let impact_pt = Vec3::new(
            loc.x.clamp(b.min.x, b.max.x),
            loc.y.clamp(b.min.y, b.max.y),
            loc.z.clamp(b.min.z, b.max.z),
        );
        Some(HitResult {
            blocking_hit: true,
            start_penetrating: false,
            time: t,
            location: loc,
            impact_point: impact_pt,
            normal: hit_normal,
            impact_normal: hit_normal,
            trace_start: start,
            trace_end: end,
            penetration_depth: 0.0,
            actor_id: b.actor_id,
            is_pawn: b.is_pawn,
            is_structure: b.is_structure,
            can_character_step_up: b.can_step_up,
            ..HitResult::default()
        })
    }
}

impl CollisionQuery for AnalyticalWorld {
    fn sweep_capsule(&self, start: Vec3, end: Vec3, capsule: Capsule) -> Option<HitResult> {
        let mut best: Option<HitResult> = None;
        for plane in &self.planes {
            if let Some(hit) = Self::sweep_plane(plane, start, end, capsule) {
                if best.is_none_or(|b| hit.start_penetrating && !b.start_penetrating || hit.time < b.time) {
                    best = Some(hit);
                }
            }
        }
        for b in &self.boxes {
            if let Some(hit) = Self::sweep_aabb(b, start, end, capsule) {
                if best.is_none_or(|cur| hit.start_penetrating && !cur.start_penetrating || hit.time < cur.time) {
                    best = Some(hit);
                }
            }
        }
        best
    }

    fn line_trace(&self, start: Vec3, end: Vec3) -> Option<HitResult> {
        self.sweep_capsule(start, end, Capsule::new(0.0, 0.0))
    }

    fn overlap_capsule(&self, center: Vec3, capsule: Capsule) -> bool {
        for plane in &self.planes {
            let (dist, _) = plane.capsule_signed_dist(center, capsule);
            if dist < -1e-4_f32 {
                return true;
            }
        }
        for b in &self.boxes {
            if center.x > b.min.x - capsule.radius + 1e-4
                && center.x < b.max.x + capsule.radius - 1e-4
                && center.y > b.min.y - capsule.radius + 1e-4
                && center.y < b.max.y + capsule.radius - 1e-4
                && center.z > b.min.z - capsule.half_height + 1e-4
                && center.z < b.max.z + capsule.half_height - 1e-4
            {
                return true;
            }
        }
        false
    }

    fn water_info(&self, point: Vec3) -> WaterInfo {
        match self.water_surface_z {
            Some(surface_z) => WaterInfo {
                in_water: point.z <= surface_z,
                surface_z,
                fluid_friction: if self.fluid_friction > 0.0 {
                    self.fluid_friction
                } else {
                    DEFAULT_FLUID_FRICTION
                },
                terminal_velocity: if self.terminal_velocity > 0.0 {
                    self.terminal_velocity
                } else {
                    DEFAULT_TERMINAL_VELOCITY
                },
            },
            None => WaterInfo {
                in_water: false,
                surface_z: f32::NEG_INFINITY,
                fluid_friction: if self.fluid_friction > 0.0 {
                    self.fluid_friction
                } else {
                    DEFAULT_FLUID_FRICTION
                },
                terminal_velocity: if self.terminal_velocity > 0.0 {
                    self.terminal_velocity
                } else {
                    DEFAULT_TERMINAL_VELOCITY
                },
            },
        }
    }
}

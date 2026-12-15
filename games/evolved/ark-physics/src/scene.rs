//! Compact static collision scene (`<= 64 B/body` including SAH BVH nodes!) matching
//! `floor-report-TheIsland.txt`: 489,617 static bodies in <=30 MB vs 787 MB stock PhysX.
//!
//! Layout:
//! - [`StaticBody`]: 48 bytes exact (exact f32 translation, canonical f32 quaternion `(x, y, z)`,
//!   exact f32 scale, `shape_id`, `user_id`, deduplicated `filter_id`, flags)
//! - [`BvhNode`]: 32 bytes exact, leaf capacity 8 => ~0.35 nodes/body (~11.2 B/body)
//! - Total static scene memory: **~59 B/body** (`<= 64 B/body`), with zero quantization drift.

use std::collections::HashMap;

use crate::bvh::{Bvh, BvhNode};
use crate::channel::{CollisionFilter, CollisionResponse, QueryFilter};
use crate::geometry::{GeometryStore, ShapeId};
use crate::intersect::ray_shape;
use crate::math::{Aabb, Quat, Transform, Vec3};
use crate::sweep::{MIN_QUERY_EXTENT, QueryShape, overlap_shape, sweep_shape};

/// One static collidable instance in the compact BVH scene: **48 bytes exact**.
#[derive(Clone, Copy, Debug)]
#[repr(C)]
pub struct StaticBody {
    pub pos: [f32; 3],
    /// Canonical unit quaternion `(x, y, z)` with `w = sqrt(max(0, 1 - x^2 - y^2 - z^2)) >= 0`.
    pub rot_xyz: [f32; 3],
    pub scale: [f32; 3],
    pub shape_id: u32,
    pub user_id: u32,
    pub filter_id: u16,
    /// Bit 0: active (1 = enabled in queries, 0 = removed/disabled).
    pub flags: u16,
}

const _: () = assert!(size_of::<StaticBody>() == 48);

const BODY_FLAG_ACTIVE: u16 = 1 << 0;

impl StaticBody {
    #[inline]
    pub fn new(transform: Transform, shape_id: ShapeId, user_id: u32, filter_id: u16) -> Self {
        Self {
            pos: transform.translation.to_array(),
            rot_xyz: transform.rotation.pack_xyz(),
            scale: transform.scale.to_array(),
            shape_id: shape_id.0,
            user_id,
            filter_id,
            flags: BODY_FLAG_ACTIVE,
        }
    }

    #[inline]
    pub fn transform(&self) -> Transform {
        Transform {
            translation: Vec3::from_array(self.pos),
            rotation: Quat::unpack_xyz(self.rot_xyz),
            scale: Vec3::from_array(self.scale),
        }
    }

    #[inline]
    pub const fn is_active(&self) -> bool {
        (self.flags & BODY_FLAG_ACTIVE) != 0
    }
}

/// Query hit result matching UE4 `FHitResult`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HitResult {
    pub blocking_hit: bool,
    pub start_penetrating: bool,
    /// Fraction `t in [0, 1]` along `start -> end`.
    pub time: f32,
    /// Distance in Unreal units (cm) from `start` to `location`.
    pub distance: f32,
    /// Shape center at time of impact (`start + (end - start) * time`).
    pub location: Vec3,
    /// Point on the hit surface.
    pub impact_point: Vec3,
    /// Unit normal pushing the query shape out of the surface.
    pub normal: Vec3,
    /// Geometric surface normal at `impact_point`.
    pub impact_normal: Vec3,
    /// Minimum translation distance when `start_penetrating` is true.
    pub penetration_depth: f32,
    /// Index of the hit body in [`StaticScene::bodies`].
    pub body_index: u32,
    /// Caller-assigned actor/instance ID.
    pub user_id: u32,
    /// Triangle/element index within the hit shape.
    pub face_index: u32,
    /// Physical material index (for meshes and heightfields).
    pub material_index: u16,
}

impl HitResult {
    /// Stock `UMovementComponent::GetPenetrationAdjustment` (`0x1425f0a10`):
    /// returns `Vec3::ZERO` if not `start_penetrating`, otherwise pushes out along `normal` by
    /// `(penetration_depth_or_0.125 + pullback_distance.abs())`.
    #[inline]
    pub fn penetration_adjustment(&self, pullback_distance: f32) -> Vec3 {
        if !self.start_penetrating {
            return Vec3::ZERO;
        }
        let depth = if self.penetration_depth <= 0.0 {
            0.125
        } else {
            self.penetration_depth
        };
        self.normal * (depth + pullback_distance.abs())
    }
}

/// Overlap result matching UE4 `FOverlapResult`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OverlapResult {
    pub body_index: u32,
    pub user_id: u32,
    pub blocking: bool,
}

/// Memory breakdown of a built [`StaticScene`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SceneMemoryStats {
    pub body_count: usize,
    pub bvh_node_count: usize,
    pub bodies_bytes: usize,
    pub bvh_bytes: usize,
    pub filter_table_bytes: usize,
    /// `bodies_bytes + bvh_bytes + filter_table_bytes` (comparable to stock 787 MB static scene).
    pub static_scene_bytes: usize,
    pub bytes_per_body: f64,
    /// Shared read-only collision geometry store (comparable to stock 233 MB collision geometry).
    pub shared_geometry_bytes: usize,
}

/// Builder for a compact [`StaticScene`].
pub struct StaticSceneBuilder {
    geometry: GeometryStore,
    bodies: Vec<StaticBody>,
    bounds: Vec<Aabb>,
    filters: Vec<CollisionFilter>,
    filter_map: HashMap<CollisionFilter, u16>,
}

impl StaticSceneBuilder {
    pub fn new(geometry: GeometryStore) -> Self {
        Self {
            geometry,
            bodies: Vec::new(),
            bounds: Vec::new(),
            filters: Vec::new(),
            filter_map: HashMap::new(),
        }
    }

    pub fn geometry(&self) -> &GeometryStore {
        &self.geometry
    }

    pub fn geometry_mut(&mut self) -> &mut GeometryStore {
        &mut self.geometry
    }

    fn intern_filter(&mut self, filter: CollisionFilter) -> u16 {
        if let Some(&id) = self.filter_map.get(&filter) {
            return id;
        }
        let id = u16::try_from(self.filters.len()).expect("at most 65535 unique collision filters");
        self.filters.push(filter);
        self.filter_map.insert(filter, id);
        id
    }

    /// Adds one static body instance to the scene. Returns false if `shape_id` has empty bounds.
    pub fn add_body(
        &mut self,
        shape_id: ShapeId,
        transform: Transform,
        filter: CollisionFilter,
        user_id: u32,
    ) -> bool {
        let Some(shape) = self.geometry.get(shape_id) else {
            return false;
        };
        let local = shape.local_bounds();
        if local.is_empty() {
            return false;
        }
        let world_aabb = local.transformed(transform);
        if !world_aabb.min.is_finite() || !world_aabb.max.is_finite() {
            return false;
        }
        let filter_id = self.intern_filter(filter);
        self.bodies.push(StaticBody::new(transform, shape_id, user_id, filter_id));
        self.bounds.push(world_aabb);
        true
    }

    /// Builds the compact SAH BVH (leaf capacity 8 => ~58 B/body total) and returns [`StaticScene`].
    pub fn build(mut self) -> StaticScene {
        let bvh = Bvh::build(&mut self.bodies, self.bounds, 8);
        self.bodies.shrink_to_fit();
        self.filters.shrink_to_fit();
        StaticScene {
            geometry: self.geometry,
            bodies: self.bodies,
            filters: self.filters,
            bvh,
        }
    }
}

/// Compact static collision scene supporting UE 4.5 / PhysX 3.4 raycasts, sweeps, and overlaps.
#[derive(Clone, Debug)]
pub struct StaticScene {
    pub geometry: GeometryStore,
    pub bodies: Vec<StaticBody>,
    pub filters: Vec<CollisionFilter>,
    pub bvh: Bvh,
}

impl StaticScene {
    pub fn body_count(&self) -> usize {
        self.bodies.len()
    }

    pub fn root_bounds(&self) -> Aabb {
        self.bvh.root_bounds()
    }

    /// Disables a static body in-place (e.g. a harvested tree or demolished structure) without rebuilding the BVH.
    pub fn set_body_active(&mut self, body_index: u32, active: bool) {
        if let Some(b) = self.bodies.get_mut(body_index as usize) {
            if active {
                b.flags |= BODY_FLAG_ACTIVE;
            } else {
                b.flags &= !BODY_FLAG_ACTIVE;
            }
        }
    }

    /// Exact memory accounting for this scene.
    pub fn memory_stats(&self) -> SceneMemoryStats {
        let body_count = self.bodies.len();
        let bvh_node_count = self.bvh.nodes.len();
        let bodies_bytes = body_count * size_of::<StaticBody>();
        let bvh_bytes = bvh_node_count * size_of::<BvhNode>();
        let filter_table_bytes = self.filters.len() * size_of::<CollisionFilter>();
        let static_scene_bytes = bodies_bytes + bvh_bytes + filter_table_bytes;
        let bytes_per_body = if body_count > 0 {
            static_scene_bytes as f64 / body_count as f64
        } else {
            0.0
        };
        SceneMemoryStats {
            body_count,
            bvh_node_count,
            bodies_bytes,
            bvh_bytes,
            filter_table_bytes,
            static_scene_bytes,
            bytes_per_body,
            shared_geometry_bytes: self.geometry.memory_bytes(),
        }
    }

    // -------------------------------------------------------------------------
    // Raycasts (LineTraceSingle / LineTraceMulti)
    // -------------------------------------------------------------------------

    /// UE4 `LineTraceSingleByChannel` / `LineTraceSingleForObjects`: returns the closest blocking
    /// hit along `start -> end` (`RaycastSingle` @ `0x142826010`).
    pub fn line_trace_single(&self, start: Vec3, end: Vec3, filter: &QueryFilter) -> Option<HitResult> {
        let delta = end - start;
        let total_len = delta.len();
        if total_len <= MIN_QUERY_EXTENT {
            return None;
        }
        let opp_dir = -(delta * (1.0 / total_len));
        let mut best: Option<HitResult> = None;

        self.bvh.traverse_ray(start, delta, 1.0, |first, count, t_max| {
            for idx in first..first + count {
                let body = &self.bodies[idx];
                if !body.is_active() || filter.ignores_user(body.user_id) {
                    continue;
                }
                let resp = self.filters[body.filter_id as usize].evaluate(filter);
                if resp != CollisionResponse::Block {
                    continue;
                }
                let Some(shape) = self.geometry.get(ShapeId(body.shape_id)) else {
                    continue;
                };
                if let Some(hit) = ray_shape(start, delta, *t_max, shape, body.transform(), filter.trace_complex) {
                    // `ConvertQueryImpactHit` (0x142820de0): start-penetrating raycast sets
                    // `Location = ImpactPoint = TraceStart` and `Normal = ImpactNormal = -TraceDir`.
                    let (loc, nrm) = if hit.start_penetrating {
                        (start, opp_dir)
                    } else {
                        (hit.point, hit.normal)
                    };
                    let cand = HitResult {
                        blocking_hit: true,
                        start_penetrating: hit.start_penetrating,
                        time: hit.t,
                        distance: hit.t * total_len,
                        location: loc,
                        impact_point: loc,
                        normal: nrm,
                        impact_normal: nrm,
                        penetration_depth: 0.0,
                        body_index: idx as u32,
                        user_id: body.user_id,
                        face_index: hit.face_index,
                        material_index: hit.material_index,
                    };
                    if is_closer_hit(cand, best) {
                        *t_max = cand.time;
                        best = Some(cand);
                    }
                }
            }
        });

        best
    }

    /// UE4 `LineTraceMultiByChannel` / `LineTraceMultiForObjects`: returns all overlap hits closer
    /// than the first blocking hit, plus the closest blocking hit itself, sorted deterministically
    /// by `(time, blocking, body_index, face_index)` (`RaycastMulti` @ `0x1428265f0`).
    pub fn line_trace_multi(&self, start: Vec3, end: Vec3, filter: &QueryFilter) -> Vec<HitResult> {
        let delta = end - start;
        let total_len = delta.len();
        if total_len <= MIN_QUERY_EXTENT {
            return Vec::new();
        }
        let opp_dir = -(delta * (1.0 / total_len));
        let mut best_block: Option<HitResult> = None;
        let mut overlaps: Vec<HitResult> = Vec::new();

        self.bvh.traverse_ray(start, delta, 1.0, |first, count, t_max| {
            for idx in first..first + count {
                let body = &self.bodies[idx];
                if !body.is_active() || filter.ignores_user(body.user_id) {
                    continue;
                }
                let resp = self.filters[body.filter_id as usize].evaluate_multi(filter);
                if resp == CollisionResponse::Ignore {
                    continue;
                }
                let Some(shape) = self.geometry.get(ShapeId(body.shape_id)) else {
                    continue;
                };
                if let Some(hit) = ray_shape(start, delta, *t_max, shape, body.transform(), filter.trace_complex) {
                    let (loc, nrm) = if hit.start_penetrating {
                        (start, opp_dir)
                    } else {
                        (hit.point, hit.normal)
                    };
                    let cand = HitResult {
                        blocking_hit: resp == CollisionResponse::Block,
                        start_penetrating: hit.start_penetrating,
                        time: hit.t,
                        distance: hit.t * total_len,
                        location: loc,
                        impact_point: loc,
                        normal: nrm,
                        impact_normal: nrm,
                        penetration_depth: 0.0,
                        body_index: idx as u32,
                        user_id: body.user_id,
                        face_index: hit.face_index,
                        material_index: hit.material_index,
                    };
                    if resp == CollisionResponse::Block {
                        if is_closer_hit(cand, best_block) {
                            *t_max = cand.time;
                            best_block = Some(cand);
                        }
                    } else {
                        overlaps.push(cand);
                    }
                }
            }
        });

        let block_t = best_block.map_or(f32::INFINITY, |b| b.time);
        overlaps.retain(|h| h.time <= block_t + 1e-6);
        if let Some(b) = best_block {
            overlaps.push(b);
        }
        overlaps.sort_by(cmp_hits);
        overlaps
    }

    // -------------------------------------------------------------------------
    // Sweeps (SweepSphere, SweepCapsule, SweepBox — single & multi)
    // -------------------------------------------------------------------------

    pub fn sweep_sphere(&self, start: Vec3, end: Vec3, radius: f32, filter: &QueryFilter) -> Option<HitResult> {
        self.sweep_single(QueryShape::Sphere { radius }, start, end, filter)
    }

    pub fn sweep_sphere_multi(&self, start: Vec3, end: Vec3, radius: f32, filter: &QueryFilter) -> Vec<HitResult> {
        self.sweep_multi(QueryShape::Sphere { radius }, start, end, filter)
    }

    pub fn sweep_capsule(
        &self,
        start: Vec3,
        end: Vec3,
        radius: f32,
        half_height: f32,
        rotation: Quat,
        filter: &QueryFilter,
    ) -> Option<HitResult> {
        self.sweep_single(QueryShape::Capsule { radius, half_height, rotation }, start, end, filter)
    }

    pub fn sweep_capsule_multi(
        &self,
        start: Vec3,
        end: Vec3,
        radius: f32,
        half_height: f32,
        rotation: Quat,
        filter: &QueryFilter,
    ) -> Vec<HitResult> {
        self.sweep_multi(QueryShape::Capsule { radius, half_height, rotation }, start, end, filter)
    }

    pub fn sweep_box(
        &self,
        start: Vec3,
        end: Vec3,
        half_extents: Vec3,
        rotation: Quat,
        filter: &QueryFilter,
    ) -> Option<HitResult> {
        self.sweep_single(QueryShape::Box { half_extents, rotation }, start, end, filter)
    }

    pub fn sweep_box_multi(
        &self,
        start: Vec3,
        end: Vec3,
        half_extents: Vec3,
        rotation: Quat,
        filter: &QueryFilter,
    ) -> Vec<HitResult> {
        self.sweep_multi(QueryShape::Box { half_extents, rotation }, start, end, filter)
    }

    fn sweep_single(&self, query: QueryShape, start: Vec3, end: Vec3, filter: &QueryFilter) -> Option<HitResult> {
        // `UWorld::SweepSingle` (0x1428293d0): nearly-zero sweep shape falls back to raycast.
        if query.is_nearly_zero() {
            return self.line_trace_single(start, end, filter);
        }
        let delta = end - start;
        let total_len = delta.len();
        // `GeomSweepSingle` (0x142827e70): traces shorter than KINDA_SMALL_NUMBER (0.0001) return false.
        if total_len <= MIN_QUERY_EXTENT {
            return None;
        }
        let he = query.half_extents();
        let mut best: Option<HitResult> = None;

        self.bvh.traverse_swept_aabb(start, delta, he, 1.0, |first, count, t_max| {
            for idx in first..first + count {
                let body = &self.bodies[idx];
                if !body.is_active() || filter.ignores_user(body.user_id) {
                    continue;
                }
                let resp = self.filters[body.filter_id as usize].evaluate(filter);
                if resp != CollisionResponse::Block {
                    continue;
                }
                let Some(shape) = self.geometry.get(ShapeId(body.shape_id)) else {
                    continue;
                };
                if let Some(hit) = sweep_shape(query, start, delta, *t_max, shape, body.transform(), filter.trace_complex) {
                    // `FPxQueryFilterCallbackSweep::postFilter` (0x142825bd0): discard initial overlaps
                    // when `bFindInitialOverlaps == false`.
                    if hit.start_penetrating && !filter.find_initial_overlaps {
                        continue;
                    }
                    let cand = HitResult {
                        blocking_hit: true,
                        start_penetrating: hit.start_penetrating,
                        time: hit.t,
                        distance: hit.t * total_len,
                        location: start + delta * hit.t,
                        impact_point: hit.impact_point,
                        normal: hit.normal,
                        impact_normal: hit.impact_normal,
                        penetration_depth: hit.penetration_depth,
                        body_index: idx as u32,
                        user_id: body.user_id,
                        face_index: hit.face_index,
                        material_index: hit.material_index,
                    };
                    if is_closer_hit(cand, best) {
                        *t_max = cand.time;
                        best = Some(cand);
                    }
                }
            }
        });

        best
    }

    fn sweep_multi(&self, query: QueryShape, start: Vec3, end: Vec3, filter: &QueryFilter) -> Vec<HitResult> {
        if query.is_nearly_zero() {
            return self.line_trace_multi(start, end, filter);
        }
        let delta = end - start;
        let total_len = delta.len();
        if total_len <= MIN_QUERY_EXTENT {
            return Vec::new();
        }
        let he = query.half_extents();
        let mut best_block: Option<HitResult> = None;
        let mut overlaps: Vec<HitResult> = Vec::new();

        self.bvh.traverse_swept_aabb(start, delta, he, 1.0, |first, count, t_max| {
            for idx in first..first + count {
                let body = &self.bodies[idx];
                if !body.is_active() || filter.ignores_user(body.user_id) {
                    continue;
                }
                let resp = self.filters[body.filter_id as usize].evaluate_multi(filter);
                if resp == CollisionResponse::Ignore {
                    continue;
                }
                let Some(shape) = self.geometry.get(ShapeId(body.shape_id)) else {
                    continue;
                };
                if let Some(hit) = sweep_shape(query, start, delta, *t_max, shape, body.transform(), filter.trace_complex) {
                    if hit.start_penetrating && !filter.find_initial_overlaps {
                        continue;
                    }
                    let cand = HitResult {
                        blocking_hit: resp == CollisionResponse::Block,
                        start_penetrating: hit.start_penetrating,
                        time: hit.t,
                        distance: hit.t * total_len,
                        location: start + delta * hit.t,
                        impact_point: hit.impact_point,
                        normal: hit.normal,
                        impact_normal: hit.impact_normal,
                        penetration_depth: hit.penetration_depth,
                        body_index: idx as u32,
                        user_id: body.user_id,
                        face_index: hit.face_index,
                        material_index: hit.material_index,
                    };
                    if resp == CollisionResponse::Block {
                        // `FPxQueryFilterCallbackSweep::postFilter` (0x142825bd0) converts blocking
                        // initial overlaps (`distance <= 0.0`) to `eTOUCH` so multi-sweeps report
                        // ALL blocking initial overlaps at `t == 0.0` (while still clamping `t_max`
                        // to 0.0 so non-initial hits behind the blocker are pruned in `AddSweepResults`).
                        if cand.start_penetrating {
                            *t_max = 0.0;
                            overlaps.push(cand);
                        } else if is_closer_hit(cand, best_block) {
                            *t_max = cand.time;
                            best_block = Some(cand);
                        }
                    } else {
                        overlaps.push(cand);
                    }
                }
            }
        });

        let has_initial_block = overlaps.iter().any(|h| h.blocking_hit && h.start_penetrating);
        let block_t = if has_initial_block {
            0.0
        } else {
            best_block.map_or(f32::INFINITY, |b| b.time)
        };
        overlaps.retain(|h| h.time <= block_t + 1e-6);
        if !has_initial_block
            && let Some(b) = best_block
        {
            overlaps.push(b);
        }
        overlaps.sort_by(cmp_hits);
        overlaps
    }

    // -------------------------------------------------------------------------
    // Overlaps (OverlapSphere, OverlapBox, OverlapCapsule)
    // -------------------------------------------------------------------------

    pub fn overlap_sphere(&self, center: Vec3, radius: f32, filter: &QueryFilter) -> Vec<OverlapResult> {
        self.overlap_query(QueryShape::Sphere { radius }, center, filter)
    }

    pub fn overlap_box(
        &self,
        center: Vec3,
        half_extents: Vec3,
        rotation: Quat,
        filter: &QueryFilter,
    ) -> Vec<OverlapResult> {
        self.overlap_query(QueryShape::Box { half_extents, rotation }, center, filter)
    }

    pub fn overlap_capsule(
        &self,
        center: Vec3,
        radius: f32,
        half_height: f32,
        rotation: Quat,
        filter: &QueryFilter,
    ) -> Vec<OverlapResult> {
        self.overlap_query(QueryShape::Capsule { radius, half_height, rotation }, center, filter)
    }

    fn overlap_query(&self, query: QueryShape, center: Vec3, filter: &QueryFilter) -> Vec<OverlapResult> {
        let query_aabb = query.world_aabb(center);
        let mut results = Vec::new();

        self.bvh.traverse_aabb(query_aabb, |first, count| {
            for idx in first..first + count {
                let body = &self.bodies[idx];
                if !body.is_active() || filter.ignores_user(body.user_id) {
                    continue;
                }
                let resp = self.filters[body.filter_id as usize].evaluate(filter);
                if resp == CollisionResponse::Ignore {
                    continue;
                }
                let Some(shape) = self.geometry.get(ShapeId(body.shape_id)) else {
                    continue;
                };
                if overlap_shape(query, center, shape, body.transform(), filter.trace_complex) {
                    results.push(OverlapResult {
                        body_index: idx as u32,
                        user_id: body.user_id,
                        blocking: resp == CollisionResponse::Block,
                    });
                }
            }
        });

        results.sort_by_key(|r| (r.body_index, r.user_id));
        results
    }
}

#[inline]
fn is_closer_hit(cand: HitResult, best: Option<HitResult>) -> bool {
    match best {
        None => true,
        Some(prev) => {
            if cand.time < prev.time - 1e-6 {
                true
            } else if (cand.time - prev.time).abs() <= 1e-6 {
                // Deterministic tie-breaker: deeper penetration first, then lower body/face index.
                if cand.start_penetrating != prev.start_penetrating {
                    cand.start_penetrating
                } else if (cand.penetration_depth - prev.penetration_depth).abs() > 1e-5 {
                    cand.penetration_depth > prev.penetration_depth
                } else {
                    (cand.body_index, cand.face_index) < (prev.body_index, prev.face_index)
                }
            } else {
                false
            }
        }
    }
}

#[inline]
fn cmp_hits(a: &HitResult, b: &HitResult) -> std::cmp::Ordering {
    a.time
        .total_cmp(&b.time)
        .then_with(|| a.blocking_hit.cmp(&b.blocking_hit))
        .then_with(|| a.body_index.cmp(&b.body_index))
        .then_with(|| a.face_index.cmp(&b.face_index))
}

//! Bridges `ark-physics` (`StaticScene`) and `ark-ai` (`NavMesh`) into `ark-movement`'s
//! `CollisionQuery` trait with zero circular dependencies.

use ark_ai::math::Vec3 as AiVec3;
use ark_ai::navmesh::{DtNavMeshParams, NavMesh, NavQuery, QueryFilter as NavQueryFilter};
use ark_movement::collision::CollisionQuery;
use ark_movement::math::Vec3 as MoveVec3;
use ark_movement::types::{
    CapsuleShape, HitActorKind, HitResult as MoveHitResult, WalkableSlopeBehavior, WaterVolumeInfo,
};
use ark_physics::channel::{CollisionChannel, QueryFilter as PhysQueryFilter};
use ark_physics::geometry::GeometryStore;
use ark_physics::math::{Quat as PhysQuat, Vec3 as PhysVec3};
use ark_physics::scene::{HitResult as PhysHitResult, StaticScene, StaticSceneBuilder};

/// Combined collision & navigation world queried by `ark-movement` and `ark-ai`.
#[derive(Clone, Debug)]
pub struct PhysicsWorld {
    pub scene: StaticScene,
    pub navmesh: NavMesh,
    /// When the static scene has 0 bodies (e.g. `--no-physics-submaps` or synthetic test),
    /// provide an infinite flat ground plane at `fallback_floor_z` so `CharacterMovement`
    /// and `ServerMove` reconciliation always have deterministic ground contact.
    pub fallback_floor_z: Option<f32>,
    pub submaps_scanned: usize,
    pub heightfields_loaded: usize,
    pub body_setups_loaded: usize,
    pub static_meshes_loaded: usize,
    pub instanced_meshes_loaded: usize,
    pub navmesh_tiles_loaded: usize,
}

impl Default for PhysicsWorld {
    fn default() -> Self {
        Self::empty_with_fallback_floor(0.0)
    }
}

impl PhysicsWorld {
    pub fn empty_with_fallback_floor(floor_z: f32) -> Self {
        let scene = StaticSceneBuilder::new(GeometryStore::new()).build();
        let navmesh = NavMesh::new(7, DtNavMeshParams::default());
        Self {
            scene,
            navmesh,
            fallback_floor_z: Some(floor_z),
            submaps_scanned: 0,
            heightfields_loaded: 0,
            body_setups_loaded: 0,
            static_meshes_loaded: 0,
            instanced_meshes_loaded: 0,
            navmesh_tiles_loaded: 0,
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn from_built(
        scene: StaticScene,
        navmesh: NavMesh,
        submaps_scanned: usize,
        heightfields_loaded: usize,
        body_setups_loaded: usize,
        static_meshes_loaded: usize,
        instanced_meshes_loaded: usize,
        navmesh_tiles_loaded: usize,
    ) -> Self {
        let fallback_floor_z = (scene.body_count() == 0).then_some(0.0);
        Self {
            scene,
            navmesh,
            fallback_floor_z,
            submaps_scanned,
            heightfields_loaded,
            body_setups_loaded,
            static_meshes_loaded,
            instanced_meshes_loaded,
            navmesh_tiles_loaded,
        }
    }

    pub fn estimated_heap_bytes(&self) -> usize {
        let stats = self.scene.memory_stats();
        stats.static_scene_bytes + stats.shared_geometry_bytes + self.navmesh.approx_ram_bytes()
    }
}

#[inline]
fn to_phys(v: MoveVec3) -> PhysVec3 {
    PhysVec3::new(v.x, v.y, v.z)
}

#[inline]
fn from_phys(v: PhysVec3) -> MoveVec3 {
    MoveVec3::new(v.x, v.y, v.z)
}

#[inline]
fn convert_hit(h: PhysHitResult) -> MoveHitResult {
    MoveHitResult {
        blocking_hit: h.blocking_hit,
        start_penetrating: h.start_penetrating,
        time: h.time,
        distance: h.distance,
        location: from_phys(h.location),
        impact_point: from_phys(h.impact_point),
        normal: from_phys(h.normal),
        impact_normal: from_phys(h.impact_normal),
        penetration_depth: h.penetration_depth,
        actor_kind: HitActorKind::WorldStatic,
        base_id: None,
        walkable_slope: WalkableSlopeBehavior::Default,
        can_character_step_up: true,
    }
}

fn fallback_sweep_plane(
    start: MoveVec3,
    end: MoveVec3,
    capsule: CapsuleShape,
    floor_z: f32,
) -> Option<MoveHitResult> {
    let bottom0 = start.z - capsule.half_height;
    let bottom1 = end.z - capsule.half_height;
    if bottom0 < floor_z - 1e-4 {
        return Some(MoveHitResult {
            blocking_hit: true,
            start_penetrating: true,
            time: 0.0,
            distance: 0.0,
            location: start,
            impact_point: MoveVec3::new(start.x, start.y, floor_z),
            normal: MoveVec3::UP,
            impact_normal: MoveVec3::UP,
            penetration_depth: floor_z - bottom0,
            actor_kind: HitActorKind::WorldStatic,
            base_id: None,
            walkable_slope: WalkableSlopeBehavior::Default,
            can_character_step_up: true,
        });
    }
    let dz = bottom1 - bottom0;
    if dz >= 0.0 || bottom1 > floor_z + 1e-4 {
        return None;
    }
    let t = ((bottom0 - floor_z) / -dz).clamp(0.0, 1.0);
    let delta = end - start;
    let loc = start + delta * t;
    Some(MoveHitResult {
        blocking_hit: true,
        start_penetrating: false,
        time: t,
        distance: delta.size() * t,
        location: loc,
        impact_point: MoveVec3::new(loc.x, loc.y, floor_z),
        normal: MoveVec3::UP,
        impact_normal: MoveVec3::UP,
        penetration_depth: 0.0,
        actor_kind: HitActorKind::WorldStatic,
        base_id: None,
        walkable_slope: WalkableSlopeBehavior::Default,
        can_character_step_up: true,
    })
}

impl CollisionQuery for PhysicsWorld {
    fn sweep_capsule(
        &self,
        start: MoveVec3,
        end: MoveVec3,
        capsule: CapsuleShape,
    ) -> Option<MoveHitResult> {
        if self.scene.body_count() > 0 {
            let filter = PhysQueryFilter::by_channel(CollisionChannel::PlayerPawn);
            // `ark-physics` capsule `half_height` is cylinder segment half-length.
            let seg_half = capsule.hemisphere_offset();
            if let Some(hit) = self.scene.sweep_capsule(
                to_phys(start),
                to_phys(end),
                capsule.radius,
                seg_half,
                PhysQuat::IDENTITY,
                &filter,
            ) {
                return Some(convert_hit(hit));
            }
        }
        self.fallback_floor_z
            .and_then(|z| fallback_sweep_plane(start, end, capsule, z))
    }

    fn line_trace(&self, start: MoveVec3, end: MoveVec3) -> Option<MoveHitResult> {
        if self.scene.body_count() > 0 {
            let filter = PhysQueryFilter::by_channel(CollisionChannel::GroundTrace);
            if let Some(hit) = self
                .scene
                .line_trace_single(to_phys(start), to_phys(end), &filter)
            {
                return Some(convert_hit(hit));
            }
        }
        if let Some(floor_z) = self.fallback_floor_z {
            let dz = end.z - start.z;
            if start.z >= floor_z && end.z <= floor_z && dz < -1e-6 {
                let t = ((start.z - floor_z) / -dz).clamp(0.0, 1.0);
                let delta = end - start;
                let pt = start + delta * t;
                return Some(MoveHitResult {
                    blocking_hit: true,
                    start_penetrating: false,
                    time: t,
                    distance: delta.size() * t,
                    location: pt,
                    impact_point: pt,
                    normal: MoveVec3::UP,
                    impact_normal: MoveVec3::UP,
                    penetration_depth: 0.0,
                    actor_kind: HitActorKind::WorldStatic,
                    base_id: None,
                    walkable_slope: WalkableSlopeBehavior::Default,
                    can_character_step_up: true,
                });
            }
        }
        None
    }

    fn overlap_capsule(&self, location: MoveVec3, capsule: CapsuleShape) -> bool {
        if self.scene.body_count() > 0 {
            let filter = PhysQueryFilter::by_channel(CollisionChannel::PlayerPawn);
            let seg_half = capsule.hemisphere_offset();
            let hits = self.scene.overlap_capsule(
                to_phys(location),
                capsule.radius,
                seg_half,
                PhysQuat::IDENTITY,
                &filter,
            );
            if hits.iter().any(|h| h.blocking) {
                return true;
            }
        }
        if let Some(floor_z) = self.fallback_floor_z {
            return (location.z - capsule.half_height) < floor_z - 1e-3;
        }
        false
    }

    fn water_volume_at(&self, _location: MoveVec3, _capsule: CapsuleShape) -> Option<WaterVolumeInfo> {
        None
    }

    fn project_to_navmesh(&self, location: MoveVec3, max_up: f32, max_down: f32) -> Option<MoveVec3> {
        if self.navmesh.tiles.is_empty() {
            return self
                .fallback_floor_z
                .map(|z| MoveVec3::new(location.x, location.y, z));
        }
        let query = NavQuery::new(&self.navmesh);
        let filter = NavQueryFilter::default();
        let half = AiVec3::new(250.0, 250.0, max_up.max(max_down).max(200.0));
        let nearest = query.find_nearest_poly(AiVec3::new(location.x, location.y, location.z), half, &filter)?;
        Some(MoveVec3::new(nearest.pos.x, nearest.pos.y, nearest.pos.z))
    }
}

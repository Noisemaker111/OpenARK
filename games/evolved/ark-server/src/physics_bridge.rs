//! Bridges `ark-physics` (`StaticScene`) and `ark-ai` (`NavMesh`) into `ark-movement`'s
//! `CollisionQuery` trait with zero circular dependencies.

use ark_ai::math::Vec3 as AiVec3;
use ark_ai::navmesh::{
    DtNavMeshParams, NavMesh, NavMeshActorProps, NavMeshTileIndex, NavQuery,
    QueryFilter as NavQueryFilter,
};
use ark_mods_runtime::vfs::VirtualFs;
use ark_movement::collision::CollisionQuery;
use ark_movement::math::Vec3 as MoveVec3;
use ark_movement::types::{
    CapsuleShape, HitActorKind, HitResult as MoveHitResult, WalkableSlopeBehavior, WaterVolumeInfo,
};
use ark_package::Package;
use ark_package::props::Value as PkgValue;
use ark_physics::channel::{CollisionChannel, QueryFilter as PhysQueryFilter};
use ark_physics::geometry::GeometryStore;
use ark_physics::math::{Quat as PhysQuat, Vec3 as PhysVec3};
use ark_physics::scene::{HitResult as PhysHitResult, StaticScene, StaticSceneBuilder};
use std::collections::HashSet;

/// Default maximum cooked RecastNavMesh tiles eagerly decoded into `ark-ai` at boot.
/// Full tile metadata (e.g. Gen2's 242,933 tiles) is indexed via `NavMeshTileIndex`;
/// a contiguous central patch of `DEFAULT_MAX_NAVMESH_TILES` tiles (~8 MiB RAM) is decoded
/// for immediate Detour pathfinding while keeping steady RSS tiny.
pub const DEFAULT_MAX_NAVMESH_TILES: usize = 1024;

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
    pub navmesh_tiles_indexed: usize,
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
            navmesh_tiles_indexed: 0,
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
            navmesh_tiles_indexed: navmesh_tiles_loaded,
        }
    }

    pub fn with_navmesh_indexed(mut self, indexed: usize) -> Self {
        self.navmesh_tiles_indexed = indexed.max(self.navmesh_tiles_loaded);
        self
    }

    pub fn estimated_heap_bytes(&self) -> usize {
        let stats = self.scene.memory_stats();
        stats.static_scene_bytes + stats.shared_geometry_bytes + self.navmesh.approx_ram_bytes()
    }
}

/// Canonical VFS content directory prefixes for official & custom ASE maps.
pub fn map_content_prefixes(map_name: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    match map_name.to_ascii_lowercase().as_str() {
        "theisland" => out.push("/Game/Maps/TheIslandSubMaps/".into()),
        "gen2" | "genesis2" => out.push("/Game/Maps/Genesis2/".into()),
        "genesis" => out.push("/Game/Maps/Genesis/".into()),
        "aberration_p" | "aberration" => out.push("/Game/Maps/Aberration/".into()),
        "extinction" => out.push("/Game/Maps/Extinction/".into()),
        "scorchedearth_p" | "scorchedearth" => out.push("/Game/Maps/ScorchedEarth/".into()),
        "ragnarok" => out.push("/Game/Mods/Ragnarok/".into()),
        "thecenter" => out.push("/Game/Mods/TheCenter/".into()),
        "valguero_p" | "valguero" => out.push("/Game/Mods/Valguero/".into()),
        "crystalisles" => out.push("/Game/Mods/CrystalIsles/".into()),
        "lostisland" => out.push("/Game/Mods/LostIsland/".into()),
        "fjordur" => out.push("/Game/Mods/FjordurOfficial/".into()),
        _ => {}
    }
    for generic in [
        format!("/Game/Maps/{map_name}SubMaps/"),
        format!("/Game/Maps/{map_name}/"),
        format!("/Game/Mods/{map_name}/"),
        format!("/Game/{map_name}/"),
    ] {
        if !out.iter().any(|p| p.eq_ignore_ascii_case(&generic)) {
            out.push(generic);
        }
    }
    out
}

/// Discovers cooked `.umap` packages for `map_name` in `vfs`, always prioritizing the persistent
/// map (`<Map>.umap`) and navigation sublevels (`PGS_Navigation.umap` / `*Navigation*.umap` /
/// `*NavMesh*.umap`) ahead of regular streaming submaps so `RecastNavMesh` tiles are discovered
/// even when `max_submaps` caps collision submap scanning.
pub fn discover_map_umaps(
    vfs: &VirtualFs,
    map_name: &str,
    max_submaps: Option<usize>,
) -> Vec<String> {
    let prefixes = map_content_prefixes(map_name);
    let persistent_file = format!("{}.umap", map_name.to_ascii_lowercase());
    let mut seen: HashSet<String> = HashSet::new();
    let mut nav_and_persistent: Vec<String> = Vec::new();
    let mut regular_submaps: Vec<String> = Vec::new();

    for pfx in &prefixes {
        let pfx_lower = pfx.to_ascii_lowercase();
        for entry in vfs.list_prefix(pfx) {
            let lower = entry.virtual_path.to_ascii_lowercase();
            // Enforce directory boundary so `/Game/Maps/Genesis/` never matches `/Game/Maps/Genesis2/`.
            if !lower.starts_with(&pfx_lower)
                || !lower.ends_with(".umap")
                || !seen.insert(lower.clone())
            {
                continue;
            }
            let file_name = lower.rsplit('/').next().unwrap_or(&lower);
            let is_priority = file_name == persistent_file
                || file_name.contains("navigation")
                || file_name.contains("navmesh")
                || file_name == "pgs_navigation.umap";
            if is_priority {
                nav_and_persistent.push(entry.virtual_path.clone());
            } else {
                regular_submaps.push(entry.virtual_path.clone());
            }
        }
    }

    if nav_and_persistent.is_empty() && regular_submaps.is_empty() {
        let single = format!("/Game/Maps/{map_name}.umap");
        if let Some(e) = vfs.resolve(&single) {
            nav_and_persistent.push(e.virtual_path.clone());
        }
    }

    nav_and_persistent.sort();
    regular_submaps.sort();
    if let Some(cap) = max_submaps {
        regular_submaps.truncate(cap);
    }

    nav_and_persistent.extend(regular_submaps);
    nav_and_persistent
}

/// Extracts cooked `ARecastNavMesh` tiles from a `.umap` package using `NavMeshTileIndex` so
/// massive worlds (like `Gen2.umap`'s 242,933 tiles) index cleanly and decode a contiguous
/// connected Detour tile patch up to `max_tiles` without high RSS.
///
/// Returns `Some((navmesh, tiles_indexed, tiles_loaded))` if a `RecastNavMesh` export was found.
pub fn load_navmesh_from_umap_bytes(
    bytes: &[u8],
    max_tiles: usize,
) -> Option<(NavMesh, usize, usize)> {
    let pkg = Package::read(bytes).ok()?;
    let exp = pkg
        .exports
        .iter()
        .find(|e| pkg.class_of(e).eq_ignore_ascii_case("RecastNavMesh"))?;
    let data = pkg.export_data(bytes, exp).ok()?;
    let body = pkg.read_body(data, exp.class, exp.object_flags).ok()?;

    let mut actor_props = NavMeshActorProps {
        export_name: pkg.name(exp.object_name),
        agent_radius: 35.0,
        agent_max_height: 144.0,
        is_sidecar: false,
    };
    if let Some(props) = &body.props {
        for p in &props.props {
            let pname = pkg.name(p.name);
            match (pname.as_str(), &p.value) {
                ("AgentRadius", PkgValue::F32(bits)) => {
                    actor_props.agent_radius = f32::from_bits(*bits);
                }
                ("AgentMaxHeight", PkgValue::F32(bits)) => {
                    actor_props.agent_max_height = f32::from_bits(*bits);
                }
                _ => {}
            }
        }
    }

    let index = NavMeshTileIndex::scan_recast_bytes(body.native).ok()?;
    let indexed_count = index.entries.len();
    let mut mesh = NavMesh::new(index.navmesh_version, index.params);
    mesh.props = actor_props;

    if indexed_count == 0 || max_tiles == 0 {
        return Some((mesh, indexed_count, 0));
    }

    let selected_indices: Vec<usize> = if indexed_count <= max_tiles {
        (0..indexed_count).collect()
    } else {
        // Select a spatially contiguous cluster of non-empty tiles closest to the map centroid
        // so Detour inter-tile portal links connect across neighboring tiles.
        let mut non_empty: Vec<(i64, usize)> = index
            .entries
            .iter()
            .enumerate()
            .filter(|(_, e)| e.poly_count > 0)
            .map(|(i, e)| {
                let d2 = i64::from(e.x) * i64::from(e.x) + i64::from(e.y) * i64::from(e.y);
                (d2, i)
            })
            .collect();
        if non_empty.is_empty() {
            (0..indexed_count.min(max_tiles)).collect()
        } else {
            non_empty.sort_unstable();
            non_empty.truncate(max_tiles);
            non_empty.into_iter().map(|(_, i)| i).collect()
        }
    };

    let mut loaded = 0usize;
    for idx in selected_indices {
        if let Ok(tile) = index.load_tile(body.native, idx) {
            mesh.add_tile(tile);
            loaded += 1;
        }
    }
    Some((mesh, indexed_count, loaded))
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

#[cfg(test)]
mod tests {
    use super::*;
    use ark_mods_runtime::vfs::{VfsLayer, VfsSource};

    #[test]
    fn discover_map_umaps_enforces_directory_boundary_between_genesis_and_genesis2() {
        let mut vfs = VirtualFs::new();
        vfs.insert(
            "/Game/Maps/Genesis/Genesis.umap",
            VfsLayer::BaseContent,
            VfsSource::Memory(Vec::new().into()),
            0,
        );
        vfs.insert(
            "/Game/Maps/Genesis/Landscape_Arctic.umap",
            VfsLayer::BaseContent,
            VfsSource::Memory(Vec::new().into()),
            0,
        );
        vfs.insert(
            "/Game/Maps/Genesis2/Gen2.umap",
            VfsLayer::BaseContent,
            VfsSource::Memory(Vec::new().into()),
            0,
        );
        vfs.insert(
            "/Game/Maps/Genesis2/PGS_Navigation.umap",
            VfsLayer::BaseContent,
            VfsSource::Memory(Vec::new().into()),
            0,
        );

        let gen1 = discover_map_umaps(&vfs, "Genesis", None);
        assert_eq!(gen1.len(), 2, "Genesis must not pick up Genesis2 submaps: {gen1:?}");
        assert!(gen1.iter().all(|p| !p.contains("Genesis2")));
    }
}

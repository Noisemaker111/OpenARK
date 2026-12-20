//! Bridges `ark-physics` (`StaticScene`) and `ark-ai` (`NavMesh`) into `ark-movement`'s
//! `CollisionQuery` trait with zero circular dependencies.

pub(crate) mod water;
pub(crate) mod foundations;

use ark_ai::math::Vec3 as AiVec3;
use ark_ai::navmesh::{
    DtNavMeshParams, NavMesh, NavMeshActorProps, NavMeshTileIndex, NavQuery,
    QueryFilter as NavQueryFilter,
};
use ark_mods_runtime::vfs::{VirtualFs, VfsSource};
use ark_movement::collision::CollisionQuery;
use ark_movement::math::Vec3 as MoveVec3;
use ark_movement::types::{
    CapsuleShape, HitActorKind, HitComponentId, HitResult as MoveHitResult, WalkableSlopeBehavior, WaterVolumeInfo,
};
use ark_package::Package;
use ark_package::props::Value as PkgValue;
use ark_physics::channel::{CollisionChannel, QueryFilter as PhysQueryFilter};
use ark_physics::geometry::GeometryStore;
use ark_physics::math::{Quat as PhysQuat, Vec3 as PhysVec3};
use ark_physics::scene::{HitResult as PhysHitResult, StaticScene, StaticSceneBuilder};
use std::collections::{HashMap, HashSet};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

/// Default maximum cooked RecastNavMesh tiles eagerly decoded into `ark-ai` at boot.
/// Full tile metadata (e.g. Gen2's 242,933 tiles) is indexed via `NavMeshTileIndex`;
/// a contiguous central patch of `DEFAULT_MAX_NAVMESH_TILES` tiles (~8 MiB RAM) is decoded
/// for immediate Detour pathfinding while keeping steady RSS tiny.
pub const DEFAULT_MAX_NAVMESH_TILES: usize = 1024;

/// Contiguous mapping from one cooked `InstancedMeshGroup`'s instance indices to
/// `StaticScene` `user_id`s so saved/live `InstancesVisibility` bitmasks can toggle
/// harvested foliage collision in-place without rebuilding the BVH.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FoliageBodyGroup {
    pub sublevel_lower: String,
    pub component_lower: String,
    /// Contiguous runs `(first_instance_index, first_user_id, count)`.
    pub ranges: Vec<(u32, u32, u32)>,
}

/// Combined collision & navigation world queried by `ark-movement` and `ark-ai`.
#[derive(Clone, Debug)]
pub struct PhysicsWorld {
    pub scene: StaticScene,
    pub(crate) water: water::WaterVolumes,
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
    /// Instance-index -> `StaticScene` `user_id` ranges for instanced foliage components.
    pub foliage_body_groups: Vec<FoliageBodyGroup>,
    /// Sorted non-overlapping `(first_uid, count, override_z, player_override_z)` runs for
    /// `UInstancedStaticMeshComponent::GetOverrideWalkableZ`.
    pub walkable_overrides: Vec<(u32, u32, f32, f32)>,
}

impl Default for PhysicsWorld {
    fn default() -> Self {
        Self::empty_with_fallback_floor(0.0)
    }
}

impl PhysicsWorld {
    /// Persistent gameplay volumes are mounted separately from map collision
    /// caches. Keep them when attaching a pinned scene to a restored world.
    pub fn attach_replay_physics(&mut self, path: &Path) -> Result<(), String> {
        let mut rebuilt = load_replay_physics(path)?;
        rebuilt.water = std::mem::take(&mut self.water);
        *self = rebuilt;
        Ok(())
    }

    pub fn empty_with_fallback_floor(floor_z: f32) -> Self {
        let scene = StaticSceneBuilder::new(GeometryStore::new()).build();
        let navmesh = NavMesh::new(7, DtNavMeshParams::default());
        Self {
            scene,
            water: Default::default(),
            navmesh,
            fallback_floor_z: Some(floor_z),
            submaps_scanned: 0,
            heightfields_loaded: 0,
            body_setups_loaded: 0,
            static_meshes_loaded: 0,
            instanced_meshes_loaded: 0,
            navmesh_tiles_loaded: 0,
            navmesh_tiles_indexed: 0,
            foliage_body_groups: Vec::new(),
            walkable_overrides: Vec::new(),
        }
    }

    /// Disables collision for harvested foliage instances whose `InstancesVisibility` bit is `0`.
    /// Returns the number of static scene bodies deactivated.
    pub fn apply_foliage_visibility(
        &mut self,
        resolved: &[crate::foliage_visibility::ResolvedFoliageVisibilityActor],
    ) -> usize {
        if self.foliage_body_groups.is_empty() || resolved.is_empty() {
            return 0;
        }
        let mut vis_by_comp: HashMap<(String, String), &[u32]> = HashMap::new();
        for actor in resolved {
            let sub = actor.sublevel_name.to_ascii_lowercase();
            for (comp, words) in &actor.components {
                if !words.is_empty() {
                    vis_by_comp.insert((sub.clone(), comp.to_ascii_lowercase()), words.as_slice());
                }
            }
        }
        if vis_by_comp.is_empty() {
            return 0;
        }
        let mut hidden_uids: std::collections::HashSet<u32> = std::collections::HashSet::new();
        for group in &self.foliage_body_groups {
            let Some(words) = vis_by_comp.get(&(group.sublevel_lower.clone(), group.component_lower.clone())) else {
                continue;
            };
            for &(first_inst, first_uid, count) in &group.ranges {
                for off in 0..count {
                    let inst = first_inst.wrapping_add(off) as usize;
                    let w = inst / 32;
                    if let Some(&word) = words.get(w)
                        && ((word >> (inst % 32)) & 1) == 0
                    {
                        hidden_uids.insert(first_uid.wrapping_add(off));
                    }
                }
            }
        }
        if hidden_uids.is_empty() {
            return 0;
        }
        let mut disabled = 0usize;
        for idx in 0..self.scene.bodies.len() {
            if hidden_uids.contains(&self.scene.bodies[idx].user_id) {
                self.scene.set_body_active(idx as u32, false);
                disabled += 1;
            }
        }
        disabled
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
            water: Default::default(),
            navmesh,
            fallback_floor_z,
            submaps_scanned,
            heightfields_loaded,
            body_setups_loaded,
            static_meshes_loaded,
            instanced_meshes_loaded,
            navmesh_tiles_loaded,
            navmesh_tiles_indexed: navmesh_tiles_loaded,
            foliage_body_groups: Vec::new(),
            walkable_overrides: Vec::new(),
        }
    }

    pub fn with_foliage_body_groups(mut self, groups: Vec<FoliageBodyGroup>) -> Self {
        self.foliage_body_groups = groups;
        self
    }

    pub fn with_walkable_overrides(mut self, overrides: Vec<(u32, u32, f32, f32)>) -> Self {
        self.walkable_overrides = overrides;
        self
    }

    #[inline]
    fn walkable_slope_for_user_id(&self, user_id: u32) -> WalkableSlopeBehavior {
        if self.walkable_overrides.is_empty() {
            return WalkableSlopeBehavior::Default;
        }
        let idx = self.walkable_overrides.partition_point(|&(first, _, _, _)| first <= user_id);
        if idx == 0 {
            return WalkableSlopeBehavior::Default;
        }
        let (first, count, _ov, pov) = self.walkable_overrides[idx - 1];
        if user_id.wrapping_sub(first) < count && pov != 0.0 {
            WalkableSlopeBehavior::Override(pov)
        } else {
            WalkableSlopeBehavior::Default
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
                || crate::cdo_compiler::name_has_any_token(file_name, &["navigation", "navmesh"])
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
fn convert_hit(
    h: PhysHitResult,
    walkable_slope: WalkableSlopeBehavior,
    start: MoveVec3,
    end: MoveVec3,
) -> MoveHitResult {
    MoveHitResult {
        blocking_hit: h.blocking_hit,
        start_penetrating: h.start_penetrating,
        time: h.time,
        distance: h.distance,
        location: from_phys(h.location),
        impact_point: from_phys(h.impact_point),
        normal: from_phys(h.normal),
        trace_start: start,
        trace_end: end,
        impact_normal: from_phys(h.impact_normal),
        penetration_depth: h.penetration_depth,
        actor_kind: HitActorKind::WorldStatic,
        base_id: None,
        component_id: Some(HitComponentId::MapBody(h.body_index)),
        walkable_slope,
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
            trace_start: start,
            trace_end: end,
            impact_normal: MoveVec3::UP,
            penetration_depth: floor_z - bottom0,
            actor_kind: HitActorKind::WorldStatic,
            base_id: None,
            component_id: None,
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
        trace_start: start,
        trace_end: end,
        impact_normal: MoveVec3::UP,
        penetration_depth: 0.0,
        actor_kind: HitActorKind::WorldStatic,
        base_id: None,
        component_id: None,
        walkable_slope: WalkableSlopeBehavior::Default,
        can_character_step_up: true,
    })
}

impl PhysicsWorld {
    /// Capsule sweep against the map scene. The second value is the hit map body's
    /// `user_id` (one per cooked component or instance), `None` when no map body was hit.
    pub(crate) fn sweep_capsule_body(
        &self,
        start: MoveVec3,
        end: MoveVec3,
        capsule: CapsuleShape,
    ) -> Option<(MoveHitResult, Option<u32>)> {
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
                return Some((convert_hit(hit, self.walkable_slope_for_user_id(hit.user_id), start, end), Some(hit.user_id)));
            }
        }
        self.fallback_floor_z
            .and_then(|z| fallback_sweep_plane(start, end, capsule, z))
            .map(|hit| (hit, None))
    }

    /// Line trace against the map scene; see [`Self::sweep_capsule_body`].
    pub(crate) fn line_trace_body(&self, start: MoveVec3, end: MoveVec3) -> Option<(MoveHitResult, Option<u32>)> {
        if self.scene.body_count() > 0 {
            // ComputeFloorDist passes the updated component's collision channel.
            let filter = PhysQueryFilter::by_channel(CollisionChannel::PlayerPawn);
            if let Some(hit) = self
                .scene
                .line_trace_single(to_phys(start), to_phys(end), &filter)
            {
                return Some((convert_hit(hit, self.walkable_slope_for_user_id(hit.user_id), start, end), Some(hit.user_id)));
            }
        }
        self.floor_plane_line_trace(start, end).map(|hit| (hit, None))
    }

    fn floor_plane_line_trace(&self, start: MoveVec3, end: MoveVec3) -> Option<MoveHitResult> {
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
                    trace_start: start,
                    trace_end: end,
                    impact_normal: MoveVec3::UP,
                    penetration_depth: 0.0,
                    actor_kind: HitActorKind::WorldStatic,
                    base_id: None,
                    component_id: None,
                    walkable_slope: WalkableSlopeBehavior::Default,
                    can_character_step_up: true,
                });
            }
        }
        None
    }
}

impl CollisionQuery for PhysicsWorld {
    fn sweep_capsule(
        &self,
        start: MoveVec3,
        end: MoveVec3,
        capsule: CapsuleShape,
    ) -> Option<MoveHitResult> {
        self.sweep_capsule_body(start, end, capsule).map(|(hit, _)| hit)
    }

    fn sweep_floor_box(
        &self,
        start: MoveVec3,
        end: MoveVec3,
        half_extents: MoveVec3,
        yaw: f32,
    ) -> Option<MoveHitResult> {
        let filter = PhysQueryFilter::by_channel(CollisionChannel::PlayerPawn);
        self.scene
            .sweep_box(
                to_phys(start), to_phys(end), to_phys(half_extents),
                PhysQuat::from_axis_angle(PhysVec3::Z, yaw), &filter,
            )
            .map(|hit| convert_hit(hit, self.walkable_slope_for_user_id(hit.user_id), start, end))
    }

    fn line_trace(&self, start: MoveVec3, end: MoveVec3) -> Option<MoveHitResult> {
        self.line_trace_body(start, end).map(|(hit, _)| hit)
    }

    /// Capsule-channel trace for UShooterCharacterMovement::ResolvePenetrationImpl (0x140bbc2b0).
    fn penetration_line_trace(&self, start: MoveVec3, end: MoveVec3) -> Option<MoveHitResult> {
        let filter = PhysQueryFilter::by_channel(CollisionChannel::PlayerPawn);
        self.scene.line_trace_single(to_phys(start), to_phys(end), &filter)
            .map(|hit| convert_hit(hit, self.walkable_slope_for_user_id(hit.user_id), start, end))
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

    fn water_volume_at(&self, location: MoveVec3, capsule: CapsuleShape) -> Option<WaterVolumeInfo> {
        self.water.at_capsule(to_phys(location), capsule)
    }

    fn water_volume_contains(&self, volume_id: usize, point: MoveVec3) -> bool {
        self.water.contains(volume_id, to_phys(point))
    }

    fn first_water_volume_hit(&self, start: MoveVec3, end: MoveVec3) -> Option<(MoveVec3, usize)> {
        let blocking_time = self.water_jump_line_trace(start, end).map_or(1.0, |hit| hit.time);
        self.water.first_ray_hit(to_phys(start), to_phys(end), blocking_time)
            .map(|(hit, id)| (from_phys(hit), id))
    }

    /// Movement-channel trace for UCharacterMovementComponent::FindWaterLine (0x1424c4e30)
    /// and UCharacterMovementComponent::CheckWaterJump (0x1424ceda0).
    fn water_jump_line_trace(&self, start: MoveVec3, end: MoveVec3) -> Option<MoveHitResult> {
        let filter = PhysQueryFilter::by_channel(CollisionChannel::PlayerPawn);
        let hit = self.scene.line_trace_single(to_phys(start), to_phys(end), &filter)?;
        Some(convert_hit(hit, self.walkable_slope_for_user_id(hit.user_id), start, end))
    }

    fn trace_water_brush(&self, volume_id: usize, start: MoveVec3, end: MoveVec3) -> Option<f32> {
        self.water.trace_brush(volume_id, to_phys(start), to_phys(end))
    }

    fn sweep_water_brush(&self, volume_id: usize, start: MoveVec3, end: MoveVec3, capsule: CapsuleShape) -> Option<MoveVec3> {
        self.water.sweep_brush(volume_id, to_phys(start), to_phys(end), capsule).map(from_phys)
    }

    fn underlying_water_volume(&self, volume_id: usize, location: MoveVec3) -> Option<WaterVolumeInfo> {
        self.water.underlying(volume_id, to_phys(location))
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

// -----------------------------------------------------------------------------
// Lossless versioned binary disk cache for `load_physics_nav`
// -----------------------------------------------------------------------------

/// Cache format magic / version fed into the fingerprint (`OPENARK_PHYSNAV_CACHE_V1`).
pub const PHYSNAV_CACHE_MAGIC: &[u8] = b"OPENARK_PHYSNAV_CACHE_V1";
/// On-disk physnav cache format version.
// Version 1 discarded all but one component per foliage type.
// Version 2 lacked per-instance foliage body mappings for harvested collision toggling.
// Version 3 lacked per-component OverrideWalkableFloorZ / PlayerOverrideWalkableFloorZ runs.
pub const PHYSNAV_CACHE_VERSION: u32 = 4;
/// Environment variable disabling the physnav disk cache when set to `1`.
pub const NO_PHYSICS_CACHE_ENV: &str = "OPENARK_NO_PHYSICS_CACHE";
/// Environment variable overriding the physnav cache directory.
pub const PHYSICS_CACHE_DIR_ENV: &str = "OPENARK_PHYSICS_CACHE_DIR";

/// Everything restored from a physnav cache hit (byte-identical to a fresh extraction).
pub struct CachedPhysNav {
    pub world: PhysicsWorld,
    pub foliage_instances: Vec<(String, [f32; 3])>,
    pub umap_foliage_bindings: Vec<crate::foliage_visibility::UmapFoliageActorBinding>,
    pub level_struct_counts: HashMap<String, usize>,
    pub player_starts: Vec<[f32; 3]>,
}

struct Fnv1a(u64);
impl Fnv1a {
    fn new() -> Self {
        Self(0xcbf2_9ce4_8422_2325)
    }
    fn feed(&mut self, bytes: &[u8]) {
        let mut h = self.0;
        for &b in bytes {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
        self.0 = h;
    }
    fn feed_u64(&mut self, v: u64) {
        self.feed(&v.to_le_bytes());
    }
    fn get(&self) -> u64 {
        self.0
    }
}

fn physnav_cache_disabled_by_env() -> bool {
    std::env::var_os(NO_PHYSICS_CACHE_ENV).is_some_and(|v| v == "1")
}

fn explicit_physnav_cache_dir() -> Option<PathBuf> {
    let v = std::env::var_os(PHYSICS_CACHE_DIR_ENV)?;
    if v.is_empty() {
        None
    } else {
        Some(PathBuf::from(v))
    }
}

/// Cache directory for `save_dir`: explicit override wins, else `<save_dir>/../.openark-physics-cache`,
/// else the system temp dir. Pure (no env reads) so tests can pass an explicit dir directly.
pub fn physnav_cache_dir_for(save_dir: Option<&Path>, explicit: Option<&Path>) -> PathBuf {
    if let Some(d) = explicit {
        return d.to_path_buf();
    }
    match save_dir {
        Some(d) => d.join("../.openark-physics-cache"),
        None => std::env::temp_dir().join("openark-physics-cache"),
    }
}

/// Resolves the physnav cache directory honoring env vars; `None` when `OPENARK_NO_PHYSICS_CACHE=1`.
pub fn physnav_cache_dir(save_dir: Option<&Path>) -> Option<PathBuf> {
    if physnav_cache_disabled_by_env() {
        return None;
    }
    Some(physnav_cache_dir_for(save_dir, explicit_physnav_cache_dir().as_deref()))
}

fn umap_entries_all_memory_backed(vfs: &VirtualFs, umap_paths: &[String]) -> bool {
    !umap_paths.is_empty()
        && umap_paths.iter().all(|p| match vfs.resolve(p) {
            Some(e) => matches!(e.source, VfsSource::Memory(_)),
            None => true,
        })
}

/// Deterministic 64-bit FNV-1a fingerprint over the cache magic+version, lowercased map name,
/// `max_submaps`, `max_nav_tiles`, and the sorted discovered `.umap` entries
/// (disk-backed: virtual path + byte length + mtime secs; memory-backed: path + length + content hash).
pub fn physnav_cache_fingerprint(
    vfs: &VirtualFs,
    map_name: &str,
    max_submaps: Option<usize>,
    max_nav_tiles: usize,
    umap_paths: &[String],
) -> u64 {
    let mut h = Fnv1a::new();
    h.feed(PHYSNAV_CACHE_MAGIC);
    h.feed_u64(u64::from(PHYSNAV_CACHE_VERSION));
    // New builds must re-extract SeekFree inlined static-mesh BodySetups and
    // owning-component collision profiles. Version 3 adds foliage body groups
    // while `decode_physnav` stays backward-compatible with pinned v2 caches.
    h.feed(b"seekfree-inline-static-mesh-v3");
    h.feed(map_name.to_ascii_lowercase().as_bytes());
    h.feed(&[0]);
    match max_submaps {
        None => h.feed(&[0]),
        Some(n) => {
            h.feed(&[1]);
            h.feed_u64(n as u64);
        }
    }
    h.feed_u64(max_nav_tiles as u64);
    let mut sorted: Vec<&String> = umap_paths.iter().collect();
    sorted.sort();
    sorted.dedup();
    h.feed_u64(sorted.len() as u64);
    for p in sorted {
        h.feed(p.as_bytes());
        h.feed(&[0]);
        match vfs.resolve(p) {
            Some(entry) => match &entry.source {
                VfsSource::Disk(disk_path) => {
                    h.feed(&[1]);
                    let (len, mtime_secs) = match std::fs::metadata(disk_path) {
                        Ok(m) => (
                            m.len(),
                            m.modified()
                                .ok()
                                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                                .map_or(0, |d| d.as_secs()),
                        ),
                        Err(_) => (entry.size_bytes, 0),
                    };
                    h.feed_u64(len);
                    h.feed_u64(mtime_secs);
                }
                VfsSource::Memory(bytes) => {
                    h.feed(&[2]);
                    h.feed_u64(bytes.len() as u64);
                    let mut inner = Fnv1a::new();
                    inner.feed(bytes);
                    h.feed_u64(inner.get());
                }
            },
            None => {
                h.feed(&[0]);
            }
        };
    }
    h.get()
}

/// Cache file name for a map + fingerprint: `physnav-v1-<map_lower>-<hash16>.bin`.
pub fn physnav_cache_filename(map_name: &str, hash: u64) -> String {
    let mut san = String::with_capacity(map_name.len());
    for c in map_name.chars() {
        if c.is_ascii_alphanumeric() {
            san.push(c.to_ascii_lowercase());
        } else {
            san.push('-');
        }
    }
    let san = san.trim_matches('-');
    let san = if san.is_empty() { "map" } else { san };
    format!("physnav-v1-{san}-{hash:016x}.bin")
}

/// Full cache file path when the cache is enabled for these umaps, else `None`
/// (disabled by env, or every discovered umap is memory-backed with no explicit dir override).
pub fn physnav_cache_path_for(
    vfs: &VirtualFs,
    map_name: &str,
    max_submaps: Option<usize>,
    max_nav_tiles: usize,
    umap_paths: &[String],
    save_dir: Option<&Path>,
) -> Option<PathBuf> {
    if physnav_cache_disabled_by_env() {
        return None;
    }
    let explicit = explicit_physnav_cache_dir();
    if explicit.is_none() && umap_entries_all_memory_backed(vfs, umap_paths) {
        return None;
    }
    let dir = physnav_cache_dir_for(save_dir, explicit.as_deref());
    let hash = physnav_cache_fingerprint(vfs, map_name, max_submaps, max_nav_tiles, umap_paths);
    Some(dir.join(physnav_cache_filename(map_name, hash)))
}

/// Writes `bytes` to `path` atomically: `<path>.tmp.<pid>` in the same directory, flush+sync,
/// then rename — replacing an existing target cleanly even on Windows (where `rename` refuses
/// to overwrite): on rename failure the old target is removed and the rename retried once.
pub fn write_file_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = PathBuf::from(format!("{}.tmp.{}", path.display(), std::process::id()));
    {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
    }
    match std::fs::rename(&tmp, path) {
        Ok(()) => Ok(()),
        Err(first_err) => {
            let _ = std::fs::remove_file(path);
            match std::fs::rename(&tmp, path) {
                Ok(()) => Ok(()),
                Err(_) => {
                    let _ = std::fs::remove_file(&tmp);
                    Err(first_err)
                }
            }
        }
    }
}

struct BlobWriter {
    buf: Vec<u8>,
}
impl BlobWriter {
    fn bytes(&mut self, b: &[u8]) {
        self.buf.extend_from_slice(b);
    }
    fn u8(&mut self, v: u8) {
        self.buf.push(v);
    }
    fn u32(&mut self, v: u32) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }
    fn u64(&mut self, v: u64) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }
    fn f32(&mut self, v: f32) {
        self.buf.extend_from_slice(&v.to_bits().to_le_bytes());
    }
    fn opt_f32(&mut self, v: Option<f32>) {
        match v {
            None => self.u8(0),
            Some(x) => {
                self.u8(1);
                self.f32(x);
            }
        }
    }
    fn opt_pos(&mut self, v: Option<[f32; 3]>) {
        match v {
            None => self.u8(0),
            Some(p) => {
                self.u8(1);
                for x in p {
                    self.f32(x);
                }
            }
        }
    }
    fn str(&mut self, s: &str) {
        self.u64(s.len() as u64);
        self.bytes(s.as_bytes());
    }
    fn blob(&mut self, b: &[u8]) {
        self.u64(b.len() as u64);
        self.bytes(b);
    }
}

struct BlobReader<'a> {
    b: &'a [u8],
    pos: usize,
}
impl<'a> BlobReader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], String> {
        let end = self
            .pos
            .checked_add(n)
            .filter(|&e| e <= self.b.len())
            .ok_or_else(|| "physnav cache truncated".to_string())?;
        let s = &self.b[self.pos..end];
        self.pos = end;
        Ok(s)
    }
    fn u8(&mut self) -> Result<u8, String> {
        Ok(self.take(1)?[0])
    }
    fn u32(&mut self) -> Result<u32, String> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().expect("4B")))
    }
    fn u64(&mut self) -> Result<u64, String> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into().expect("8B")))
    }
    fn count(&mut self) -> Result<usize, String> {
        let n = self.u64()?;
        usize::try_from(n).map_err(|_| "physnav cache count overflow".to_string())
    }
    fn f32(&mut self) -> Result<f32, String> {
        Ok(f32::from_bits(self.u32()?))
    }
    fn opt_f32(&mut self) -> Result<Option<f32>, String> {
        match self.u8()? {
            0 => Ok(None),
            1 => Ok(Some(self.f32()?)),
            _ => Err("physnav cache: invalid option tag".into()),
        }
    }
    fn opt_pos(&mut self) -> Result<Option<[f32; 3]>, String> {
        match self.u8()? {
            0 => Ok(None),
            1 => Ok(Some([self.f32()?, self.f32()?, self.f32()?])),
            _ => Err("physnav cache: invalid option tag".into()),
        }
    }
    fn str(&mut self) -> Result<String, String> {
        self.text().map(str::to_owned)
    }
    fn text(&mut self) -> Result<&'a str, String> {
        std::str::from_utf8(self.blob()?).map_err(|_| "physnav cache: invalid utf-8".to_string())
    }
    fn blob(&mut self) -> Result<&'a [u8], String> {
        let n = self.count()?;
        self.take(n)
    }
    fn finish(&self) -> Result<(), String> {
        if self.pos == self.b.len() {
            Ok(())
        } else {
            Err("physnav cache: trailing bytes".into())
        }
    }
}

/// Encodes a full physnav cache blob (magic+version, world stats, scene, navmesh,
/// foliage, bindings, level counts, player starts, trailing FNV-1a checksum).
pub fn encode_physnav_cache(
    world: &PhysicsWorld,
    foliage_instances: &[(String, [f32; 3])],
    umap_foliage_bindings: &[crate::foliage_visibility::UmapFoliageActorBinding],
    level_struct_counts: &HashMap<String, usize>,
    player_starts: &[[f32; 3]],
) -> Result<Vec<u8>, String> {
    let scene_bytes = world
        .scene
        .to_bytes()
        .map_err(|e| format!("physnav cache: scene encode failed: {e}"))?;
    let nav_bytes = world
        .navmesh
        .to_bytes()
        .map_err(|e| format!("physnav cache: navmesh encode failed: {e}"))?;
    let mut w = BlobWriter { buf: Vec::new() };
    w.bytes(PHYSNAV_CACHE_MAGIC);
    w.u32(PHYSNAV_CACHE_VERSION);
    w.opt_f32(world.fallback_floor_z);
    w.u64(world.submaps_scanned as u64);
    w.u64(world.heightfields_loaded as u64);
    w.u64(world.body_setups_loaded as u64);
    w.u64(world.static_meshes_loaded as u64);
    w.u64(world.instanced_meshes_loaded as u64);
    w.u64(world.navmesh_tiles_loaded as u64);
    w.u64(world.navmesh_tiles_indexed as u64);
    w.blob(&scene_bytes);
    w.blob(&nav_bytes);
    w.u64(foliage_instances.len() as u64);
    for (path, pos) in foliage_instances {
        w.str(path);
        for x in pos {
            w.f32(*x);
        }
    }
    w.u64(umap_foliage_bindings.len() as u64);
    for b in umap_foliage_bindings {
        w.str(&b.package_vpath);
        w.str(&b.sublevel_name);
        w.bytes(&b.package_guid);
        w.str(&b.actor_name);
        let mut pairs: Vec<(&String, &String)> = b.type_to_component.iter()
            .flat_map(|(k, names)| names.iter().map(move |name| (k, name))).collect();
        pairs.sort();
        w.u64(pairs.len() as u64);
        for (k, v) in pairs {
            w.str(k);
            w.str(v);
        }
        w.opt_pos(b.centroid);
    }
    let mut levels: Vec<(&String, &usize)> = level_struct_counts.iter().collect();
    levels.sort();
    w.u64(levels.len() as u64);
    for (k, v) in levels {
        w.str(k);
        w.u64(*v as u64);
    }
    w.u64(player_starts.len() as u64);
    for p in player_starts {
        for x in p {
            w.f32(*x);
        }
    }
    w.u64(world.foliage_body_groups.len() as u64);
    for g in &world.foliage_body_groups {
        w.str(&g.sublevel_lower);
        w.str(&g.component_lower);
        w.u64(g.ranges.len() as u64);
        for &(first_inst, first_uid, count) in &g.ranges {
            w.u32(first_inst);
            w.u32(first_uid);
            w.u32(count);
        }
    }
    w.u64(world.walkable_overrides.len() as u64);
    for &(first_uid, count, ov, pov) in &world.walkable_overrides {
        w.u32(first_uid);
        w.u32(count);
        w.f32(ov);
        w.f32(pov);
    }
    let mut hasher = Fnv1a::new();
    hasher.feed(&w.buf);
    w.u64(hasher.get());
    Ok(w.buf)
}

/// Decodes a physnav cache blob written by [`encode_physnav_cache`]; any mismatch in
/// magic, version, checksum, or truncation is an `Err` (never a panic).
pub fn decode_physnav_cache(bytes: &[u8]) -> Result<CachedPhysNav, String> {
    decode_physnav(bytes, true)
}

fn decode_physnav(bytes: &[u8], retain_foliage: bool) -> Result<CachedPhysNav, String> {
    if bytes.len() < 8 {
        return Err("physnav cache: truncated (no checksum)".into());
    }
    let (payload, tail) = bytes.split_at(bytes.len() - 8);
    let stored = u64::from_le_bytes(tail.try_into().expect("8B"));
    let mut hasher = Fnv1a::new();
    hasher.feed(payload);
    if hasher.get() != stored {
        return Err("physnav cache: checksum mismatch".into());
    }
    let mut r = BlobReader { b: payload, pos: 0 };
    if r.take(PHYSNAV_CACHE_MAGIC.len())? != PHYSNAV_CACHE_MAGIC {
        return Err("physnav cache: bad magic".into());
    }
    let version = r.u32()?;
    if version != 2 && version != 3 && version != PHYSNAV_CACHE_VERSION {
        return Err("physnav cache: version mismatch".into());
    }
    let fallback_floor_z = r.opt_f32()?;
    let submaps_scanned = r.count()?;
    let heightfields_loaded = r.count()?;
    let body_setups_loaded = r.count()?;
    let static_meshes_loaded = r.count()?;
    let instanced_meshes_loaded = r.count()?;
    let navmesh_tiles_loaded = r.count()?;
    let navmesh_tiles_indexed = r.count()?;
    let scene = ark_physics::StaticScene::from_bytes(r.blob()?)
        .map_err(|e| format!("physnav cache: scene decode failed: {e}"))?;
    let navmesh = NavMesh::from_bytes(r.blob()?)
        .map_err(|e| format!("physnav cache: navmesh decode failed: {e}"))?;
    let nf = r.count()?;
    let mut foliage_instances = Vec::with_capacity(if retain_foliage { nf } else { 0 });
    for _ in 0..nf {
        let path = r.text()?;
        let pos = [r.f32()?, r.f32()?, r.f32()?];
        if retain_foliage {
            foliage_instances.push((path.to_owned(), pos));
        }
    }
    let nb = r.count()?;
    let mut umap_foliage_bindings = Vec::with_capacity(nb);
    for _ in 0..nb {
        let package_vpath = r.str()?;
        let sublevel_name = r.str()?;
        let guid_bytes = r.take(16)?;
        let mut package_guid = [0u8; 16];
        package_guid.copy_from_slice(guid_bytes);
        let actor_name = r.str()?;
        let nm = r.count()?;
        let mut type_to_component = HashMap::with_capacity(nm);
        for _ in 0..nm {
            let k = r.str()?;
            let v = r.str()?;
            type_to_component.entry(k).or_insert_with(std::collections::BTreeSet::new).insert(v);
        }
        let centroid = r.opt_pos()?;
        umap_foliage_bindings.push(crate::foliage_visibility::UmapFoliageActorBinding {
            package_vpath,
            sublevel_name,
            package_guid,
            actor_name,
            type_to_component,
            centroid,
        });
    }
    let nl = r.count()?;
    let mut level_struct_counts = HashMap::with_capacity(nl);
    for _ in 0..nl {
        let k = r.str()?;
        let v = r.count()?;
        level_struct_counts.insert(k, v);
    }
    let nps = r.count()?;
    let mut player_starts = Vec::with_capacity(nps);
    for _ in 0..nps {
        player_starts.push([r.f32()?, r.f32()?, r.f32()?]);
    }
    let foliage_body_groups = if version >= 3 {
        let ng = r.count()?;
        let mut groups = Vec::with_capacity(ng);
        for _ in 0..ng {
            let sublevel_lower = r.str()?;
            let component_lower = r.str()?;
            let nr = r.count()?;
            let mut ranges = Vec::with_capacity(nr);
            for _ in 0..nr {
                ranges.push((r.u32()?, r.u32()?, r.u32()?));
            }
            groups.push(FoliageBodyGroup { sublevel_lower, component_lower, ranges });
        }
        groups
    } else {
        Vec::new()
    };
    let walkable_overrides = if version >= 4 {
        let nw = r.count()?;
        let mut ovs = Vec::with_capacity(nw);
        for _ in 0..nw {
            ovs.push((r.u32()?, r.u32()?, r.f32()?, r.f32()?));
        }
        ovs
    } else {
        Vec::new()
    };
    r.finish()?;
    let world = PhysicsWorld {
        scene,
        water: Default::default(),
        navmesh,
        fallback_floor_z,
        submaps_scanned,
        heightfields_loaded,
        body_setups_loaded,
        static_meshes_loaded,
        instanced_meshes_loaded,
        navmesh_tiles_loaded,
        navmesh_tiles_indexed,
        foliage_body_groups,
        walkable_overrides,
    };
    Ok(CachedPhysNav { world, foliage_instances, umap_foliage_bindings, level_struct_counts, player_starts })
}

/// Atomically saves a physnav cache file (see [`write_file_atomic`]).
pub fn save_physnav_cache(
    path: &Path,
    world: &PhysicsWorld,
    foliage_instances: &[(String, [f32; 3])],
    umap_foliage_bindings: &[crate::foliage_visibility::UmapFoliageActorBinding],
    level_struct_counts: &HashMap<String, usize>,
    player_starts: &[[f32; 3]],
) -> io::Result<()> {
    let bytes = encode_physnav_cache(world, foliage_instances, umap_foliage_bindings, level_struct_counts, player_starts)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    write_file_atomic(path, &bytes)
}

/// Loads a physnav cache file; corrupt/version-mismatched/truncated files are `Err`, never a panic.
pub fn load_physnav_cache(path: &Path) -> Result<CachedPhysNav, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("physnav cache: read {}: {e}", path.display()))?;
    decode_physnav_cache(&bytes)
}

/// Movement replays use only the world. Validate the entire file, including
/// foliage UTF-8 and positions, without owning millions of discarded names.
pub fn load_replay_physics(path: &Path) -> Result<PhysicsWorld, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("physnav cache: read {}: {e}", path.display()))?;
    Ok(decode_physnav(&bytes, false)?.world)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ark_mods_runtime::vfs::{VfsLayer, VfsSource};

    #[test]
    fn replay_validates_foliage_even_when_it_does_not_retain_it() {
        let marker = "test-foliage-name";
        let mut bytes = encode_physnav_cache(
            &PhysicsWorld::empty_with_fallback_floor(0.0),
            &[(marker.into(), [0.0; 3])], &[], &HashMap::new(), &[],
        ).unwrap();
        assert!(decode_physnav(&bytes, false).unwrap().foliage_instances.is_empty());
        let payload_len = bytes.len() - 8;
        let (data, checksum) = bytes.split_at_mut(payload_len);
        let start = data.windows(marker.len()).position(|s| s == marker.as_bytes()).unwrap();
        data[start] = 0xff;
        let mut hash = Fnv1a::new();
        hash.feed(data);
        checksum.copy_from_slice(&hash.get().to_le_bytes());
        for retain in [false, true] {
            assert_eq!(decode_physnav(&bytes, retain).err().as_deref(), Some("physnav cache: invalid utf-8"));
        }
    }

    #[test]
    fn walkable_overrides_roundtrip_and_lookup_by_user_id() {
        let world = PhysicsWorld::empty_with_fallback_floor(0.0).with_walkable_overrides(vec![
            (10, 5, 0.4, 0.4),
            (20, 2, 0.8, 0.0),
            (30, 1, 2.0, 2.0),
        ]);
        assert_eq!(world.walkable_slope_for_user_id(9), WalkableSlopeBehavior::Default);
        assert_eq!(world.walkable_slope_for_user_id(10), WalkableSlopeBehavior::Override(0.4));
        assert_eq!(world.walkable_slope_for_user_id(14), WalkableSlopeBehavior::Override(0.4));
        assert_eq!(world.walkable_slope_for_user_id(15), WalkableSlopeBehavior::Default);
        assert_eq!(world.walkable_slope_for_user_id(20), WalkableSlopeBehavior::Default);
        assert_eq!(world.walkable_slope_for_user_id(30), WalkableSlopeBehavior::Override(2.0));

        let bytes = encode_physnav_cache(&world, &[], &[], &HashMap::new(), &[]).unwrap();
        let decoded = decode_physnav_cache(&bytes).unwrap();
        assert_eq!(decoded.world.walkable_overrides, world.walkable_overrides);
    }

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

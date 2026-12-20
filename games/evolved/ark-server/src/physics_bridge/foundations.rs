//! A save can change independently of a map's physnav cache. Keep the
//! static placed structures in a separate scene, sharing one shape per component.
use super::*;
use crate::cdo_compiler::{CompiledStructureCdo, DEFAULT_STRUCTURE_SCALE_FACTOR};
use ark_gameplay::structures::Structure;
use ark_physics::{StructureResolver, geometry::ShapeGeometry, math::Transform};
use ark_world::{World, store::ObjectId};
use std::cell::RefCell;

/// The component a movement base names (`ACharacter::BasedMovement.MovementBase`).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum BaseKey {
    /// A map collision body (`user_id` of the map scene; one per cooked component or instance).
    MapBody(u32),
    /// A cooked component of a placed structure actor.
    Placed { owner: ObjectId, component: String },
}

/// Stable `BaseId`s for the components characters stand on, so the pending adjustment can
/// carry `NewBase` across scene rebuilds.
#[derive(Default)]
pub(crate) struct BaseRegistry {
    keys: Vec<BaseKey>,
    ids: HashMap<BaseKey, ark_movement::BaseId>,
}

impl BaseRegistry {
    fn intern(&mut self, key: BaseKey) -> ark_movement::BaseId {
        if let Some(&id) = self.ids.get(&key) {
            return id;
        }
        self.keys.push(key.clone());
        let id = self.keys.len() as ark_movement::BaseId;
        self.ids.insert(key, id);
        id
    }

    pub fn key(&self, id: ark_movement::BaseId) -> Option<&BaseKey> {
        usize::try_from(id).ok().and_then(|i| i.checked_sub(1)).and_then(|i| self.keys.get(i))
    }
}

#[derive(Default)]
pub(crate) struct Foundations {
    content: Option<PathBuf>,
    meshes: HashMap<String, Option<ark_physics::structure::ResolvedStructure>>,
    scene: Option<StaticScene>,
    owners: Vec<ObjectId>,
    /// Cooked component name of each placed shape (`ResolvedStructureComponent::component_name`).
    shape_components: HashMap<u32, String>,
    bases: RefCell<BaseRegistry>,
    excluded: std::collections::HashSet<ObjectId>,
    /// Structures whose class CDO sets `bNoCollision`; a saved value replaces it.
    class_no_collision: std::collections::HashSet<ObjectId>,
    scales: HashMap<ObjectId, f32>,
    foundation_count: usize,
    contacts: Option<RefCell<Vec<ObjectId>>>,
}

/// `APrimalStructure::ApplyScale` (0x1408ee580), first statement:
/// `bActorEnableCollision = !bNoCollision`. `APrimalStructure::APrimalStructure`
/// clears `bNoCollision`; the Blueprint CDO may set it and a saved value is
/// loaded over the CDO before `BeginPlay` calls `ApplyScale(false)`.
fn actor_enable_collision(saved_no_collision: Option<bool>, class_no_collision: bool) -> bool {
    !saved_no_collision.unwrap_or(class_no_collision)
}

impl Foundations {
    pub fn reset(&mut self) {
        self.excluded.clear();
        self.class_no_collision.clear();
        self.scales.clear();
        self.invalidate();
    }

    pub fn register(&mut self, id: ObjectId, facts: &CompiledStructureCdo) {
        // APrimalStructureDoor::GotoDoorState drives Blueprint animation, so
        // the static mesh pose is insufficient.
        if facts.kind == crate::cdo_compiler::StructureClassKind::Door {
            self.excluded.insert(id);
        }
        if facts.no_collision {
            self.class_no_collision.insert(id);
        }
        if facts.scale_factor != DEFAULT_STRUCTURE_SCALE_FACTOR {
            self.scales.insert(id, facts.scale_factor);
        }
        self.invalidate();
    }

    pub fn remove(&mut self, id: ObjectId) {
        self.excluded.remove(&id);
        self.class_no_collision.remove(&id);
        self.scales.remove(&id);
        self.invalidate();
    }

    pub fn configure(&mut self, content: &Path) {
        self.meshes.clear();
        self.content = Some(content.into());
        self.invalidate();
    }

    pub fn invalidate(&mut self) {
        self.scene = None;
        self.owners.clear();
        self.shape_components.clear();
        self.foundation_count = 0;
    }

    pub fn prepare(
        &mut self,
        world: &World,
        structures: &HashMap<ObjectId, Structure>,
        platforms: &crate::mount_rules::PlatformBasing,
    ) {
        let Some(root) = &self.content else { return };
        if self.scene.is_some() {
            return;
        }
        // Drop package headers after initial extraction. A subsequent build
        // or decay only needs to reindex instances of already known meshes.
        let mut resolver = None;
        let mut builder = StaticSceneBuilder::new(GeometryStore::new());
        let mut classes = HashMap::new();
        let mut ids: Vec<_> = structures
            .iter()
            .filter_map(|(&id, s)| {
                (!self.excluded.contains(&id)
                    && s.health > 0.0
                    && world.objects().is_active(id)
                    && !platforms.is_based(id))
                .then_some(id)
            })
            .collect();
        ids.sort_unstable();
        for id in ids {
            let objects = world.objects();
            let Some(loc) = objects.location_of(id) else { continue };
            let saved_no_collision = objects.get_bool(id, world.names(), "bNoCollision");
            if !actor_enable_collision(saved_no_collision, self.class_no_collision.contains(&id)) {
                continue;
            }
            // The class mesh is not evidence for a different saved variant.
            if ["CurrentVariantIndex", "StructureMesh", "RelativeScale3D"]
                .iter()
                .any(|name| objects.find_property(id, world.names(), name, 0).is_some())
            {
                continue;
            }
            let class = structures[&id].class_name.as_str();
            let components = classes.entry(class).or_insert_with(|| {
                let Some(resolved) = self.meshes.entry(class.to_owned()).or_insert_with(|| {
                    match resolver
                        .get_or_insert_with(|| StructureResolver::new(root))
                        .resolve(class)
                    {
                        Ok(value) => value.cloned(),
                        Err(e) => {
                            eprintln!("placed structure collision unavailable for {class}: {e}");
                            None
                        }
                    }
                }) else {
                    return Vec::new();
                };
                resolved
                    .components
                    .iter()
                    .filter(|c| c.filter.enabled.query_enabled())
                    .map(|c| {
                        let shape = builder.geometry_mut().add(ShapeGeometry::Body(c.geometry.clone()));
                        self.shape_components.insert(shape.0, c.component_name.clone());
                        (shape, c.local_transform, c.filter)
                    })
                    .collect()
            });
            // ApplyScale multiplies the root component's relative scale on
            // BeginPlay for an unmounted structure. The saved position and
            // rotation are independent of the ScaleFactor field.
            let scale = objects.get_f32(id, world.names(), "ScaleFactor")
                .or_else(|| self.scales.get(&id).copied())
                .unwrap_or(DEFAULT_STRUCTURE_SCALE_FACTOR);
            let actor = Transform::new(
                PhysVec3::new(loc[0], loc[1], loc[2]),
                PhysQuat::from_ue_rotator_deg(loc[3], loc[4], loc[5]),
                PhysVec3::ONE * scale,
            );
            let owner = self.owners.len() as u32;
            let mut placed = false;
            for &(shape, local, filter) in components.iter() {
                placed |= builder.add_body(shape, local.compose(actor), filter, owner);
            }
            if placed {
                self.owners.push(id);
                self.foundation_count += usize::from(structures[&id].is_foundation);
            }
        }
        self.scene = Some(builder.build());
    }

    pub fn count(&self) -> usize {
        self.foundation_count
    }

    pub fn record_contacts(&mut self) {
        self.contacts = Some(RefCell::new(Vec::new()));
    }

    pub fn take_contacts(&mut self) -> Vec<ObjectId> {
        self.contacts.as_mut().map_or_else(Vec::new, |contacts| std::mem::take(contacts.get_mut()))
    }

    /// The movement `BaseId` of a component.
    pub fn base_id(&self, key: BaseKey) -> ark_movement::BaseId {
        self.bases.borrow_mut().intern(key)
    }

    /// The component behind a movement `BaseId` handed out by [`MovementScene`].
    pub fn base_key(&self, id: ark_movement::BaseId) -> Option<BaseKey> {
        self.bases.borrow().key(id).cloned()
    }

    pub fn query<'a>(&'a self, map: &'a PhysicsWorld, world: &'a World) -> MovementScene<'a> {
        MovementScene {
            map,
            world,
            placed: self,
        }
    }
}

pub(crate) struct MovementScene<'a> {
    map: &'a PhysicsWorld,
    world: &'a World,
    placed: &'a Foundations,
}

impl MovementScene<'_> {
    fn active(&self, index: u32) -> bool {
        self.placed
            .owners
            .get(index as usize)
            .is_some_and(|&id| self.world.objects().is_active(id))
    }

    fn record_contact(&self, index: u32) {
        if let Some(contacts) = &self.placed.contacts {
            let id = self.placed.owners[index as usize];
            let mut contacts = contacts.borrow_mut();
            if !contacts.contains(&id) {
                contacts.push(id);
            }
        }
    }

    /// `FHitResult::Component` of a map hit, as a movement base.
    fn map_hit(&self, hit: Option<(MoveHitResult, Option<u32>)>) -> Option<MoveHitResult> {
        hit.map(|(mut hit, body)| {
            hit.base_id = body.map(|uid| self.placed.bases.borrow_mut().intern(BaseKey::MapBody(uid)));
            hit
        })
    }

    fn nearest(
        &self,
        terrain: Option<MoveHitResult>,
        start: MoveVec3,
        end: MoveVec3,
        channel: CollisionChannel,
        query: impl Fn(&StaticScene, &PhysQueryFilter) -> Option<PhysHitResult>,
    ) -> Option<MoveHitResult> {
        let Some(scene) = &self.placed.scene else {
            return terrain;
        };
        let mut filter = PhysQueryFilter::by_channel(channel);
        while let Some(hit) = query(scene, &filter) {
            if terrain.as_ref().is_some_and(|other| other.time <= hit.time) {
                break;
            }
            // A demolition can precede the gameplay map's next sync. Resolve
            // the full generation handle, then continue past a dead body.
            if !self.active(hit.user_id) {
                filter.ignore_user_ids.push(hit.user_id);
                continue;
            }
            self.record_contact(hit.user_id);
            let mut result = convert_hit(hit, WalkableSlopeBehavior::Default, start, end);
            result.actor_kind = HitActorKind::Structure;
            result.component_id = Some(HitComponentId::StructureBody(hit.body_index));
            let shape = scene.bodies[hit.body_index as usize].shape_id;
            if let Some(component) = self.placed.shape_components.get(&shape) {
                let owner = self.placed.owners[hit.user_id as usize];
                let key = BaseKey::Placed { owner, component: component.clone() };
                result.base_id = Some(self.placed.bases.borrow_mut().intern(key));
            }
            return Some(result);
        }
        terrain
    }
}

impl CollisionQuery for MovementScene<'_> {
    fn sweep_capsule(&self, start: MoveVec3, end: MoveVec3, capsule: CapsuleShape) -> Option<MoveHitResult> {
        self.nearest(
            self.map_hit(self.map.sweep_capsule_body(start, end, capsule)),
            start,
            end,
            CollisionChannel::PlayerPawn,
            |scene, filter| {
                scene.sweep_capsule(
                    to_phys(start),
                    to_phys(end),
                    capsule.radius,
                    capsule.hemisphere_offset(),
                    PhysQuat::IDENTITY,
                    filter,
                )
            },
        )
    }

    fn sweep_floor_box(
        &self,
        start: MoveVec3,
        end: MoveVec3,
        half_extents: MoveVec3,
        yaw: f32,
    ) -> Option<MoveHitResult> {
        self.nearest(
            self.map.sweep_floor_box(start, end, half_extents, yaw),
            start,
            end,
            CollisionChannel::PlayerPawn,
            |scene, filter| {
                scene.sweep_box(
                    to_phys(start), to_phys(end), to_phys(half_extents),
                    PhysQuat::from_axis_angle(PhysVec3::Z, yaw), filter,
                )
            },
        )
    }

    fn line_trace(&self, start: MoveVec3, end: MoveVec3) -> Option<MoveHitResult> {
        self.nearest(
            self.map_hit(self.map.line_trace_body(start, end)),
            start,
            end,
            // A character floor test uses the pawn's channel. GroundTrace
            // is a terrain query and intentionally passes through buildings.
            CollisionChannel::PlayerPawn,
            |scene, filter| scene.line_trace_single(to_phys(start), to_phys(end), filter),
        )
    }

    fn penetration_line_trace(&self, start: MoveVec3, end: MoveVec3) -> Option<MoveHitResult> {
        self.nearest(
            self.map.penetration_line_trace(start, end),
            start,
            end,
            CollisionChannel::PlayerPawn,
            |scene, filter| scene.line_trace_single(to_phys(start), to_phys(end), filter),
        )
    }

    fn overlap_capsule(&self, location: MoveVec3, capsule: CapsuleShape) -> bool {
        self.map.overlap_capsule(location, capsule)
            || self.placed.scene.as_ref().is_some_and(|scene| {
                scene
                    .overlap_capsule(
                        to_phys(location),
                        capsule.radius,
                        capsule.hemisphere_offset(),
                        PhysQuat::IDENTITY,
                        &PhysQueryFilter::by_channel(CollisionChannel::PlayerPawn),
                    )
                    .iter()
                    .any(|hit| {
                        if hit.blocking && self.active(hit.user_id) {
                            self.record_contact(hit.user_id);
                            true
                        } else {
                            false
                        }
                    })
            })
    }

    fn network_time_seconds(&self) -> f64 {
        self.world.clock().world_time_seconds()
    }

    fn water_volume_at(&self, location: MoveVec3, capsule: CapsuleShape) -> Option<WaterVolumeInfo> {
        self.map.water_volume_at(location, capsule)
    }

    fn water_volume_contains(&self, volume_id: usize, point: MoveVec3) -> bool {
        self.map.water_volume_contains(volume_id, point)
    }

    fn first_water_volume_hit(&self, start: MoveVec3, end: MoveVec3) -> Option<(MoveVec3, usize)> {
        let blocking_time = self.water_jump_line_trace(start, end).map_or(1.0, |hit| hit.time);
        self.map.water.first_ray_hit(to_phys(start), to_phys(end), blocking_time)
            .map(|(hit, id)| (from_phys(hit), id))
    }

    fn water_jump_line_trace(&self, start: MoveVec3, end: MoveVec3) -> Option<MoveHitResult> {
        self.nearest(
            self.map.water_jump_line_trace(start, end),
            start,
            end,
            CollisionChannel::PlayerPawn,
            |scene, filter| scene.line_trace_single(to_phys(start), to_phys(end), filter),
        )
    }

    fn trace_water_brush(&self, volume_id: usize, start: MoveVec3, end: MoveVec3) -> Option<f32> {
        self.map.trace_water_brush(volume_id, start, end)
    }

    fn sweep_water_brush(&self, volume_id: usize, start: MoveVec3, end: MoveVec3, capsule: CapsuleShape) -> Option<MoveVec3> {
        self.map.sweep_water_brush(volume_id, start, end, capsule)
    }

    fn underlying_water_volume(&self, volume_id: usize, location: MoveVec3) -> Option<WaterVolumeInfo> {
        self.map.underlying_water_volume(volume_id, location)
    }

    fn project_to_navmesh(&self, location: MoveVec3, max_up: f32, max_down: f32) -> Option<MoveVec3> {
        self.map.project_to_navmesh(location, max_up, max_down)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ark_physics::CollisionFilter;

    #[test]
    fn saved_no_collision_replaces_the_class_default() {
        assert!(actor_enable_collision(Some(false), true));
        assert!(!actor_enable_collision(Some(true), false));
        assert!(!actor_enable_collision(None, true));
        assert!(actor_enable_collision(None, false));
    }

    #[test]
    fn removed_support_exposes_the_live_floor_and_then_terrain() {
        let mut world = World::new();
        let mut builder = StaticSceneBuilder::new(GeometryStore::new());
        let shape = builder.geometry_mut().add_box(PhysVec3::new(100., 100., 5.));
        let mut owners = vec![];
        for z in [45., 15.] {
            let id = world.spawn_actor("Foundation_C", [0., 0., z, 0., 0., 0.]);
            assert!(builder.add_body(
                shape,
                Transform::from_translation(PhysVec3::new(0., 0., z)),
                CollisionFilter::block_all(),
                owners.len() as u32
            ));
            owners.push(id);
        }
        let placed = Foundations {
            owners,
            scene: Some(builder.build()),
            ..Default::default()
        };
        let map = PhysicsWorld::empty_with_fallback_floor(0.);
        let trace = |world: &World| {
            placed
                .query(&map, world)
                .line_trace(MoveVec3::UP * 100., -MoveVec3::UP * 10.)
                .unwrap()
        };
        assert!((trace(&world).location.z - 50.).abs() < 0.01);
        assert_eq!(trace(&world).actor_kind, HitActorKind::Structure);
        world.destroy(placed.owners[0]);
        assert!((trace(&world).location.z - 20.).abs() < 0.01);
        world.destroy(placed.owners[1]);
        assert_eq!(trace(&world).actor_kind, HitActorKind::WorldStatic);
        assert!(trace(&world).location.z.abs() < 0.01);
    }

    #[test]
    #[ignore = "recorded elevated StepUp: set OPENARK_CONTENT_DIR"]
    fn elevated_forward_sweep_stops_at_saved_wall_until_demolition() {
        let content = std::env::var_os("OPENARK_CONTENT_DIR").unwrap();
        let mut world = World::new();
        let mut structures = HashMap::new();
        let mut placed = Foundations::default();
        placed.configure(Path::new(&content));
        // The save has two coincident wall actors. Isolate one copy so
        // removing it really leaves the edge unobstructed.
        let floor = world.spawn_actor("Floor_Stone_C", [66236.99, 251015.05, -14359.495, 0., -94.0155, 0.]);
        let wall = world.spawn_actor("Wall_Stone_C", [66095.14, 251025., -14303.495, 0., 175.98445, 0.]);
        for (id, class) in [(floor, "Floor_Stone_C"), (wall, "Wall_Stone_C")] {
            let facts = crate::cdo_compiler::CompiledStructureCdo::fallback(class);
            placed.register(id, &facts);
            structures.insert(
                id,
                Structure::new(
                    id.index,
                    class,
                    facts.structure_material,
                    ark_gameplay::Vec3::ZERO,
                    1,
                    1,
                    100.,
                    facts.is_foundation(),
                    0.,
                ),
            );
        }
        let map = PhysicsWorld::empty_with_fallback_floor(-15000.);
        let sweep = |placed: &Foundations, world: &World| {
            placed.query(&map, world).sweep_capsule(
                MoveVec3::new(66031.75, 250975.70, -14200.),
                MoveVec3::new(66035.42, 250977.86, -14200.),
                CapsuleShape::new(45., 86.),
            )
        };
        placed.prepare(&world, &structures, &Default::default());
        let hit = sweep(&placed, &world).expect("forward sweep must stop at the wall");
        assert!(
            !hit.start_penetrating && hit.actor_kind == HitActorKind::Structure,
            "{hit:?}"
        );
        // The recorded end of the move also includes the slide along the
        // wall. At the sweep hit the capsule must be tangent to its face.
        assert!(hit.impact_normal.x < -0.99 && hit.impact_normal.z.abs() < 0.01);
        assert!(((hit.location - hit.impact_point).size_2d() - 45.).abs() < 0.02);
        world.destroy(wall);
        assert!(sweep(&placed, &world).is_none());
        placed.remove(wall);
        structures.remove(&wall);
        placed.prepare(&world, &structures, &Default::default());
        assert_eq!(placed.count(), 1);
        assert!(sweep(&placed, &world).is_none());
    }

    #[test]
    #[ignore = "real Island step: set OPENARK_CONTENT_DIR"]
    fn first_contact_with_the_rotated_stone_foundation() {
        let content = std::env::var_os("OPENARK_CONTENT_DIR").expect("set OPENARK_CONTENT_DIR");
        let mut world = World::new();
        let class = "Floor_Stone_C";
        let id = world.spawn_actor(class, [66236.992, 251015.05, -14359.495, 0., -94.0155, 0.]);
        let floor = Structure::new(
            1,
            class,
            ark_gameplay::structures::StructureMaterial::Stone,
            ark_gameplay::Vec3::ZERO,
            1,
            1,
            100.,
            true,
            0.,
        );
        let mut placed = Foundations::default();
        placed.configure(Path::new(&content));
        placed.prepare(&world, &HashMap::from([(id, floor)]), &Default::default());
        assert_eq!(placed.count(), 1);
        let map = PhysicsWorld::empty_with_fallback_floor(-15000.);
        let scene = placed.query(&map, &world);
        let capsule = CapsuleShape::new(45., 86.);
        let before = MoveVec3::new(66034.35, 250980.61, -14268.48);
        let after = MoveVec3::new(66034.70, 250983.19, -14268.53);
        assert!(!scene.overlap_capsule(before, capsule));
        let hit = scene
            .sweep_capsule(before, after, capsule)
            .expect("crossing the side must hit");
        assert_eq!(hit.actor_kind, HitActorKind::Structure);
        assert!(!hit.start_penetrating);
        let top = scene
            .line_trace(
                MoveVec3::new(66237., 251015., -14000.),
                MoveVec3::new(66237., 251015., -14500.),
            )
            .unwrap();
        assert!((top.location.z + 14305.233).abs() < 0.02, "{top:?}");
    }
}

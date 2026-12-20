//! A save can change independently of a map's physnav cache. Keep the
//! static placed structures in a separate scene, sharing one shape per component.
use super::*;
use crate::cdo_compiler::{CompiledStructureCdo, DEFAULT_STRUCTURE_SCALE_FACTOR, StructureFlag, StructureFlags};
use ark_gameplay::structures::Structure;
use ark_physics::channel::{CollisionEnabled, CollisionResponse};
use ark_physics::structure::ResolvedAttachParent;
use ark_physics::{CollisionFilter, StructureResolver, geometry::ShapeGeometry, math::Transform};
use ark_world::{World, store::ObjectId};
use std::cell::RefCell;
use std::collections::BTreeMap;

/// Class CDO facts one placed structure's collision starts from.
#[derive(Clone, Copy, Debug)]
struct ClassFacts {
    no_collision: bool,
    scale_factor: f32,
    flags: StructureFlags,
    is_door: bool,
    door_open_state: i8,
}

impl Default for ClassFacts {
    fn default() -> Self {
        Self {
            no_collision: false,
            scale_factor: DEFAULT_STRUCTURE_SCALE_FACTOR,
            flags: StructureFlags::native(),
            is_door: false,
            door_open_state: 0,
        }
    }
}

impl From<&CompiledStructureCdo> for ClassFacts {
    fn from(facts: &CompiledStructureCdo) -> Self {
        Self {
            no_collision: facts.no_collision,
            scale_factor: facts.scale_factor,
            flags: facts.flags,
            is_door: facts.kind == crate::cdo_compiler::StructureClassKind::Door,
            door_open_state: facts.door_open_state,
        }
    }
}

/// One cached class component: its shape plus what `prepare` needs per actor.
struct ClassComponent {
    shape: ark_physics::ShapeId,
    local: Transform,
    relative: Transform,
    parents: Vec<ResolvedAttachParent>,
    filter: CollisionFilter,
    is_root: bool,
    custom_tag: Option<String>,
}

/// One resolved class as `prepare` places it.
#[derive(Default)]
struct ClassShape {
    root_scale: PhysVec3,
    components: Vec<ClassComponent>,
    my_static_mesh_parent: Option<Option<String>>,
    second_door_parent: Option<Option<String>>,
}

/// Placed structures left out of the scene for a reason stock does not share.
/// The resolver found no collision mesh among the class's CDO subobjects;
/// stock also builds Blueprint construction-script components
/// (`AActor::ExecuteConstruction` 0x14247a470 runs
/// `USimpleConstructionScript::ExecuteScriptOnActor` 0x142693440).
pub(crate) const GAP_CLASS_UNRESOLVED: &str = "classCollisionUnresolved";
pub(crate) const GAP_BLUEPRINT_COLLISION_CHANNELS: &str = "blueprintPostSetStructureCollisionChannels";
pub(crate) const GAP_DOOR_BLUEPRINT_STATE: &str = "doorBlueprintGotoDoorState";
pub(crate) const GAP_DOOR_PIVOT: &str = "doorPivotUnresolved";
/// Stock keeps these colliding where their dino or pawn carries them; the
/// static scene has no moving bodies.
pub(crate) const GAP_SADDLE_BASED: &str = "saddleBasedMoving";
pub(crate) const GAP_ATTACHED_TO_PAWN: &str = "attachedToPawnMoving";
/// Not a gap: stock's own [`begin_play_destroys`], counted so it shows.
pub(crate) const STOCK_BEGIN_PLAY_DESTROY: &str = "stockBeginPlayDestroy";
/// Every reason `prepare` counts.
pub(crate) const GAP_REASONS: [&str; 7] = [
    GAP_CLASS_UNRESOLVED,
    GAP_BLUEPRINT_COLLISION_CHANNELS,
    GAP_DOOR_BLUEPRINT_STATE,
    GAP_DOOR_PIVOT,
    GAP_SADDLE_BASED,
    GAP_ATTACHED_TO_PAWN,
    STOCK_BEGIN_PLAY_DESTROY,
];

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
    classes: HashMap<ObjectId, ClassFacts>,
    /// Structures left out by [`GAP_REASONS`], counted on the last `prepare`.
    gaps: BTreeMap<&'static str, usize>,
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

/// `APrimalStructure::ApplyScale` (0x1408ee580) as `BeginPlay` calls it on the
/// server (`param_1 == false`, `Role == ROLE_Authority`): unless `ScaleFactor`
/// equals 1.0 (0x143fcce14), `RootComponent->SetRelativeScale3D(
/// RootComponent->RelativeScale3D * ScaleFactor)`. Returns the root's new
/// relative scale. The rest of the function scales placement offsets and
/// reregisters or re-mobilizes components; none of that moves collision.
fn apply_scale(root_relative_scale: PhysVec3, scale_factor: f32) -> PhysVec3 {
    if scale_factor == 1.0 {
        return root_relative_scale;
    }
    PhysVec3::new(
        root_relative_scale.x * scale_factor,
        root_relative_scale.y * scale_factor,
        root_relative_scale.z * scale_factor,
    )
}

/// `APrimalStructure::SetStructureCollisionChannels` (0x1408ec7f0) for one
/// `UMeshComponent` of `OwnedComponents`, as `PostSpawnInitialize`
/// (0x1408eacc0) runs it the tick after `BeginPlay` (0x1408e81d0) schedules it
/// for a structure without `bNoCollision`. On a dedicated server
/// `IsActorTickAllowed` (0x1401d15d0) is 1, which skips the dynamic material
/// and destructible-mesh branches; the remaining primary-mesh and draw-scale
/// writes do not touch collision. `attached_to` is `AttachedTo != nullptr`.
/// The profile names resolve through `UCollisionProfile` (DefaultEngine.ini).
fn set_structure_collision_channels(
    flags: StructureFlags,
    no_collision: bool,
    attached_to: bool,
    custom_tag: Option<&str>,
    mut c: CollisionFilter,
) -> CollisionFilter {
    use CollisionChannel as Ch;
    use CollisionResponse::{Block, Ignore, Overlap};
    use StructureFlag as F;
    let tag_is = |name: &str| custom_tag.is_some_and(|tag| tag.eq_ignore_ascii_case(name));
    if flags.get(F::DontSetStructureCollisionChannels) {
        return c;
    }
    if tag_is("CustomCollision") || tag_is("NoCollision") {
        return c;
    }
    if tag_is("OnlyBlockSelfTrace") {
        c.set_response_to_all_channels(Ignore);
        c.set_response(Ch::OnlyBlockSelfTrace, Block);
        return c;
    }
    if no_collision {
        c.enabled = CollisionEnabled::NoCollision;
        return c;
    }
    if !flags.get(F::DontOverrideCollisionProfile) {
        if flags.get(F::IsFloor) {
            c = CollisionFilter::from_profile_name("StructureFloor");
        } else if flags.get(F::IsWall) {
            c = CollisionFilter::from_profile_name("StructureWall");
        } else if flags.get(F::IsFoundation) {
            c = CollisionFilter::from_profile_name("StructureFoundation");
        } else {
            c.object_channel = Ch::Structure;
        }
    } else {
        c.object_channel = Ch::Structure;
    }
    if flags.get(F::ForceBlockIk) {
        c.set_response(Ch::StationaryObjectsIk, Block);
        c.set_response(Ch::PlayerControlStationaryObjectIk, Block);
    }
    if flags.get(F::ForceBlockStationaryTraces) {
        c.set_response(Ch::StationaryObjects, Block);
    }
    let floor = flags.get(F::IsFloor) || flags.get(F::ForceFloorCollisionGroup);
    c.set_response(Ch::StructureFloor, if floor { Block } else { Ignore });
    c.set_response(Ch::StructureWall, if flags.get(F::IsWall) { Block } else { Ignore });
    c.set_response(Ch::StructureFoundation, if flags.get(F::IsFoundation) { Block } else { Ignore });
    if flags.get(F::IgnorePawns) && !tag_is("ForceBlockPawns") {
        c.set_response(Ch::PlayerPawn, Ignore);
        c.set_response(Ch::DinoPawn, Ignore);
        c.set_response(Ch::DinoPawnCollideWithRider, Ignore);
        c.set_response(Ch::PhysicsBody, Ignore);
        c.set_response(Ch::StationaryObjectsIk, Ignore);
        c.set_response(Ch::StructureAny, Overlap);
    } else {
        c.set_response(Ch::StructureAny, Block);
    }
    if flags.get(F::ForceIgnoreStationaryObjectTrace) {
        c.set_response(Ch::StationaryObjects, Ignore);
    }
    if flags.get(F::UseOnlyBlockSelfTraceChannel) {
        c.set_response(Ch::OnlyBlockSelfTrace, Block);
    }
    if !flags.get(F::AllowAttachToPawn) || !attached_to {
        c.set_response(Ch::OnlyCollideWithStationary, Block);
    } else {
        c.set_response(Ch::Visibility, Ignore);
    }
    if flags.get(F::StructureUseAltCollisionChannel) {
        c.set_response(Ch::StructureAny, Ignore);
        c.object_channel = Ch::FlightBlocker;
    }
    c
}

/// `APrimalStructure::BeginPlay` (0x1408e81d0), authority branch after the
/// `SaddleDino` attach: a structure saved on a dino whose `SaddleDino` is
/// null, or saved `bWasAttachedToPawn` with a null `AttachedTo`, sets
/// `bStructureIgnoreDying` and calls `Destroy(false, true)` (vtable slot 162,
/// `AActor::Destroy`), returning before the rest of `BeginPlay`.
fn begin_play_destroys(attached_to_dino_id1: u32, saddle_dino: bool, was_attached_to_pawn: bool, attached_to: bool) -> bool {
    (attached_to_dino_id1 != 0 && !saddle_dino) || (was_attached_to_pawn && !attached_to)
}

/// Whether a saved actor reference resolves to a live object.
fn saved_actor_is_live(objects: &ark_world::ObjectStore, names: &ark_world::NameTable, id: ObjectId, prop: &str) -> bool {
    matches!(
        objects.get_obj_ref(id, names, prop),
        Some(ark_world::store::SavedObjRef::Index(index)) if objects.resolve_save_index(index).is_some()
    )
}

/// `APrimalStructureDoor::BeginPlay` (0x14098c060) and `Tick` (0x14098c1d0):
/// the angle `DoorOpenState` aims at, from -0x5a (0x5a with
/// `bInvertOpenCloseDirection`).
fn door_target_angle(door_open_state: i8, invert_open_close_direction: bool) -> f32 {
    let open: i32 = if invert_open_close_direction { 0x5a } else { -0x5a };
    match door_open_state {
        0 => 0.0,
        1 => open as f32,
        _ => (-open) as f32,
    }
}

/// `APrimalStructureDoor::Tick` (0x14098c1d0): `base` with `angle` added on
/// the axis `bRotateYaw`, else `bRotatePitch`, else `bRotateRoll` picks.
fn door_rotator(base: [f32; 3], angle: f32, flags: StructureFlags) -> [f32; 3] {
    let [pitch, yaw, roll] = base;
    if flags.get(StructureFlag::RotateYaw) {
        [pitch + 0.0, angle + yaw, roll + 0.0]
    } else if !flags.get(StructureFlag::RotatePitch) {
        if flags.get(StructureFlag::RotateRoll) {
            [pitch + 0.0, yaw + 0.0, angle + roll]
        } else {
            base
        }
    } else {
        [angle + pitch, yaw + 0.0, roll + 0.0]
    }
}

/// Door pivot rotators a placed `APrimalStructureDoor` ends up with, in the
/// order `Tick` (0x14098c1d0) sets them. `BeginPlay` (0x14098c060) sets
/// `CurrentDoorAngle` to the target and calls `GotoDoorState` (0x14098d710),
/// which starts the tick unless `bPreventDoorInterpolation` (or calls
/// `BPGotoDoorState` first with `bUseBPGotoDoorState`). `FInterpConstantTo`
/// keeps an angle already at its target; `Tick` then sets `MyStaticMesh`'s
/// `AttachParent` to the CDO pivot rotation plus the angle and, with
/// `bUseSecondDoor`, the `SecondDoor` mesh's `AttachParent` to
/// `SecondDoorDefaultRot` (its template rotation, copied in
/// `PostInitializeComponents` 0x1409907c0) minus the angle. That lookup
/// scans every actor component; the resolver only sees CDO-owned ones, so a
/// missing `SecondDoor` is counted rather than read as stock's null mesh.
fn door_pivots(
    flags: StructureFlags,
    door_open_state: i8,
    shape: &ClassShape,
) -> Result<Vec<(String, [f32; 3])>, &'static str> {
    if flags.get(StructureFlag::UseBpGotoDoorState) {
        return Err(GAP_DOOR_BLUEPRINT_STATE);
    }
    let ticks = flags.get(StructureFlag::IsDoorMoving) || !flags.get(StructureFlag::PreventDoorInterpolation);
    if !ticks {
        return Ok(Vec::new());
    }
    let angle = door_target_angle(door_open_state, flags.get(StructureFlag::InvertOpenCloseDirection));
    // A pivot no collision mesh hangs under changes nothing here.
    let template = |name: &str| {
        shape
            .components
            .iter()
            .flat_map(|c| &c.parents)
            .find(|p| p.component_name == name)
            .map(|p| p.rotator.ok_or(GAP_DOOR_PIVOT))
            .transpose()
    };
    let mut pivots = Vec::new();
    let Some(Some(pivot)) = &shape.my_static_mesh_parent else { return Err(GAP_DOOR_PIVOT) };
    if let Some(base) = template(pivot)? {
        pivots.push((pivot.clone(), door_rotator(base, angle, flags)));
    }
    if flags.get(StructureFlag::UseSecondDoor) {
        let Some(Some(pivot)) = &shape.second_door_parent else { return Err(GAP_DOOR_PIVOT) };
        if let Some(base) = template(pivot)? {
            pivots.push((pivot.clone(), door_rotator(base, -angle, flags)));
        }
    }
    Ok(pivots)
}

/// A component's actor-local transform with the given pivots re-rotated
/// (`SetRelativeLocationAndRotation` keeps each pivot's location and scale).
fn posed_local(c: &ClassComponent, pivots: &[(String, [f32; 3])]) -> Transform {
    if pivots.is_empty() {
        return c.local;
    }
    c.parents.iter().fold(c.relative, |local, parent| {
        let transform = match pivots.iter().rev().find(|(name, _)| *name == parent.component_name) {
            Some((_, [pitch, yaw, roll])) => Transform::new(
                parent.transform.translation,
                PhysQuat::from_ue_rotator_deg(*pitch, *yaw, *roll),
                parent.transform.scale,
            ),
            None => parent.transform,
        };
        local.compose(transform)
    })
}

impl Foundations {
    pub fn reset(&mut self) {
        self.classes.clear();
        self.invalidate();
    }

    pub fn register(&mut self, id: ObjectId, facts: &CompiledStructureCdo) {
        self.classes.insert(id, facts.into());
        self.invalidate();
    }

    pub fn remove(&mut self, id: ObjectId) {
        self.classes.remove(&id);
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
        self.gaps.clear();
        self.foundation_count = 0;
    }

    /// Placed structures left out of the last scene, by [`GAP_REASONS`].
    pub fn gaps(&self) -> &BTreeMap<&'static str, usize> {
        &self.gaps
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
            .filter_map(|(&id, s)| (s.health > 0.0 && world.objects().is_active(id)).then_some(id))
            .collect();
        ids.sort_unstable();
        for id in ids {
            let objects = world.objects();
            let names = world.names();
            let Some(loc) = objects.location_of(id) else { continue };
            let class_facts = self.classes.get(&id).copied().unwrap_or_default();
            // Saved properties load over the class CDO.
            let mut flags = class_facts.flags;
            for flag in StructureFlag::ALL {
                if let Some(value) = objects.get_bool(id, names, flag.property()) {
                    flags.set(flag, value);
                }
            }
            // `SaddleDino` resolves into platform basing at hydration. The
            // constructor (0x1408e5d20) leaves `AttachedToDinoID1` 0.
            let saddle_dino = platforms.is_based(id);
            let attached_to = saved_actor_is_live(objects, names, id, "AttachedTo");
            let attached_to_dino_id1 = objects.get_u32(id, names, "AttachedToDinoID1").unwrap_or(0);
            let was_attached_to_pawn = flags.get(StructureFlag::WasAttachedToPawn);
            if begin_play_destroys(attached_to_dino_id1, saddle_dino, was_attached_to_pawn, attached_to) {
                *self.gaps.entry(STOCK_BEGIN_PLAY_DESTROY).or_default() += 1;
                continue;
            }
            if saddle_dino {
                *self.gaps.entry(GAP_SADDLE_BASED).or_default() += 1;
                continue;
            }
            if attached_to {
                *self.gaps.entry(GAP_ATTACHED_TO_PAWN).or_default() += 1;
                continue;
            }
            let saved_no_collision = objects.get_bool(id, names, "bNoCollision");
            if !actor_enable_collision(saved_no_collision, class_facts.no_collision) {
                continue;
            }
            // Blueprint code may rewrite the channels after the native pass.
            if flags.get(StructureFlag::BpPostSetStructureCollisionChannels) {
                *self.gaps.entry(GAP_BLUEPRINT_COLLISION_CHANNELS).or_default() += 1;
                continue;
            }
            // A saved CurrentVariant keeps the class collision on a dedicated
            // server: APrimalStructure::RefreshVariantSettings (0x14095f3f0)
            // returns when IsActorTickAllowed (0x1401d15d0, `mov eax,1`)
            // is 1, and BeginPlay only calls it when that is not 1.
            let class = structures[&id].class_name.as_str();
            let shape = &*classes.entry(class).or_insert_with(|| {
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
                    return ClassShape::default();
                };
                let components = resolved
                    .components
                    .iter()
                    .map(|c| {
                        let shape = builder.geometry_mut().add(ShapeGeometry::Body(c.geometry.clone()));
                        self.shape_components.insert(shape.0, c.component_name.clone());
                        ClassComponent {
                            shape,
                            local: c.local_transform,
                            relative: c.relative_transform,
                            parents: c.parents.clone(),
                            filter: c.filter,
                            is_root: c.is_root,
                            custom_tag: c.custom_tag.clone(),
                        }
                    })
                    .collect();
                ClassShape {
                    root_scale: resolved.root_scale,
                    components,
                    my_static_mesh_parent: resolved.my_static_mesh_parent.clone(),
                    second_door_parent: resolved.second_door_parent.clone(),
                }
            });
            if shape.components.is_empty() {
                *self.gaps.entry(GAP_CLASS_UNRESOLVED).or_default() += 1;
                continue;
            }
            let pivots = if class_facts.is_door {
                let door_open_state = objects.get_i8(id, names, "DoorOpenState").unwrap_or(class_facts.door_open_state);
                match door_pivots(flags, door_open_state, shape) {
                    Ok(pivots) => pivots,
                    Err(gap) => {
                        *self.gaps.entry(gap).or_default() += 1;
                        continue;
                    }
                }
            } else {
                Vec::new()
            };
            // The saved position and rotation are independent of ScaleFactor.
            let scale_factor = objects
                .get_f32(id, names, "ScaleFactor")
                .unwrap_or(class_facts.scale_factor);
            let location = PhysVec3::new(loc[0], loc[1], loc[2]);
            let rotation = PhysQuat::from_ue_rotator_deg(loc[3], loc[4], loc[5]);
            // A mesh that is itself the root carries its own RelativeScale3D
            // in `local`; every other component sits under the root's scale.
            let root = Transform::new(location, rotation, apply_scale(shape.root_scale, scale_factor));
            let root_mesh = Transform::new(location, rotation, apply_scale(PhysVec3::ONE, scale_factor));
            let owner = self.owners.len() as u32;
            let mut placed = false;
            for c in &shape.components {
                // Only structures with a null AttachedTo get here.
                let filter = set_structure_collision_channels(flags, false, attached_to, c.custom_tag.as_deref(), c.filter);
                if !filter.enabled.query_enabled() {
                    continue;
                }
                let parent = if c.is_root { root_mesh } else { root };
                placed |= builder.add_body(c.shape, posed_local(c, &pivots).compose(parent), filter, owner);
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
    use ue_archive::tagged::{Property, Tag};

    /// One-box class already resolved, so `prepare` never opens content.
    pub(super) fn synthetic_class(
        class: &str,
        local: Transform,
        is_root: bool,
        root_scale: PhysVec3,
        filter: CollisionFilter,
    ) -> Foundations {
        let box_elem = ark_physics::package::BoxElem {
            center: PhysVec3::ZERO,
            rotation: PhysQuat::IDENTITY,
            half_extents: PhysVec3::new(5., 5., 5.),
        };
        let geometry = ark_physics::BodyGeometry::new(
            Default::default(),
            vec![],
            vec![box_elem],
            vec![],
            vec![],
            None,
        );
        let resolved = ark_physics::ResolvedStructure {
            class_name: class.into(),
            components: vec![ark_physics::ResolvedStructureComponent {
                component_name: "StructureMesh".into(),
                mesh_path: String::new(),
                local_transform: local,
                is_root,
                custom_tag: None,
                relative_transform: local,
                parents: vec![],
                filter,
                geometry,
            }],
            root_scale,
            my_static_mesh_parent: Some(None),
            second_door_parent: None,
        };
        Foundations {
            content: Some(PathBuf::from("synthetic")),
            meshes: HashMap::from([(class.to_owned(), Some(resolved))]),
            ..Default::default()
        }
    }

    fn placed_structure(world: &mut World, class: &str, loc: [f32; 6]) -> (ObjectId, Structure) {
        let id = world.spawn_actor(class, loc);
        let facts = CompiledStructureCdo::fallback(class);
        let structure = Structure::new(
            id.index,
            class,
            facts.structure_material,
            ark_gameplay::Vec3::ZERO,
            1,
            1,
            100.,
            false,
            0.,
        );
        (id, structure)
    }

    /// A property as the save loader leaves it on `id`.
    fn save(world: &mut World, id: ObjectId, name: &str, ty: &str, tag: Tag, value: Vec<u8>) {
        let name = world.names_mut().intern(name);
        let ty = world.names_mut().intern(ty);
        let size = value.len() as i32;
        assert!(world.objects_mut().set_property(id, Property { name, ty, size, index: 0, tag, value }));
    }

    fn top_z(placed: &Foundations, world: &World, x: f32, y: f32) -> Option<f32> {
        let map = PhysicsWorld::empty_with_fallback_floor(-10_000.);
        let hit = placed
            .query(&map, world)
            .line_trace(MoveVec3::new(x, y, 1000.), MoveVec3::new(x, y, -1000.))?;
        (hit.actor_kind == HitActorKind::Structure).then_some(hit.location.z)
    }

    #[test]
    fn scale_factor_multiplies_the_root_template_scale() {
        let mut world = World::new();
        let class = "Scaled_C";
        let (id, structure) = placed_structure(&mut world, class, [0., 0., 0., 0., 0., 0.]);
        // StructureMesh sits 10 above a root whose template scale is (1, 1, 3).
        let mut placed = synthetic_class(
            class,
            Transform::from_translation(PhysVec3::new(0., 0., 10.)),
            false,
            PhysVec3::new(1., 1., 3.),
            CollisionFilter::block_all(),
        );
        let mut facts = CompiledStructureCdo::fallback(class);
        facts.scale_factor = 2.;
        placed.register(id, &facts);
        placed.prepare(&world, &HashMap::from([(id, structure)]), &Default::default());
        // Root scale (2, 2, 6): the mesh centre lands at 60, its half height is 30.
        let top = top_z(&placed, &world, 0., 0.).unwrap();
        assert!((top - 90.).abs() < 0.01, "{top}");
        // The box spans 2 * 5 = 10 on each side in x.
        assert!(top_z(&placed, &world, 9.9, 0.).is_some());
        assert!(top_z(&placed, &world, 10.1, 0.).is_none());
    }

    #[test]
    fn a_root_mesh_scales_only_its_own_relative_scale() {
        let mut world = World::new();
        let class = "RootMesh_C";
        let (id, structure) = placed_structure(&mut world, class, [0., 0., 0., 0., 0., 0.]);
        let mut placed = synthetic_class(
            class,
            Transform::new(PhysVec3::ZERO, PhysQuat::IDENTITY, PhysVec3::new(1., 1., 2.)),
            true,
            PhysVec3::new(1., 1., 2.),
            CollisionFilter::block_all(),
        );
        let mut facts = CompiledStructureCdo::fallback(class);
        facts.scale_factor = 3.;
        placed.register(id, &facts);
        placed.prepare(&world, &HashMap::from([(id, structure)]), &Default::default());
        let top = top_z(&placed, &world, 0., 0.).unwrap();
        assert!((top - 30.).abs() < 0.01, "{top}");
    }

    /// A unit box at the origin whose class sets `flags` and whose mesh
    /// template has `filter` and `tag`; returns the pawn trace's top hit.
    fn channels_top(filter: CollisionFilter, tag: Option<&str>, set: &[StructureFlag]) -> (Option<f32>, Foundations) {
        let mut world = World::new();
        let class = "Channels_C";
        let (id, structure) = placed_structure(&mut world, class, [0., 0., 0., 0., 0., 0.]);
        let mut placed = synthetic_class(class, Transform::IDENTITY, false, PhysVec3::ONE, filter);
        if let Some(Some(resolved)) = placed.meshes.get_mut(class) {
            resolved.components[0].custom_tag = tag.map(str::to_owned);
        }
        let mut facts = CompiledStructureCdo::fallback(class);
        for &flag in set {
            facts.flags.set(flag, true);
        }
        placed.register(id, &facts);
        placed.prepare(&world, &HashMap::from([(id, structure)]), &Default::default());
        (top_z(&placed, &world, 0., 0.), placed)
    }

    fn blocks(filter: CollisionFilter, tag: Option<&str>, set: &[StructureFlag]) -> bool {
        channels_top(filter, tag, set).0.is_some_and(|z| (z - 5.).abs() < 0.01)
    }

    #[test]
    fn floor_profile_gives_a_no_collision_template_pawn_collision() {
        use StructureFlag::*;
        let none = CollisionFilter::no_collision();
        assert!(!blocks(none, None, &[]));
        // SetCollisionProfileName("StructureFloor") enables QueryAndPhysics.
        assert!(blocks(none, None, &[IsFloor]));
        assert!(blocks(none, None, &[IsWall]));
        assert!(blocks(none, None, &[IsFoundation]));
        // bDontOverrideCollisionProfile only retypes the object channel.
        assert!(!blocks(none, None, &[IsFloor, DontOverrideCollisionProfile]));
        // Tagged meshes keep their own settings.
        assert!(!blocks(none, Some("CustomCollision"), &[IsFloor]));
        assert!(!blocks(none, Some("NoCollision"), &[IsFloor]));
        assert!(!blocks(none, None, &[IsFloor, DontSetStructureCollisionChannels]));
    }

    #[test]
    fn ignore_pawns_and_self_trace_tags_drop_pawn_blocking() {
        use StructureFlag::*;
        let all = CollisionFilter::block_all();
        assert!(blocks(all, None, &[]));
        assert!(!blocks(all, None, &[IgnorePawns]));
        assert!(blocks(all, Some("ForceBlockPawns"), &[IgnorePawns]));
        assert!(!blocks(all, Some("OnlyBlockSelfTrace"), &[IsFloor]));
        let filter = set_structure_collision_channels(
            StructureFlags::default(),
            false,
            false,
            None,
            all,
        );
        assert_eq!(filter.object_channel, CollisionChannel::Structure);
        assert_eq!(filter.response_to(CollisionChannel::StructureAny), CollisionResponse::Block);
        assert_eq!(filter.response_to(CollisionChannel::StructureFloor), CollisionResponse::Ignore);
        assert_eq!(filter.response_to(CollisionChannel::OnlyCollideWithStationary), CollisionResponse::Block);
    }

    #[test]
    fn blueprint_post_channels_is_a_counted_gap() {
        let (top, placed) = channels_top(
            CollisionFilter::block_all(),
            None,
            &[StructureFlag::BpPostSetStructureCollisionChannels],
        );
        assert_eq!(top, None);
        assert_eq!(placed.gaps().get(GAP_BLUEPRINT_COLLISION_CHANNELS), Some(&1));
    }

    /// A door leaf box 50 along +Y under an identity `DoorRoot` pivot.
    fn door(saved_state: Option<i8>, set: &[StructureFlag], pivot: Option<Option<&str>>) -> (World, Foundations) {
        let mut world = World::new();
        let class = "Door_Test_C";
        let (id, structure) = placed_structure(&mut world, class, [0., 0., 0., 0., 0., 0.]);
        if let Some(state) = saved_state {
            save(&mut world, id, "DoorOpenState", "Int8Property", Tag::None, vec![state as u8]);
        }
        let relative = Transform::from_translation(PhysVec3::new(0., 50., 0.));
        let mut placed = synthetic_class(class, relative, false, PhysVec3::ONE, CollisionFilter::block_all());
        if let Some(Some(resolved)) = placed.meshes.get_mut(class) {
            resolved.my_static_mesh_parent = pivot.map(|p| p.map(str::to_owned));
            resolved.components[0].parents = vec![ResolvedAttachParent {
                component_name: "DoorRoot".into(),
                transform: Transform::IDENTITY,
                rotator: Some([0.; 3]),
            }];
        }
        let mut facts = CompiledStructureCdo::fallback(class);
        assert_eq!(facts.kind, crate::cdo_compiler::StructureClassKind::Door);
        for &flag in set {
            facts.flags.set(flag, true);
        }
        placed.register(id, &facts);
        placed.prepare(&world, &HashMap::from([(id, structure)]), &Default::default());
        (world, placed)
    }

    #[test]
    fn a_closed_door_keeps_the_template_pose() {
        let (world, placed) = door(None, &[], Some(Some("DoorRoot")));
        assert!(top_z(&placed, &world, 0., 50.).is_some());
        assert!(top_z(&placed, &world, 50., 0.).is_none());
    }

    #[test]
    fn an_open_door_swings_its_pivot_by_ninety_degrees() {
        // DoorOpenState 1 aims at -90 yaw; inverted it aims at +90.
        let (world, placed) = door(Some(1), &[], Some(Some("DoorRoot")));
        assert!(top_z(&placed, &world, 0., 50.).is_none());
        assert!(top_z(&placed, &world, 50., 0.).is_some());
        let (world, placed) = door(Some(1), &[StructureFlag::InvertOpenCloseDirection], Some(Some("DoorRoot")));
        assert!(top_z(&placed, &world, -50., 0.).is_some());
        let (world, placed) = door(Some(2), &[], Some(Some("DoorRoot")));
        assert!(top_z(&placed, &world, -50., 0.).is_some());
        // Without interpolation the tick never starts.
        let (world, placed) = door(Some(1), &[StructureFlag::PreventDoorInterpolation], Some(Some("DoorRoot")));
        assert!(top_z(&placed, &world, 0., 50.).is_some());
    }

    #[test]
    fn unmodelled_door_poses_are_counted_gaps() {
        let (world, placed) = door(None, &[StructureFlag::UseBpGotoDoorState], Some(Some("DoorRoot")));
        assert!(top_z(&placed, &world, 0., 50.).is_none());
        assert_eq!(placed.gaps().get(GAP_DOOR_BLUEPRINT_STATE), Some(&1));
        let (_, placed) = door(None, &[], Some(None));
        assert_eq!(placed.gaps().get(GAP_DOOR_PIVOT), Some(&1));
        let (_, placed) = door(None, &[StructureFlag::UseSecondDoor], Some(Some("DoorRoot")));
        assert_eq!(placed.gaps().get(GAP_DOOR_PIVOT), Some(&1));
    }

    #[test]
    fn a_class_without_resolved_collision_is_a_counted_gap() {
        let mut world = World::new();
        let class = "Unresolved_C";
        let (id, structure) = placed_structure(&mut world, class, [0., 0., 0., 0., 0., 0.]);
        let mut placed = Foundations {
            content: Some(PathBuf::from("synthetic")),
            meshes: HashMap::from([(class.to_owned(), None)]),
            ..Default::default()
        };
        // A door must not report a pivot it never had a mesh for.
        let facts = CompiledStructureCdo::fallback("Door_Unresolved_C");
        assert_eq!(facts.kind, crate::cdo_compiler::StructureClassKind::Door);
        placed.register(id, &facts);
        placed.prepare(&world, &HashMap::from([(id, structure)]), &Default::default());
        assert!(top_z(&placed, &world, 0., 0.).is_none());
        assert_eq!(placed.gaps().get(GAP_CLASS_UNRESOLVED), Some(&1));
        assert_eq!(placed.gaps().get(GAP_DOOR_PIVOT), None);
    }

    #[test]
    fn begin_play_destroys_structures_that_lost_their_dino_or_pawn() {
        assert!(begin_play_destroys(7, false, false, false));
        assert!(!begin_play_destroys(7, true, false, false));
        assert!(begin_play_destroys(0, false, true, false));
        assert!(!begin_play_destroys(0, false, true, true));
        assert!(!begin_play_destroys(0, false, false, false));
    }

    /// A unit box at the origin with `saved` attach state; returns whether it
    /// collides and the counts `prepare` left.
    fn attached(dino_id1: Option<u32>, was_attached_to_pawn: bool, on_platform: bool) -> (bool, Foundations) {
        let mut world = World::new();
        let class = "Attached_C";
        let (id, structure) = placed_structure(&mut world, class, [0., 0., 0., 0., 0., 0.]);
        if let Some(dino_id1) = dino_id1 {
            let value = dino_id1.to_le_bytes().to_vec();
            save(&mut world, id, "AttachedToDinoID1", "UInt32Property", Tag::None, value);
        }
        if was_attached_to_pawn {
            save(&mut world, id, "bWasAttachedToPawn", "BoolProperty", Tag::Bool(1), vec![]);
        }
        let mut platforms = crate::mount_rules::PlatformBasing::default();
        if on_platform {
            let raft = world.spawn_actor("Raft_BP_C", [0., 0., -50., 0., 0., 0.]);
            platforms.register(id, raft, [0., 0., 50., 0.]);
        }
        let mut placed = synthetic_class(class, Transform::IDENTITY, false, PhysVec3::ONE, CollisionFilter::block_all());
        placed.register(id, &CompiledStructureCdo::fallback(class));
        placed.prepare(&world, &HashMap::from([(id, structure)]), &platforms);
        (top_z(&placed, &world, 0., 0.).is_some(), placed)
    }

    #[test]
    fn attached_structures_follow_begin_play() {
        let (collides, placed) = attached(None, false, false);
        assert!(collides);
        assert!(placed.gaps().is_empty());
        // Saved on a dino that did not load: stock destroys it.
        let (collides, placed) = attached(Some(7), false, false);
        assert!(!collides);
        assert_eq!(placed.gaps().get(STOCK_BEGIN_PLAY_DESTROY), Some(&1));
        let (collides, placed) = attached(None, true, false);
        assert!(!collides);
        assert_eq!(placed.gaps().get(STOCK_BEGIN_PLAY_DESTROY), Some(&1));
        // Riding a loaded platform: stock keeps it, the static scene cannot.
        let (collides, placed) = attached(Some(7), false, true);
        assert!(!collides);
        assert_eq!(placed.gaps().get(GAP_SADDLE_BASED), Some(&1));
    }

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

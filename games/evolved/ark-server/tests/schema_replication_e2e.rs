//! Convert-Once Reset Track 1 E2E: every PDB `GetLifetimeReplicatedProps` class (including the
//! 31 previously-missing classes) has a non-empty live `RepLayout`, and `schema_sync` replicates
//! live World tagged properties onto that layout (actors, subobjects, defaults overlay, static
//! array indices, object refs, primitive/enum/struct/array types).

use std::collections::HashMap;

use ark_server::cdo_compiler::CdoRegistry;
use ark_server::schema_sync::{
    ReplicatedDefaults, sync_dino_and_status_from_world, sync_dropped_item_from_world,
    sync_structure_with_cdo_defaults, sync_world_object_to_actor,
    sync_world_object_to_actor_with_defaults, sync_world_object_to_subobject,
};
use ark_server_net::bitstream::{Rotator, Vec3};
use ark_server_net::control::HandshakeConfig;
use ark_server_net::gen_layouts::{
    EXTRA_REPLICATED_CLASSES, PDB_REPLICATED_CLASSES, all_pdb_replicated_layouts,
};
use ark_server_net::netguid::NetworkGuid;
use ark_server_net::replayout::{PropValue, RepLayout};
use ark_server_net::server::DedicatedNetServer;
use ark_world::store::ObjectId;
use ark_world::World;
use ue_archive::tagged::{Property, Tag};

fn set_prop(
    world: &mut World,
    id: ObjectId,
    name: &str,
    type_name: &str,
    index: i32,
    tag: Tag,
    value: Vec<u8>,
) {
    let prop_name = world.names_mut().intern(name);
    let ty = world.names_mut().intern(type_name);
    let size = i32::try_from(value.len()).expect("property value fits i32");
    let ok = world.objects_mut().set_property(
        id,
        Property { name: prop_name, ty, size, index, tag, value },
    );
    assert!(ok, "set_property failed for {name}");
}

fn set_bool(world: &mut World, id: ObjectId, name: &str, value: bool) {
    set_prop(world, id, name, "BoolProperty", 0, Tag::Bool(u8::from(value)), Vec::new());
}

fn set_i8(world: &mut World, id: ObjectId, name: &str, value: i8) {
    set_prop(world, id, name, "Int8Property", 0, Tag::None, vec![value as u8]);
}

fn set_i8_indexed(world: &mut World, id: ObjectId, name: &str, index: i32, value: i8) {
    set_prop(world, id, name, "Int8Property", index, Tag::None, vec![value as u8]);
}

fn set_i16_indexed(world: &mut World, id: ObjectId, name: &str, index: i32, value: i16) {
    set_prop(world, id, name, "Int16Property", index, Tag::None, value.to_le_bytes().to_vec());
}

fn set_u16(world: &mut World, id: ObjectId, name: &str, value: u16) {
    set_prop(world, id, name, "UInt16Property", 0, Tag::None, value.to_le_bytes().to_vec());
}

fn set_f64(world: &mut World, id: ObjectId, name: &str, value: f64) {
    set_prop(world, id, name, "DoubleProperty", 0, Tag::None, value.to_le_bytes().to_vec());
}

fn set_i32(world: &mut World, id: ObjectId, name: &str, value: i32) {
    set_prop(world, id, name, "IntProperty", 0, Tag::None, value.to_le_bytes().to_vec());
}

fn set_u32(world: &mut World, id: ObjectId, name: &str, value: u32) {
    set_prop(world, id, name, "UInt32Property", 0, Tag::None, value.to_le_bytes().to_vec());
}

fn set_f32(world: &mut World, id: ObjectId, name: &str, value: f32) {
    set_prop(world, id, name, "FloatProperty", 0, Tag::None, value.to_le_bytes().to_vec());
}

fn set_byte(world: &mut World, id: ObjectId, name: &str, value: u8) {
    set_prop(world, id, name, "ByteProperty", 0, Tag::None, vec![value]);
}

fn set_enum_byte(world: &mut World, id: ObjectId, name: &str, enum_name: &str, value: u8) {
    let enum_ref = world.names_mut().intern(enum_name);
    set_prop(world, id, name, "ByteProperty", 0, Tag::Byte(enum_ref), vec![value]);
}

fn set_str(world: &mut World, id: ObjectId, name: &str, value: &str) {
    let mut w = ue_archive::Writer::default();
    w.string(&ue_archive::ArkStr::new(value));
    let bytes = w.into_vec();
    set_prop(world, id, name, "StrProperty", 0, Tag::None, bytes);
}

fn set_object(world: &mut World, id: ObjectId, name: &str, target: ObjectId) {
    // 4-byte `SavedObjRef::Index`: resolved by object index when not in the save-index map.
    let bytes = (target.index as i32).to_le_bytes().to_vec();
    set_prop(world, id, name, "ObjectProperty", 0, Tag::None, bytes);
}

fn set_u32_array(world: &mut World, id: ObjectId, name: &str, values: &[u32]) {
    let inner_name = world.names_mut().intern("UInt32Property");
    let mut bytes = i32::try_from(values.len()).unwrap().to_le_bytes().to_vec();
    for v in values {
        bytes.extend_from_slice(&v.to_le_bytes());
    }
    set_prop(world, id, name, "ArrayProperty", 0, Tag::Array(inner_name), bytes);
}

fn set_linear_color(world: &mut World, id: ObjectId, name: &str, rgba: [f32; 4]) {
    let struct_name = world.names_mut().intern("LinearColor");
    let mut bytes = Vec::with_capacity(16);
    for c in rgba {
        bytes.extend_from_slice(&c.to_le_bytes());
    }
    set_prop(world, id, name, "StructProperty", 0, Tag::Struct(struct_name), bytes);
}

fn spawn_replicated_actor(net: &mut DedicatedNetServer, class_name: &str) -> NetworkGuid {
    net.spawn_actor(
        class_name,
        NetworkGuid::DEFAULT,
        format!("test-{class_name}"),
        Vec3::ZERO,
        Rotator::ZERO,
    )
    .unwrap_or_else(|e| panic!("spawn_actor({class_name}) failed: {e}"))
}

fn empty_guid_map() -> HashMap<ObjectId, NetworkGuid> {
    HashMap::new()
}

#[test]
fn all_84_pdb_replicated_classes_have_non_empty_live_layouts() {
    let net = DedicatedNetServer::new(HandshakeConfig::default());
    assert_eq!(PDB_REPLICATED_CLASSES.len(), 84);
    assert_eq!(EXTRA_REPLICATED_CLASSES.len(), 31);

    for spec in EXTRA_REPLICATED_CLASSES {
        let layout = net
            .layouts
            .get(spec.short_name)
            .unwrap_or_else(|| panic!("missing live layout for extra class {}", spec.short_name));
        assert!(!layout.properties.is_empty(), "empty RepLayout for extra class {}", spec.short_name);
        assert!(!spec.fields.is_empty(), "empty field table for extra class {}", spec.short_name);
    }

    for cls in PDB_REPLICATED_CLASSES {
        let layout = net
            .layouts
            .get(cls.short_name)
            .unwrap_or_else(|| panic!("missing live layout for PDB class {}", cls.short_name));
        assert!(
            !layout.properties.is_empty(),
            "empty RepLayout for PDB class {}",
            cls.short_name
        );
    }

    for (name, layout) in all_pdb_replicated_layouts() {
        assert!(!layout.properties.is_empty(), "all_pdb_replicated_layouts empty for {name}");
    }
}

#[test]
fn schema_sync_actor_primitives_strings_arrays_static_index_object_ref_and_defaults() {
    let mut world = World::new();
    let target = world.spawn_actor("PrimalStructureSign", [100.0, 0.0, 0.0, 0.0, 0.0, 0.0]);
    let door = world.spawn_actor("PrimalStructureDoor", [0.0, 0.0, 0.0, 0.0, 0.0, 0.0]);

    // Own fields of the newly-added PrimalStructureDoor.
    set_i8(&mut world, door, "DoorOpenState", 2);
    set_bool(&mut world, door, "bIsLocked", true);
    set_bool(&mut world, door, "bIsPinLocked", false);
    // Inherited PrimalTargetableActor field.
    set_f32(&mut world, door, "ReplicatedHealth", 250.5);
    // Inherited PrimalStructure fields: string, object ref, fixed static array, dynamic array.
    set_str(&mut world, door, "OwnerName", "Alice");
    set_object(&mut world, door, "AttachedTo", target);
    set_i16_indexed(&mut world, door, "StructureColors", 1, -12);
    set_i16_indexed(&mut world, door, "StructureColors", 3, 321);
    set_u32(&mut world, door, "StructureID", 9876);
    set_u32_array(&mut world, door, "LinkedStructuresID", &[10, 20]);

    let mut net = DedicatedNetServer::new(HandshakeConfig::default());
    let actor_guid = spawn_replicated_actor(&mut net, "PrimalStructureDoor");
    let target_guid = NetworkGuid(0x2002);
    let mut world_to_guid = empty_guid_map();
    world_to_guid.insert(door, actor_guid);
    world_to_guid.insert(target, target_guid);

    let mut defaults = ReplicatedDefaults::new();
    // World value must win over this default.
    defaults.insert("OwnerName".to_string(), PropValue::Str("DefaultOwner".to_string()));
    // Absent from World: defaults overlay supplies these.
    defaults.insert("StructureColors[2]".to_string(), PropValue::Int16(77));
    defaults.insert("MaxHealth".to_string(), PropValue::Float(100.0));

    let written = sync_world_object_to_actor_with_defaults(
        &mut net,
        &world,
        door,
        actor_guid,
        &world_to_guid,
        &defaults,
    );
    assert_eq!(written, 12, "expected 10 world properties + 2 defaults written");

    let layout = net.layouts.get("PrimalStructureDoor").expect("layout").clone();
    let actor = net.actors.get(&actor_guid).expect("actor");
    assert_eq!(layout.get_by_name(&actor.properties, "DoorOpenState"), Some(&PropValue::Int8(2)));
    assert_eq!(layout.get_by_name(&actor.properties, "bIsLocked"), Some(&PropValue::Bool(true)));
    assert_eq!(layout.get_by_name(&actor.properties, "bIsPinLocked"), Some(&PropValue::Bool(false)));
    assert_eq!(
        layout.get_by_name(&actor.properties, "ReplicatedHealth"),
        Some(&PropValue::Float(250.5))
    );
    assert_eq!(
        layout.get_by_name(&actor.properties, "OwnerName"),
        Some(&PropValue::Str("Alice".to_string()))
    );
    assert_eq!(
        layout.get_by_name(&actor.properties, "StructureColors[1]"),
        Some(&PropValue::Int16(-12))
    );
    assert_eq!(
        layout.get_by_name(&actor.properties, "StructureColors[2]"),
        Some(&PropValue::Int16(77))
    );
    assert_eq!(
        layout.get_by_name(&actor.properties, "StructureColors[3]"),
        Some(&PropValue::Int16(321))
    );
    assert_eq!(
        layout.get_by_name(&actor.properties, "StructureID"),
        Some(&PropValue::UInt32(9876))
    );
    assert_eq!(
        layout.get_by_name(&actor.properties, "AttachedTo"),
        Some(&PropValue::Object(target_guid))
    );
    assert_eq!(
        layout.get_by_name(&actor.properties, "LinkedStructuresID"),
        Some(&PropValue::Array(vec![PropValue::UInt32(10), PropValue::UInt32(20)]))
    );
    assert_eq!(
        layout.get_by_name(&actor.properties, "MaxHealth"),
        Some(&PropValue::Float(100.0))
    );
}

#[test]
fn schema_sync_new_classes_enum_struct_and_more_actors() {
    let mut world = World::new();
    let crop = world.spawn_actor(
        "PrimalStructureItemContainer_CropPlot",
        [0.0, 0.0, 0.0, 0.0, 0.0, 0.0],
    );
    set_bool(&mut world, crop, "bIsWatered", true);
    set_f32(&mut world, crop, "WaterAmount", 42.5);
    set_enum_byte(&mut world, crop, "CurrentCropPhase", "ESeedCropPhase", 3);
    set_i32(&mut world, crop, "FertilizerAmount", 150);
    set_byte(&mut world, crop, "NumGreenHouseStructures", 9);
    // Inherited PrimalStructureItemContainer + PrimalTargetableActor fields.
    set_bool(&mut world, crop, "bIsLocked", true);
    set_f32(&mut world, crop, "ReplicatedHealth", 600.0);

    let projectile = world.spawn_actor("ShooterProjectile", [5.0, 0.0, 0.0, 0.0, 0.0, 0.0]);
    set_linear_color(&mut world, projectile, "CustomColor", [0.25, 0.5, 0.75, 1.0]);
    set_bool(&mut world, projectile, "bHasImpacted", true);

    let pipe = world.spawn_actor("PrimalStructureWaterPipe", [10.0, 0.0, 0.0, 0.0, 0.0, 0.0]);
    set_bool(&mut world, pipe, "bHasWater", true);
    set_f32(&mut world, pipe, "ReplicatedHealth", 90.0);

    let sign = world.spawn_actor("PrimalStructureSign", [20.0, 0.0, 0.0, 0.0, 0.0, 0.0]);
    set_str(&mut world, sign, "SignText", "Hello ARK");

    let bear_trap = world.spawn_actor("PrimalStructureBearTrap", [30.0, 0.0, 0.0, 0.0, 0.0, 0.0]);
    let victim = world.spawn_actor("ShooterCharacter", [30.0, 1.0, 0.0, 0.0, 0.0, 0.0]);
    set_i8(&mut world, bear_trap, "CurrentTrapState", -3);
    set_object(&mut world, bear_trap, "ImmobilizedCharacter", victim);
    set_f32(&mut world, bear_trap, "ReplicatedHealth", 55.0);

    let mut net = DedicatedNetServer::new(HandshakeConfig::default());
    let crop_guid = spawn_replicated_actor(&mut net, "PrimalStructureItemContainer_CropPlot");
    let projectile_guid = spawn_replicated_actor(&mut net, "ShooterProjectile");
    let pipe_guid = spawn_replicated_actor(&mut net, "PrimalStructureWaterPipe");
    let sign_guid = spawn_replicated_actor(&mut net, "PrimalStructureSign");
    let trap_guid = spawn_replicated_actor(&mut net, "PrimalStructureBearTrap");
    let victim_guid = NetworkGuid(0x2004);

    let mut world_to_guid = empty_guid_map();
    world_to_guid.insert(crop, crop_guid);
    world_to_guid.insert(projectile, projectile_guid);
    world_to_guid.insert(pipe, pipe_guid);
    world_to_guid.insert(sign, sign_guid);
    world_to_guid.insert(bear_trap, trap_guid);
    world_to_guid.insert(victim, victim_guid);

    assert!(sync_world_object_to_actor(&mut net, &world, crop, crop_guid, &world_to_guid) >= 7);
    assert!(sync_world_object_to_actor(&mut net, &world, projectile, projectile_guid, &world_to_guid) >= 2);
    assert!(sync_world_object_to_actor(&mut net, &world, pipe, pipe_guid, &world_to_guid) >= 2);
    assert!(sync_world_object_to_actor(&mut net, &world, sign, sign_guid, &world_to_guid) >= 1);
    assert!(sync_world_object_to_actor(&mut net, &world, bear_trap, trap_guid, &world_to_guid) >= 3);

    // CropPlot: Bool, Float, Enum (ByteProperty with enum detail), Int32, Byte, inherited fields.
    let crop_layout = net.layouts.get("PrimalStructureItemContainer_CropPlot").unwrap().clone();
    let crop_actor = net.actors.get(&crop_guid).unwrap();
    assert_eq!(
        crop_layout.get_by_name(&crop_actor.properties, "bIsWatered"),
        Some(&PropValue::Bool(true))
    );
    assert_eq!(
        crop_layout.get_by_name(&crop_actor.properties, "WaterAmount"),
        Some(&PropValue::Float(42.5))
    );
    assert_eq!(
        crop_layout.get_by_name(&crop_actor.properties, "CurrentCropPhase"),
        Some(&PropValue::Byte(3))
    );
    assert_eq!(
        crop_layout.get_by_name(&crop_actor.properties, "FertilizerAmount"),
        Some(&PropValue::Int32(150))
    );
    assert_eq!(
        crop_layout.get_by_name(&crop_actor.properties, "NumGreenHouseStructures"),
        Some(&PropValue::Byte(9))
    );
    assert_eq!(
        crop_layout.get_by_name(&crop_actor.properties, "bIsLocked"),
        Some(&PropValue::Bool(true))
    );
    assert_eq!(
        crop_layout.get_by_name(&crop_actor.properties, "ReplicatedHealth"),
        Some(&PropValue::Float(600.0))
    );

    // ShooterProjectile: LinearColor struct (4 floats) + Bool.
    let proj_layout = net.layouts.get("ShooterProjectile").unwrap().clone();
    let proj_actor = net.actors.get(&projectile_guid).unwrap();
    assert_eq!(
        proj_layout.get_by_name(&proj_actor.properties, "CustomColor"),
        Some(&PropValue::Struct(vec![
            PropValue::Float(0.25),
            PropValue::Float(0.5),
            PropValue::Float(0.75),
            PropValue::Float(1.0),
        ]))
    );
    assert_eq!(
        proj_layout.get_by_name(&proj_actor.properties, "bHasImpacted"),
        Some(&PropValue::Bool(true))
    );

    let pipe_layout = net.layouts.get("PrimalStructureWaterPipe").unwrap().clone();
    let pipe_actor = net.actors.get(&pipe_guid).unwrap();
    assert_eq!(
        pipe_layout.get_by_name(&pipe_actor.properties, "bHasWater"),
        Some(&PropValue::Bool(true))
    );
    assert_eq!(
        pipe_layout.get_by_name(&pipe_actor.properties, "ReplicatedHealth"),
        Some(&PropValue::Float(90.0))
    );

    let sign_layout = net.layouts.get("PrimalStructureSign").unwrap().clone();
    let sign_actor = net.actors.get(&sign_guid).unwrap();
    assert_eq!(
        sign_layout.get_by_name(&sign_actor.properties, "SignText"),
        Some(&PropValue::Str("Hello ARK".to_string()))
    );

    let trap_layout = net.layouts.get("PrimalStructureBearTrap").unwrap().clone();
    let trap_actor = net.actors.get(&trap_guid).unwrap();
    assert_eq!(
        trap_layout.get_by_name(&trap_actor.properties, "CurrentTrapState"),
        Some(&PropValue::Int8(-3))
    );
    assert_eq!(
        trap_layout.get_by_name(&trap_actor.properties, "ImmobilizedCharacter"),
        Some(&PropValue::Object(victim_guid))
    );
    assert_eq!(
        trap_layout.get_by_name(&trap_actor.properties, "ReplicatedHealth"),
        Some(&PropValue::Float(55.0))
    );
}

#[test]
fn schema_sync_subobject_uses_component_schema() {
    let mut world = World::new();
    let owner = world.spawn_actor("PrimalStructureSign", [0.0; 6]);
    let comp = world
        .spawn_component(owner, "StructurePaintingComponent", "Painting")
        .expect("spawn painting component");
    set_i32(&mut world, comp, "UniquePaintingId", 4242);
    set_i32(&mut world, comp, "PaintingRevision", 7);

    let mut net = DedicatedNetServer::new(HandshakeConfig::default());
    let actor_guid = spawn_replicated_actor(&mut net, "PrimalStructureSign");
    let sub_guid = net
        .attach_subobject(actor_guid, "StructurePaintingComponent", NetworkGuid::DEFAULT, "Painting", false)
        .expect("attach painting subobject");

    let mut world_to_guid = empty_guid_map();
    world_to_guid.insert(owner, actor_guid);
    world_to_guid.insert(comp, sub_guid);

    let written = sync_world_object_to_subobject(
        &mut net,
        &world,
        comp,
        actor_guid,
        sub_guid,
        &world_to_guid,
    );
    // StructurePaintingComponent's own two fields; inherited ActorComponent fields are unset.
    assert_eq!(written, 2);

    let layout: RepLayout = net.layouts.get("StructurePaintingComponent").unwrap().clone();
    let actor = net.actors.get(&actor_guid).unwrap();
    let sub = actor.subobjects.iter().find(|s| s.guid == sub_guid).expect("subobject");
    assert_eq!(layout.get_by_name(&sub.properties, "UniquePaintingId"), Some(&PropValue::Int32(4242)));
    assert_eq!(layout.get_by_name(&sub.properties, "PaintingRevision"), Some(&PropValue::Int32(7)));
}



#[test]
fn schema_sync_dino_and_status_subobject_replicates_typed_properties() {
    let mut world = World::new();
    let dino = world.spawn_actor("Rex_Character_BP_C", [0.0; 6]);
    let status = world
        .spawn_component(dino, "PrimalDinoStatusComponent", "MyCharacterStatusComponent")
        .expect("spawn dino status component");

    set_str(&mut world, dino, "TamedName", "Rexy");
    set_u32(&mut world, dino, "DinoID1", 0x1122_3344);
    set_u32(&mut world, dino, "DinoID2", 0x5566_7788);
    set_i32(&mut world, dino, "TamingTeamID", 1_000_000_042);
    set_f32(&mut world, dino, "RequiredTameAffinity", 1_250.5);
    set_bool(&mut world, dino, "bIsFemale", true);

    set_i32(&mut world, status, "BaseCharacterLevel", 78);
    set_u16(&mut world, status, "ExtraCharacterLevel", 12);
    set_f32(&mut world, status, "ReplicatedExperiencePoints", 34567.5);
    set_i8_indexed(&mut world, status, "CurrentStatusStates", 2, -4);
    set_bool(&mut world, status, "bAllowLevelUps", true);

    let mut net = DedicatedNetServer::new(HandshakeConfig::default());
    let dino_guid = spawn_replicated_actor(&mut net, "PrimalDinoCharacter");
    let status_guid = net
        .attach_subobject(
            dino_guid,
            "PrimalDinoStatusComponent",
            NetworkGuid::DEFAULT,
            "MyCharacterStatusComponent",
            false,
        )
        .expect("attach status subobject");

    let mut world_to_guid = empty_guid_map();
    world_to_guid.insert(dino, dino_guid);
    world_to_guid.insert(status, status_guid);

    let written = sync_dino_and_status_from_world(
        &mut net,
        &world,
        dino,
        dino_guid,
        Some(status),
        Some(status_guid),
        &world_to_guid,
    );
    assert!(written >= 11, "dino + status props written: {written}");

    let dino_layout = net.layouts.get("PrimalDinoCharacter").unwrap().clone();
    let actor = net.actors.get(&dino_guid).unwrap();
    assert_eq!(
        dino_layout.get_by_name(&actor.properties, "TamedName"),
        Some(&PropValue::Str("Rexy".to_string()))
    );
    assert_eq!(
        dino_layout.get_by_name(&actor.properties, "DinoID1"),
        Some(&PropValue::UInt32(0x1122_3344))
    );
    assert_eq!(
        dino_layout.get_by_name(&actor.properties, "DinoID2"),
        Some(&PropValue::UInt32(0x5566_7788))
    );
    assert_eq!(
        dino_layout.get_by_name(&actor.properties, "TamingTeamID"),
        Some(&PropValue::Int32(1_000_000_042))
    );
    assert_eq!(
        dino_layout.get_by_name(&actor.properties, "RequiredTameAffinity"),
        Some(&PropValue::Float(1_250.5))
    );
    assert_eq!(
        dino_layout.get_by_name(&actor.properties, "bIsFemale"),
        Some(&PropValue::Bool(true))
    );

    let status_layout = net.layouts.get("PrimalDinoStatusComponent").unwrap().clone();
    let sub = actor
        .subobjects
        .iter()
        .find(|s| s.guid == status_guid)
        .expect("status subobject");
    assert_eq!(
        status_layout.get_by_name(&sub.properties, "BaseCharacterLevel"),
        Some(&PropValue::Int32(78))
    );
    assert_eq!(
        status_layout.get_by_name(&sub.properties, "ExtraCharacterLevel"),
        Some(&PropValue::UInt16(12))
    );
    assert_eq!(
        status_layout.get_by_name(&sub.properties, "ReplicatedExperiencePoints"),
        Some(&PropValue::Float(34567.5))
    );
    assert_eq!(
        status_layout.get_by_name(&sub.properties, "CurrentStatusStates[2]"),
        Some(&PropValue::Int8(-4))
    );
    assert_eq!(
        status_layout.get_by_name(&sub.properties, "bAllowLevelUps"),
        Some(&PropValue::Bool(true))
    );
}

#[test]
fn schema_sync_dropped_item_replicates_typed_properties() {
    let mut world = World::new();
    let drop = world.spawn_actor("DroppedItem", [10.0, 20.0, 30.0, 0.0, 0.0, 0.0]);
    set_str(&mut world, drop, "DroppedByName", "Survivor");
    set_f64(&mut world, drop, "DroppedItemDestructionTime", 12345.25);
    set_bool(&mut world, drop, "bAssignedToTribePickupOnly", true);
    set_i32(&mut world, drop, "AssignedToTribeID", 4242);

    let mut net = DedicatedNetServer::new(HandshakeConfig::default());
    let guid = spawn_replicated_actor(&mut net, "DroppedItem");
    let mut world_to_guid = empty_guid_map();
    world_to_guid.insert(drop, guid);

    let written = sync_dropped_item_from_world(&mut net, &world, drop, guid, &world_to_guid);
    assert_eq!(written, 4, "dropped item typed props written");

    let layout = net.layouts.get("DroppedItem").unwrap().clone();
    let actor = net.actors.get(&guid).unwrap();
    assert_eq!(
        layout.get_by_name(&actor.properties, "DroppedByName"),
        Some(&PropValue::Str("Survivor".to_string()))
    );
    assert_eq!(
        layout.get_by_name(&actor.properties, "DroppedItemDestructionTime"),
        Some(&PropValue::Double(12345.25))
    );
    assert_eq!(
        layout.get_by_name(&actor.properties, "bAssignedToTribePickupOnly"),
        Some(&PropValue::Bool(true))
    );
    assert_eq!(
        layout.get_by_name(&actor.properties, "AssignedToTribeID"),
        Some(&PropValue::Int32(4242))
    );
}

#[test]
fn schema_sync_structure_overlays_cdo_defaults_and_world_overrides() {
    let mut world = World::new();
    let floor = world.spawn_actor("Floor_Wood_SM_New_C", [0.0; 6]);
    set_str(&mut world, floor, "OwnerName", "Builder");
    set_f32(&mut world, floor, "ReplicatedHealth", 1234.5);
    set_bool(&mut world, floor, "bIsFoundation", false);

    let box_obj = world.spawn_actor("PrimalStructureStorageBox_C", [5.0, 0.0, 0.0, 0.0, 0.0, 0.0]);

    let mut net = DedicatedNetServer::new(HandshakeConfig::default());
    let floor_guid = spawn_replicated_actor(&mut net, "PrimalStructure");
    let box_guid = spawn_replicated_actor(&mut net, "PrimalStructureItemContainer");
    let mut world_to_guid = empty_guid_map();
    world_to_guid.insert(floor, floor_guid);
    world_to_guid.insert(box_obj, box_guid);

    let cdo = CdoRegistry::new();
    let floor_written =
        sync_structure_with_cdo_defaults(&mut net, &world, &cdo, floor, floor_guid, &world_to_guid);
    assert!(floor_written >= 4, "floor props written: {floor_written}");

    let floor_layout = net.layouts.get("PrimalStructure").unwrap().clone();
    let floor_actor = net.actors.get(&floor_guid).unwrap();
    assert_eq!(
        floor_layout.get_by_name(&floor_actor.properties, "MaxHealth"),
        Some(&PropValue::Float(5_000.0)),
        "fallback wood floor CDO default fills MaxHealth"
    );
    assert_eq!(
        floor_layout.get_by_name(&floor_actor.properties, "ReplicatedHealth"),
        Some(&PropValue::Float(1234.5)),
        "live world health overrides CDO default"
    );
    assert_eq!(
        floor_layout.get_by_name(&floor_actor.properties, "bIsFoundation"),
        Some(&PropValue::Bool(false)),
        "live world foundation flag overrides CDO default"
    );
    assert_eq!(
        floor_layout.get_by_name(&floor_actor.properties, "OwnerName"),
        Some(&PropValue::Str("Builder".to_string()))
    );

    let box_written =
        sync_structure_with_cdo_defaults(&mut net, &world, &cdo, box_obj, box_guid, &world_to_guid);
    assert!(box_written >= 3, "storage box props written: {box_written}");
    let box_layout = net.layouts.get("PrimalStructureItemContainer").unwrap().clone();
    let box_actor = net.actors.get(&box_guid).unwrap();
    assert_eq!(
        box_layout.get_by_name(&box_actor.properties, "MaxItemCount"),
        Some(&PropValue::Int32(30)),
        "cooked/fallback structure CDO supplies container MaxItemCount"
    );
    assert_eq!(
        box_layout.get_by_name(&box_actor.properties, "MaxHealth"),
        Some(&PropValue::Float(1_600.0))
    );
    assert_eq!(
        box_layout.get_by_name(&box_actor.properties, "ReplicatedHealth"),
        Some(&PropValue::Float(1_600.0)),
        "CDO default fills ReplicatedHealth when world has no live value"
    );
}

use super::*;
use crate::rpc_structures::{StructureClientEvent as Event, StructureServerRpc as Rpc};
use ark_server_net::bitstream::{Rotator, Vec3};
use ark_server_net::control::HandshakeConfig;

fn hydrate(w: &World) -> LiveDispatchers {
    let mut live = LiveDispatchers::new();
    hydrate_live_dispatchers_from_world(w, &HashMap::new(), &HashMap::new(), &TribeRegistry::new(), &mut live);
    live
}

fn actor(w: &mut World, class: &str, sid: u32) -> ObjectId {
    let oid = w.spawn_actor(class, [100.0; 6]);
    set_u32(w, oid, "StructureID", sid);
    set_i32(w, oid, "TargetingTeam", 42);
    set_u32(w, oid, "OriginalPlacerPlayerID", 7);
    oid
}

fn dispatch(live: &mut LiveDispatchers, rpc: Rpc) -> Event {
    let mut events = live
        .structures
        .handle(rpc, &live.tribes, &mut live.structure_world, 10.0);
    assert_eq!(events.len(), 1);
    events.pop().unwrap()
}

fn replicated(w: &World, oid: ObjectId, class: &str) -> (DedicatedNetServer, NetworkGuid) {
    let mut net = DedicatedNetServer::new(HandshakeConfig::default());
    let guid = net
        .spawn_actor(class, NetworkGuid::DEFAULT, "Test", Vec3::ZERO, Rotator::ZERO)
        .unwrap();
    crate::schema_sync::sync_structure_with_cdo_defaults(
        &mut net,
        w,
        &crate::cdo_compiler::CdoRegistry::new(),
        oid,
        guid,
        &HashMap::new(),
    );
    (net, guid)
}
fn read(net: &DedicatedNetServer, guid: NetworkGuid, name: &str) -> Option<PropValue> {
    let actor = &net.actors[&guid];
    net.layouts[&actor.class_name]
        .get_by_name(&actor.properties, name)
        .cloned()
}

#[test]
fn lock_pin_and_activation_change_independently_and_preserve_fuel_and_owner() {
    let mut w = World::new();
    let oid = actor(&mut w, "StorageBox_Small_C", 99);
    set_bool(&mut w, oid, "bIsLocked", true);
    set_bool(&mut w, oid, "bIsPinLocked", true);
    set_u32(&mut w, oid, "CurrentPinCode", 0);
    set_str(&mut w, oid, "OriginalOwnerName", "First owner");
    set_str(&mut w, oid, "OwnerName", "Current owner");
    set_str(&mut w, oid, "BoxName", "Spare");
    set_bool(&mut w, oid, "bContainerActivated", true);
    set_bool(&mut w, oid, "bHasFuel", true);
    set_f64(&mut w, oid, "CurrentFuelTimeCache", 119.125);
    let mut live = hydrate(&w);
    let (mut net, guid) = replicated(&w, oid, "PrimalStructureItemContainer");
    let guids = HashMap::from([(oid, guid)]);
    for name in ["bIsLocked", "bIsPinLocked", "bHasFuel", "bContainerActivated"] {
        assert_eq!(read(&net, guid, name), Some(PropValue::Bool(true)), "{name}");
    }
    assert!(read(&net, guid, "CurrentPinCode").is_none());
    assert!(live.structure_world.structures[&99].is_pin_locked());
    let rejected = dispatch(
        &mut live,
        Rpc::SetPin {
            player_id: 8,
            structure_id: 99,
            pin: None,
        },
    );
    assert!(matches!(rejected, Event::Rejected { .. }));
    assert_eq!(flush_live_mutations_to_world(&mut w, &mut live).total(), 0);
    assert_eq!(live.structures.box_names[&99], "Spare");
    let rename = dispatch(
        &mut live,
        Rpc::Rename {
            player_id: 7,
            structure_id: 99,
            name: "Supplies".into(),
        },
    );
    sync_structure_change(&mut net, &live, &guids, &rename);
    assert_eq!(read(&net, guid, "BoxName"), Some(PropValue::Str("Supplies".into())));
    let clear = dispatch(
        &mut live,
        Rpc::SetPin {
            player_id: 7,
            structure_id: 99,
            pin: None,
        },
    );
    assert!(matches!(clear, Event::PinSet { .. }));
    sync_structure_change(&mut net, &live, &guids, &clear);
    assert_eq!(read(&net, guid, "bIsPinLocked"), Some(PropValue::Bool(false)));
    assert_eq!(read(&net, guid, "bIsLocked"), Some(PropValue::Bool(true)));
    let off = dispatch(
        &mut live,
        Rpc::ToggleActivation {
            player_id: 7,
            structure_id: 99,
            active: false,
        },
    );
    sync_structure_change(&mut net, &live, &guids, &off);
    assert_eq!(read(&net, guid, "bContainerActivated"), Some(PropValue::Bool(false)));
    assert_eq!(flush_live_mutations_to_world(&mut w, &mut live).structures_updated, 1);
    assert_eq!(flush_live_mutations_to_world(&mut w, &mut live).total(), 0);
    let (w, _) = World::load_save_bytes(&w.export_save_bytes()).unwrap();
    let mut live = hydrate(&w);
    let oid = live.structure_world_ids[&99];
    assert!(!live.structure_world.structures[&99].is_pin_locked());
    assert!(live.structure_locked[&99]);
    assert!(!live.structures.activated[&99]);
    assert_eq!(live.structures.box_names[&99], "Supplies");
    assert_eq!(live.structure_world.structures[&99].owner_name, "Current owner");
    assert_eq!(w.get_prop_str(oid, "OriginalOwnerName").as_deref(), Some("First owner"));
    assert_eq!(get_f64(&w, oid, "CurrentFuelTimeCache"), Some(119.125));
    assert_eq!(w.objects().get_bool(oid, w.names(), "bHasFuel"), Some(true));
    assert!(w.objects().find_property(oid, w.names(), "Health", 0).is_none());
    let unlock = dispatch(
        &mut live,
        Rpc::ToggleLock {
            player_id: 7,
            structure_id: 99,
            locked: false,
        },
    );
    sync_structure_change(&mut net, &live, &guids, &unlock);
    assert_eq!(read(&net, guid, "bIsLocked"), Some(PropValue::Bool(false)));
    assert!(matches!(
        dispatch(
            &mut live,
            Rpc::ToggleLock {
                player_id: 7,
                structure_id: 99,
                locked: true
            }
        ),
        Event::LockToggled { .. }
    ));
}

#[test]
fn co_located_beds_keep_spawn_identity_name_and_absolute_deadline() {
    let mut w = World::new();
    let a = actor(&mut w, "SimpleBed_C", 40);
    let b = actor(&mut w, "SimpleBed_C", 41);
    set_i32(&mut w, a, "BedID", 41);
    set_i32(&mut w, b, "BedID", 52);
    set_u32(&mut w, a, "LinkedPlayerID", 17);
    set_str(&mut w, a, "BedName", "East");
    set_str(&mut w, a, "OwnerName", "Owner");
    set_f64(&mut w, a, "NextAllowedUseTime", 123456.123456789);
    let mut live = hydrate(&w);
    assert_eq!(live.structures.bed_for_spawn_point(41), Some(40));
    assert_eq!(live.structures.bed_for_spawn_point(40), None);
    let travel = || Rpc::RequestFastTravelToPoint {
        player_id: 7,
        player_team: 42,
        from_spawn_point: 41,
        to_spawn_point: 52,
        at_time: 150000.0,
    };
    live.structures.bed_ids.insert(41, 41);
    assert_eq!(live.structures.bed_for_spawn_point(41), None);
    assert!(spawn_point_info_value(&live, 40).is_none());
    assert!(matches!(dispatch(&mut live, travel()), Event::Rejected { .. }));
    live.structures.bed_ids.insert(41, 52);
    assert_eq!(live.structures.beds[&40].owner, 17);
    let PropValue::Struct(fields) = spawn_point_info_value(&live, 40).unwrap() else {
        panic!()
    };
    assert_eq!(fields[0], PropValue::Int32(41));
    assert_eq!(fields[1], PropValue::Str("East".into()));
    assert_eq!(fields[5], PropValue::Double(123456.123456789));
    assert_eq!(fields[6], PropValue::Bool(false));
    let (mut net, guid) = replicated(&w, a, "PrimalStructureBed");
    let guids = HashMap::from([(a, guid)]);
    assert_eq!(read(&net, guid, "NextAllowedUseTime"), Some(fields[5].clone()));
    let respawn = |at_time| Rpc::BedRespawn {
        player_id: 17,
        structure_id: 40,
        player_team: 42,
        at_time,
    };
    assert!(matches!(dispatch(&mut live, respawn(123456.0)), Event::Rejected { .. }));
    let event = dispatch(&mut live, respawn(123457.875));
    assert!(matches!(event, Event::BedSpawnAllowed { .. }));
    sync_structure_change(&mut net, &live, &guids, &event);
    let deadline = 123457.875 + live.structures.beds[&40].cooldown_secs();
    assert_eq!(
        read(&net, guid, "NextAllowedUseTime"),
        Some(PropValue::Double(deadline))
    );
    let rename = |player_id| Rpc::NotifyEditText {
        player_id,
        structure_id: Some(40),
        extra_id1: 0,
        extra_id2: 0,
        text: "North".into(),
    };
    assert!(matches!(dispatch(&mut live, rename(8)), Event::Rejected { .. }));
    let event = dispatch(&mut live, rename(7));
    sync_structure_change(&mut net, &live, &guids, &event);
    assert_eq!(read(&net, guid, "BedName"), Some(PropValue::Str("North".into())));
    assert_eq!(flush_live_mutations_to_world(&mut w, &mut live).structures_updated, 1);
    let (w, _) = World::load_save_bytes(&w.export_save_bytes()).unwrap();
    let mut live = hydrate(&w);
    assert_eq!(live.structures.beds[&40].name, "North");
    assert_eq!(live.structure_world.structures[&40].owner_name, "Owner");
    assert_eq!(live.structures.beds[&40].next_allowed_use_time, deadline);
    assert_eq!(live.structures.beds[&41].next_allowed_use_time, 0.0);
    assert!(matches!(
        dispatch(&mut live, respawn(deadline - 1.0)),
        Event::Rejected { .. }
    ));
    assert!(matches!(
        dispatch(&mut live, respawn(deadline + 1.0)),
        Event::BedSpawnAllowed { .. }
    ));
    assert!(matches!(
        dispatch(&mut live, travel()),
        Event::FastTravelCompleted { from: 40, to: 41, .. }
    ));
}

#[test]
fn placed_link_survives_reindex_and_pickup_clears_the_last_neighbor() {
    let mut w = World::new();
    let first = actor(&mut w, "Floor_Wood_C", 88);
    let parent = actor(&mut w, "Floor_Wood_C", 90);
    let mut live = hydrate(&w);
    let mut child = live.structure_world.structures[&90].clone();
    child.id = 700;
    let place = dispatch(
        &mut live,
        Rpc::Place {
            structure: Box::new(child),
            link_to: Some(90),
            is_ceiling: false,
        },
    );
    assert!(matches!(place, Event::Placed { .. }), "{place:?}");
    let (mut net, guid) = replicated(&w, parent, "PrimalStructure");
    let guids = HashMap::from([(parent, guid)]);
    assert_eq!(
        sync_structure_change(&mut net, &live, &guids, &place),
        vec![(guid, PropValue::Array(vec![PropValue::UInt32(700)]))]
    );
    assert!(sync_structure_change(&mut net, &live, &guids, &place).is_empty());
    assert_eq!(
        read(&net, guid, "LinkedStructuresID"),
        Some(PropValue::Array(vec![PropValue::UInt32(700)]))
    );
    w.destroy(first);
    let result = flush_live_mutations_to_world(&mut w, &mut live);
    assert_eq!(result.structure_link_write_failures, 0);
    assert_eq!(result.structures_spawned, 1);
    assert_eq!(result.structures_updated, 1);
    w.flush_pending_kill();
    let (mut w, _) = World::load_save_bytes(&w.export_save_bytes()).unwrap();
    let mut live = hydrate(&w);
    assert_eq!(live.structure_world.structures[&90].linked_structures, [700]);
    assert_eq!(live.structure_world.structures[&700].linked_structures, [90]);
    live.structures.always_allow_pickup = true;
    let pickup = dispatch(
        &mut live,
        Rpc::Pickup {
            player_id: 7,
            structure_id: 700,
            at_time: 0.0,
        },
    );
    assert!(matches!(pickup, Event::PickedUp { .. }), "{pickup:?}");
    let guids = HashMap::from([(live.structure_world_ids[&90], guid)]);
    assert_eq!(
        sync_structure_change(&mut net, &live, &guids, &pickup),
        vec![(guid, PropValue::Array(vec![]))]
    );
    assert_eq!(read(&net, guid, "LinkedStructuresID"), Some(PropValue::Array(vec![])));
    flush_live_mutations_to_world(&mut w, &mut live);
    w.flush_pending_kill();
    let (w, _) = World::load_save_bytes(&w.export_save_bytes()).unwrap();
    let live = hydrate(&w);
    assert!(live.structure_world.structures[&90].linked_structures.is_empty());
    assert!(!live.structure_world.structures.contains_key(&700));
}

#[test]
fn saved_off_generator_stays_off_and_inventory_changes_reach_power_and_actor() {
    let mut world = World::new();
    let gen_oid = actor(&mut world, "ElectricGenerator_C", 93);
    set_bool(&mut world, gen_oid, "bContainerActivated", false);
    let inv = world
        .spawn_component(gen_oid, "PrimalInventoryBP_ElectricGenerator_C", "Inventory")
        .unwrap();
    let mut live = hydrate(&world);
    assert!(!live.structures.activated[&93]);
    assert!(!live.structures.powered_structures.contains(&93));
    let (mut net, guid) = replicated(&world, gen_oid, "PrimalStructureItemContainer");
    let guids = HashMap::from([(gen_oid, guid)]);
    live.container_inventories
        .get_mut(&inv)
        .unwrap()
        .inv
        .items
        .push(PrimalItem::resource(945, "PrimalItemResource_Gasoline_C", 2, 100, 1.0));
    live.tick_all_subsystems(&mut world, 1.0, 100.0, &[]);
    assert!(!live.structures.powered_structures.contains(&93));
    replicate_fuel(&mut net, &live, &guids);
    assert_eq!(read(&net, guid, "bHasFuel"), Some(PropValue::Bool(true)));
    let on = dispatch(
        &mut live,
        Rpc::ToggleActivation {
            player_id: 7,
            structure_id: 93,
            active: true,
        },
    );
    assert!(matches!(on, Event::ActivationToggled { .. }));
    live.tick_all_subsystems(&mut world, 1.0, 101.0, &[]);
    assert!(live.structures.powered_structures.contains(&93));
    let remaining = live.structures.power_network.nodes[&93].gasoline;
    assert!(remaining > 1.0 && remaining < 2.0);
    live.tick_all_subsystems(&mut world, 1.0, 102.0, &[]);
    assert!(live.structures.power_network.nodes[&93].gasoline < remaining);
    flush_live_mutations_to_world(&mut world, &mut live);
    assert_eq!(world.objects().get_bool(gen_oid, world.names(), "bHasFuel"), Some(true));
    let items = &mut live.container_inventories.get_mut(&inv).unwrap().inv.items;
    items.clear();
    items.push(PrimalItem::resource(
        947,
        "PrimalItemResource_GasolineCan_C",
        3,
        100,
        1.0,
    ));
    live.tick_all_subsystems(&mut world, 1.0, 103.0, &[]);
    replicate_fuel(&mut net, &live, &guids);
    assert!(!live.structures.powered_structures.contains(&93));
    assert_eq!(read(&net, guid, "bHasFuel"), Some(PropValue::Bool(false)));
    flush_live_mutations_to_world(&mut world, &mut live);
    let (world, _) = World::load_save_bytes(&world.export_save_bytes()).unwrap();
    let live = hydrate(&world);
    assert!(!live.structures.powered_structures.contains(&93));
    assert_eq!(
        world
            .objects()
            .get_bool(live.structure_world_ids[&93], world.names(), "bHasFuel"),
        Some(false)
    );
}

#[test]
fn repeated_save_records_share_one_bed_and_mutations_do_not_resurrect_it() {
    let mut w = World::new();
    let bed = actor(&mut w, "SimpleBed_C", 100);
    set_i32(&mut w, bed, "BedID", 710);
    let mut save = w.export_save();
    save.objects[0].guid = [1; 16];
    save.objects.push(save.objects[0].clone());
    let (mut w, _) = World::load_save_bytes(&ark_save::write(&save)).unwrap();
    let mut live = hydrate(&w);
    assert_eq!(live.structures.beds.len(), 1);
    assert_eq!(live.structures.bed_for_spawn_point(710), Some(100));
    let rename = dispatch(
        &mut live,
        Rpc::Rename {
            player_id: 7,
            structure_id: 100,
            name: "Home".into(),
        },
    );
    assert!(matches!(rename, Event::Renamed { .. }));
    flush_live_mutations_to_world(&mut w, &mut live);
    let (mut w, _) = World::load_save_bytes(&w.export_save_bytes()).unwrap();
    assert_eq!(w.objects().iter_ids().count(), 2);
    for oid in w.objects().iter_ids() {
        assert_eq!(w.get_prop_str(oid, "BedName").as_deref(), Some("Home"));
    }
    let mut live = hydrate(&w);
    live.structures.always_allow_pickup = true;
    assert!(matches!(
        dispatch(
            &mut live,
            Rpc::Pickup {
                player_id: 7,
                structure_id: 100,
                at_time: 1.0
            }
        ),
        Event::PickedUp { .. }
    ));
    flush_live_mutations_to_world(&mut w, &mut live);
    w.flush_pending_kill();
    let (w, _) = World::load_save_bytes(&w.export_save_bytes()).unwrap();
    assert!(hydrate(&w).structures.beds.is_empty());

    // Coincident path and location with a different GUID is a collision,
    // not another copy. No arbitrary winner for its duplicate spawn point.
    save.objects[1].guid = [2; 16];
    let (w, _) = World::load_save_bytes(&ark_save::write(&save)).unwrap();
    let live = hydrate(&w);
    assert_eq!(live.structures.beds.len(), 2);
    assert!(live.structures.bed_for_spawn_point(710).is_none());
}

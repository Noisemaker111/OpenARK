use ark_server::live_world_sync::{flush_live_mutations_to_world, hydrate_live_dispatchers_from_world};
use ark_server::net_bridge::LiveDispatchers;
use ark_world::World;
use ark_world::store::{ObjectDesc, SavedObjRef};
use std::collections::HashMap;
use ue_archive::tagged::{Property, Tag};

fn hydrate(world: &World) -> LiveDispatchers {
    let mut live = LiveDispatchers::new();
    hydrate_live_dispatchers_from_world(
        world,
        &Default::default(),
        &Default::default(),
        &Default::default(),
        &mut live,
    );
    live
}

#[test]
fn links_follow_duplicate_object_references_across_runtime_id_reassignment() {
    let mut world = World::new();
    let names = world.names_mut();
    let floor = names.intern("Thatch_Floor_C");
    let wall = names.intern("Thatch_Wall_Small_C");
    let name = names.intern("FloorInstance");
    let mut source = ObjectDesc::actor(wall, names.intern("WallInstance"), [0.; 6]);
    source.save_index = Some(0);
    // Target the duplicate first, then a different object with the same
    // path and transform. The indices address save records, not actors.
    let value: Vec<_> = [2_i32, 0, 3, 0, 2].into_iter().flat_map(i32::to_le_bytes).collect();
    source.properties.push(Property {
        name: names.intern("LinkedStructures"),
        ty: names.intern("ArrayProperty"),
        size: value.len() as i32,
        index: 0,
        tag: Tag::Array(names.intern("ObjectProperty")),
        value,
    });
    let names = names.clone();
    let source = world.objects_mut().insert(&names, source);
    let mut insert = |index, guid| {
        let mut desc = ObjectDesc::actor(floor, name, [1.; 6]);
        desc.guid = [guid; 16];
        desc.save_index = Some(index);
        world.objects_mut().insert(&names, desc)
    };
    let first = insert(1, 1);
    let second = insert(2, 2);
    let alias = insert(3, 1);
    let check = |world: &World| {
        let live = hydrate(world);
        let by_object: HashMap<_, _> = live.structure_world_ids.iter().map(|(&sid, &oid)| (oid, sid)).collect();
        assert_eq!(by_object.len(), 3);
        assert!(!by_object.contains_key(&alias));
        let links = &live.structure_world.structures[&by_object[&source]].linked_structures;
        assert_eq!(links, &[by_object[&first], by_object[&second]]);
        by_object[&first]
    };
    let old = check(&world);
    // A later saved actor reserves the ID previously assigned to the first.
    let name = world.names_mut().intern("StructureID");
    let ty = world.names_mut().intern("UInt32Property");
    world.objects_mut().set_property(
        second,
        Property {
            name,
            ty,
            size: 4,
            index: 0,
            tag: Tag::None,
            value: old.to_le_bytes().to_vec(),
        },
    );
    assert_ne!(check(&world), old);
}

#[test]
#[ignore = "supply a private stock .ark via OPENARK_STRUCTURE_SAVE"]
fn stock_structures() {
    let bytes = std::fs::read(std::env::var_os("OPENARK_STRUCTURE_SAVE").unwrap()).unwrap();
    let (mut w, _) = World::load_save_bytes(&bytes).unwrap();
    let mut live = hydrate(&w);

    // Resolve the save references independently through the store, not
    // through location or the runtime's structure-link decoder.
    let mut by_object: HashMap<_, _> = live.structure_world_ids.iter().map(|(&sid, &oid)| (oid, sid)).collect();
    assert_eq!(by_object.len(), live.structure_world_ids.len());
    // Check every backing record, including links to and from aliases. The
    // save can store different indices for the same GUID, class and path.
    let store = w.objects();
    let identity = |oid| {
        let guid = store.guid_of(oid).filter(|g| *g != [0; 16])?;
        let path = store.full_name(oid, w.names()).filter(|p| !p.is_empty())?;
        Some((guid, store.class_of(oid)?, path.to_ascii_lowercase()))
    };
    let mut represented = HashMap::new();
    for (&oid, &sid) in &by_object {
        if let Some(key) = identity(oid) {
            assert!(represented.insert(key, sid).is_none());
        }
    }
    for oid in store.iter_ids().filter(|&oid| store.is_active(oid)) {
        if let Some(&sid) = identity(oid).and_then(|key| represented.get(&key)) {
            by_object.insert(oid, sid);
        }
    }
    let mut linked = 0;
    for (&oid, &sid) in &by_object {
        let refs = match store.find_property(oid, w.names(), "LinkedStructures", 0) {
            None => Vec::new(),
            Some(_) => store
                .get_obj_ref_array(oid, w.names(), "LinkedStructures")
                .expect("invalid saved links"),
        };
        let expected: Vec<_> = refs
            .into_iter()
            .filter_map(|r| {
                let SavedObjRef::Index(i) = r else {
                    panic!("external link without local identity")
                };
                if i < 0 {
                    return None;
                }
                let target = store.resolve_save_index(i).expect("missing saved target");
                Some(by_object[&target])
            })
            .collect();
        assert_eq!(expected, live.structure_world.structures[&sid].linked_structures);
        linked += expected.len();
    }
    assert!(linked > 0);
    // Count all backing records independently. TheIsland has duplicate
    // records per bed as well as distinct beds at the same location.
    let mut records = 0;
    let mut deadlines = 0;
    for oid in w.objects().iter_ids() {
        let Some(point) = w.objects().get_i32(oid, w.names(), "BedID") else {
            continue;
        };
        let Some(sid) = live.structures.bed_for_spawn_point(point) else {
            panic!("unresolved or ambiguous saved bed")
        };
        let canonical = live.structure_world_ids[&sid];
        assert_eq!(w.objects().guid_of(oid), w.objects().guid_of(canonical));
        assert_eq!(
            w.objects().full_name(oid, w.names()),
            w.objects().full_name(canonical, w.names())
        );
        if let Some(p) = w.objects().find_property(oid, w.names(), "NextAllowedUseTime", 0) {
            let expected = f64::from_le_bytes(w.objects().property_bytes(&p).try_into().unwrap());
            assert_eq!(expected, live.structures.beds[&sid].next_allowed_use_time);
            deadlines += 1;
        }
        records += 1;
    }
    assert!(records >= live.structures.beds.len());
    let mut timed = 0;
    for (&sid, bed) in &live.structures.beds {
        let id = live.structure_world_ids[&sid];
        let point = w.objects().get_i32(id, w.names(), "BedID").unwrap();
        assert_eq!(live.structures.spawn_point_id(sid), Some(point));
        assert_eq!(live.structures.bed_for_spawn_point(point), Some(sid));
        if let Some(p) = w.objects().find_property(id, w.names(), "NextAllowedUseTime", 0) {
            let expected = f64::from_le_bytes(w.objects().property_bytes(&p).try_into().unwrap());
            assert_eq!(expected, bed.next_allowed_use_time);
            timed += 1;
        }
    }
    assert!(timed > 0);
    eprintln!(
        "Checked {linked} resolved links across {} records of {} actors, {} beds from {records} records, {timed} cooldowns from {deadlines} records",
        by_object.len(),
        live.structure_world_ids.len(),
        live.structures.beds.len()
    );
    assert_eq!(flush_live_mutations_to_world(&mut w, &mut live).total(), 0);
    assert!(w.export_save_bytes() == bytes);
}

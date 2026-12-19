use ark_server::live_world_sync::{flush_live_mutations_to_world, hydrate_live_dispatchers_from_world};
use ark_server::net_bridge::LiveDispatchers;
use ark_world::World;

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
#[ignore = "supply a private stock .ark via OPENARK_STRUCTURE_SAVE"]
fn stock_structures() {
    let bytes = std::fs::read(std::env::var_os("OPENARK_STRUCTURE_SAVE").unwrap()).unwrap();
    let (mut w, _) = World::load_save_bytes(&bytes).unwrap();
    let mut live = hydrate(&w);

    // Resolve the save references independently through the store, not
    // through location or the runtime's structure-link decoder.
    let by_object: std::collections::HashMap<_, _> =
        live.structure_world_ids.iter().map(|(&sid, &oid)| (oid, sid)).collect();
    assert_eq!(by_object.len(), live.structure_world_ids.len());
    let mut linked = 0;
    for (&sid, &oid) in &live.structure_world_ids {
        let Some(refs) = w.objects().get_obj_ref_array(oid, w.names(), "LinkedStructures") else {
            continue;
        };
        let expected: Vec<_> = refs
            .into_iter()
            .filter_map(|r| {
                let ark_world::store::SavedObjRef::Index(i) = r else {
                    return None;
                };
                by_object.get(&w.objects().resolve_save_index(i)?).copied()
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
        "Checked {linked} resolved links, {} beds from {records} records, {timed} cooldowns from {deadlines} records",
        live.structures.beds.len()
    );
    assert_eq!(flush_live_mutations_to_world(&mut w, &mut live).total(), 0);
    assert!(w.export_save_bytes() == bytes);
}

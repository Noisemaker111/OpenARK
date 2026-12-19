use super::*;
use ark_server::gameplay_world::GameplayWorld;
use ark_server_net::netguid::NetworkGuid;
use std::{fs, process::Command};

fn join(g: &mut GameplayWorld, w: &mut World, c: u32) {
    g.spawn_player_for_connection(
        w,
        c,
        PLAYER_DATA_ID,
        "RoundTripSurvivor".into(),
        NetworkGuid(100 + c),
        NetworkGuid(200 + c),
        [123., 456., 98.],
    );
}

fn save(dir: &Path, g: &mut GameplayWorld, w: &mut World) {
    g.persist_all_players(w, "TheIsland");
    assert_eq!(g.write_profiles_to_dir(dir).unwrap(), 2);
    fs::write(dir.join("TheIsland.ark"), w.export_save_bytes()).unwrap();
}

fn inventory(w: &World, live: &LiveDispatchers, id: u64, owner: &str, qty: u32) -> ObjectId {
    let item = find_by_item_net_id(w, id).unwrap();
    assert_eq!(
        w.objects()
            .iter_ids()
            .filter(|&i| w.objects().is_active(i)
                && w.objects()
                    .get_item_net_id(i, w.names())
                    .is_some_and(|(a, b)| ark_server::net_bridge::combine_item_id(a, b) == id))
            .count(),
        1
    );
    let inv = owner_inv_of(w, item).unwrap();
    let parent = w.objects().outer_of(inv).unwrap();
    assert_eq!(w.names().resolve(w.objects().class_of(parent).unwrap()), owner);
    let stacks: Vec<_> = live
        .container_inventories
        .iter()
        .flat_map(|(key, v)| {
            v.inv
                .items
                .iter()
                .chain(&v.inv.equipped)
                .filter(move |i| i.id == id)
                .map(move |i| (*key, i.quantity))
        })
        .collect();
    println!("item={id} owner={owner} stacks={stacks:?}");
    assert_eq!(
        w.objects().get_u32(item, w.names(), "ItemQuantity"),
        Some(qty),
        "wrong stack quantity"
    );
    assert_eq!(stacks, vec![(inv, qty)]);
    inv
}

fn stage(dir: &Path, phase: &str) {
    let (mut w, _) = World::load_save_bytes(&fs::read(dir.join("TheIsland.ark")).unwrap()).unwrap();
    let mut g = GameplayWorld::new(Default::default());
    assert_eq!(g.load_profiles_and_tribes(dir), (1, 1));
    g.hydrate_from_world(&mut w, 15.);
    let saved = g.find_saved_player(&w, PLAYER_DATA_ID).unwrap();
    assert_eq!(saved.player_data_id, Some(PLAYER_DATA_ID));
    let pawn = saved.existing_pawn_id.unwrap();
    let c = if phase == "move" { 2 } else { 3 };
    join(&mut g, &mut w, c);
    let p = &g.players[&c];
    println!(
        "pid={} phase={phase} survivor={} tribe={} pawn={pawn:?}",
        std::process::id(),
        p.steam_id,
        p.targeting_team
    );
    assert_eq!(p.world_pawn_id, pawn);
    assert_eq!(p.targeting_team, TRIBE_ID);
    assert_eq!(
        g.tribe_files[&TRIBE_ID].members_player_names(),
        vec!["RoundTripSurvivor"]
    );
    assert_eq!(p.movement.location.x, 123.);
    let mut live = LiveDispatchers::new();
    hydrate_live_dispatchers_from_world(&w, &g.profiles, &g.tribe_files, &g.tribes, &mut live);
    let small = "StorageBox_Small_C";
    let large = "StorageBox_Large_C";
    let a = inventory(&w, &live, CROSSBOW_ID, small, 1);
    let b = inventory(&w, &live, STONE_B_ID, large, 33);
    assert_eq!(
        read_indexed_u16(&w, find_by_item_net_id(&w, CROSSBOW_ID).unwrap(), "ItemStatValues", 2),
        Some(1234)
    );
    inventory(
        &w,
        &live,
        BERRY_ID,
        if c == 2 { small } else { large },
        if phase == "wrong" { 8 } else { 7 },
    );
    if phase == "move" {
        let mut source = live.container_inventories.remove(&a).unwrap();
        let destination = live.container_inventories.get_mut(&b).unwrap();
        assert_eq!(source.transfer_quantity_to(destination, BERRY_ID, 7).unwrap(), 7);
        assert!(source.find_item(BERRY_ID).is_none());
        assert_eq!(destination.find_item(BERRY_ID).unwrap().quantity, 7);
        live.container_inventories.insert(a, source);
        flush_live_mutations_to_world(&mut w, &mut live);
        save(dir, &mut g, &mut w);
    }
}

#[test]
fn cold_rejoin() {
    let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../target/continuity");
    if let Some(dir) = std::env::var_os("OPENARK_CONTINUITY_CHILD") {
        let dir = PathBuf::from(dir).canonicalize().unwrap();
        assert!(dir.starts_with(base.canonicalize().unwrap()));
        assert!(matches!(dir.file_name().unwrap().to_str(), Some("first" | "repeat")));
        stage(&dir, &std::env::var("OPENARK_CONTINUITY_PHASE").unwrap());
        return;
    }
    let root = base.join(format!(
        "{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let fixture = root.join("fixture");
    fs::create_dir_all(&fixture).unwrap();
    let (mut w, _) = build_fixture();
    let mut g = GameplayWorld::new(Default::default());
    join(&mut g, &mut w, 1);
    g.next_tribe_id = TRIBE_ID;
    g.create_tribe(&mut w, 1, "RoundTripTribe", "TheIsland").unwrap();
    save(&fixture, &mut g, &mut w);
    let source: Vec<_> = fs::read_dir(&fixture)
        .unwrap()
        .map(|e| {
            let e = e.unwrap();
            (e.file_name(), fs::read(e.path()).unwrap())
        })
        .collect();
    println!("evidence {}", root.display());
    for trial in ["first", "repeat"] {
        let dir = root.join(trial);
        fs::create_dir(&dir).unwrap();
        for (file, bytes) in &source {
            fs::copy(fixture.join(file), dir.join(file)).unwrap();
            assert_eq!(fs::read(dir.join(file)).unwrap(), *bytes);
        }
        for phase in ["move", "rejoin", "wrong"] {
            let out = Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "continuity::cold_rejoin", "--nocapture"])
                .env("OPENARK_CONTINUITY_CHILD", &dir)
                .env("OPENARK_CONTINUITY_PHASE", phase)
                .output()
                .unwrap();
            let log = format!(
                "{}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
            fs::write(root.join(format!("{trial}-{phase}.log")), &log).unwrap();
            for (name, bytes) in &source {
                assert_eq!(fs::read(fixture.join(name)).unwrap(), *bytes);
            }
            assert!(log.contains("survivor="), "{log}");
            if phase == "wrong" {
                assert!(!out.status.success() && log.contains("wrong stack quantity"), "{log}");
            } else {
                assert!(out.status.success(), "{log}");
                println!("{log}");
            }
        }
    }
}

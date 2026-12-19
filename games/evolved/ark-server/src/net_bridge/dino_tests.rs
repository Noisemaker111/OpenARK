use super::*;
use crate::gameplay_world::GameplayWorld;
use ark_server_net::server::ClientSession;

fn runtime() -> NetworkRuntime {
    let mut srv = NetworkRuntime::bind(
        "127.0.0.1",
        0,
        0,
        0,
        false,
        String::new(),
        "Creature replication".into(),
        "TheIsland".into(),
        "/Game/Maps/TheIslandSubMaps/TheIsland".into(),
        None,
        10,
        true,
        false,
        &[],
    )
    .unwrap();
    for cid in [1, 2] {
        srv.udp
            .net
            .clients
            .insert(cid, ClientSession::new(cid, "127.0.0.1:0".parse().unwrap(), 1));
    }
    srv
}

// Values committed by send_properties, after per-connection lifetime conditions.
fn sent(srv: &NetworkRuntime, cid: u32, id: ObjectId, field: &str) -> PropValue {
    let net = &srv.udp.net;
    let client = &net.clients[&cid];
    let guid = srv.world_to_net_guid[&id];
    let channel = &client.actor_channels[&guid];
    if let Some(value) = net.layouts["Dino_Character_BP_C"].get_by_name(&channel.rep_state.values, field) {
        return value.clone();
    }
    let sub = &client.subobject_rep_states[&srv.world_to_status_guid[&id]];
    net.layouts["PrimalCharacterStatusComponent"]
        .get_by_name(&sub.values, field)
        .unwrap()
        .clone()
}

#[test]
fn dino_channels_follow_taming_riding_and_dismount() {
    use crate::mounted_movement::MountedMoveState;
    use ark_movement::types::MovementMode;

    use ark_server_net::actor_channel::{ActorBunchBlock, ActorChannel};
    use ark_server_net::netguid::{NetGuidCache, PackageMapClient};
    use ark_server_net::packet::NetConnection;
    use ark_server_net::stock_layouts::PRIMAL_CHARACTER_STATUS_COMPONENT as STATUS;
    use std::sync::LazyLock;

    let mut srv = runtime();
    let mut world = World::new();
    let id = world.spawn_actor("Argent_Character_BP_C", [100.0, 0.0, 98.0, 0.0, 0.0, 0.0]);
    let sid = world
        .spawn_component(
            id,
            "DinoCharacterStatusComponent_BP_Argent_C",
            "DinoCharacterStatus_BP_Argent_C1",
        )
        .unwrap();
    let mut gp = GameplayWorld::new(ark_gameplay::ServerRules::default());
    gp.hydrate_from_world(&mut world, 15.0);
    let player = srv
        .spawn_stock_post_join_player(&PostJoinPlayerConfig {
            connection_id: 1,
            steam_id: 1,
            player_id: 1,
            player_name: "Rider".into(),
            tribe_name: String::new(),
            targeting_team: 50_001,
            spawn_location: NetVec3::ZERO,
            spawn_rotation: NetRotator::ZERO,
            max_health: 100.0,
            current_health: 100.0,
            max_inventory_weight: 200.0,
            base_character_level: 1,
            include_unique_id: true,
        })
        .unwrap();
    srv.player_guids.insert(1, player);
    gp.spawn_player_for_connection(
        &mut world,
        1,
        1,
        "Rider".into(),
        player.player_controller,
        player.character,
        [0., 0., 98.],
    );
    gp.statuses.get_mut(&sid).unwrap().base_character_level = 23;
    srv.sync_nearby_world_actors(&world, &gp);
    let guid = srv.world_to_net_guid[&id];
    let status_guid = srv.world_to_status_guid[&id];
    srv.udp.net.replicate_actor_for_client(2, guid, 1.0).unwrap();
    // Decode what the observer actually receives on the same channel before
    // and after taming. The original wild status block carries the level only.
    static STATUS_LAYOUT: LazyLock<RepLayout> = LazyLock::new(|| STATUS.build_rep_layout());
    static STATUS_CACHE: LazyLock<ClassNetCache> = LazyLock::new(|| STATUS.build_class_net_cache());
    let mut receiver = NetConnection::new();
    let mut pm = PackageMapClient::new();
    let mut cache = NetGuidCache::new();
    let (layout, net_cache) = build_dino_net_class();
    let mut values = layout.default_values();
    let mut decode = |srv: &mut NetworkRuntime, now| {
        let mut fields = Vec::new();
        for (_, data) in srv.udp.net.clients.get_mut(&2).unwrap().conn.flush_net(now) {
            for bunch in receiver.received_packet(&data, now).unwrap().delivered_bunches {
                let packet = ActorChannel::process_bunch_with_subobjects(
                    &bunch,
                    guid,
                    &layout,
                    &net_cache,
                    &mut values,
                    &mut pm,
                    &mut cache,
                    |sub, _| (sub == status_guid).then_some((&*STATUS_LAYOUT, &*STATUS_CACHE)),
                )
                .unwrap();
                for block in packet.blocks {
                    if let ActorBunchBlock::Properties { target_guid, result } = block
                        && target_guid == status_guid
                    {
                        fields.extend(result.changed_properties);
                    }
                }
            }
        }
        (
            fields,
            layout.get_by_name(&values, "ReplicatedCurrentHealth").cloned().unwrap(),
        )
    };
    assert_eq!(decode(&mut srv, 1.).0, ["BaseCharacterLevel"]);
    assert_eq!(sent(&srv, 2, id, "BaseCharacterLevel"), PropValue::Int32(23));
    assert_eq!(
        sent(&srv, 2, id, "ReplicatedGlobalMaxStatusValues"),
        PropValue::Float(0.)
    );
    assert_eq!(sent(&srv, 2, id, "ReplicatedCurrentStatusValues"), PropValue::Float(0.));
    assert_eq!(sent(&srv, 2, id, "bAllowLevelUps"), PropValue::Bool(false));
    let st = gp.statuses.get_mut(&sid).unwrap();
    st.is_tamed = true;
    st.current_values[0] = 71.;
    st.current_values[2] = 12.;
    gp.dino_stubs.get_mut(&id).unwrap().is_tamed = true;
    gp.dino_saddles.insert(id, "PrimalItemArmor_ArgentavisSaddle_C".into());
    srv.set_class_vpaths(HashMap::from([(
        "primalitemarmor_argentavissaddle".into(),
        "/Game/PrimalEarth/CoreBlueprints/Items/Armor/Saddles/PrimalItemArmor_ArgentavisSaddle.uasset".into(),
    )]));
    srv.sync_dino_state_immediate(&world, &gp, id, None, 2.);
    srv.udp.net.replicate_actor_for_client(2, guid, 2.).unwrap();
    let (fields, health) = decode(&mut srv, 2.);
    assert_eq!(health, PropValue::Float(71.));
    assert!(fields.iter().any(|s| s == "ReplicatedGlobalCurrentStatusValues"));
    assert!(
        !fields
            .iter()
            .any(|s| s.starts_with("ReplicatedCurrentStatusValues") || s.starts_with("MaxStatusValues"))
    );
    assert_eq!(srv.world_to_status_guid[&id], status_guid);
    for field in ["ReplicatedCurrentHealth", "ReplicatedGlobalCurrentStatusValues"] {
        assert_eq!(sent(&srv, 2, id, field), PropValue::Float(71.));
    }
    assert_eq!(
        sent(&srv, 2, id, "ReplicatedGlobalCurrentStatusValues[2]"),
        PropValue::Float(12.)
    );
    assert_eq!(sent(&srv, 2, id, "bCheatForceTameRide"), PropValue::Bool(false));
    // An equipped saddle alone cannot opt an actor into passenger replication.
    assert_eq!(
        sent(&srv, 2, id, "SaddleItemClass"),
        PropValue::Object(NetworkGuid::INVALID)
    );

    let mut mount = MountedMoveState::new(
        MoveVec3::new(100., 0., 98.),
        ark_movement::math::Rotator::default(),
        200.,
        500.,
        true,
    );
    mount.movement.velocity = MoveVec3::new(70., -50., 35.);
    let p = gp.players.get_mut(&1).unwrap();
    p.mounted_dino = Some(id);
    p.mounted_state = Some(mount);
    srv.apply_dino_mount(1, guid, 3.);
    srv.sync_nearby_world_actors(&world, &gp);
    for cid in [1, 2] {
        srv.udp.net.replicate_actor_for_client(cid, guid, 3.1).unwrap();
        assert_eq!(sent(&srv, cid, id, "Rider"), PropValue::Object(player.character));
    }
    assert_eq!(sent(&srv, 1, id, "RemoteRole"), PropValue::Byte(2));
    assert_eq!(sent(&srv, 2, id, "RemoteRole"), PropValue::Byte(1));
    assert_ne!(sent(&srv, 1, id, "ReplicatedMovementMode"), PropValue::Byte(4));
    assert_eq!(sent(&srv, 2, id, "ReplicatedMovementMode"), PropValue::Byte(4));
    let PropValue::RepMovement(m) = sent(&srv, 2, id, "ReplicatedMovement") else {
        panic!("missing movement")
    };
    assert_eq!(m.linear_velocity, NetVec3::new(70., -50., 35.));
    gp.players
        .get_mut(&1)
        .unwrap()
        .mounted_state
        .as_mut()
        .unwrap()
        .movement
        .set_movement_mode(MovementMode::Falling, 0);
    srv.sync_nearby_world_actors(&world, &gp);
    srv.udp.net.replicate_actor_for_client(2, guid, 4.).unwrap();
    assert_eq!(sent(&srv, 2, id, "ReplicatedMovementMode"), PropValue::Byte(2));
    let p = gp.players.get_mut(&1).unwrap();
    p.mounted_dino = None;
    p.mounted_state = None;
    gp.dino_saddles.remove(&id);
    srv.apply_dino_dismount(1, guid);
    srv.sync_nearby_world_actors(&world, &gp);
    for cid in [1, 2] {
        srv.udp.net.replicate_actor_for_client(cid, guid, 5.).unwrap();
        for field in ["SaddleItemClass", "Rider", "Owner", "Controller"] {
            assert_eq!(sent(&srv, cid, id, field), PropValue::Object(NetworkGuid::INVALID));
        }
        assert_eq!(sent(&srv, cid, id, "ReplicatedMovementMode"), PropValue::Byte(1));
    }
    srv.a2s.stop();
}

#[test]
#[ignore = "ARK_DINO_SAVE, ARK_DINO_CONTENT and ARK_DINO_VIEW=x,y,z near a saddled passenger mount"]
fn saved_dino_values() {
    let root = PathBuf::from(std::env::var_os("ARK_DINO_CONTENT").unwrap());
    let save = PathBuf::from(std::env::var_os("ARK_DINO_SAVE").unwrap());
    let (mut world, _) = World::load_save_file(&save).unwrap();
    let mut vfs = ark_mods_runtime::vfs::VirtualFs::new();
    vfs.mount_base_dir(&root).unwrap();
    let paths: HashMap<_, _> = vfs
        .list_prefix("/Game/")
        .into_iter()
        .filter_map(|e| {
            let name = Path::new(&e.virtual_path);
            name.extension()?.eq_ignore_ascii_case("uasset").then(|| {
                (
                    name.file_stem().unwrap().to_string_lossy().to_lowercase(),
                    e.virtual_path.clone(),
                )
            })
        })
        .collect();
    let mut gp = GameplayWorld::new(ark_gameplay::ServerRules::default());
    gp.set_cdo_context(vec![root.clone()], vec![], paths.clone());
    gp.hydrate_from_world(&mut world, 15.0);
    let mut srv = runtime();
    srv.set_class_vpaths(paths);
    let view: Vec<f32> = std::env::var("ARK_DINO_VIEW")
        .unwrap()
        .split(',')
        .map(|s| s.parse().unwrap())
        .collect();
    gp.spawn_player_for_connection(
        &mut world,
        1,
        1,
        "Observer".into(),
        NetworkGuid(100),
        NetworkGuid(101),
        view.try_into().unwrap(),
    );
    srv.sync_nearby_world_actors(&world, &gp);
    let mut checked = 0;
    let mut keys = HashSet::new();
    let mut saddled = Vec::new();
    for (&id, &guid) in &srv.world_to_net_guid {
        let o = world.objects();
        let names = world.names();
        let (Some(a), Some(b)) = (o.get_u32(id, names, "DinoID1"), o.get_u32(id, names, "DinoID2")) else {
            continue;
        };
        let Some((sid, _, _)) = find_actor_status_subobject(&world, id) else {
            continue;
        };
        assert!(keys.insert((a, b)), "ambiguous dinosaur ID pair");
        let st = &gp.statuses[&sid];
        srv.udp.net.replicate_actor_for_client(2, guid, 1.).unwrap();
        let field = |key| sent(&srv, 2, id, key);
        assert_eq!(field("DinoID1"), PropValue::UInt32(a));
        assert_eq!(field("DinoID2"), PropValue::UInt32(b));
        assert_eq!(field("BaseCharacterLevel"), PropValue::Int32(st.base_character_level));
        assert_eq!(field("ReplicatedCurrentHealth"), PropValue::Float(st.current_values[0]));
        assert_eq!(field("ReplicatedCurrentStatusValues"), PropValue::Float(0.));
        let float = |key| match field(key) {
            PropValue::Float(f) => f,
            _ => panic!("{key}"),
        };
        let PropValue::Byte(mode) = field("ReplicatedMovementMode") else {
            panic!("mode")
        };
        println!(
            "creature {a} {b} {} {} {} {} {} {} {} {mode}",
            names.resolve(o.class_of(id).unwrap()),
            st.base_character_level,
            float("ReplicatedMaxHealth"),
            float("ReplicatedCurrentHealth"),
            float("ReplicatedMaxTorpor"),
            float("ReplicatedGlobalMaxStatusValues"),
            matches!(field("SaddleItemClass"),PropValue::Object(g) if g.is_valid())
        );
        if let PropValue::Object(saddle) = field("SaddleItemClass")
            && saddle.is_valid()
        {
            let class = &gp.dino_saddles[&id];
            assert!(
                srv.udp
                    .net
                    .guid_cache
                    .full_path(saddle)
                    .unwrap()
                    .ends_with(&format!(".{class}"))
            );
            saddled.push(id);
        }
        checked += 1;
    }
    assert!(checked > 0);
    assert!(!saddled.is_empty(), "choose a view with a saddled passenger mount");
    // The isolated in-memory world changes after the initial replication.
    for id in saddled {
        let guid = srv.world_to_net_guid[&id];
        let sid = find_actor_status_subobject(&world, id).unwrap().0;
        let original = sent(&srv, 2, id, "ReplicatedCurrentHealth");
        gp.dino_saddles.remove(&id);
        gp.statuses.get_mut(&sid).unwrap().current_values[0] *= 0.5;
        let damaged = gp.statuses[&sid].current_values[0];
        srv.sync_nearby_world_actors(&world, &gp);
        srv.udp.net.replicate_actor_for_client(2, guid, 2.).unwrap();
        assert_eq!(
            sent(&srv, 2, id, "SaddleItemClass"),
            PropValue::Object(NetworkGuid::INVALID)
        );
        assert_ne!(
            sent(&srv, 2, id, "ReplicatedCurrentHealth"),
            original,
            "stale pre-damage value"
        );
        assert_eq!(sent(&srv, 2, id, "ReplicatedCurrentHealth"), PropValue::Float(damaged));
        assert_eq!(
            sent(&srv, 2, id, "ReplicatedGlobalCurrentStatusValues"),
            PropValue::Float(damaged)
        );
    }
    srv.a2s.stop();
}

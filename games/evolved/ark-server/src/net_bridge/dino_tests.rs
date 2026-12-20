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
fn live_team_clocks_reach_new_viewers_without_resending_initial_only_dino_time() {
    let mut srv = runtime();
    let mut world = World::new();
    let at = [100., 0., 98., 0., 0., 0.];
    let tame = world.spawn_actor("Dodo_Character_BP_C", at);
    let floor = world.spawn_actor("Floor_Stone_C", at);
    let team = 50_123_i32;
    let name = world.names_mut().intern("TargetingTeam");
    let ty = world.names_mut().intern("IntProperty");
    for id in [tame, floor] {
        assert!(world.objects_mut().set_property(id, ue_archive::tagged::Property {
            name, ty, size: 4, index: 0, tag: ue_archive::tagged::Tag::None, value: team.to_le_bytes().to_vec(),
        }));
    }
    let mut gp = GameplayWorld::new(Default::default());
    gp.hydrate_from_world(&mut world, 15.);
    gp.spawn_player_for_connection(&mut world, 1, 1, "Tester".into(), NetworkGuid(2), NetworkGuid(4), [0.,0.,98.]);
    gp.players.get_mut(&1).unwrap().targeting_team = team;
    let clock = |srv: &mut NetworkRuntime, id, cid, at| {
        let guid = srv.world_to_net_guid[&id];
        let net = &mut srv.udp.net;
        net.replicate_actor_for_client(cid, guid, at).unwrap();
        let values = &net.clients[&cid].actor_channels[&guid].rep_state.values;
        net.layouts[&net.actors[&guid].class_name].get_by_name(values,"LastInAllyRangeTime").cloned().unwrap()
    };
    let tick = |world: &mut World, gp: &mut GameplayWorld, srv: &mut NetworkRuntime| {
        world.clock_mut().advance(0.03125);
        gp.tick_friendly_range(world);
        srv.sync_nearby_world_actors(world,gp);
        PropValue::Double(world.clock().world_time_seconds())
    };
    let first = tick(&mut world,&mut gp,&mut srv);
    assert_eq!(clock(&mut srv,tame,1,1.),first);
    assert_eq!(clock(&mut srv,floor,1,1.),first);
    let second = tick(&mut world,&mut gp,&mut srv);
    assert_ne!(first,second);
    assert_eq!(clock(&mut srv,tame,1,2.),first);
    assert_eq!(clock(&mut srv,tame,2,2.),second);
    assert_eq!(clock(&mut srv,floor,1,2.),second);
    srv.a2s.stop();
}

#[test]
fn sleeping_public_status_survives_wake_without_leaking_current_owner_values() {
    let mut srv = runtime();
    let net = &mut srv.udp.net;
    let pawn = net.spawn_actor("ShooterCharacter", srv.archetype_player_pawn, "Player", NetVec3::ZERO, NetRotator::ZERO).unwrap();
    net.actors.get_mut(&pawn).unwrap().meta.owner_connection = Some(1);
    let component = net.attach_subobject(pawn, "PrimalCharacterStatusComponent", srv.stock_guids.status_component_class,
        "PlayerCharacterStatus", true).unwrap();
    let mut status = ark_gameplay::status::CharacterStatus::new(
        ark_gameplay::status::StatusSpeciesDefaults::human_player(), [0; 12], false, &Default::default(),
    );
    for (now, asleep, hp) in [(1., true, 65.), (2., false, 95.)] {
        status.current_values[0] = hp;
        net.set_actor_property(pawn, "bIsSleeping", PropValue::Bool(asleep));
        survivor_status::stats(net, pawn, component, &status, survivor_status::SurvivorView::Connected { carried_weight: 12.5 });
        for viewer in [1, 2] {
            net.replicate_actor_for_client(viewer, pawn, now).unwrap();
            let shadow = &net.clients[&viewer].subobject_rep_states[&component];
            let read = |name| net.layouts["PrimalCharacterStatusComponent"].get_by_name(&shadow.values, name).cloned();
            assert_eq!(read("ReplicatedCurrentStatusValues"), Some(PropValue::Float(if viewer == 1 { hp } else { 0. })));
            assert_eq!(read("ReplicatedGlobalCurrentStatusValues"), Some(PropValue::Float(if viewer == 1 { 0. } else { 65. })));
        }
    }
    srv.shutdown();
}

#[test]
fn upload_deadline_requires_an_eligible_class_and_keeps_saved_precision() {
    let mut srv = runtime();
    let mut world = World::new();
    let id = world.spawn_actor("Example_Character_BP_C", [0.0; 6]);
    let created = 991260.9267537305_f64;
    let name = world.names_mut().intern("OriginalCreationTime");
    let ty = world.names_mut().intern("DoubleProperty");
    world.objects_mut().set_property(id, ue_archive::tagged::Property {
        name, ty, size: 8, index: 0, tag: ue_archive::tagged::Tag::None,
        value: created.to_le_bytes().to_vec(),
    });
    let net = &mut srv.udp.net;
    net.load_actor_defaults(
        "/Game/Prevented.Default__Example_C\tbPreventUploading\tBoolProperty\ttrue\n\
         /Game/Eligible.Default__Example_C\tbPreventUploading\tBoolProperty\tfalse"
    ).unwrap();
    for (package, layout, expected) in [
        ("/Game/Eligible", "Dino_Character_BP_C", created),
        ("/Game/Prevented", "Dino_Character_BP_C", 0.0),
        ("/Game/Unknown", "Dino_Character_BP_C", 0.0),
        ("/Game/Player", "ShooterCharacter", created),
    ] {
        let arch = net.guid_cache.register_class_and_archetype(package, "Example_C", Guid::ZERO).2;
        let guid = net.spawn_actor(layout, arch, package, NetVec3::ZERO, NetRotator::ZERO).unwrap();
        crate::schema_sync::seed_upload_time(net, &world, id, guid);
        assert_eq!(
            net.layouts[layout].get_by_name(&net.actors[&guid].properties, "UploadEarliestValidTime"),
            Some(&PropValue::Double(expected)), "{package}"
        );
    }
    srv.shutdown();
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
    gp.update_stasis_bubble(&mut world, &gp.build_unstasis_casters());
    assert!(gp.active_dinos.contains_key(&id));
    srv.sync_nearby_world_actors(&world, &gp);
    let guid = srv.world_to_net_guid[&id];
    let status_guid = srv.world_to_status_guid[&id];
    srv.udp.net.replicate_actor_for_client(2, guid, 1.0).unwrap();
    let PropValue::Object(ai) = sent(&srv, 2, id, "Controller") else { panic!("no controller") };
    assert!(ai.is_dynamic() && ai.is_valid() && ai != guid);
    assert!(!srv.udp.net.actors.contains_key(&ai));
    assert!(!srv.udp.net.clients[&2].actor_channels.contains_key(&ai));
    assert!(srv.udp.net.guid_cache.get(ai).is_none());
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
        ark_movement::CapsuleShape::default(),
        ark_movement::config::MovementConfig::default(),
        ark_movement::MovementMode::Flying,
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
        assert_eq!(sent(&srv, cid, id, "Controller"), PropValue::Object(player.player_controller));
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
        .set_movement_mode(MovementMode::Falling, 0, &ark_movement::AnalyticalWorld::default());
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
        assert_eq!(sent(&srv, cid, id, "Controller"), PropValue::Object(ai));
        for field in ["SaddleItemClass", "Rider", "Owner"] {
            assert_eq!(sent(&srv, cid, id, field), PropValue::Object(NetworkGuid::INVALID));
        }
        assert_eq!(sent(&srv, cid, id, "ReplicatedMovementMode"), PropValue::Byte(1));
    }
    gp.update_stasis_bubble(&mut world, &[]);
    assert!(!gp.active_dinos.contains_key(&id));
    srv.sync_nearby_world_actors(&world, &gp);
    srv.udp.net.replicate_actor_for_client(2, guid, 6.).unwrap();
    assert_eq!(sent(&srv, 2, id, "Controller"), PropValue::Object(NetworkGuid::INVALID));
    gp.update_stasis_bubble(&mut world, &gp.build_unstasis_casters());
    srv.sync_nearby_world_actors(&world, &gp);
    srv.udp.net.replicate_actor_for_client(2, guid, 7.).unwrap();
    let PropValue::Object(new_ai) = sent(&srv, 2, id, "Controller") else { panic!("no new controller") };
    assert!(new_ai.is_valid() && new_ai != ai);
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

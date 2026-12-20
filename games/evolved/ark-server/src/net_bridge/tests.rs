use super::*;
use ark_server_net::actor_channel::ActorChannel;
    use ark_server_net::bitstream::{NetName, Rotator, UniqueNetIdRepl, Vec3};
    use ark_server_net::control::ControlMessage;
    use ark_server_net::netguid::{NetGuidCache, PackageMapClient};
    use ark_server_net::packet::NetConnection;
    use ark_server_net::stock_layouts::{CHARACTER_MOVEMENT_COMPONENT, SHOOTER_PLAYER_CONTROLLER};
    use std::net::SocketAddr;

    #[test]
    fn net_bridge_wires_stock_world_singletons_post_join_and_inbound_rpcs() {
        let mut srv = NetworkRuntime::bind(
            "127.0.0.1",
            0,
            0,
            0,
            false,
            String::new(),
            "OpenARK NetBridge Test".into(),
            "TheIsland".into(),
            "/Game/Maps/TheIslandSubMaps/TheIsland".into(),
            None,
            10,
            true,
            false,
            &[],
        )
        .expect("bind NetworkRuntime");

        // World singletons must be spawned with real stock classes.
        assert!(srv.udp.net.actors.contains_key(&srv.world_singletons.world_settings));
        assert!(srv.udp.net.actors.contains_key(&srv.world_singletons.day_cycle_manager));
        assert!(srv.udp.net.actors.contains_key(&srv.world_singletons.game_state));

        // Drive a client handshake through NMT_Join directly into `srv.udp.net`.
        let peer: SocketAddr = "127.0.0.1:59011".parse().unwrap();
        let mut client = NetConnection::new();
        let mut t = 1.0;
        client
            .send_bunch(
                ControlMessage::Hello {
                    is_little_endian: 1,
                    client_info: String::new(),
                    remote_network_version: srv.udp.net.config.network_version,
                    remote_network_features: srv.udp.net.config.network_features,
                    checksum_guid: Guid::ZERO,
                    client_checksum: 0,
                }
                .to_bunch(true),
            )
            .unwrap();
        for (_, pkt) in client.flush_net(t) {
            t += 0.01;
            let (replies, _) = srv.udp.net.on_udp_packet(peer, &pkt, t).unwrap();
            for (_, r) in replies {
                let _ = client.received_packet(&r, t).unwrap();
            }
        }
        client
            .send_bunch(
                ControlMessage::Login {
                    client_response: "OK".into(),
                    request_url: "TheIsland?Name=BridgeTester".into(),
                    unique_id: UniqueNetIdRepl::steam(76561198000000777),
                    flags: 0,
                }
                .to_bunch(false),
            )
            .unwrap();
        client.send_bunch(ControlMessage::Netspeed { net_speed: 60_000 }.to_bunch(false)).unwrap();
        client.send_bunch(ControlMessage::Join { join_token: 99 }.to_bunch(false)).unwrap();
        let mut joined_cid = None;
        for (_, pkt) in client.flush_net(t) {
            t += 0.01;
            let (replies, evs) = srv.udp.net.on_udp_packet(peer, &pkt, t).unwrap();
            for (_, r) in replies {
                let _ = client.received_packet(&r, t).unwrap();
            }
            for ev in evs {
                if let ServerEvent::PlayerJoined { connection_id, .. } = ev {
                    joined_cid = Some(connection_id);
                }
            }
        }
        let cid = joined_cid.expect("PlayerJoined");

        let guids = srv
            .spawn_stock_post_join_player(&PostJoinPlayerConfig {
                connection_id: cid,
                steam_id: 76561198000000777,
                player_id: 7,
                player_name: "BridgeTester".into(),
                tribe_name: "BridgeTribe".into(),
                targeting_team: 50_007,
                spawn_location: Vec3::new(10.0, 20.0, 96.0),
                spawn_rotation: Rotator::ZERO,
                max_health: 100.0,
                current_health: 100.0,
                max_inventory_weight: 200.0,
                base_character_level: 1,
                include_unique_id: true,
            })
            .expect("spawn_stock_post_join_player");

        // Flush initial actor channel opens so PC and Character channels exist.
        t += 0.05;
        let _ = srv.udp.net.tick_replicate(0.05, t).unwrap();
        let pc_ch_idx = srv.udp.net.clients[&cid].actor_channels[&guids.player_controller].ch_index;
        let char_ch_idx = srv.udp.net.clients[&cid].actor_channels[&guids.character].ch_index;

        // Send inbound stock RPCs (ServerAcknowledgePossession, ServerUpdateCamera,
        // ServerNotifyLoadedWorld, ServerMove, ServerMoveDual, ServerMoveOld).
        let pc_layout = SHOOTER_PLAYER_CONTROLLER.build_rep_layout();
        let pc_cache = SHOOTER_PLAYER_CONTROLLER.build_class_net_cache();
        let mv_cache = CHARACTER_MOVEMENT_COMPONENT.build_class_net_cache();
        let mut cpm = PackageMapClient::new();
        let ccache = NetGuidCache::new();
        let pc_ch = ActorChannel::new(pc_ch_idx, guids.player_controller, &pc_layout);
        let char_ch = ActorChannel::new(char_ch_idx, guids.character, &pc_layout);

        client
            .send_bunch(
                pc_ch
                    .build_rpc_bunch(
                        &pc_cache,
                        guids.player_controller,
                        "ServerAcknowledgePossession",
                        &[PropValue::Object(guids.character)],
                        &mut cpm,
                        &ccache,
                    )
                    .unwrap()
                    .0,
            )
            .unwrap();
        client
            .send_bunch(
                pc_ch
                    .build_rpc_bunch(
                        &pc_cache,
                        guids.player_controller,
                        "ServerUpdateCamera",
                        &[PropValue::Vector(Vec3::new(400.0, 500.0, 200.0)), PropValue::Int32(0)],
                        &mut cpm,
                        &ccache,
                    )
                    .unwrap()
                    .0,
            )
            .unwrap();
        client
            .send_bunch(
                pc_ch
                    .build_rpc_bunch(
                        &pc_cache,
                        guids.player_controller,
                        "ServerNotifyLoadedWorld",
                        &[PropValue::Name(NetName::Dynamic {
                            name: "/Game/Maps/TheIslandSubMaps/TheIsland".into(),
                            number: 0,
                        })],
                        &mut cpm,
                        &ccache,
                    )
                    .unwrap()
                    .0,
            )
            .unwrap();
        client
            .send_bunch(
                char_ch
                    .build_client_subobject_rpc_bunch(
                        &mv_cache,
                        guids.movement_component,
                        "ServerMove",
                        &[
                            PropValue::Float(0.5),
                            PropValue::Vector(Vec3::new(10.0, 0.0, 0.0)),
                            PropValue::Vector(Vec3::new(15.0, 20.0, 96.0)),
                            PropValue::Byte(0),
                            PropValue::Byte(0),
                            PropValue::UInt32(0),
                            PropValue::Object(NetworkGuid::INVALID),
                            PropValue::Name(NetName::Hardcoded(0)),
                            PropValue::Byte(1),
                        ],
                        &mut cpm,
                        &ccache,
                    )
                    .unwrap()
                    .0,
            )
            .unwrap();

        // All 5 stock rotation RPCs (10, 11, 13, 14, 15) on the movement subobject.
        let rot = Rotator::new(0.0, 45.0, 0.0);
        for (name, args) in [
            (
                "ServerMoveDualOnlyRotation",
                vec![
                    PropValue::Float(0.40),
                    PropValue::UInt32(0x1000),
                    PropValue::Float(0.44),
                    PropValue::Byte(1),
                    PropValue::UInt32(0x2000),
                ],
            ),
            (
                "ServerMoveDualWithRotation",
                vec![
                    PropValue::Float(0.40),
                    PropValue::Vector(Vec3::new(5.0, 0.0, 0.0)),
                    PropValue::Byte(0),
                    PropValue::UInt32(0x1000),
                    PropValue::Float(0.44),
                    PropValue::Vector(Vec3::new(10.0, 0.0, 0.0)),
                    PropValue::Vector(Vec3::new(20.0, 20.0, 96.0)),
                    PropValue::Byte(0),
                    PropValue::Byte(2),
                    PropValue::UInt32(0x3000),
                    PropValue::Object(NetworkGuid::INVALID),
                    PropValue::Name(NetName::Hardcoded(0)),
                    PropValue::Byte(1),
                    PropValue::Rotator(rot),
                    PropValue::Rotator(rot),
                ],
            ),
            (
                "ServerMoveOldWithRotation",
                vec![
                    PropValue::Float(0.30),
                    PropValue::Vector(Vec3::new(5.0, 0.0, 0.0)),
                    PropValue::Byte(0),
                    PropValue::Rotator(rot),
                ],
            ),
            (
                "ServerMoveOnlyRotation",
                vec![PropValue::Float(0.46), PropValue::Byte(3), PropValue::UInt32(0x4000)],
            ),
            (
                "ServerMoveWithRotation",
                vec![
                    PropValue::Float(0.48),
                    PropValue::Vector(Vec3::new(10.0, 0.0, 0.0)),
                    PropValue::Vector(Vec3::new(25.0, 20.0, 96.0)),
                    PropValue::Byte(0),
                    PropValue::Byte(4),
                    PropValue::UInt32(0x5000),
                    PropValue::Object(NetworkGuid::INVALID),
                    PropValue::Name(NetName::Hardcoded(0)),
                    PropValue::Byte(1),
                    PropValue::Rotator(rot),
                ],
            ),
        ] {
            client
                .send_bunch(
                    char_ch
                        .build_client_subobject_rpc_bunch(
                            &mv_cache,
                            guids.movement_component,
                            name,
                            &args,
                            &mut cpm,
                            &ccache,
                        )
                        .unwrap()
                        .0,
                )
                .unwrap();
        }

        for (_, pkt) in client.flush_net(t) {
            t += 0.01;
            let _ = srv.udp.net.on_udp_packet(peer, &pkt, t).unwrap();
        }
        srv.sync_client_rpc_state();

        let rpc_st = srv.connection_rpc_state(cid).expect("connection_rpc_state");
        assert_eq!(rpc_st.acknowledged_pawn, Some(guids.character));
        assert_eq!(
            rpc_st.loaded_world_package.as_deref(),
            Some("/Game/Maps/TheIslandSubMaps/TheIsland")
        );
        assert!(rpc_st.camera_location.is_some());
        assert_eq!(rpc_st.server_move_dual_only_rotation_count, 1);
        assert_eq!(rpc_st.server_move_dual_with_rotation_count, 1);
        assert_eq!(rpc_st.server_move_old_with_rotation_count, 1);
        assert_eq!(rpc_st.server_move_only_rotation_count, 1);
        assert_eq!(rpc_st.server_move_with_rotation_count, 1);
        assert_eq!(rpc_st.last_view, 0x5000);
        assert_eq!(rpc_st.last_client_roll, 4);
        assert_eq!(rpc_st.last_rotation.map(|r| r.yaw), Some(45.0));
        assert_eq!(srv.udp.net.clients[&cid].acknowledged_pawn_guid, Some(guids.character));

        let pending = srv.drain_rpcs();
        assert!(
            pending
                .iter()
                .any(|r| matches!(r, PendingRpc::ServerMove { connection_id, .. } if *connection_id == cid)),
            "expected queued ServerMove from CharacterMovementComponent subobject RPC"
        );
        let moves: Vec<_> = pending.iter().filter_map(|rpc| match rpc {
            PendingRpc::ServerMove { connection_id, input, .. } if *connection_id == cid => Some(input),
            _ => None,
        }).collect();
        assert_eq!(moves.len(), 4);
        let pending_move = moves[1];
        assert_eq!(pending_move.timestamp, 0.40);
        assert_eq!(pending_move.in_accel, MoveVec3::new(5.0, 0.0, 0.0));
        assert_eq!(pending_move.view, 0x1000);
        assert_eq!(pending_move.client_loc, ark_movement::SKIP_CLIENT_ERROR_CHECK_LOC);
        assert_eq!(moves[2].timestamp, 0.44);
        assert_eq!(moves[2].in_accel, MoveVec3::new(10.0, 0.0, 0.0));
        assert_eq!(moves[2].view, 0x3000);
        assert!(pending.iter().any(|rpc| matches!(rpc,
            PendingRpc::ServerMoveOld { input, .. } if input.old_timestamp == 0.30)));
        srv.a2s.stop();
    }

    #[test]
    fn stage_88_30_inbound_rpcs_chat_and_real_blueprint_world_replication() {
        let mut srv = NetworkRuntime::bind(
            "127.0.0.1",
            0,
            0,
            0,
            false,
            String::new(),
            "OpenARK 88.30 Test".into(),
            "TheIsland".into(),
            "/Game/Maps/TheIslandSubMaps/TheIsland".into(),
            None,
            10,
            true,
            false,
            &[],
        )
        .expect("bind NetworkRuntime");

        // Verify real Blueprint archetype resolution for both VFS-mapped & canonical beach classes.
        let mut vpaths = HashMap::new();
        vpaths.insert(
            "custommod_dino_bp".into(),
            "/Game/Mods/12345/CustomMod_Dino_BP.uasset".into(),
        );
        srv.set_class_vpaths(vpaths);
        let dodo_arch = srv
            .resolve_blueprint_archetype("Dodo_Character_BP_C")
            .expect("canonical Dodo archetype");
        assert_eq!(
            srv.udp.net.guid_cache.full_path(dodo_arch).as_deref(),
            Some("/Game/PrimalEarth/Dinos/Dodo/Dodo_Character_BP.Default__Dodo_Character_BP_C")
        );
        let mod_arch = srv
            .resolve_blueprint_archetype("CustomMod_Dino_BP_C")
            .expect("VFS mod archetype");
        assert_eq!(
            srv.udp.net.guid_cache.full_path(mod_arch).as_deref(),
            Some("/Game/Mods/12345/CustomMod_Dino_BP.Default__CustomMod_Dino_BP_C")
        );

        // Spawn a nearby dino & structure in `World` and verify dynamic relevancy replication.
        let mut world = World::new();
        let dodo_id = world.spawn_actor("Dodo_Character_BP_C", [100.0, 200.0, 98.0, 0.0, 45.0, 0.0]);
        let thatch_id = world.spawn_actor("ThatchFoundation_C", [300.0, 200.0, 98.0, 0.0, 0.0, 0.0]);
        let mut gp = crate::gameplay_world::GameplayWorld::new(ark_gameplay::ServerRules::default());
        gp.spawn_player_for_connection(
            &mut world,
            1,
            76561198000000777,
            "BeachTester".into(),
            NetworkGuid(100),
            NetworkGuid(101),
            [0.0, 0.0, 98.0],
        );

        let replicated_count = srv.sync_nearby_world_actors(&world, &gp);
        assert_eq!(replicated_count, 2, "expected Dodo + ThatchFoundation replicated nearby");
        assert!(srv.world_to_net_guid.contains_key(&dodo_id));
        assert!(srv.world_to_net_guid.contains_key(&thatch_id));

        // Verify ClientChatMessage, ServerReadMessageOFTheDay, ServerRequestActorItems, and
        // ServerRequestDinoOrderGroups exist in the live ClassNetCaches.
        let pc_cache = srv.udp.net.net_caches.get("ShooterPlayerController").unwrap();
        assert_eq!(pc_cache.get_by_index(128).map(|f| f.name.as_str()), Some("ClientChatMessage"));
        assert_eq!(pc_cache.get_by_index(141).map(|f| f.name.as_str()), Some("ClientFinishedReceivingActorItems"));
        assert_eq!(pc_cache.get_by_index(208).map(|f| f.name.as_str()), Some("ClientSetHUDAndInitUIScenes"));
        assert_eq!(pc_cache.get_by_index(289).map(|f| f.name.as_str()), Some("ServerReadMessageOFTheDay"));
        assert_eq!(pc_cache.get_by_index(299).map(|f| f.name.as_str()), Some("ServerRequestActorItems"));
        let ps_cache = srv.udp.net.net_caches.get("ShooterPlayerState").unwrap();
        assert_eq!(ps_cache.get_by_index(85).map(|f| f.name.as_str()), Some("ServerRequestDinoOrderGroups"));

        srv.a2s.stop();
    }

    #[test]
    fn stone_structures_resolve_archetype_and_replicate_without_vfs_index() {
        // Regression (stock-compare run-GyPPd6): with sparse Stream content the
        // VFS stem index has no loose BP `.uasset` for stone structures, and
        // the canonical fallback table lacked them, so
        // `resolve_blueprint_archetype` returned `None` and world sync silently
        // skipped every saved Wall_Stone_C (54), Floor_Stone_C (14) and
        // Ceiling_Stone_C (14) while canonical Thatch pieces spawned.
        let mut srv = NetworkRuntime::bind(
            "127.0.0.1",
            0,
            0,
            0,
            false,
            String::new(),
            "OpenARK Stone Structure Test".into(),
            "TheIsland".into(),
            "/Game/Maps/TheIslandSubMaps/TheIsland".into(),
            None,
            10,
            true,
            false,
            &[],
        )
        .expect("bind NetworkRuntime");
        // No VFS stem index at all: resolution must come from the canonical table.
        srv.set_class_vpaths(HashMap::new());

        for (class, expected_arch) in [
            (
                "Wall_Stone_C",
                "/Game/PrimalEarth/Structures/Stone/Stone_Wall/Wall_Stone.Default__Wall_Stone_C",
            ),
            (
                "Ceiling_Stone_C",
                "/Game/PrimalEarth/Structures/Stone/Stone_Ceiling/Ceiling_Stone.Default__Ceiling_Stone_C",
            ),
            (
                "Floor_Stone_C",
                "/Game/PrimalEarth/Structures/Stone/Stone_Floor/Floor_Stone.Default__Floor_Stone_C",
            ),
            (
                "Thatch_Wall_Small_C",
                "/Game/PrimalEarth/Structures/Thatch/Thatch_Wall_Small.Default__Thatch_Wall_Small_C",
            ),
            (
                "Door_Stone_C",
                "/Game/PrimalEarth/Structures/Stone/Stone_Door/Door_Stone.Default__Door_Stone_C",
            ),
            (
                "Doorframe_Stone_C",
                "/Game/PrimalEarth/Structures/Stone/Stone_Doorframe/Doorframe_Stone.Default__Doorframe_Stone_C",
            ),
            (
                "SupplyCrate_Level03_C",
                "/Game/PrimalEarth/Structures/SupplyCrate_Level03.Default__SupplyCrate_Level03_C",
            ),
        ] {
            let arch = srv
                .resolve_blueprint_archetype(class)
                .unwrap_or_else(|| panic!("canonical archetype for {class}"));
            assert_eq!(
                srv.udp.net.guid_cache.full_path(arch).as_deref(),
                Some(expected_arch),
                "{class} archetype path"
            );
        }

        // Saved stone/thatch structures near the player must enter replication
        // (not just resolve): spawn them exactly as a `.ark` load would classify.
        let mut world = World::new();
        let wall_id = world.spawn_actor("Wall_Stone_C", [300.0, 200.0, 98.0, 0.0, 45.0, 0.0]);
        let small_wall_id =
            world.spawn_actor("Thatch_Wall_Small_C", [500.0, 200.0, 98.0, 0.0, 0.0, 0.0]);
        for id in [wall_id, small_wall_id] {
            assert!(world.set_prop_str(id, "OwnerName", "Stone Tribe"));
        }
        assert!(world.set_prop_str(small_wall_id, "OwningPlayerName", "Builder"));
        srv.udp.net.load_actor_defaults(
            "/Game/PrimalEarth/Structures/Stone/Stone_Wall/Wall_Stone.Default__Wall_Stone_C\tbCanBeDamaged\tBoolProperty\tfalse\n"
        ).unwrap();
        assert_eq!(world.objects().kind_of(wall_id), Some(ObjectKind::Structure));
        assert_eq!(
            world.objects().kind_of(small_wall_id),
            Some(ObjectKind::Structure)
        );
        let mut gp = crate::gameplay_world::GameplayWorld::new(ark_gameplay::ServerRules::default());
        gp.hydrate_from_world(&mut world, 15.);
        gp.spawn_player_for_connection(
            &mut world,
            1,
            76561198000000778,
            "StoneTester".into(),
            NetworkGuid(100),
            NetworkGuid(101),
            [0.0, 0.0, 98.0],
        );

        srv.sync_nearby_world_actors(&world, &gp);
        assert!(
            srv.world_to_net_guid.contains_key(&wall_id),
            "Wall_Stone_C must replicate without a VFS archetype index"
        );
        assert!(
            srv.world_to_net_guid.contains_key(&small_wall_id),
            "Thatch_Wall_Small_C must replicate without a VFS archetype index"
        );
        let prop = |id, name| {
            let actor = &srv.udp.net.actors[&srv.world_to_net_guid[&id]];
            srv.udp.net.layouts[&actor.class_name].get_by_name(&actor.properties, name).cloned()
        };
        for id in [wall_id, small_wall_id] {
            assert_eq!(prop(id, "OwnerName"), Some(PropValue::Str("Stone Tribe".into())));
        }
        assert_eq!(prop(wall_id, "OwningPlayerName"), Some(PropValue::Str(String::new())));
        assert_eq!(prop(small_wall_id, "OwningPlayerName"), Some(PropValue::Str("Builder".into())));
        assert_eq!(prop(wall_id, "bCanBeDamaged"), Some(PropValue::Bool(false)));
        assert_eq!(prop(small_wall_id, "bCanBeDamaged"), Some(PropValue::Bool(true)));

        srv.a2s.stop();
    }

    #[test]
    fn secondary_action_routes_to_dedicated_variants_not_alt_fire() {
        // Stock: ServerStartSecondaryAction_Implementation -> StartSecondaryAction()
        // (never alt-fire). The dedicated ShooterWeapon registrations must queue
        // WeaponSecondaryAction/WeaponSecondaryStop, not WeaponFire{alt_fire:true}.
        let mut srv = NetworkRuntime::bind(
            "127.0.0.1",
            0,
            0,
            0,
            false,
            String::new(),
            "OpenARK Secondary Test".into(),
            "TheIsland".into(),
            "/Game/Maps/TheIslandSubMaps/TheIsland".into(),
            None,
            10,
            true,
            false,
            &[],
        )
        .expect("bind NetworkRuntime");

        use ark_server_net::replayout::{DecodedRpc, RpcContext};
        let weapon_guid = NetworkGuid(4242);
        let ctx = RpcContext {
            connection_id: 7,
            actor_guid: weapon_guid,
            target_guid: NetworkGuid::INVALID,
        };
        let mk = |name: &str| DecodedRpc {
            function_name: name.to_string(),
            field_net_index: 0,
            reliable: true,
            direction: RpcDirection::Server,
            args: vec![PropValue::Object(weapon_guid)],
        };
        assert!(
            srv.udp
                .net
                .rpc_router
                .dispatch("ShooterWeapon", &ctx, &mk("ServerStartSecondaryAction"))
                .expect("dispatch start secondary"),
            "ServerStartSecondaryAction must be handled by a dedicated registration"
        );
        assert!(
            srv.udp
                .net
                .rpc_router
                .dispatch("ShooterWeapon", &ctx, &mk("ServerStopSecondaryAction"))
                .expect("dispatch stop secondary"),
            "ServerStopSecondaryAction must be handled by a dedicated registration"
        );

        let pending = srv.drain_rpcs();
        assert_eq!(pending.len(), 2, "expected exactly the two secondary-action RPCs: {pending:?}");
        assert!(matches!(
            &pending[0],
            PendingRpc::WeaponSecondaryAction { connection_id: 7, weapon_guid: g } if *g == weapon_guid
        ));
        assert!(matches!(
            &pending[1],
            PendingRpc::WeaponSecondaryStop { connection_id: 7, weapon_guid: g } if *g == weapon_guid
        ));
        assert!(
            pending.iter().all(|r| !matches!(r, PendingRpc::WeaponFire { .. } | PendingRpc::WeaponStopFire { .. })),
            "secondary action must never queue alt-fire: {pending:?}"
        );
        srv.a2s.stop();
    }

    #[test]
    fn stage_145_hud_bp_and_remote_inventory_subobjects() {
        let mut srv = NetworkRuntime::bind(
            "127.0.0.1",
            0,
            0,
            0,
            false,
            String::new(),
            "OpenARK 145 Test".into(),
            "TheIsland".into(),
            "/Game/Maps/TheIslandSubMaps/TheIsland".into(),
            None,
            10,
            true,
            false,
            &[],
        )
        .expect("bind NetworkRuntime");

        // 1. Cooked Blueprint HUD + PlayerController (prevents HubWidgetClass == NULL crash on pressing I).
        assert_eq!(
            srv.udp.net.guid_cache.full_path(srv.class_shooter_hud).as_deref(),
            Some("/Game/PrimalEarth/CoreBlueprints/ShooterHudBP.ShooterHudBP_C")
        );
        assert_eq!(
            srv.udp.net.guid_cache.full_path(srv.archetype_player_controller).as_deref(),
            Some("/Game/PrimalEarth/CoreBlueprints/PlayerControllerBlueprint.Default__PlayerControllerBlueprint_C")
        );

        // 2. Dino + container structure with child PrimalInventoryComponent subobjects replicate
        // exact PrimalInventoryComponent leaf names independently of rider prediction.
        let mut vpaths = HashMap::new();
        vpaths.insert("forge".into(), "/Game/PrimalEarth/Structures/Forge.uasset".into());
        srv.set_class_vpaths(vpaths);
        let mut world = World::new();
        let dodo_id = world.spawn_actor("Dodo_Character_BP_C", [100.0, 200.0, 98.0, 0.0, 45.0, 0.0]);
        let dodo_inv = world
            .spawn_component(dodo_id, "PrimalInventoryComponent", "PrimalInventory1")
            .expect("dodo inventory component");
        let forge_id = world.spawn_actor("Forge_C", [300.0, 200.0, 98.0, 0.0, 0.0, 0.0]);
        let forge_inv = world
            .spawn_component(forge_id, "PrimalInventoryBP_Forge_C", "PrimalInventoryBP_Forge_C1")
            .expect("forge inventory component");

        assert_eq!(
            find_actor_inventory_subobject(&world, dodo_id),
            Some((
                dodo_inv,
                "PrimalInventory1".to_string(),
                "PrimalInventoryComponent".to_string()
            ))
        );
        assert_eq!(
            find_actor_inventory_subobject(&world, forge_id),
            Some((
                forge_inv,
                "PrimalInventoryBP_Forge_C1".to_string(),
                "PrimalInventoryBP_Forge_C".to_string()
            ))
        );

        let mut gp = crate::gameplay_world::GameplayWorld::new(ark_gameplay::ServerRules::default());
        gp.spawn_player_for_connection(
            &mut world,
            1,
            76561198000000777,
            "ChestTester".into(),
            NetworkGuid(100),
            NetworkGuid(101),
            [0.0, 0.0, 98.0],
        );

        let replicated_count = srv.sync_nearby_world_actors(&world, &gp);
        assert_eq!(replicated_count, 2);
        let dino = srv.world_to_net_guid[&dodo_id];
        let movement_count = |srv: &NetworkRuntime| srv.udp.net.actors[&dino].subobjects.iter()
            .filter(|sub| sub.class_name == "CharacterMovementComponent").count();
        assert_eq!(movement_count(&srv), 0);
        assert!(!srv.world_to_move_guid.contains_key(&dodo_id));
        // Exercise replication directly, independent of species-specific ride eligibility.
        let guids = srv.spawn_stock_post_join_player(&PostJoinPlayerConfig {
            connection_id: 1, steam_id: 76561198000000777, player_id: 1, player_name: "ChestTester".into(),
            tribe_name: String::new(), targeting_team: 50_001, spawn_location: Vec3::new(0.0, 0.0, 98.0),
            spawn_rotation: Rotator::ZERO, max_health: 100.0, current_health: 100.0,
            max_inventory_weight: 200.0, base_character_level: 1, include_unique_id: true,
        }).expect("player");
        srv.player_guids.insert(1, guids);
        srv.apply_dino_mount(1, dino, 1.0);
        let movement = srv.world_to_move_guid[&dodo_id];
        assert_eq!(movement_count(&srv), 1);
        assert_eq!(srv.udp.net.guid_cache.get(movement).unwrap().path_name, "CharMoveComp");
        let mounted = srv.udp.net.actors[&dino].subobjects.iter()
            .find(|sub| sub.class_name == "CharacterMovementComponent").unwrap();
        let layout = &srv.udp.net.layouts["CharacterMovementComponent"];
        for prop in ["bIsActive", "bReplicates"] {
            assert_eq!(layout.get_by_name(&mounted.properties, prop), Some(&PropValue::Bool(true)), "{prop}");
        }
        srv.apply_dino_dismount(1, dino);
        srv.apply_dino_mount(1, dino, 2.0);
        assert_eq!(srv.world_to_move_guid[&dodo_id], movement);
        assert_eq!(movement_count(&srv), 1);
        let dodo_inv_guid = *srv.world_to_inv_guid.get(&dodo_id).expect("dino inventory guid");
        let forge_inv_guid = *srv.world_to_inv_guid.get(&forge_id).expect("forge inventory guid");
        assert_eq!(srv.resolve_remote_inventory_world_id(dodo_inv_guid), Some(dodo_inv));
        assert_eq!(srv.resolve_remote_inventory_world_id(forge_inv_guid), Some(forge_inv));
        assert_eq!(
            srv.udp.net.guid_cache.get(forge_inv_guid).map(|e| e.path_name.as_str()),
            Some("PrimalInventoryBP_Forge_C1")
        );

        // 3. FItemNetInfo::ItemQuantity is 0-based on the wire (`UPrimalItem::InitFromNetInfo` adds +1).
        let pick = ark_gameplay::inventory::PrimalItem::resource(1, "PrimalItem_WeaponStonePick_C", 1, 1, 2.0);
        let net_pick = srv.build_item_net_info(&pick, Some(0), 10.0).expect("pick net info");
        assert_eq!(net_pick.item_quantity, 0, "quantity 1 must encode as 0 on the wire");
        let meat = ark_gameplay::inventory::PrimalItem::resource(2, "PrimalItemResource_Stone_C", 42, 100, 0.5);
        let net_meat = srv.build_item_net_info(&meat, Some(5), 10.0).expect("stone net info");
        assert_eq!(net_meat.item_quantity, 41, "quantity 42 must encode as 41 on the wire");

        srv.a2s.stop();
    }

    #[test]
    fn item_net_info_creation_time_preserves_saved_value_not_send_clock() {
        // Stock-compare run-GyPPd6: 318 shared ClientAddActorItem ids differed
        // only in creation_time because we sent the send-time world clock.
        // Keep the item's value (Some(0.0) for a missing property). Only new
        // runtime items may use the caller-supplied creation moment.
        let mut srv = NetworkRuntime::bind(
            "127.0.0.1",
            0,
            0,
            0,
            false,
            String::new(),
            "OpenARK CreationTime Test".into(),
            "TheIsland".into(),
            "/Game/Maps/TheIslandSubMaps/TheIsland".into(),
            None,
            10,
            true,
            false,
            &[],
        )
        .expect("bind NetworkRuntime");

        let mut saved = ark_gameplay::inventory::PrimalItem::resource(1, "PrimalItem_WeaponStonePick_C", 1, 1, 2.0);
        saved.creation_time = Some(743051.897020014);
        let net_saved = srv.build_item_net_info(&saved, None, 9999.0).expect("saved net info");
        assert_eq!(net_saved.creation_time, 743051.897020014);

        let mut delta_default = ark_gameplay::inventory::PrimalItem::resource(2, "PrimalItem_WeaponStonePick_C", 1, 1, 2.0);
        delta_default.creation_time = Some(0.0);
        let net_default = srv.build_item_net_info(&delta_default, None, 9999.0).expect("delta-default net info");
        assert_eq!(net_default.creation_time, 0.0, "delta-omitted saved items must send 0.0 like stock, not the clock");

        let fresh = ark_gameplay::inventory::PrimalItem::resource(3, "PrimalItem_WeaponStonePick_C", 1, 1, 2.0);
        let net_fresh = srv.build_item_net_info(&fresh, None, 9999.0).expect("fresh net info");
        assert_eq!(net_fresh.creation_time, 9999.0, "never-hydrated runtime items keep the caller creation moment");

        let net_engram = srv
            .build_engram_item_net_info(&crate::gameplay_world::SavedEngram {
                class: "PrimalItem_WeaponStonePick_C".into(), id: 12345, creation_time: 9999.0,
                custom_item_id: 18, slot: Some(9), quantity: 5, durability: 2.5, base_durability: 80.0,
            }, Some(9))
            .expect("engram net info");
        assert_eq!(net_engram.creation_time, 9999.0);
        assert_eq!(net_engram.slot_index, 10);
        assert_eq!(net_engram.custom_item_id, 18);
        assert_eq!(net_engram.item_quantity, 4);
        assert_eq!(net_engram.durability, 2.5);

        srv.a2s.stop();
    }

    #[test]
    fn streamed_level_channels_follow_each_viewer_and_restore_the_saved_mask() {
        use ark_server_net::{control::HandshakeState, server::ClientSession};

        let mut srv = NetworkRuntime::bind(
            "127.0.0.1", 0, 0, 0, false, String::new(), "Foliage".into(),
            "TheIsland".into(), "/Game/Maps/TheIslandSubMaps/TheIsland".into(),
            None, 10, true, false, &[],
        ).unwrap();
        let path = "/Game/Maps/North.North:PersistentLevel.InstancedFoliageActor_0";
        srv.set_foliage_visibility_actors(vec![crate::foliage_visibility::ResolvedFoliageVisibilityActor {
            static_actor_path: path.into(), package_guid: [1;16], sublevel_name: "North".into(),
            actor_name: "InstancedFoliageActor_0".into(), centroid: None,
            components: vec![("HierarchicalInstancedStaticMeshComponent_7".into(),vec![u32::MAX])],
        }]);
        for cid in [1, 2] {
            let addr = format!("127.0.0.1:{}", 28000 + cid).parse().unwrap();
            let mut client = ClientSession::new(cid, addr, 0);
            client.handshake.state = HandshakeState::Joined;
            srv.udp.net.clients.insert(cid, client);
            let guids = srv.spawn_stock_post_join_player(&PostJoinPlayerConfig {
                connection_id: cid,
                steam_id: u64::from(cid),
                player_id: cid as i32,
                player_name: format!("Viewer {cid}"),
                tribe_name: String::new(),
                targeting_team: cid as i32,
                spawn_location: NetVec3::ZERO,
                spawn_rotation: NetRotator::ZERO,
                max_health: 100.0,
                current_health: 100.0,
                max_inventory_weight: 100.0,
                base_character_level: 1,
                include_unique_id: false,
            }).unwrap();
            srv.player_guids.insert(cid, guids);
        }
        let update = |srv: &mut NetworkRuntime, cid, name: &str, number, visible, now| {
            srv.live.handle_stock_rpc(cid, "ServerUpdateLevelVisibility", &[
                PropValue::Name(NetName::Dynamic { name: name.into(), number }),
                PropValue::Bool(visible),
            ], now);
            crate::live_world_sync::emit_queued_client_events(srv, cid, now);
        };
        update(&mut srv, 1, "/Game/Other/North", 0, true, 0.0);
        update(&mut srv, 2, "/Game/Maps/North", 1, true, 0.0);
        assert!(srv.foliage_actor_guids.is_empty());

        update(&mut srv, 1, "/Game/Maps/North", 0, true, 1.0);
        let guid = srv.foliage_actor_guids[path];
        srv.udp.net.replicate_actor_for_client(2, guid, 1.0).unwrap();
        srv.udp.net.tick_replicate(0.1, 1.0).unwrap();
        let first_channel = srv.udp.net.clients[&1].actor_channels[&guid].ch_index;
        assert!(!srv.udp.net.clients[&2].actor_channels.contains_key(&guid));

        update(&mut srv, 2, "/Game/Maps/North", 0, true, 2.0);
        srv.udp.net.tick_replicate(0.1, 2.0).unwrap();
        let other_channel = srv.udp.net.clients[&2].actor_channels[&guid].ch_index;

        update(&mut srv, 1, "/game/maps/north", 0, false, 3.0);
        assert!(!srv.udp.net.clients[&1].actor_channels.contains_key(&guid));
        srv.udp.net.tick_replicate(0.1, 3.0).unwrap();
        assert!(!srv.udp.net.clients[&1].actor_channels.contains_key(&guid));
        assert_eq!(srv.udp.net.clients[&2].actor_channels[&guid].ch_index, other_channel);
        update(&mut srv, 1, "/Game/Maps/North", 0, true, 4.0);
        srv.udp.net.tick_replicate(0.1, 4.0).unwrap();

        let actor = &srv.udp.net.actors[&guid];
        assert_eq!(actor.subobjects.len(), 1);
        let sub = &actor.subobjects[0];
        let layout = srv.udp.net.layouts.get(&sub.class_name).unwrap();
        let client = &srv.udp.net.clients[&1];
        assert_ne!(client.actor_channels[&guid].ch_index, first_channel);
        assert_eq!(layout.get_by_name(&client.subobject_rep_states[&sub.guid].values, "InstancesVisibility"),
            Some(&PropValue::Array(vec![PropValue::UInt32(u32::MAX)])));
    }

    #[test]
    fn stage_147c_equip_player_weapon_spawns_shooter_weapon_and_sets_current_weapon() {
        let mut srv = NetworkRuntime::bind(
            "127.0.0.1",
            0,
            0,
            0,
            false,
            String::new(),
            "OpenARK 147C Equip Test".into(),
            "TheIsland".into(),
            "/Game/Maps/TheIslandSubMaps/TheIsland".into(),
            None,
            10,
            true,
            false,
            &[],
        )
        .expect("bind NetworkRuntime");
        let guids = srv
            .spawn_stock_post_join_player(&PostJoinPlayerConfig {
                connection_id: 1,
                steam_id: 76561198000000888,
                player_id: 7,
                player_name: "Picker".into(),
                tribe_name: String::new(),
                targeting_team: 50_007,
                spawn_location: Vec3::new(10.0, 20.0, 96.0),
                spawn_rotation: Rotator::ZERO,
                max_health: 100.0,
                current_health: 100.0,
                max_inventory_weight: 200.0,
                base_character_level: 1,
                include_unique_id: true,
            })
            .expect("spawn_stock_post_join_player");
        srv.player_guids.insert(1, guids);

        let pick = ark_gameplay::inventory::PrimalItem::resource(1, "PrimalItem_WeaponStonePick_C", 1, 1, 2.0);
        let weapon_guid = srv
            .equip_player_weapon(1, &pick, 10.0)
            .expect("stone pick equips a ShooterWeapon actor");
        assert_eq!(srv.player_weapon_guids.get(&1), Some(&weapon_guid));

        let weapon = srv.udp.net.actors.get(&weapon_guid).expect("weapon actor spawned");
        assert_eq!(weapon.class_name, "ShooterWeapon");
        assert_eq!(weapon.meta.owner_connection, Some(1));
        assert!(weapon.meta.always_relevant);
        assert_eq!(weapon.meta.net_priority, 7.2);
        let weapon_layout = srv.udp.net.layouts.get("ShooterWeapon").unwrap();
        let wp = |name: &str| weapon_layout.get_by_name(&weapon.properties, name).cloned();
        assert_eq!(wp("MyPawn"), Some(PropValue::Object(guids.character)));
        assert_eq!(wp("Owner"), Some(PropValue::Object(guids.character)));
        assert_eq!(wp("Instigator"), Some(PropValue::Object(guids.character)));
        assert_eq!(wp("TargetingTeam"), Some(PropValue::Int32(50_007)));
        assert!(matches!(wp("AssociatedItemNetInfo"), Some(PropValue::ItemNetInfo(_))));
        assert_eq!(wp("CurrentAmmo"), Some(PropValue::Int32(0)));
        assert_eq!(wp("CurrentAmmoInClip"), Some(PropValue::Int32(0)));
        assert_eq!(wp("Role"), Some(PropValue::Byte(3)));
        assert_eq!(wp("RemoteRole"), Some(PropValue::Byte(2)));

        // Pawn `CurrentWeapon` (handle 90) now points at the weapon actor.
        let char_actor = srv.udp.net.actors.get(&guids.character).unwrap();
        let char_layout = srv.udp.net.layouts.get(&char_actor.class_name).cloned().unwrap();
        assert_eq!(
            char_layout
                .property_by_handle(stock_handles::SHOOTER_CHAR_CURRENT_WEAPON)
                .map(|(_, p)| p.name.as_str()),
            Some("CurrentWeapon")
        );
        assert_eq!(
            char_layout.get_by_name(&char_actor.properties, "CurrentWeapon"),
            Some(&PropValue::Object(weapon_guid))
        );

        // A non-weapon item does not unequip the held weapon.
        let meat = ark_gameplay::inventory::PrimalItem::resource(2, "PrimalItemConsumable_RawMeat_C", 1, 1, 0.5);
        assert_eq!(srv.equip_player_weapon(1, &meat, 11.0), None);
        assert_eq!(srv.player_weapon_guids.get(&1), Some(&weapon_guid));

        let generation = srv.udp.net.actors[&guids.character].change_gen;
        let fists = srv.equip_player_fists(1, 12.0).unwrap();
        assert!(!srv.udp.net.actors.contains_key(&weapon_guid));
        assert_eq!(srv.udp.net.actors[&guids.character].change_gen, generation + 1);
        let weapon_guid = srv.equip_player_weapon(1, &pick, 13.0).unwrap();
        assert!(!srv.udp.net.actors.contains_key(&fists));
        assert_eq!(srv.udp.net.actors[&guids.character].change_gen, generation + 2);

        // Unequip clears the handle, the map entry, and the actor itself.
        srv.unequip_player_weapon(1);
        assert!(!srv.player_weapon_guids.contains_key(&1));
        assert!(!srv.udp.net.actors.contains_key(&weapon_guid));
        let char_actor = srv.udp.net.actors.get(&guids.character).unwrap();
        assert_eq!(
            char_layout.get_by_name(&char_actor.properties, "CurrentWeapon"),
            Some(&PropValue::Object(NetworkGuid::INVALID))
        );

        srv.a2s.stop();
    }

    #[test]
    fn stage_147c_dino_container_subobject_parity_and_tamed_team_normalization() {
        let mut srv = NetworkRuntime::bind(
            "127.0.0.1",
            0,
            0,
            0,
            false,
            String::new(),
            "OpenARK 147C FE Test".into(),
            "TheIsland".into(),
            "/Game/Maps/TheIslandSubMaps/TheIsland".into(),
            None,
            10,
            true,
            false,
            &[],
        )
        .expect("bind NetworkRuntime");
        let mut vpaths = HashMap::new();
        vpaths.insert("forge".into(), "/Game/PrimalEarth/Structures/Forge.uasset".into());
        srv.set_class_vpaths(vpaths);

        let mut world = World::new();
        let dodo_id = world.spawn_actor("Dodo_Character_BP_C", [100.0, 200.0, 98.0, 0.0, 45.0, 0.0]);
        srv.udp.net.load_actor_defaults(
            "/Game/PrimalEarth/Dinos/Dodo/Dodo_Character_BP.Default__Dodo_Character_BP_C\tbPreventUploading\tBoolProperty\tfalse\n\
             /Game/PrimalEarth/Dinos/Dodo/Dodo_Character_BP.Default__Dodo_Character_BP_C\tbCanBeDamaged\tBoolProperty\ttrue"
        ).unwrap();
        let created = 777756.2869661055_f64;
        for (field, time) in [("OriginalCreationTime", created), ("LastInAllyRangeTime", created + 90.0)] {
            let name = world.names_mut().intern(field);
            let ty = world.names_mut().intern("DoubleProperty");
            world.objects_mut().set_property(dodo_id, ue_archive::tagged::Property {
                name, ty, size: 8, index: 0, tag: ue_archive::tagged::Tag::None,
                value: time.to_le_bytes().to_vec(),
            });
        }
        let _dodo_inv = world
            .spawn_component(dodo_id, "PrimalInventoryComponent", "PrimalInventory1")
            .expect("dodo inventory component");
        let forge_id = world.spawn_actor("Forge_C", [300.0, 200.0, 98.0, 0.0, 0.0, 0.0]);
        let _forge_inv = world
            .spawn_component(forge_id, "PrimalInventoryBP_Forge_C", "PrimalInventoryBP_Forge_C1")
            .expect("forge inventory component");
        // Saved team below the tribe band (7) on a tamed dino: the replicated team
        // must still normalize into the >= 50_000 band so F/E gates open.
        {
            let n = world.names_mut().intern("TargetingTeam");
            let ty = world.names_mut().intern("IntProperty");
            world.objects_mut().set_property(
                dodo_id,
                ue_archive::tagged::Property {
                    name: n,
                    ty,
                    size: 4,
                    index: 0,
                    tag: ue_archive::tagged::Tag::None,
                    value: 7i32.to_le_bytes().to_vec(),
                },
            );
        }
        assert_eq!(
            find_actor_inventory_subobject(&world, dodo_id),
            Some((
                _dodo_inv,
                "PrimalInventory1".to_string(),
                "PrimalInventoryComponent".to_string()
            ))
        );

        let mut gp = crate::gameplay_world::GameplayWorld::new(ark_gameplay::ServerRules::default());
        gp.spawn_player_for_connection(
            &mut world,
            1,
            76561198000000999,
            "Tamer".into(),
            NetworkGuid(100),
            NetworkGuid(101),
            [0.0, 0.0, 98.0],
        );
        gp.dino_stubs.insert(
            dodo_id,
            crate::gameplay_world::StasisedDino {
                pos: [100.0, 200.0, 98.0],
                team: ark_ai::perception::TargetingTeam::Tribe(7),
                is_tamed: true,
                owner_tribe: Some(7),
                is_herbivore_flee: false,
                habitat: ark_ai::dino_ai::DinoHabitat::Land,
                is_land_walker: false,
                bad_floor_penetrations: 0,
                ground_clearance_z: None,
                stasis_mult: 1.0,
                tick_id: None,
            },
        );

        use ark_gameplay::status::{CharacterStatus, Stat, StatusSpeciesDefaults, StatMultipliers, STAT_COUNT};
        let mut status = CharacterStatus::new(StatusSpeciesDefaults::rex(), [0; STAT_COUNT], true,
            &StatMultipliers::official_defaults());
        status.max_values[Stat::Weight.index()] = 82.0;
        gp.statuses.insert(dodo_id, status);
        let name = world.names_mut().intern("bMaxInventoryWeightUseCharacterStatus");
        let ty = world.names_mut().intern("BoolProperty");
        world.objects_mut().set_property(_dodo_inv, ue_archive::tagged::Property {
            name, ty, size: 0, index: 0, tag: ue_archive::tagged::Tag::Bool(1), value: Vec::new(),
        });
        let replicated_count = srv.sync_nearby_world_actors(&world, &gp);
        assert_eq!(replicated_count, 2);

        let sub_prop = |srv: &NetworkRuntime, actor_guid: NetworkGuid, sub_class: &str, prop: &str| {
            let actor = srv.udp.net.actors.get(&actor_guid).expect("actor");
            let sub = actor
                .subobjects
                .iter()
                .find(|s| s.class_name == sub_class)
                .expect("subobject attached");
            let layout = srv.udp.net.layouts.get(sub_class).expect("layout");
            layout.get_by_name(&sub.properties, prop).cloned()
        };

        let dodo_guid = *srv.world_to_net_guid.get(&dodo_id).expect("dodo guid");
        let dodo_layout = srv.udp.net.layouts.get("Dino_Character_BP_C").unwrap().clone();
        {
            let actor = srv.udp.net.actors.get(&dodo_guid).unwrap();
            assert_eq!(
                dodo_layout.get_by_name(&actor.properties, "UploadEarliestValidTime"),
                Some(&PropValue::Double(created))
            );
            assert_eq!(
                dodo_layout.get_by_name(&actor.properties, "TargetingTeam"),
                Some(&PropValue::Int32(50_007))
            );
            assert_eq!(
                dodo_layout.get_by_name(&actor.properties, "bCheatForceTameRide"),
                Some(&PropValue::Bool(false))
            );
        }
        assert!(!srv.udp.net.actors[&dodo_guid].subobjects.iter()
            .any(|sub| sub.class_name == "CharacterMovementComponent"));
        for prop in ["bIsActive", "bReplicates"] {
            assert_eq!(
                sub_prop(&srv, dodo_guid, "PrimalInventoryComponent", prop),
                Some(PropValue::Bool(true)),
                "unmounted dino inventory {prop}"
            );
        }

        let forge_guid = *srv.world_to_net_guid.get(&forge_id).expect("forge guid");
        assert_eq!(
            sub_prop(&srv, forge_guid, "PrimalInventoryComponent", "bIsActive"),
            Some(PropValue::Bool(true))
        );
        assert_eq!(
            sub_prop(&srv, forge_guid, "PrimalInventoryComponent", "bReplicates"),
            Some(PropValue::Bool(true))
        );

        // Update path: a later stub team below the band re-normalizes too.
        let weight = |srv:&NetworkRuntime| sub_prop(srv,dodo_guid,"PrimalInventoryComponent","MaxInventoryWeight");
        assert_eq!(weight(&srv), Some(PropValue::Float(82.0)));
        world.set_prop_f32(dodo_id, "BabyAge", 0.25);
        gp.statuses.get_mut(&dodo_id).unwrap().max_values[Stat::Weight.index()] = 96.0;
        if let Some(stub) = gp.dino_stubs.get_mut(&dodo_id) {
            stub.team = ark_ai::perception::TargetingTeam::Tribe(9);
        }
        let _ = srv.sync_nearby_world_actors(&world, &gp);
        assert_eq!(weight(&srv), Some(PropValue::Float(96.0)));
        let actor = srv.udp.net.actors.get(&dodo_guid).unwrap();
        assert_eq!(
            dodo_layout.get_by_name(&actor.properties, "TargetingTeam"),
            Some(&PropValue::Int32(50_009))
        );
        let baby = world.names_mut().intern("bIsBaby");
        world.objects_mut().set_property(dodo_id, ue_archive::tagged::Property {
            name: baby, ty, size: 0, index: 0, tag: ue_archive::tagged::Tag::Bool(1), value: Vec::new(),
        });
        let _ = srv.sync_nearby_world_actors(&world, &gp);
        assert_eq!(weight(&srv), Some(PropValue::Float(24.0)));
        world.objects_mut().set_property(_dodo_inv, ue_archive::tagged::Property {
            name, ty, size: 0, index: 0, tag: ue_archive::tagged::Tag::Bool(0), value: Vec::new(),
        });
        gp.statuses.get_mut(&dodo_id).unwrap().infinite_weight = true;
        let _ = srv.sync_nearby_world_actors(&world, &gp);
        assert_eq!(weight(&srv), Some(PropValue::Float(24.0)));

        srv.a2s.stop();
    }

    #[test]
    fn heuristic_use_item_stats_regression_mammoth_water_ammo_skin() {
        // "mAMMOth" must never trip an ammo exclusion; saddles inherit bUseItemStats=true.
        assert!(heuristic_use_item_stats_for_class("PrimalItemArmor_MammothSaddle_C"));
        assert!(heuristic_use_item_stats_for_class("PrimalItemArmor_HideBoots_C"));
        assert!(heuristic_use_item_stats_for_class("PrimalItem_WeaponCrossbow_C"));
        // Engram fallback (Dec 18 live disconnect): Stone Club's cooked package is
        // absent from sparse Tiny content, so the engram builder's class-name
        // heuristic must still yield stats=true or the client drops the bunch.
        assert!(heuristic_use_item_stats_for_class("PrimalItem_WeaponStoneClub_C"));
        assert!(heuristic_use_item_stats_for_class("PrimalItem_WeaponStoneClub"));
        assert!(!heuristic_use_item_stats_for_class("TaxidermyTool_LR_C"));
        assert!(!heuristic_use_item_stats_for_class("PrimalItem_WeaponTaxidermyTool_C"));
        assert!(heuristic_use_item_stats_for_class("Whip_LR_C"));
        assert!(heuristic_use_item_stats_for_class("PrimalItem_WeaponWhip_C"));
        assert!(!heuristic_use_item_stats_for_class("PrimalItem_WeaponMagnifyingGlass_C"));
        assert!(!heuristic_use_item_stats_for_class("PrimalItem_WeaponSpyglass_C"));
        assert!(!heuristic_use_item_stats_for_class("PrimalItem_WeaponCompass_C"));
        assert!(!heuristic_use_item_stats_for_class("PrimalItem_WeaponPaintbrush_C"));
        assert!(!heuristic_use_item_stats_for_class("PrimalItem_WeaponBoomerang_US_C"));
        assert!(!heuristic_use_item_stats_for_class("PrimalItem_WeaponOilJar_US_C"));
        assert!(!heuristic_use_item_stats_for_class("PrimalItem_WeaponAlarmTrap_US_C"));
        assert!(!heuristic_use_item_stats_for_class("PrimalItem_WeaponPoisonTrap_US_C"));
        assert!(!heuristic_use_item_stats_for_class("PrimalItem_WeaponFishingNet_US_C"));
        // Water containers have durability but bUseItemStats=false.
        assert!(!heuristic_use_item_stats_for_class("PrimalItemConsumable_WaterJarCraftable_C"));
        assert!(!heuristic_use_item_stats_for_class("PrimalItemConsumable_WaterskinCraftable_C"));
        assert!(!heuristic_use_item_stats_for_class("PrimalItemConsumable_CanteenCraftable_C"));
        // Real ammo, skins, and structures never have item stats.
        assert!(!heuristic_use_item_stats_for_class("PrimalItemAmmo_ArrowStone_C"));
        assert!(!heuristic_use_item_stats_for_class("PrimalItemSkin_BoneHelmet_C"));
        assert!(!heuristic_use_item_stats_for_class("PrimalItemStructure_Bed_Simple_C"));
    }

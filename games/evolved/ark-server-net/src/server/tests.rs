    use super::*;
    use crate::bitstream::Guid;

    #[test]
    fn saturated_connections_still_send_reliable_rpcs_and_report_unknown_names() {
        use crate::stock_layouts::{CHARACTER_MOVEMENT_COMPONENT, SHOOTER_PLAYER_CONTROLLER};
        let movement = CHARACTER_MOVEMENT_COMPONENT.build_class_net_cache();
        let controller = SHOOTER_PLAYER_CONTROLLER.build_class_net_cache();
        let mut conn = NetConnection::new_ark_server();
        assert!(!skip_unreliable_rpc(&conn, &movement, "ClientAckGoodMove"));
        conn.queue_ack(34);
        // 14 packet bits, one ACK flag and 14 bits for the acknowledged ID.
        conn.queued_bits = -3 * 8;
        assert!(skip_unreliable_rpc(&conn, &movement, "ClientAckGoodMove"));
        assert!(!skip_unreliable_rpc(&conn, &controller, "ClientChatMessage"));
        conn.queued_bits = -4 * 8;
        assert!(!skip_unreliable_rpc(&conn, &movement, "ClientAckGoodMove"));
        conn.queued_bits = 8;
        for name in ["ClientAckGoodMove", "ClientAdjustPosition", "ClientVeryShortAdjustPosition"] {
            assert!(skip_unreliable_rpc(&conn, &movement, name));
        }
        assert!(!skip_unreliable_rpc(&conn, &controller, "ClientChatMessage"));
        assert!(!skip_unreliable_rpc(&conn, &controller, "UnknownRpc"));
    }

    fn peer(port: u16) -> SocketAddr {
        SocketAddr::from(([127, 0, 0, 1], port))
    }

    /// Inserts a synthetic client directly (no wire handshake) with the given
    /// handshake state and packet timestamps.
    #[allow(clippy::too_many_arguments)]
    fn add_client(
        server: &mut DedicatedNetServer,
        addr: SocketAddr,
        state: HandshakeState,
        steam_id: Option<u64>,
        last_recv: f64,
        last_send: f64,
        packets_sent: u64,
    ) -> u32 {
        let id = server.next_client_id;
        server.next_client_id += 1;
        let mut c = ClientSession::new(id, addr, 0xABCD);
        c.handshake.state = state;
        c.handshake.steam_id = steam_id;
        c.conn.stats.last_recv_time = last_recv;
        c.conn.stats.last_send_time = last_send;
        c.conn.stats.packets_sent = packets_sent;
        server.addr_to_client.insert(addr, id);
        server.clients.insert(id, c);
        id
    }

    /// (a) Raw UDP: an `AwaitingJoin` client stuck in a 60 s mod load receives a
    /// real UE4 keepalive every 0.5 s, so `packets_sent` (and thus the client's
    /// `LastReceiveTime`) keeps advancing. Nothing is emitted before the first
    /// packet ever sent (`packets_sent == 0` guards handshake ordering).
    #[test]
    fn keepalive_emitted_during_long_awaiting_join_load_raw_udp() {
        let mut server = DedicatedNetServer::new(HandshakeConfig::default());
        // Never sent anything yet: no keepalive may disrupt the first packet.
        let fresh = add_client(
            &mut server,
            peer(41001),
            HandshakeState::AwaitingJoin,
            Some(76561198000000001),
            10.0,
            10.0,
            0,
        );
        let out = server.tick_replicate(0.033, 20.0).unwrap();
        assert!(out.is_empty(), "no keepalive before first handshake packet: {out:?}");
        assert_eq!(server.clients[&fresh].conn.stats.packets_sent, 0);
        server.clients.remove(&fresh);
        server.addr_to_client.remove(&peer(41001));

        let cid = add_client(
            &mut server,
            peer(41002),
            HandshakeState::AwaitingJoin,
            Some(76561198000000001),
            10.0,
            10.0,
            1,
        );
        // 60 s load, ticked every 0.5 s: one keepalive per tick.
        for i in 1..=120u64 {
            let now = 10.0 + 0.5 * i as f64;
            let out = server.tick_replicate(0.5, now).unwrap();
            assert_eq!(out.len(), 1, "expected one keepalive at t={now}: {out:?}");
            assert_eq!(out[0].0, peer(41002));
            assert_eq!(server.clients[&cid].conn.stats.packets_sent, 1 + i);
            assert_eq!(server.clients[&cid].conn.stats.last_send_time, now);
        }
        // Between intervals: nothing.
        let out = server.tick_replicate(0.2, 70.2).unwrap();
        assert!(out.is_empty(), "no keepalive before 0.5 s elapsed: {out:?}");
    }

    /// (a, SNS) The same keepalive, SNS-wrapped, reaches an SNS peer as a data
    /// frame carrying the UE4 keepalive payload.
    #[test]
    fn keepalive_emitted_during_long_awaiting_join_load_sns() {
        let mut server = DedicatedNetServer::new(HandshakeConfig::default());
        let addr = peer(41003);
        let cid = add_client(
            &mut server,
            addr,
            HandshakeState::AwaitingJoin,
            Some(76561198000000001),
            5.0,
            5.0,
            3,
        );
        server.sns.insert_test_session(addr, 5.0);

        let out = server.tick_replicate(0.6, 5.6).unwrap();
        assert_eq!(out.len(), 1, "one SNS-wrapped keepalive expected: {out:?}");
        assert_eq!(out[0].0, addr);
        assert_eq!(out[0].1[0], 0x80, "SNS data-frame marker: {:02x?}", &out[0].1[..4]);
        assert_eq!(server.clients[&cid].conn.stats.packets_sent, 4);
        assert_eq!(server.clients[&cid].conn.stats.last_send_time, 5.6);

        // Next interval emits again (60 s load would repeat this every 0.5 s).
        let out = server.tick_replicate(0.5, 6.1).unwrap();
        assert_eq!(out.len(), 1);
        assert_eq!(server.clients[&cid].conn.stats.packets_sent, 5);
    }

    /// (b) A joined client silent > 45 s is pruned with `PlayerDisconnected`,
    /// removed from `clients`, `addr_to_client`, and SNS.
    #[test]
    fn joined_client_silent_over_45s_is_pruned() {
        let mut server = DedicatedNetServer::new(HandshakeConfig::default());
        let addr = peer(41004);
        let cid = add_client(
            &mut server,
            addr,
            HandshakeState::Joined,
            Some(76561198090749127),
            100.0,
            100.0,
            9,
        );
        server.sns.insert_test_session(addr, 100.0);

        // 44 s of silence: still alive.
        assert!(server.prune_timed_out_clients(144.0).is_empty());
        assert!(server.clients.contains_key(&cid));

        let events = server.prune_timed_out_clients(146.0);
        assert_eq!(events.len(), 1);
        match &events[0] {
            ServerEvent::PlayerDisconnected { connection_id, reason } => {
                assert_eq!(*connection_id, cid);
                assert!(reason.contains("timed out"), "reason: {reason}");
            }
            other => panic!("expected PlayerDisconnected, got {other:?}"),
        }
        assert!(!server.clients.contains_key(&cid));
        assert!(!server.addr_to_client.contains_key(&addr));
        assert!(server.sns.session(&addr).is_none());
    }

    /// (c) A handshaking client gets the generous 180 s window: alive at 120 s
    /// of silence, pruned past 180 s. A client that never recorded receive
    /// activity (`last_recv_time == 0.0`) is never pruned.
    #[test]
    fn handshaking_client_uses_180s_timeout_and_zero_activity_never_pruned() {
        let mut server = DedicatedNetServer::new(HandshakeConfig::default());
        let cid = add_client(
            &mut server,
            peer(41005),
            HandshakeState::AwaitingJoin,
            Some(76561198000000002),
            100.0,
            100.0,
            2,
        );
        let synthetic = add_client(
            &mut server,
            peer(41006),
            HandshakeState::AwaitingJoin,
            None,
            0.0,
            0.0,
            0,
        );

        assert!(server.prune_timed_out_clients(220.0).is_empty(), "120 s silent must survive");
        assert!(server.clients.contains_key(&cid));

        let events = server.prune_timed_out_clients(281.0);
        assert_eq!(events.len(), 1, "only the timed-out handshaking client prunes");
        assert!(matches!(
            &events[0],
            ServerEvent::PlayerDisconnected { connection_id, .. } if *connection_id == cid
        ));
        assert!(!server.clients.contains_key(&cid));
        // Never-recorded activity: untouched even at absurd times.
        assert!(server.prune_timed_out_clients(999_999.0).is_empty());
        assert!(server.clients.contains_key(&synthetic));
    }

    /// Drives one raw-UDP client through Hello -> Login -> Join, returning the
    /// events emitted by the Join packet.
    fn drive_join(
        server: &mut DedicatedNetServer,
        addr: SocketAddr,
        steam_id: u64,
        name: &str,
        t: f64,
    ) -> Vec<ServerEvent> {
        let mut cc = NetConnection::new();
        let feed = |cc: &mut NetConnection, server: &mut DedicatedNetServer, at: f64| {
            let mut evs = Vec::new();
            for (_pid, pkt) in cc.flush_net(at) {
                let (replies, e) = server.on_udp_packet(addr, &pkt, at + 0.02).unwrap();
                evs.extend(e);
                for (_to, r) in replies {
                    let _ = cc.received_packet(&r, at + 0.04);
                }
            }
            evs
        };

        cc.send_bunch(
            ControlMessage::Hello {
                is_little_endian: 1,
                client_info: String::new(),
                remote_network_version: server.config.network_version,
                remote_network_features: server.config.network_features,
                checksum_guid: Guid::ZERO,
                client_checksum: 0,
            }
            .to_bunch(true),
        )
        .unwrap();
        let _ = feed(&mut cc, server, t);

        cc.send_bunch(
            ControlMessage::Login {
                client_response: "ok".into(),
                request_url: format!("TheIsland?Name={name}"),
                unique_id: UniqueNetIdRepl::steam(steam_id),
                flags: 0,
            }
            .to_bunch(false),
        )
        .unwrap();
        let _ = feed(&mut cc, server, t + 1.0);

        cc.send_bunch(ControlMessage::Netspeed { net_speed: 65_000 }.to_bunch(false))
            .unwrap();
        cc.send_bunch(ControlMessage::Join { join_token: 77 }.to_bunch(false))
            .unwrap();
        feed(&mut cc, server, t + 2.0)
    }

    /// (d) Reconnecting with the same SteamID evicts the stale older connection:
    /// `PlayerDisconnected` (superseded) precedes `PlayerJoined`, and the old
    /// client/SNS session are gone.
    #[test]
    fn duplicate_steam_id_reconnect_evicts_stale_connection_first() {
        let mut server = DedicatedNetServer::new(HandshakeConfig::default());
        let steam = 76561198090749127u64;
        let first_addr = peer(41010);
        let second_addr = peer(41011);

        let evs1 = drive_join(&mut server, first_addr, steam, "Ghost", 10.0);
        let old_cid = match evs1.as_slice() {
            [ServerEvent::PlayerJoined { connection_id, .. }] => *connection_id,
            other => panic!("expected single PlayerJoined, got {other:?}"),
        };
        server.sns.insert_test_session(first_addr, 12.0);

        let evs2 = drive_join(&mut server, second_addr, steam, "Back", 20.0);
        assert_eq!(evs2.len(), 2, "expected disconnect-then-join, got {evs2:?}");
        match &evs2[0] {
            ServerEvent::PlayerDisconnected { connection_id, reason } => {
                assert_eq!(*connection_id, old_cid);
                assert_eq!(reason, &format!("superseded by reconnect (cid={})", match &evs2[1] {
                    ServerEvent::PlayerJoined { connection_id, .. } => *connection_id,
                    other => panic!("expected PlayerJoined second, got {other:?}"),
                }));
            }
            other => panic!("expected PlayerDisconnected first, got {other:?}"),
        }
        let new_cid = match &evs2[1] {
            ServerEvent::PlayerJoined { connection_id, steam_id, .. } => {
                assert_eq!(*steam_id, steam);
                *connection_id
            }
            other => panic!("expected PlayerJoined second, got {other:?}"),
        };
        assert_ne!(new_cid, old_cid);
        assert!(!server.clients.contains_key(&old_cid), "stale client must be evicted");
        assert!(!server.addr_to_client.contains_key(&first_addr));
        assert!(server.sns.session(&first_addr).is_none(), "stale SNS session must be removed");
        assert!(server.clients.contains_key(&new_cid));
    }

    /// Drains the client's queued bunches into wire packets and returns
    /// their total byte size (packet framing included).
    fn drain_wire_bytes(server: &mut DedicatedNetServer, cid: u32, t: f64) -> usize {
        server
            .clients
            .get_mut(&cid)
            .expect("client present")
            .conn
            .flush_net(t)
            .iter()
            .map(|(_, pkt)| pkt.len())
            .sum()
    }

    #[test]
    fn placed_world_settings_opens_with_only_the_runtime_gravity_delta() {
        use crate::{actor_channel::ContentBlockHeader, bitstream::BitReader};
        use ark_package::level::WorldSettingsExport;

        let mut server = DedicatedNetServer::new(HandshakeConfig::default());
        let reg = server.register_stock_ark_classes();
        let world = server.spawn_world_singletons(&reg, "Test", 1, 0., 0., false).unwrap();
        let fallback = world.world_settings;
        let mut cooked = WorldSettingsExport {
            path: "/Game/Maps/TestMap.TestMap:PersistentLevel.Settings".into(),
            class_path: "/Script/WrongPackage.PrimalWorldSettings".into(),
            package_guid: [7; 16],
            time_dilation: 0.75,
            matinee_time_dilation: 0.5,
            gravity_z: 0.0,
        };
        assert_eq!(server.bind_placed_world_settings(fallback, &cooked), None);
        assert!(server.actors.contains_key(&fallback));
        cooked.class_path = "/Script/ShooterGame.PrimalWorldSettings".into();
        let guid = server.bind_placed_world_settings(fallback, &cooked).unwrap();
        assert_eq!(server.actors.len(), 3);
        assert!(!server.actors.contains_key(&fallback));
        assert!(server.actors[&guid].meta.always_relevant);

        let cid = add_client(&mut server, peer(41008), HandshakeState::Joined, None, 0., 0., 0);
        server.replicate_actor_for_client(cid, guid, 1.0).unwrap();
        let packets = server.clients.get_mut(&cid).unwrap().conn.flush_net(1.0);
        let mut client = NetConnection::new();
        let bunches: Vec<_> = packets.iter().flat_map(|(_, bytes)| {
            client.received_packet(bytes, 1.1).unwrap().delivered_bunches
        }).collect();
        let [bunch] = bunches.as_slice() else { panic!("expected one open bunch") };
        assert!(bunch.open && bunch.has_guids);
        let mut reader = BitReader::new(&bunch.data, bunch.num_bits).unwrap();
        let mut pm = PackageMapClient::new();
        let mut cache = NetGuidCache::new();
        pm.read_export_block(&mut reader, &mut cache).unwrap();
        let spawn = ActorSpawnHeader::read_from(&mut reader, &mut pm, &mut cache).unwrap();
        assert_eq!(spawn.actor_guid, guid);
        assert_eq!(spawn.archetype_guid, NetworkGuid::INVALID);
        assert_eq!(cache.full_path(guid).unwrap(), cooked.path.replace(':', "."));
        let header = ContentBlockHeader::read_from(&mut reader, guid, &mut pm, &mut cache).unwrap();
        assert!(header.is_actor && header.has_rep_layout);
        let bits = reader.read_int_packed().unwrap() as usize;
        assert_eq!(reader.bits_left(), bits);
        let layout = &server.layouts["WorldSettings"];
        let mut values = layout.default_values();
        let delta = layout.receive_properties(&mut reader, &mut values, &mut pm, &mut cache).unwrap();
        assert_eq!(delta.changed_properties, ["WorldGravityZ"]);
        assert_eq!(layout.get_by_name(&values, "WorldGravityZ"), Some(&PropValue::Float(-980.0)));
        assert!(reader.at_end());
    }

    #[test]
    fn channel_reopen_resends_unchanged_inventory_against_a_fresh_baseline() {
        fn opening(cached: bool, active: bool) -> Vec<(i32, Vec<u8>)> {
            let mut server = DedicatedNetServer::new(HandshakeConfig::default());
            let reg = server.register_stock_ark_classes();
            let cid = add_client(&mut server, peer(41022), HandshakeState::Joined, None, 10., 10., 1);
            let pawn = server.spawn_actor("ShooterCharacter", reg.shooter_character_archetype,
                "Pawn", Vec3::ZERO, Rotator::ZERO).unwrap();
            let inv = server.attach_subobject(pawn, "PrimalInventoryComponent",
                reg.inventory_component_class, "PrimalInventory1", true).unwrap();
            assert!(server.set_subobject_property(pawn, inv, "bIsActive", PropValue::Bool(active)));
            if cached {
                let values = server.actors[&pawn].subobjects[0].properties.clone();
                server.clients.get_mut(&cid).unwrap().subobject_rep_states.insert(inv, RepState { values });
            }
            server.replicate_actor_for_client(cid, pawn, 11.).unwrap();
            server.clients.get_mut(&cid).unwrap().conn.flush_net(11.)
        }
        let fresh = opening(false, true);
        assert_ne!(fresh, opening(false, false));
        assert_eq!(fresh, opening(true, true));
    }

    /// Stage 147-B: post-load singleton + HUD re-assertion opens missing
    /// singleton channels, re-sends state on already-open ones (shadow reset
    /// beats the diff no-op), keeps the live GameState values intact, and
    /// queues a fresh `ClientSetHUDAndInitUIScenes`.
    #[test]
    fn inventory_path_requires_an_open_parent_and_exact_inventory_component() {
        let mut server = DedicatedNetServer::new(HandshakeConfig::default());
        let reg = server.register_stock_ark_classes();
        let cid = add_client(&mut server, peer(41021), HandshakeState::Joined, None, 10.0, 10.0, 1);
        let pawn = server.spawn_actor("ShooterCharacter", reg.shooter_character_archetype,
            "Pawn", Vec3::ZERO, Rotator::ZERO).unwrap();
        let inv = server.attach_subobject(pawn, "PrimalInventoryComponent",
            reg.inventory_component_class, "PrimalInventory1", true).unwrap();
        let path = |name: &str| {
            let mut writer = crate::bitstream::BitWriter::new();
            writer.write_u32(pawn.0);
            writer.write_fstring(name);
            writer.into_bytes()
        };
        let resolve = |s: &DedicatedNetServer, bytes: &[u8]| {
            resolve_inventory_path(bytes, &s.clients[&cid], &s.actors, &s.guid_cache)
        };
        let mut bytes = path("PrimalInventory1");
        assert_eq!(resolve(&server, &bytes), None);
        server.replicate_actor_for_client(cid, pawn, 11.0).unwrap();
        assert_eq!(resolve(&server, &bytes), Some(inv));
        assert_eq!(resolve(&server, &path("Other")), None);
        bytes.push(0);
        assert_eq!(resolve(&server, &bytes), None);
    }

    #[test]
    fn reassert_world_singletons_and_hud_opens_and_resends_singletons_and_hud() {
        let mut server = DedicatedNetServer::new(HandshakeConfig::default());
        let reg = server.register_stock_ark_classes();
        let cid = add_client(
            &mut server,
            peer(41020),
            HandshakeState::Joined,
            Some(76561198000014720),
            10.0,
            10.0,
            1,
        );
        let world = server
            .spawn_world_singletons(&reg, "ReassertSession", 3, 45_000.0, 999.0, false)
            .expect("spawn world singletons");
        // No world singletons replicated yet (`world: None`): their channels
        // must be opened by the re-assert, not assumed present.
        let guids = server
            .spawn_post_join_player(
                &reg,
                None,
                &PostJoinPlayerConfig {
                    connection_id: cid,
                    steam_id: 76561198000014720,
                    player_id: 14720,
                    player_name: "ReassertTester".into(),
                    tribe_name: String::new(),
                    targeting_team: 50_000,
                    spawn_location: Vec3::new(10.0, 20.0, 96.0),
                    spawn_rotation: Rotator::ZERO,
                    max_health: 100.0,
                    current_health: 100.0,
                    max_inventory_weight: 200.0,
                    base_character_level: 1,
                    include_unique_id: true,
                },
            )
            .expect("spawn post-join player");
        assert!(
            !server.clients[&cid].actor_channels.contains_key(&world.game_state),
            "precondition: no GameState channel before re-assert"
        );
        drain_wire_bytes(&mut server, cid, 11.0);
        assert!(!server.clients[&cid].conn.has_pending_data(), "precondition: wire drained");

        // Path 1: channels not yet open on this client -> open + replicate.
        server
            .reassert_world_singletons_and_hud(
                cid,
                guids.player_controller,
                guids.character,
                reg.shooter_hud_class,
                &world,
            )
            .expect("reassert with unopened singleton channels");
        for guid in [world.world_settings, world.day_cycle_manager, world.game_state] {
            let channel = server.clients[&cid]
                .actor_channels
                .get(&guid)
                .unwrap_or_else(|| panic!("singleton {guid:?} channel must be opened by re-assert"));
            assert!(channel.opened, "singleton {guid:?} channel must be opened");
        }
        assert!(
            server.clients[&cid].conn.has_pending_data(),
            "re-assert must queue the HUD re-send (and singleton bunches)"
        );
        // Live GameState values survive the re-assert untouched.
        let gs = &server.actors[&world.game_state];
        let gs_layout = &server.layouts[&gs.class_name];
        assert_eq!(
            gs_layout.get_by_name(&gs.properties, "MatchState"),
            Some(&PropValue::Name(NetName::Dynamic { name: "InProgress".into(), number: 0 }))
        );
        assert_eq!(gs_layout.get_by_name(&gs.properties, "bIsDediServer"), Some(&PropValue::Bool(true)));
        assert_eq!(gs_layout.get_by_name(&gs.properties, "DayNumber"), Some(&PropValue::Int32(3)));
        drain_wire_bytes(&mut server, cid, 12.0);

        // Control: a bare replicate of the already-open, unchanged GameState
        // diffs to a no-op and queues nothing.
        server.replicate_actor_for_client(cid, world.game_state, 12.0).expect("bare replicate");
        assert!(
            !server.clients[&cid].conn.has_pending_data(),
            "unchanged GameState must diff to a no-op without the dirty reset"
        );

        // Path 2: channels already open -> dirty reset forces a real re-send.
        // Measure against a HUD-only control (same RPCs re-assert sends, no
        // singleton state): re-assert must move strictly more wire bytes.
        server
            .send_client_rpc(cid, guids.player_controller, "ClientRestart", &[PropValue::Object(guids.character)])
            .expect("control ClientRestart");
        server
            .send_client_rpc(
                cid,
                guids.player_controller,
                "ClientSetHUDAndInitUIScenes",
                &[PropValue::Object(reg.shooter_hud_class)],
            )
            .expect("control HUD RPC");
        let control_bytes = drain_wire_bytes(&mut server, cid, 13.0);

        server
            .reassert_world_singletons_and_hud(
                cid,
                guids.player_controller,
                guids.character,
                reg.shooter_hud_class,
                &world,
            )
            .expect("reassert with already-open singleton channels");
        let reassert_bytes = drain_wire_bytes(&mut server, cid, 14.0);
        assert!(
            reassert_bytes > control_bytes,
            "open-channel re-assert must re-send singleton state beyond the HUD/restart RPCs \
             (reassert={reassert_bytes}B vs control={control_bytes}B)"
        );
        for guid in [world.world_settings, world.day_cycle_manager, world.game_state] {
            assert!(
                server.clients[&cid].actor_channels[&guid].opened,
                "singleton {guid:?} channel stays opened after re-assert"
            );
        }

        // Unknown client fails loud instead of silently queuing nothing.
        let err = server
            .reassert_world_singletons_and_hud(999_999, guids.player_controller, guids.character, reg.shooter_hud_class, &world)
            .expect_err("unknown cid must error");
        assert!(err.contains("999999"), "error names the client: {err}");
    }

    #[test]
    fn world_containers_never_replicate_before_player_controller_channel_opens() {
        let mut server = DedicatedNetServer::new(HandshakeConfig::default());
        let reg = server.register_stock_ark_classes();
        let world = server
            .spawn_world_singletons(&reg, "TheIsland", 1, 43200.0, 100.0, true)
            .expect("world singletons");

        // Spawn a high-priority bAlwaysRelevant supply crate BEFORE the client joins.
        let crate_guid = server
            .spawn_actor(
                "PrimalStructureItemContainer_SupplyCrate",
                reg.primal_structure_class,
                "SupplyCrate_Level15_C_1",
                Vec3::new(1000.0, 2000.0, 500.0),
                Rotator::ZERO,
            )
            .expect("spawn supply crate");
        if let Some(a) = server.actors.get_mut(&crate_guid) {
            a.meta.always_relevant = true;
            a.meta.net_priority = 50.0;
        }

        // Client joins; before PlayerController is even spawned, tick_replicate must NOT
        // replicate the supply crate (which would trip UE4's `Client had no PlayerController
        // when received a PrimalInventoryComponent!` assertion).
        let evs = drive_join(&mut server, peer(41099), 76561198090749199, "CrateSafe", 10.0);
        let cid = match evs.as_slice() {
            [ServerEvent::PlayerJoined { connection_id, .. }] => *connection_id,
            other => panic!("expected PlayerJoined, got {other:?}"),
        };
        let _ = server.tick_replicate(0.05, 13.0).expect("tick before PC");
        assert!(
            !server.clients[&cid].actor_channels.contains_key(&crate_guid),
            "supply crate must NOT open before ShooterPlayerController exists"
        );

        // Spawn the client's post-join PlayerController + Pawn.
        let guids = server
            .spawn_post_join_player(
                &reg,
                Some(world),
                &PostJoinPlayerConfig {
                    connection_id: cid,
                    steam_id: 76561198090749199,
                    player_id: 99,
                    player_name: "CrateSafe".into(),
                    tribe_name: String::new(),
                    targeting_team: 50_099,
                    spawn_location: Vec3::new(0.0, 0.0, 100.0),
                    spawn_rotation: Rotator::ZERO,
                    max_health: 100.0,
                    current_health: 100.0,
                    max_inventory_weight: 200.0,
                    base_character_level: 1,
                    include_unique_id: false,
                },
            )
            .expect("spawn player");
        assert!(
            server.clients[&cid].actor_channels.contains_key(&guids.player_controller),
            "ShooterPlayerController channel is open"
        );
        // Next tick (now that PC channel is open) replicates the supply crate safely.
        let _ = server.tick_replicate(0.05, 13.2).expect("tick after PC open");
        assert!(
            server.clients[&cid].actor_channels.contains_key(&crate_guid),
            "supply crate replicates safely once ShooterPlayerController is open"
        );
    }

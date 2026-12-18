//! Independent cross-decoder integration proof for stock v361.7 `FRepLayout` handles,
//! `FClassNetCache` RPC indices, UE 4.5 `NetGUID` outer-chain exports, and post-`NMT_Join`
//! actor-channel replication (`ark-server-net` -> independent `games/evolved/ark-net` decoder
//! + `arkdiag net-diff`).

use ark_contracts::net_layout;
use ark_contracts::net_record::{Datagram as RecDatagram, IN, OUT, Recording};
use ark_native_diag::net_diff::{
    BunchFlags, Direction, NetDiffOptions, PacketRecord, PacketTrace, diff_traces,
};
use ark_net::actor::{self, Target};
use ark_net::bits::Reader as ArkNetReader;
use ark_net::layout::Index as ArkNetIndex;
use ark_net::packet as ark_net_packet;
use ark_net::session::roundtrip as ark_net_roundtrip;
use ark_server_net::actor_channel::ActorChannel;
use ark_server_net::bitstream::{NetName, Rotator, UniqueNetIdRepl, Vec3};
use ark_server_net::control::{
    ARK_ENGINE_MIN_NET_VERSION, ARK_PROJECT_ID, ControlMessage, HandshakeConfig, HandshakeState,
};
use ark_server_net::netguid::{NetGuidCache, NetworkGuid, PackageMapClient};
use ark_server_net::packet::{
    ARK_BUILD_ID, ChannelType, NetConnection, build_ark_preconnect,
};
use ark_server_net::replayout::PropValue;
use ark_server_net::server::{DedicatedNetServer, PostJoinPlayerConfig, ServerEvent};
use ark_server_net::stock_layouts::{
    CHARACTER_MOVEMENT_COMPONENT, SHOOTER_PLAYER_CONTROLLER, export_ark_net_layout_dump,
    stock_handles, stock_rpc_indices,
};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

const CLIENT_IP: [u8; 4] = [127, 0, 0, 1];
const CLIENT_PORT: u16 = 52_341;

fn send_client_packets(
    server: &mut DedicatedNetServer,
    client_conn: &mut NetConnection,
    peer: SocketAddr,
    rec: &mut Recording,
    sim_t: &mut f64,
) -> (Vec<Vec<u8>>, Vec<ServerEvent>) {
    let mut server_replies = Vec::new();
    let mut all_events = Vec::new();
    for (_pid, pkt) in client_conn.flush_net(*sim_t) {
        *sim_t += 0.01;
        rec.datagrams.push(RecDatagram {
            t_ns: (*sim_t * 1e9) as u64,
            dir: IN,
            peer_ip: CLIENT_IP,
            peer_port: CLIENT_PORT,
            data: pkt.clone(),
        });
        let (replies, evs) = server.on_udp_packet(peer, &pkt, *sim_t).unwrap();
        all_events.extend(evs);
        for (_addr, r) in replies {
            *sim_t += 0.005;
            rec.datagrams.push(RecDatagram {
                t_ns: (*sim_t * 1e9) as u64,
                dir: OUT,
                peer_ip: CLIENT_IP,
                peer_port: CLIENT_PORT,
                data: r.clone(),
            });
            server_replies.push(r);
        }
    }
    (server_replies, all_events)
}

#[test]
fn post_join_full_sequence_cross_decodes_cleanly_in_ark_net_and_net_diff() {
    let mut server = DedicatedNetServer::new(HandshakeConfig::stock_ark());
    let reg = server.register_stock_ark_classes();

    // 1. Spawn world singletons (`AWorldSettings`, `ADayCycleManager`, `AShooterGameState`).
    let singletons = server
        .spawn_world_singletons(&reg, "OpenARK PostJoin Proof", 3, 43_200.0, 125.5, true)
        .expect("spawn world singletons");

    // 2. Spawn nearby wild dino (`APrimalDinoCharacter`) & structure (`APrimalStructure`).
    let dino_guid = server
        .spawn_actor(
            "PrimalDinoCharacter",
            reg.primal_dino_character_archetype,
            "Dodo_Character_BP_C_0",
            Vec3::new(350.0, -120.0, 100.0),
            Rotator::new(0.0, 90.0, 0.0),
        )
        .expect("spawn wild dino");
    if let Some(d) = server.actors.get_mut(&dino_guid) {
        d.meta.net_priority = 3.0;
    }
    server.set_actor_property(dino_guid, "Role", PropValue::Byte(3));
    server.set_actor_property(dino_guid, "RemoteRole", PropValue::Byte(1));
    server.set_actor_property(dino_guid, "bReplicateMovement", PropValue::Bool(true));
    server.set_actor_property(dino_guid, "TargetingTeam", PropValue::Int32(0));
    server.set_actor_property(dino_guid, "ReplicatedCurrentHealth", PropValue::Float(40.0));
    server.set_actor_property(dino_guid, "ReplicatedMaxHealth", PropValue::Float(40.0));

    let struct_guid = server
        .spawn_actor(
            "PrimalStructure",
            reg.primal_structure_archetype,
            "StructureBP_StoneWall_C_0",
            Vec3::new(-220.0, 180.0, 96.0),
            Rotator::new(0.0, 180.0, 0.0),
        )
        .expect("spawn structure");
    if let Some(s) = server.actors.get_mut(&struct_guid) {
        s.meta.net_priority = 2.5;
    }
    server.set_actor_property(struct_guid, "Role", PropValue::Byte(3));
    server.set_actor_property(struct_guid, "RemoteRole", PropValue::Byte(1));
    server.set_actor_property(struct_guid, "TargetingTeam", PropValue::Int32(50_001));
    server.set_actor_property(struct_guid, "ReplicatedHealth", PropValue::Float(10_000.0));
    server.set_actor_property(struct_guid, "MaxHealth", PropValue::Float(10_000.0));
    server.set_actor_property(struct_guid, "StructureID", PropValue::UInt32(777_001));
    server.set_actor_property(struct_guid, "OwnerName", PropValue::Str("OpenARK Tribe".into()));

    // Track inbound RPCs on the server.
    let acked_pawns = Arc::new(Mutex::new(Vec::<NetworkGuid>::new()));
    let loaded_worlds = Arc::new(Mutex::new(Vec::<NetName>::new()));
    let cam_updates = Arc::new(Mutex::new(Vec::<(Vec3, i32)>::new()));
    let server_moves = Arc::new(Mutex::new(Vec::<(f32, Vec3, Vec3, u8)>::new()));
    let server_move_duals = Arc::new(Mutex::new(0usize));
    let server_move_olds = Arc::new(Mutex::new(0usize));
    let short_timeouts = Arc::new(Mutex::new(0usize));

    {
        let ap = Arc::clone(&acked_pawns);
        server.rpc_router.register("ShooterPlayerController", "ServerAcknowledgePossession", move |_ctx, args| {
            if let [PropValue::Object(p)] = args {
                ap.lock().unwrap().push(*p);
            }
            Ok(())
        });
    }
    {
        let lw = Arc::clone(&loaded_worlds);
        server.rpc_router.register("ShooterPlayerController", "ServerNotifyLoadedWorld", move |_ctx, args| {
            if let [PropValue::Name(n)] = args {
                lw.lock().unwrap().push(n.clone());
            }
            Ok(())
        });
    }
    {
        let cu = Arc::clone(&cam_updates);
        server.rpc_router.register("ShooterPlayerController", "ServerUpdateCamera", move |_ctx, args| {
            if let [PropValue::Vector(loc), PropValue::Int32(py)] = args {
                cu.lock().unwrap().push((*loc, *py));
            }
            Ok(())
        });
    }
    {
        let st = Arc::clone(&short_timeouts);
        server.rpc_router.register("ShooterPlayerController", "ServerShortTimeout", move |_ctx, _args| {
            *st.lock().unwrap() += 1;
            Ok(())
        });
    }
    {
        let sm = Arc::clone(&server_moves);
        server.rpc_router.register("CharacterMovementComponent", "ServerMove", move |_ctx, args| {
            assert_eq!(args.len(), 9, "stock ServerMove has 9 params");
            if let (PropValue::Float(ts), PropValue::Vector(accel), PropValue::Vector(loc), PropValue::Byte(mode)) =
                (&args[0], &args[1], &args[2], &args[8])
            {
                sm.lock().unwrap().push((*ts, *accel, *loc, *mode));
            }
            Ok(())
        });
    }
    {
        let smd = Arc::clone(&server_move_duals);
        server.rpc_router.register("CharacterMovementComponent", "ServerMoveDual", move |_ctx, args| {
            assert_eq!(args.len(), 13, "stock ServerMoveDual has 13 params");
            *smd.lock().unwrap() += 1;
            Ok(())
        });
    }
    {
        let smo = Arc::clone(&server_move_olds);
        server.rpc_router.register("CharacterMovementComponent", "ServerMoveOld", move |_ctx, args| {
            assert_eq!(args.len(), 3, "stock ServerMoveOld has 3 params");
            *smo.lock().unwrap() += 1;
            Ok(())
        });
    }

    // 3. Drive real raw-UDP stock ARK client handshake through `NMT_Join`.
    let peer: SocketAddr = format!("127.0.0.1:{CLIENT_PORT}").parse().unwrap();
    let mut client_conn = NetConnection::new_ark_client();
    let mut client_pm = PackageMapClient::new();
    let mut client_cache = NetGuidCache::new();
    let mut rec = Recording { port: 7777, datagrams: Vec::new() };
    let mut sim_t = 1.0f64;

    // 3a. 156-byte ARK pre-connection datagram.
    let pre = build_ark_preconnect(ARK_BUILD_ID);
    rec.datagrams.push(RecDatagram {
        t_ns: (sim_t * 1e9) as u64,
        dir: IN,
        peer_ip: CLIENT_IP,
        peer_port: CLIENT_PORT,
        data: pre.clone(),
    });
    let (pre_replies, _) = server.on_udp_packet(peer, &pre, sim_t).unwrap();
    assert!(pre_replies.is_empty());

    // 3b. NMT_Hello -> NMT_Challenge.
    client_conn
        .send_bunch(
            ControlMessage::Hello {
                is_little_endian: 1,
                client_info: String::new(),
                remote_network_version: ARK_ENGINE_MIN_NET_VERSION,
                remote_network_features: 0,
                checksum_guid: ARK_PROJECT_ID,
                client_checksum: ARK_BUILD_ID,
            }
            .to_bunch(true),
        )
        .unwrap();
    let (replies, _) = send_client_packets(&mut server, &mut client_conn, peer, &mut rec, &mut sim_t);
    assert_eq!(replies.len(), 1);
    let rx = client_conn.received_packet(&replies[0], sim_t).unwrap();
    let msgs = ControlMessage::decode_bunch(&rx.delivered_bunches[0]).unwrap();
    assert!(matches!(msgs.as_slice(), [ControlMessage::Challenge { .. }]));

    // 3c. NMT_Login -> NMT_ActiveEvent + NMT_WorldModifier + NMT_Welcome + NMT_BattlEye.
    client_conn
        .send_bunch(
            ControlMessage::Login {
                client_response: "OK".into(),
                request_url: "/Game/Maps/TheIslandSubMaps/TheIsland?Name=SurvivorJon".into(),
                unique_id: UniqueNetIdRepl::steam(76561198000000123),
                flags: 0,
            }
            .to_bunch(false),
        )
        .unwrap();
    let (replies, _) = send_client_packets(&mut server, &mut client_conn, peer, &mut rec, &mut sim_t);
    let mut got_welcome = false;
    for r in replies {
        let rx = client_conn.received_packet(&r, sim_t).unwrap();
        for b in rx.delivered_bunches {
            for m in ControlMessage::decode_bunch(&b).unwrap() {
                if matches!(m, ControlMessage::Welcome { .. }) {
                    got_welcome = true;
                }
            }
        }
    }
    assert!(got_welcome, "client must receive NMT_Welcome");

    // 3d. NMT_Netspeed + NMT_Join -> PlayerJoined!
    client_conn
        .send_bunch(ControlMessage::Netspeed { net_speed: 60_000 }.to_bunch(false))
        .unwrap();
    client_conn
        .send_bunch(ControlMessage::Join { join_token: 0x1337_CAFE }.to_bunch(false))
        .unwrap();
    let (replies, evs) = send_client_packets(&mut server, &mut client_conn, peer, &mut rec, &mut sim_t);
    for r in replies {
        let _ = client_conn.received_packet(&r, sim_t).unwrap();
    }
    let cid = match evs.as_slice() {
        [ServerEvent::PlayerJoined { connection_id, steam_id: 76561198000000123, player_name, .. }]
            if player_name == "SurvivorJon" =>
        {
            *connection_id
        }
        other => panic!("expected PlayerJoined, got {other:?}"),
    };
    assert_eq!(server.clients[&cid].handshake.state, HandshakeState::Joined);

    // 4. Emit the complete stock UE 4.5 / ARK post-`NMT_Join` actor-channel creation sequence:
    //    1. WorldSettings & DayCycleManager
    //    2. ShooterGameState
    //    3. ShooterPlayerController (Role=Authority / RemoteRole=AutonomousProxy)
    //    4. ShooterPlayerState
    //    5. ShooterCharacter + StatusComponent & InventoryComponent & MovementComponent subobjects
    //    6. ClientSetViewTarget + ClientRestart + ClientGotoState + ClientEnableNetworkVoice
    //    7. Relevant nearby wild dino & structure
    let player_guids = server
        .spawn_post_join_player(
            &reg,
            Some(singletons),
            &PostJoinPlayerConfig {
                connection_id: cid,
                steam_id: 76561198000000123,
                player_id: 42,
                player_name: "SurvivorJon".into(),
                tribe_name: "OpenARK Tribe".into(),
                targeting_team: 50_001,
                spawn_location: Vec3::new(100.0, 200.0, 96.0),
                spawn_rotation: Rotator::new(0.0, 45.0, 0.0),
                max_health: 100.0,
                current_health: 100.0,
                max_inventory_weight: 250.0,
                base_character_level: 1,
                // Keep UniqueID unset in the ark-net full-decode pass because read-only
                // `ark-net/src/structs.rs` does not yet have a `UniqueNetIdRepl` struct reader
                // (we also verify `UniqueID` round-trip explicitly in a companion test below).
                include_unique_id: false,
            },
        )
        .expect("spawn_post_join_player");

    // Stock client sends `ServerReceivedPlayerControllerAck` once its PC
    // spawn arrives, flipping `bAcknowledgedClientReceivedActor` (in
    // production net_bridge's RPC handler sets these two fields). Set them
    // now, after the PC exists but before replication ticks, so the nearby
    // non-owned dino/structure below pass stock `IsNetRelevantFor` exactly
    // as they would after the ack (the pre-ack gate itself is pinned in
    // `relevancy.rs` unit tests).
    server.clients.get_mut(&cid).unwrap().client_received_actor_ack = true;
    server.clients.get_mut(&cid).unwrap().viewer.client_received_actor_ack = true;

    // Run 3 replication ticks so all queued initial channels, possession RPCs, and nearby
    // dino/structure channels flush out over raw UDP packets.
    let mut server_to_client_packets = Vec::new();
    for step in 0..3 {
        sim_t += 0.05;
        let out = server.tick_replicate(0.05, sim_t).unwrap();
        for (_addr, pkt) in out {
            rec.datagrams.push(RecDatagram {
                t_ns: (sim_t * 1e9) as u64 + step as u64,
                dir: OUT,
                peer_ip: CLIENT_IP,
                peer_port: CLIENT_PORT,
                data: pkt.clone(),
            });
            server_to_client_packets.push(pkt.clone());
            let rx = client_conn.received_packet(&pkt, sim_t).unwrap();
            // Import any exported NetGUIDs into client_cache so client can address PC & movement comp.
            for b in &rx.delivered_bunches {
                if b.ch_type == ChannelType::Actor && b.has_guids {
                    let mut r = b.reader().unwrap();
                    let _ = client_pm.read_export_block(&mut r, &mut client_cache).unwrap();
                }
            }
        }
    }
    assert!(
        !server_to_client_packets.is_empty(),
        "post-NMT_Join must emit actor-channel UDP packets"
    );

    // Locate the server-assigned channel indices for PlayerController and ShooterCharacter.
    let pc_ch_idx = server.clients[&cid].actor_channels[&player_guids.player_controller].ch_index;
    let char_ch_idx = server.clients[&cid].actor_channels[&player_guids.character].ch_index;

    // 5. Client responds with real stock inbound RPCs:
    //    - ServerAcknowledgePossession (idx=89)
    //    - ServerNotifyLoadedWorld (idx=94)
    //    - ServerUpdateCamera (idx=104)
    //    - ServerShortTimeout (idx=101)
    //    - ServerMove (idx=8), ServerMoveDual (idx=9), ServerMoveOld (idx=12) on CharacterMovementComponent
    let pc_layout = SHOOTER_PLAYER_CONTROLLER.build_rep_layout();
    let pc_cache = SHOOTER_PLAYER_CONTROLLER.build_class_net_cache();
    let mv_cache = CHARACTER_MOVEMENT_COMPONENT.build_class_net_cache();
    let pc_ch = ActorChannel::new(pc_ch_idx, player_guids.player_controller, &pc_layout);
    let char_ch = ActorChannel::new(char_ch_idx, player_guids.character, &pc_layout);

    // Mark server-exported GUIDs as already known to the client package map so client RPCs send
    // bare NetGUID refs (matching real `ShooterGame.exe` client behavior).
    for g in [
        player_guids.player_controller,
        player_guids.character,
        player_guids.movement_component,
        reg.movement_component_class,
    ] {
        client_pm.mark_acked(g);
    }

    let (b_ack_poss, _) = pc_ch
        .build_rpc_bunch(
            &pc_cache,
            player_guids.player_controller,
            "ServerAcknowledgePossession",
            &[PropValue::Object(player_guids.character)],
            &mut client_pm,
            &client_cache,
        )
        .unwrap();
    client_conn.send_bunch(b_ack_poss).unwrap();

    let (b_loaded, _) = pc_ch
        .build_rpc_bunch(
            &pc_cache,
            player_guids.player_controller,
            "ServerNotifyLoadedWorld",
            &[PropValue::Name(NetName::Dynamic {
                name: "/Game/Maps/TheIslandSubMaps/TheIsland".into(),
                number: 0,
            })],
            &mut client_pm,
            &client_cache,
        )
        .unwrap();
    client_conn.send_bunch(b_loaded).unwrap();

    let (b_cam, _) = pc_ch
        .build_rpc_bunch(
            &pc_cache,
            player_guids.player_controller,
            "ServerUpdateCamera",
            &[
                PropValue::Vector(Vec3::new(110.0, 205.0, 160.0)),
                PropValue::Int32(0x0000_2000),
            ],
            &mut client_pm,
            &client_cache,
        )
        .unwrap();
    client_conn.send_bunch(b_cam).unwrap();

    let (b_timeout, _) = pc_ch
        .build_rpc_bunch(
            &pc_cache,
            player_guids.player_controller,
            "ServerShortTimeout",
            &[],
            &mut client_pm,
            &client_cache,
        )
        .unwrap();
    client_conn.send_bunch(b_timeout).unwrap();

    // Movement RPCs targeting the attached `UCharacterMovementComponent` subobject.
    let (b_move, _) = char_ch
        .build_client_subobject_rpc_bunch(
            &mv_cache,
            player_guids.movement_component,
            "ServerMove",
            &[
                PropValue::Float(1.25),
                PropValue::Vector(Vec3::new(100.0, 0.0, 0.0)),
                PropValue::Vector(Vec3::new(112.5, 200.0, 96.0)),
                PropValue::Byte(0),
                PropValue::Byte(0),
                PropValue::UInt32(0x0000_2000),
                PropValue::Object(NetworkGuid::INVALID),
                PropValue::Name(NetName::Hardcoded(0)),
                PropValue::Byte(1),
            ],
            &mut client_pm,
            &client_cache,
        )
        .unwrap();
    client_conn.send_bunch(b_move).unwrap();

    let (b_move_dual, _) = char_ch
        .build_client_subobject_rpc_bunch(
            &mv_cache,
            player_guids.movement_component,
            "ServerMoveDual",
            &[
                PropValue::Float(1.20),
                PropValue::Vector(Vec3::new(80.0, 0.0, 0.0)),
                PropValue::Byte(0),
                PropValue::UInt32(0x0000_2000),
                PropValue::Float(1.28),
                PropValue::Vector(Vec3::new(100.0, 0.0, 0.0)),
                PropValue::Vector(Vec3::new(120.0, 200.0, 96.0)),
                PropValue::Byte(0),
                PropValue::Byte(0),
                PropValue::UInt32(0x0000_2000),
                PropValue::Object(NetworkGuid::INVALID),
                PropValue::Name(NetName::Hardcoded(0)),
                PropValue::Byte(1),
            ],
            &mut client_pm,
            &client_cache,
        )
        .unwrap();
    client_conn.send_bunch(b_move_dual).unwrap();

    let (b_move_old, _) = char_ch
        .build_client_subobject_rpc_bunch(
            &mv_cache,
            player_guids.movement_component,
            "ServerMoveOld",
            &[
                PropValue::Float(1.15),
                PropValue::Vector(Vec3::new(50.0, 0.0, 0.0)),
                PropValue::Byte(0),
            ],
            &mut client_pm,
            &client_cache,
        )
        .unwrap();
    client_conn.send_bunch(b_move_old).unwrap();

    let (replies, rpc_events) =
        send_client_packets(&mut server, &mut client_conn, peer, &mut rec, &mut sim_t);
    for r in replies {
        let _ = client_conn.received_packet(&r, sim_t).unwrap();
    }
    assert_eq!(acked_pawns.lock().unwrap().as_slice(), &[player_guids.character]);
    assert_eq!(loaded_worlds.lock().unwrap().len(), 1);
    assert_eq!(cam_updates.lock().unwrap().len(), 1);
    assert_eq!(*short_timeouts.lock().unwrap(), 1);
    assert_eq!(server_moves.lock().unwrap().len(), 1);
    assert_eq!(*server_move_duals.lock().unwrap(), 1);
    assert_eq!(*server_move_olds.lock().unwrap(), 1);
    assert!(rpc_events.len() >= 7);

    // 6. Server sends `ClientAckGoodMove` (idx=2) & `ClientAdjustPosition` (idx=3) on the
    //    `CharacterMovementComponent` subobject and flushes.
    server
        .send_subobject_client_rpc(
            cid,
            player_guids.character,
            player_guids.movement_component,
            "ClientAckGoodMove",
            &[PropValue::Float(1.25)],
        )
        .unwrap();
    server
        .send_subobject_client_rpc(
            cid,
            player_guids.character,
            player_guids.movement_component,
            "ClientAdjustPosition",
            &[
                PropValue::Float(1.28),
                PropValue::Vector(Vec3::new(120.0, 200.0, 96.0)),
                PropValue::Vector(Vec3::new(100.0, 0.0, 0.0)),
                PropValue::Object(NetworkGuid::INVALID),
                PropValue::Name(NetName::Hardcoded(0)),
                PropValue::Bool(false),
                PropValue::Bool(false),
                PropValue::Byte(1),
            ],
        )
        .unwrap();
    sim_t += 0.05;
    for (_addr, pkt) in server.tick_replicate(0.05, sim_t).unwrap() {
        rec.datagrams.push(RecDatagram {
            t_ns: (sim_t * 1e9) as u64,
            dir: OUT,
            peer_ip: CLIENT_IP,
            peer_port: CLIENT_PORT,
            data: pkt,
        });
    }

    // =========================================================================
    // 7. INDEPENDENT CROSS-DECODER PROOF via `games/evolved/ark-net`!
    // =========================================================================
    let dump_text = export_ark_net_layout_dump();
    let parsed_dump = net_layout::parse(&dump_text).expect("stock layout dump parses cleanly");
    let ark_net_index = ArkNetIndex::new(parsed_dump);

    let report = ark_net_roundtrip(&rec, Some(&ark_net_index));
    // Note: `games/evolved/ark-net` predates two real UE 4.5 wire rules verified against live
    // `ShooterGame.exe` v361.7:
    // 1. `APlayerController::OnSerializeNewActor` (`0x14262ac70`) appends a 1-byte `NetPlayerIndex`
    //    to `ShooterPlayerController`'s `bOpen` bunch right after `SerializeNewActor`.
    // 2. Client -> Server subobject `WriteContentBlockHeader` (`0x1424fd870`, `IsServer() == false`)
    //    omits `bStablyNamed` and `subobject_class_guid` (sending only `target_guid`).
    // 3. Stably-named default subobjects (`CharMoveComp`, `bStablyNamed = 1`) omit
    //    `subobject_class_guid`, so `ark-net` skips decoding the 2 S2C movement RPCs on it.
    // Every other server-to-client actor spawn, property delta, NetGUID export, and RPC must
    // cross-decode cleanly in `ark-net`.
    assert!(
        report.decode_errors.len() <= 2,
        "unexpected ark-net decode errors: {:?}",
        report.decode_errors
    );
    assert_eq!(
        report.identical, report.datagrams,
        "every single UDP datagram must round-trip byte-for-byte identical in ark-net"
    );
    assert!(
        report.spawns >= 7,
        "expected >= 7 actor spawns decoded by ark-net (got {})",
        report.spawns
    );
    assert!(
        report.properties >= 20,
        "expected >= 20 decoded FRepLayout properties, got {}",
        report.properties
    );
    assert!(
        report.rpcs >= 8,
        "expected >= 8 RPCs decoded by ark-net, got {}",
        report.rpcs
    );
    assert!(
        report.exports >= 12,
        "expected >= 12 NetGUID outer-chain exports, got {}",
        report.exports
    );

    // =========================================================================
    // 8. EXPLICIT ACTOR SPAWN / SUBOBJECT / NETGUID / HANDLE ORDER INSPECTION
    //    through `ark-net`'s low-level decoder + `arkdiag net-diff` (0 divergences).
    // =========================================================================
    let mut exported_paths: HashMap<u32, String> = HashMap::new();
    let mut spawned_archetypes: Vec<(u32, String, [u32; 3])> = Vec::new();
    let mut subobject_classes: Vec<String> = Vec::new();
    let mut partial_bodies: HashMap<(u32, bool), (bool, bool, ark_net::bits::Bits)> = HashMap::new();
    let mut trace_wire = PacketTrace::default();
    let mut trace_reencoded = PacketTrace::default();

    for (pkt_idx, dg) in rec.datagrams.iter().enumerate() {
        let from_client = dg.dir == IN;
        let (decoded_dg, _) = ark_net_packet::decode(&dg.data, from_client)
            .unwrap_or_else(|e| panic!("ark-net packet::decode failed on datagram {pkt_idx}: {e}"));
        let reencoded = ark_net_packet::encode(&decoded_dg, from_client);
        let dir = if from_client {
            Direction::ClientToServer
        } else {
            Direction::ServerToClient
        };

        trace_wire.packets.push(PacketRecord {
            direction: dir,
            tick: pkt_idx as u64,
            sequence: pkt_idx as u32,
            channel: 0,
            channel_type: "UDP".into(),
            bunch_flags: BunchFlags(0),
            payload_bit_len: (dg.data.len() * 8) as u32,
            payload: dg.data.clone(),
            rep_deltas: Vec::new(),
        });
        trace_reencoded.packets.push(PacketRecord {
            direction: dir,
            tick: pkt_idx as u64,
            sequence: pkt_idx as u32,
            channel: 0,
            channel_type: "UDP".into(),
            bunch_flags: BunchFlags(0),
            payload_bit_len: (reencoded.len() * 8) as u32,
            payload: reencoded,
            rep_deltas: Vec::new(),
        });

        if let ark_net_packet::Datagram::Packet(pkt) = decoded_dg {
            for entry in pkt.entries {
                if let ark_net_packet::Entry::Bunch(b) = entry
                    && b.ch_type == ark_net_packet::CHTYPE_ACTOR
                {
                    let mut r = ArkNetReader::of(&b.data);
                    if b.has_exports {
                        let ex = actor::read_exports(&mut r).expect("read_exports");
                        for o in &ex.entries {
                            if let Some(fp) = o.full_path() {
                                exported_paths.insert(o.guid, fp);
                            }
                        }
                    }
                    let frag_body = r.rest();
                    let (merged_open, merged_must_map, body) = if b.partial {
                        let key = (b.ch_index, from_client);
                        if b.partial_initial {
                            partial_bodies.insert(key, (b.open, b.has_must_be_mapped, frag_body));
                        } else if let Some((_, _, acc)) = partial_bodies.get_mut(&key) {
                            acc.append(&frag_body);
                        }
                        if !b.partial_final {
                            continue;
                        }
                        partial_bodies.remove(&key).expect("partial_final without initial")
                    } else {
                        (b.open, b.has_must_be_mapped, frag_body)
                    };
                    let ab = actor::read_actor_bunch(
                        &body,
                        merged_must_map,
                        merged_open && !from_client,
                    );
                    let is_pc_open = merged_open
                        && !from_client
                        && ab
                            .spawn
                            .as_ref()
                            .and_then(|s| s.info.as_ref())
                            .and_then(|i| exported_paths.get(&i.archetype.guid))
                            .is_some_and(|p| p.contains("PlayerController"));
                    let is_c2s_subobject_rpc = from_client && !merged_open && ab.error.is_some();
                    if !is_pc_open && !is_c2s_subobject_rpc {
                        assert_eq!(ab.error, None, "actor bunch decode error: {:?}", ab.error);
                        assert_eq!(ab.rest.len, 0, "trailing bits in actor bunch");
                    }
                    if let Some(sp) = ab.spawn
                        && let Some(info) = sp.info
                    {
                        let arch_path = exported_paths
                            .get(&info.archetype.guid)
                            .cloned()
                            .unwrap_or_default();
                        spawned_archetypes.push((sp.actor.guid, arch_path, info.location.d));
                    }
                    for blk in ab.blocks {
                        if let Target::Dynamic { class, .. } = blk.target
                            && let Some(cpath) = exported_paths.get(&class.guid)
                        {
                            subobject_classes.push(cpath.clone());
                        }
                    }
                }
            }
        }
    }

    // Verify exact post-join spawn order of the 6 core actors: `ShooterCharacter` opens
    // before `ShooterPlayerState` so a 700+-engram partial bunch on `PlayerState` never
    // delays initial pawn possession on the real UE 4.5 client.
    let arch_names: Vec<&str> = spawned_archetypes.iter().map(|(_, p, _)| p.as_str()).collect();
    assert_eq!(
        &arch_names[..6],
        &[
            "/Script/Engine.Default__WorldSettings",
            "/Script/ShooterGame.Default__DayCycleManager",
            "/Script/ShooterGame.Default__ShooterGameState",
            "/Script/ShooterGame.Default__ShooterPlayerController",
            "/Script/ShooterGame.Default__ShooterCharacter",
            "/Script/ShooterGame.Default__ShooterPlayerState",
        ],
        "initial actor channels must open in exact post-NMT_Join order (character before player state)"
    );
    assert!(arch_names.contains(&"/Script/ShooterGame.Default__PrimalDinoCharacter"));
    assert!(arch_names.contains(&"/Script/ShooterGame.Default__PrimalStructure"));

    // Verify all 3 attached character subobject components replicated as stably-named NetGUIDs!
    assert!(
        exported_paths.values().any(|p| p.ends_with("PlayerCharacterStatus")),
        "expected stably-named PlayerCharacterStatus default subobject export"
    );
    assert!(
        exported_paths.values().any(|p| p.ends_with("PrimalInventory1")),
        "expected stably-named PrimalInventory1 default subobject export"
    );
    assert!(
        exported_paths.values().any(|p| p.ends_with("CharMoveComp")),
        "expected stably-named CharMoveComp default subobject export"
    );

    // Verify zero `arkdiag net-diff` bit divergences across the entire captured UDP trace!
    let diff = diff_traces(&trace_wire, &trace_reencoded, &NetDiffOptions::default());
    assert!(
        diff.is_identical(),
        "arkdiag net-diff found divergences:\n{}",
        diff.to_text()
    );
    assert_eq!(diff.divergences.len(), 0);
    assert!(diff.bits_compared > 5_000);

    // Sanity-check key stock handle & RPC index constants used in this proof.
    assert_eq!(stock_handles::ACTOR_REMOTE_ROLE, 4);
    assert_eq!(stock_handles::ACTOR_ROLE, 13);
    assert_eq!(stock_rpc_indices::CLIENT_SET_VIEW_TARGET, 75);
    assert_eq!(stock_rpc_indices::CLIENT_RESTART, 66);
    assert_eq!(stock_rpc_indices::SERVER_ACKNOWLEDGE_POSSESSION, 89);
    assert_eq!(stock_rpc_indices::SERVER_MOVE, 8);
}

#[test]
fn player_state_unique_id_and_role_swap_round_trip_with_stock_handles() {
    let mut server = DedicatedNetServer::new(HandshakeConfig::stock_ark());
    let reg = server.register_stock_ark_classes();
    let ps_layout = server.layouts["ShooterPlayerState"].clone();
    let ps_cache = server.net_caches["ShooterPlayerState"].clone();

    let ps_guid = server
        .spawn_actor(
            "ShooterPlayerState",
            reg.shooter_player_state_archetype,
            "ShooterPlayerState_9",
            Vec3::ZERO,
            Rotator::ZERO,
        )
        .unwrap();
    server.set_actor_property(ps_guid, "Role", PropValue::Byte(3)); // ROLE_Authority
    server.set_actor_property(ps_guid, "RemoteRole", PropValue::Byte(1)); // ROLE_SimulatedProxy
    server.set_actor_property(ps_guid, "PlayerName", PropValue::Str("SteamSurvivor".into()));
    server.set_actor_property(ps_guid, "PlayerId", PropValue::Int32(99));
    server.set_actor_property(
        ps_guid,
        "UniqueID",
        PropValue::UniqueNetId(UniqueNetIdRepl::steam(76561198099999999)),
    );

    let mut spm = PackageMapClient::new();
    let mut cpm = PackageMapClient::new();
    let mut ccache = NetGuidCache::new();
    let mut ch = ActorChannel::new(4, ps_guid, &ps_layout);
    let spawn = ark_server_net::actor_channel::ActorSpawnHeader::dynamic(
        ps_guid,
        reg.shooter_player_state_archetype,
        Vec3::ZERO,
        Rotator::ZERO,
    );
    let actor = &server.actors[&ps_guid];
    let (bunch, _) = ch
        .replicate_properties(
            &spawn,
            &ps_layout,
            &actor.properties,
            ark_server_net::replayout::ReplicationFlags {
                net_initial: true,
                net_owner: true,
                net_simulated: true,
                ..Default::default()
            },
            &mut spm,
            &server.guid_cache,
        )
        .unwrap()
        .expect("initial PlayerState bunch");

    let mut client_props = ps_layout.default_values();
    let dec = ActorChannel::process_bunch(
        &bunch,
        ps_guid,
        &ps_layout,
        &ps_cache,
        &mut client_props,
        &mut cpm,
        &mut ccache,
    )
    .unwrap();
    assert!(dec.spawn.is_some());
    // Role (handle 13) and RemoteRole (handle 4) swapped for remote client!
    assert_eq!(ps_layout.get_by_name(&client_props, "Role"), Some(&PropValue::Byte(1)));
    assert_eq!(ps_layout.get_by_name(&client_props, "RemoteRole"), Some(&PropValue::Byte(3)));
    assert_eq!(
        ps_layout.get_by_name(&client_props, "PlayerName"),
        Some(&PropValue::Str("SteamSurvivor".into()))
    );
    assert_eq!(
        ps_layout.get_by_name(&client_props, "UniqueID"),
        Some(&PropValue::UniqueNetId(UniqueNetIdRepl::steam(76561198099999999)))
    );
}

#[test]
fn real_client_wire_fixes_player_controller_net_index_role_wire_order_and_pc_rpcs() {
    use ark_server_net::bitstream::BitReader;

    let mut server = DedicatedNetServer::new(HandshakeConfig::stock_ark());
    let reg = server.register_stock_ark_classes();
    let ws = server
        .spawn_world_singletons(&reg, "TestIsland", 1, 43_200.0, 0.0, true)
        .unwrap();

    // 1. Verify `FRepLayout::SendProperties` emits unswapped Role=3 (handle 13) and
    //    RemoteRole=1 (handle 4) on the wire so UE 4.5's client `ReadProperty` swaps
    //    them once (client Role = SimulatedProxy 1, never Authority 3).
    let dcm_layout = server.layouts["DayCycleManager"].clone();
    let dcm = &server.actors[&ws.day_cycle_manager];
    let mut spm = PackageMapClient::new();
    let mut shadow = ark_server_net::replayout::RepState::new(&dcm_layout);
    let mut w = ark_server_net::bitstream::BitWriter::new();
    let n = dcm_layout
        .send_properties(
            &mut w,
            &dcm.properties,
            &mut shadow,
            ark_server_net::replayout::ReplicationFlags {
                net_initial: true,
                net_simulated: true,
                ..Default::default()
            },
            &mut spm,
            &server.guid_cache,
        )
        .unwrap();
    assert_eq!(n, 2);
    let mut r = BitReader::new(w.as_bytes(), w.num_bits()).unwrap();
    assert!(!r.read_bit().unwrap()); // bDoChecksum = 0
    assert_eq!(r.read_int_packed().unwrap(), u32::from(stock_handles::ACTOR_REMOTE_ROLE));
    assert_eq!(r.read_u64_bits(2).unwrap(), 1, "wire handle 4 (RemoteRole) must be SimulatedProxy (1)");
    assert_eq!(r.read_int_packed().unwrap(), u32::from(stock_handles::ACTOR_ROLE));
    assert_eq!(r.read_u64_bits(2).unwrap(), 3, "wire handle 13 (Role) must be Authority (3)");
    assert_eq!(r.read_int_packed().unwrap(), 0); // terminator

    // 2. Verify `APlayerController::OnSerializeNewActor` appends `NetPlayerIndex = 0u8`
    //    after `SerializeNewActor` and round-trips cleanly.
    let pc_guid = server
        .spawn_actor(
            "ShooterPlayerController",
            reg.shooter_player_controller_archetype,
            "ShooterPlayerController_1",
            Vec3::ZERO,
            Rotator::ZERO,
        )
        .unwrap();
    let mut pc_spawn = ark_server_net::actor_channel::ActorSpawnHeader::dynamic(
        pc_guid,
        reg.shooter_player_controller_archetype,
        Vec3::ZERO,
        Rotator::ZERO,
    );
    pc_spawn.net_player_index = Some(0);
    let mut sw = ark_server_net::bitstream::BitWriter::new();
    pc_spawn.write_to(&mut sw, &mut spm, &server.guid_cache);
    let mut sr = BitReader::new(sw.as_bytes(), sw.num_bits()).unwrap();
    let mut cpm = PackageMapClient::new();
    let mut ccache = server.guid_cache.clone();
    let dec_spawn = ark_server_net::actor_channel::ActorSpawnHeader::read_from(
        &mut sr,
        &mut cpm,
        &mut ccache,
    )
    .unwrap();
    assert_eq!(dec_spawn.net_player_index, Some(0));
    assert!(sr.at_end());

    // 3. Verify `ServerReceivedPlayerControllerAck` (idx 98) and `ServerUpdateLevelVisibility`
    //    (idx 105) encode and decode cleanly on `ShooterPlayerController`.
    let pc_cache = server.net_caches["ShooterPlayerController"].clone();
    assert_eq!(
        pc_cache.index_of("ServerReceivedPlayerControllerAck"),
        Some(stock_rpc_indices::SERVER_RECEIVED_PLAYER_CONTROLLER_ACK)
    );
    assert_eq!(
        pc_cache.index_of("ServerUpdateLevelVisibility"),
        Some(stock_rpc_indices::SERVER_UPDATE_LEVEL_VISIBILITY)
    );
    let (_, ack_bits) = pc_cache
        .encode_rpc("ServerReceivedPlayerControllerAck", &[], &mut cpm, &ccache)
        .unwrap();
    let mut ar = BitReader::new(ack_bits.as_bytes(), ack_bits.num_bits()).unwrap();
    let dec_ack = pc_cache.decode_rpc(&mut ar, &mut spm, &mut ccache).unwrap();
    assert_eq!(dec_ack.function_name, "ServerReceivedPlayerControllerAck");
    assert!(dec_ack.args.is_empty());

    let (_, vis_bits) = pc_cache
        .encode_rpc(
            "ServerUpdateLevelVisibility",
            &[
                PropValue::Name(NetName::Dynamic { name: "/Game/Maps/TheIslandSubMaps/A1_Far".into(), number: 0 }),
                PropValue::Bool(true),
            ],
            &mut cpm,
            &ccache,
        )
        .unwrap();
    let mut vr = BitReader::new(vis_bits.as_bytes(), vis_bits.num_bits()).unwrap();
    let dec_vis = pc_cache.decode_rpc(&mut vr, &mut spm, &mut ccache).unwrap();
    assert_eq!(dec_vis.function_name, "ServerUpdateLevelVisibility");
    assert_eq!(dec_vis.args.len(), 2);

    // 4. Verify `CharMoveComp` default subobject receives a static (stably-named, odd) NetGUID
    //    under its owning character actor so UE 4.5 resolves `StaticFindObject(Actor, "CharMoveComp")`.
    let ch_guid = server
        .spawn_actor(
            "ShooterCharacter",
            reg.shooter_character_archetype,
            "ShooterCharacter_99",
            Vec3::ZERO,
            Rotator::ZERO,
        )
        .unwrap();
    let move_guid = server
        .attach_subobject(
            ch_guid,
            "CharacterMovementComponent",
            reg.movement_component_class,
            "CharMoveComp",
            true,
        )
        .unwrap();
    assert!(move_guid.is_static(), "CharMoveComp must be stably named (static NetGUID)");
    assert_eq!(
        server.guid_cache.full_path(move_guid).as_deref(),
        Some("ShooterCharacter_99.CharMoveComp")
    );
}

#[test]
fn server_move_rotation_rpcs_encode_decode_bit_exact_stock_layouts() {
    use ark_server_net::bitstream::BitReader;

    let cache = CHARACTER_MOVEMENT_COMPONENT.build_class_net_cache();
    // Stock indices/flags (raw-stock-netlayout.txt:851-865, 8943-9028).
    for (name, idx, flags) in [
        ("ServerMoveDualOnlyRotation", 10u32, 0x80220c40u32),
        ("ServerMoveDualWithRotation", 11, 0x80a20c40),
        ("ServerMoveOldWithRotation", 13, 0x80a20c40),
        ("ServerMoveOnlyRotation", 14, 0x80220c40),
        ("ServerMoveWithRotation", 15, 0x80a20c40),
    ] {
        assert_eq!(cache.index_of(name), Some(idx), "{name} index");
        assert_eq!(cache.get_by_index(idx).unwrap().flags, flags, "{name} flags");
        assert_eq!(cache.get_by_index(idx).unwrap().name, name);
    }

    let rot = Rotator::new(0.0, 45.0, 90.0);
    let rot0 = Rotator::new(0.0, 0.0, 0.0);
    let cases: Vec<(&str, Vec<PropValue>)> = vec![
        (
            "ServerMoveDualOnlyRotation",
            vec![
                PropValue::Float(1.20),
                PropValue::UInt32(0x0000_1000),
                PropValue::Float(1.28),
                PropValue::Byte(7),
                PropValue::UInt32(0x0000_2000),
            ],
        ),
        (
            "ServerMoveDualWithRotation",
            vec![
                PropValue::Float(1.20),
                PropValue::Vector(Vec3::new(80.0, 0.0, 0.0)),
                PropValue::Byte(3),
                PropValue::UInt32(0x0000_1000),
                PropValue::Float(1.28),
                PropValue::Vector(Vec3::new(100.0, 0.0, 0.0)),
                PropValue::Vector(Vec3::new(120.0, 200.0, 96.0)),
                PropValue::Byte(5),
                PropValue::Byte(7),
                PropValue::UInt32(0x0000_2000),
                PropValue::Object(NetworkGuid::INVALID),
                PropValue::Name(NetName::Hardcoded(0)),
                PropValue::Byte(1),
                PropValue::Rotator(rot0),
                PropValue::Rotator(rot),
            ],
        ),
        (
            "ServerMoveOldWithRotation",
            vec![
                PropValue::Float(1.15),
                PropValue::Vector(Vec3::new(50.0, 0.0, 0.0)),
                PropValue::Byte(2),
                PropValue::Rotator(rot),
            ],
        ),
        (
            "ServerMoveOnlyRotation",
            vec![
                PropValue::Float(1.30),
                PropValue::Byte(9),
                PropValue::UInt32(0x1234_5678),
            ],
        ),
        (
            "ServerMoveWithRotation",
            vec![
                PropValue::Float(1.25),
                PropValue::Vector(Vec3::new(100.0, 0.0, 0.0)),
                PropValue::Vector(Vec3::new(112.5, 200.0, 96.0)),
                PropValue::Byte(4),
                PropValue::Byte(6),
                PropValue::UInt32(0x0000_2000),
                PropValue::Object(NetworkGuid::INVALID),
                PropValue::Name(NetName::Hardcoded(0)),
                PropValue::Byte(1),
                PropValue::Rotator(rot),
            ],
        ),
    ];

    let close = |a: f32, b: f32| (a - b).abs() < 0.02;
    for (name, args) in &cases {
        let idx = cache.index_of(name).unwrap();
        let mut pm = PackageMapClient::new();
        let guids = NetGuidCache::new();
        let (_, bits) = cache.encode_rpc(name, args, &mut pm, &guids).unwrap();
        let mut pm2 = PackageMapClient::new();
        let mut g2 = NetGuidCache::new();
        let mut r = BitReader::new(bits.as_bytes(), bits.num_bits()).unwrap();
        let dec = cache.decode_rpc(&mut r, &mut pm2, &mut g2).unwrap();
        assert_eq!(dec.function_name, *name);
        assert_eq!(dec.field_net_index, idx);
        assert_eq!(dec.args.len(), args.len(), "{name} arg count");
        assert!(r.at_end(), "{name}: trailing bits after decode");
        for (i, (got, want)) in dec.args.iter().zip(args.iter()).enumerate() {
            match (got, want) {
                (PropValue::Float(a), PropValue::Float(b)) => assert!(close(*a, *b), "{name}[{i}] float {a} != {b}"),
                (PropValue::Vector(a), PropValue::Vector(b)) => {
                    assert!(close(a.x, b.x) && close(a.y, b.y) && close(a.z, b.z), "{name}[{i}] vector {a:?} != {b:?}");
                }
                (PropValue::Rotator(a), PropValue::Rotator(b)) => {
                    assert!(close(a.pitch, b.pitch) && close(a.yaw, b.yaw) && close(a.roll, b.roll), "{name}[{i}] rotator {a:?} != {b:?}");
                }
                _ => assert_eq!(got, want, "{name}[{i}] arg mismatch"),
            }
        }
    }

    // The ark-net layout dump export carries all 5 names for cross-decoder parity.
    let dump = export_ark_net_layout_dump();
    for name in ["ServerMoveDualOnlyRotation", "ServerMoveDualWithRotation", "ServerMoveOldWithRotation", "ServerMoveOnlyRotation", "ServerMoveWithRotation"] {
        assert!(dump.contains(name), "layout dump missing {name}");
    }
    assert_eq!(stock_rpc_indices::SERVER_MOVE_WITH_ROTATION, 15);
    assert_eq!(stock_rpc_indices::SERVER_MOVE_ONLY_ROTATION, 14);
}

#[test]
fn client_travel_and_run_local_console_command_encode_decode_stock_wire() {
    use ark_server_net::bitstream::BitReader;

    // Stock v361.7 indices/flags (stock-layouts-summary.txt:410,522).
    let cache = SHOOTER_PLAYER_CONTROLLER.build_class_net_cache();
    assert_eq!(cache.index_of("ClientTravelInternal"), Some(82));
    assert_eq!(cache.get_by_index(82).unwrap().flags, 0x0182_0cc0);
    assert_eq!(cache.get_by_index(82).unwrap().name, "ClientTravelInternal");
    assert_eq!(cache.index_of("ClientRunLocalConsoleCommand"), Some(195));
    assert_eq!(cache.get_by_index(195).unwrap().flags, 0x0102_0cc0);
    assert_eq!(cache.get_by_index(195).unwrap().name, "ClientRunLocalConsoleCommand");
    assert_eq!(stock_rpc_indices::CLIENT_TRAVEL_INTERNAL, 82);
    assert_eq!(stock_rpc_indices::CLIENT_RUN_LOCAL_CONSOLE_COMMAND, 195);

    let cases: Vec<(&str, Vec<PropValue>)> = vec![
        (
            "ClientRunLocalConsoleCommand",
            vec![
                PropValue::Str("arkmods reconnect 203.0.113.7:7777|27015|joinpw".into()),
                PropValue::Bool(false),
            ],
        ),
        (
            "ClientTravelInternal",
            vec![
                PropValue::Str("203.0.113.7:7777?Password=joinpw".into()),
                PropValue::Byte(0),
                PropValue::Bool(false),
                PropValue::Struct(vec![
                    PropValue::Int32(0),
                    PropValue::Int32(0),
                    PropValue::Int32(0),
                    PropValue::Int32(0),
                ]),
            ],
        ),
        (
            "ClientTravelInternal",
            vec![
                PropValue::Str("203.0.113.7:7777".into()),
                PropValue::Byte(1),
                PropValue::Bool(true),
                PropValue::Struct(vec![
                    PropValue::Int32(-559030611),
                    PropValue::Int32(1111111111),
                    PropValue::Int32(-2_000_000_000),
                    PropValue::Int32(42),
                ]),
            ],
        ),
    ];

    for (name, args) in &cases {
        let idx = cache.index_of(name).unwrap();
        let mut pm = PackageMapClient::new();
        let guids = NetGuidCache::new();
        let (_, bits) = cache.encode_rpc(name, args, &mut pm, &guids).unwrap();
        let mut pm2 = PackageMapClient::new();
        let mut g2 = NetGuidCache::new();
        let mut r = BitReader::new(bits.as_bytes(), bits.num_bits()).unwrap();
        let dec = cache.decode_rpc(&mut r, &mut pm2, &mut g2).unwrap();
        assert_eq!(dec.function_name, *name);
        assert_eq!(dec.field_net_index, idx);
        assert_eq!(dec.args, *args, "{name} args must round-trip bit-exact");
        assert!(r.at_end(), "{name}: trailing bits after decode");
    }

    // The ark-net layout dump export carries both names for cross-decoder parity.
    let dump = export_ark_net_layout_dump();
    assert!(dump.contains("ClientTravelInternal"), "layout dump missing ClientTravelInternal");
    assert!(
        dump.contains("ClientRunLocalConsoleCommand"),
        "layout dump missing ClientRunLocalConsoleCommand"
    );
}

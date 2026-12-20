//! Stage 152-B: live minute-0-to-15 survival loop E2E over real server RPC routing.
//!
//! Pins:
//! - unlocked-engram crafting (`ServerCraftItem` with deterministic default-blueprint IDs)
//!   and physical blueprint-item crafting consume ingredients, deliver the crafted items,
//!   grant XP, reject unknown/un-unlocked IDs, and push live weight to the client;
//! - eating a Mejoberry via `ServerRequestInventoryUseItem` restores Food and decrements
//!   the stack while structure items are left untouched for placement;
//! - `ServerSplitItemStack` splits a stack into both expected stacks and updates the client;
//! - `ServerRequestPlaceStructure` consumes the structure item, spawns the structure at
//!   `BuildLocation`/`BuildRotation` in `World` + `live.structure_world`, replicates weight,
//!   and survives `.ark` save export/reparse.

use ark_gameplay::ServerRules;
use ark_gameplay::status::Stat;
use ark_server::boot::BootedServer;
use ark_server::cli::LaunchConfig;
use ark_server::gameplay_world::GameplayWorld;
use ark_server::net_bridge::split_item_id;
use ark_server::runtime::engram_blueprint_item_id;
use ark_server_net::bitstream::{NetName, Rotator, Vec3};
use ark_server_net::netguid::NetworkGuid;
use ark_server_net::replayout::{DecodedRpc, PropValue, RpcContext, RpcDirection};
use ark_world::World;
use std::path::PathBuf;

mod common;

const CONN: u32 = 1;
const STEAM_ID: u64 = 76561198000015201;

fn temp_dir(tag: &str) -> PathBuf {
    common::temp_dir("openark_survival_loop", tag)
}

fn boot_server(tag: &str) -> BootedServer {
    let mut server = before_join(tag);
    server.debug_join_player(CONN, STEAM_ID, "SurvivalLoopTester").expect("join player");
    server
}

fn before_join(tag: &str) -> BootedServer {
    let dir = temp_dir(tag);
    let save_dir = dir.join("save");
    std::fs::create_dir_all(&save_dir).unwrap();
    let save_file = save_dir.join("TheIsland.ark");
    std::fs::write(&save_file, World::new().export_save_bytes()).unwrap();
    let args = vec![
        "TheIsland?listen".to_string(),
        "-Port=0".to_string(),
        "-QueryPort=0".to_string(),
        "-RCONPort=0".to_string(),
        "--bind".into(),
        "127.0.0.1".into(),
        "--save-file".into(),
        save_file.to_string_lossy().into_owned(),
        "--save-out".into(),
        save_dir.join("out.ark").to_string_lossy().into_owned(),
        "--steam-id".into(),
        "90200014600000001".into(),
        "--tick-hz".into(),
        "30".into(),
        "--no-physics-submaps".into(),
        "--no-steam-auth".into(),
    ];
    let cfg = LaunchConfig::parse_args(args).expect("parse launch config");
    BootedServer::boot(cfg).expect("boot server")
}

fn item_id_struct(id: u64) -> PropValue {
    let (id1, id2) = split_item_id(id);
    PropValue::Struct(vec![PropValue::UInt32(id1), PropValue::UInt32(id2)])
}

fn add_item(server: &mut BootedServer, class_name: &str, quantity: u32, blueprint: bool) -> u64 {
    let id = server.gameplay.alloc_item_id();
    let mut item = server.gameplay.make_item(id, class_name, quantity);
    item.is_blueprint = blueprint;
    let spoil = server.gameplay.rules.global_spoiling_time_multiplier;
    let player = server
        .gameplay
        .players
        .get_mut(&CONN)
        .expect("joined player");
    player.inventory.add_item(item, spoil);
    player
        .inventory
        .items
        .iter()
        .rev()
        .find(|it| it.class_name == class_name && it.is_blueprint == blueprint)
        .map(|it| it.id)
        .expect("item added to inventory")
}

fn inventory_quantity(server: &BootedServer, class_name: &str, include_blueprints: bool) -> u32 {
    server
        .gameplay
        .players
        .get(&CONN)
        .expect("joined player")
        .inventory
        .items
        .iter()
        .filter(|it| it.class_name == class_name && (include_blueprints || !it.is_blueprint))
        .map(|it| it.quantity)
        .sum()
}

fn player_weight(server: &BootedServer) -> f32 {
    server
        .gameplay
        .players
        .get(&CONN)
        .expect("joined player")
        .inventory
        .total_weight()
}

fn actor_float(server: &BootedServer, guid: NetworkGuid, prop: &str) -> Option<f32> {
    let net = server.network.as_ref()?;
    let actor = net.udp.net.actors.get(&guid)?;
    let layout = net.udp.net.layouts.get(&actor.class_name)?;
    match layout.get_by_name(&actor.properties, prop)? {
        PropValue::Float(v) => Some(*v),
        _ => None,
    }
}

fn dispatch_rpc(
    server: &mut BootedServer,
    class_name: &str,
    rpc_name: &str,
    args: Vec<PropValue>,
) {
    dispatch_rpc_at(server, class_name, rpc_name, args, 1.0);
}

fn dispatch_rpc_at(server: &mut BootedServer, class_name: &str, rpc_name: &str, args: Vec<PropValue>, now: f64) {
    dispatch_to_actor(server, class_name, NetworkGuid::INVALID, rpc_name, args, now);
}

fn dispatch_to_actor(
    server: &mut BootedServer,
    class_name: &str,
    actor_guid: NetworkGuid,
    rpc_name: &str,
    args: Vec<PropValue>,
    now: f64,
) {
    let handled = {
        let net = server.network.as_mut().expect("live network");
        net.udp
            .net
            .rpc_router
            .dispatch(
                class_name,
                &RpcContext {
                    connection_id: CONN,
                    actor_guid,
                    target_guid: NetworkGuid::INVALID,
                },
                &DecodedRpc {
                    function_name: rpc_name.to_string(),
                    field_net_index: 0,
                    reliable: true,
                    direction: RpcDirection::Server,
                    args,
                },
            )
            .unwrap_or_else(|e| panic!("dispatch {class_name}::{rpc_name}: {e}"))
    };
    assert!(handled, "router must handle {class_name}::{rpc_name}");
    server
        .debug_drain_rpcs(now)
        .unwrap_or_else(|e| panic!("process {class_name}::{rpc_name}: {e}"));
}

#[test]
fn survivor_ground_speed_uses_current_load_and_inherited_pawn_shape() {
    use ark_gameplay::status::Stat;
    let mut server = boot_server("survivor-speed");
    let p = server.gameplay.players.get_mut(&CONN).unwrap();
    assert_eq!((p.movement.capsule.radius,p.movement.capsule.half_height), (45.0,86.0));
    let cfg = &p.movement.config;
    assert_eq!((cfg.max_step_height, cfg.jump_z_velocity), (70.0, 500.0));
    assert!((cfg.walkable_floor_angle() - 50.0).abs() < 0.001);
    assert_eq!((cfg.max_walk_speed_crouched, cfg.max_walk_speed_prone), (200.0, 75.0));
    assert_eq!(cfg.backwards_max_speed_multiplier, 0.65);
    assert_eq!(cfg.water_submerged_depth_threshold, 0.8);
    assert!(cfg.reduce_backwards_movement);
    p.status.max_values[Stat::Weight.index()] = 240.0;
    p.status.current_values[Stat::Weight.index()] = 213.95003;
    p.status.current_values[Stat::SpeedMultiplier.index()] = 0.285;
    // Joined survivor walks at 276.49 to 276.99 cm/s over the open terrain.
    assert!((276.49..=276.99).contains(&p.effective_max_walk_speed()));
    let speed = |direction: f32| {
        let mut pawn = p.movement.clone();
        pawn.config.character_speed_multiplier = p.effective_max_walk_speed() / pawn.config.max_walk_speed;
        pawn.location = ark_movement::Vec3::UP * 88.15;
        let floor = ark_server::physics_bridge::PhysicsWorld::empty_with_fallback_floor(0.);
        for _ in 0..20 {
            pawn.move_autonomous(0., 0.02, ark_movement::MovementInput {
                acceleration: ark_movement::Vec3::FORWARD * (direction * 2048.),
                ..Default::default()
            }, &floor);
        }
        pawn.velocity.x
    };
    assert!((276.1..277.1).contains(&speed(1.)));
    assert!((-180.2..-179.3).contains(&speed(-1.)));
    p.status.current_values[Stat::Weight.index()] = 0.0;
    assert!((p.effective_max_walk_speed() - 492.8 * 1.285).abs() < 0.001);
    p.is_running = true;
    assert!((p.effective_max_walk_speed() - 492.8 * 1.285 * 1.81).abs() < 0.001);
    p.status.current_values[Stat::Weight.index()] = 240.0;
    assert_eq!(p.effective_max_walk_speed(),0.0);
    p.status.current_values[Stat::Weight.index()] = 0.0;
    p.status.current_values[Stat::SpeedMultiplier.index()] = 1.4;
    for running in [false, false, true, false] {
        server.gameplay.set_mounted_running(CONN, false, running);
        let player = &server.gameplay.players[&CONN];
        assert_eq!(player.movement.config.max_walk_speed, 492.8);
        assert!((player.movement.get_max_speed() - player.effective_max_walk_speed()).abs() < 0.001);
    }
    let player = server.gameplay.players.get_mut(&CONN).unwrap();
    player.movement.set_movement_mode(ark_movement::MovementMode::Swimming, 0);
    assert!((player.movement.get_max_speed() - 300.0 * 2.4).abs() < 0.001);
}

#[test]
fn position_recovery_does_not_turn_accumulated_error_into_momentum() {
    use ark_gameplay::Vec3 as GpVec3;
    use ark_gameplay::structures::{Structure, StructureMaterial};
    use ark_movement::{CompressedFlags, ServerMoveInput, Vec3};
    let mut server = boot_server("survivor-recovery");
    let structure_id = server.world.spawn_actor("Structure_Floor_Stone_C", [0.0; 6]);
    server.gameplay.structures.insert(
        structure_id,
        Structure::new(
            1,
            "Structure_Floor_Stone_C".to_string(),
            StructureMaterial::Stone,
            GpVec3::new(0.0, 0.0, 0.0),
            0,
            0,
            15000.0,
            true,
            1.0,
        ),
    );
    let player = server.gameplay.players.get_mut(&CONN).unwrap();
    let start = Vec3::UP * 88.15;
    let velocity = Vec3::FORWARD * 120.;
    player.movement.location = start;
    player.movement.velocity = velocity;
    let floor = ark_server::physics_bridge::PhysicsWorld::empty_with_fallback_floor(0.);
    let input = ServerMoveInput {
        timestamp: 0.02,
        in_accel: Vec3::ZERO,
        client_loc: start + Vec3::new(40., 30., 0.),
        compressed_flags: CompressedFlags::NONE,
        client_roll: 0,
        view: 0,
        client_movement_base: None,
        client_movement_mode: 1,
    };
    server.gameplay.handle_server_move(&mut server.world, &floor, CONN, input, 1.).unwrap();
    let player = &server.gameplay.players[&CONN];
    assert!(player.last_position_check.unwrap().2);
    assert_eq!(player.movement.location, input.client_loc);
    assert_eq!(player.movement.velocity, velocity);
}

#[test]
fn one_socket_frame_flushes_the_newest_adjustment_with_its_input_receipts() {
    use ark_movement::{CompressedFlags, ServerMoveInput};
    use ark_server::net_bridge::PendingRpc;
    use ark_server_net::packet::NetConnection;
    use ark_server_net::server::ClientSession;
    use std::net::UdpSocket;
    let mut server = before_join("socket-movement-pass");
    let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
    socket.set_read_timeout(Some(std::time::Duration::from_secs(2))).unwrap();
    let mut session = ClientSession::new(CONN,socket.local_addr().unwrap(),1);
    session.conn=NetConnection::new_ark_server();
    server.network.as_mut().unwrap().udp.net.clients.insert(CONN,session);
    server.debug_join_player(CONN,STEAM_ID,"Movement").unwrap();
    let pawn=player_guid(&server).character;
    let mut client=NetConnection::new_ark_client();
    let net=server.network.as_mut().unwrap();
    let session=net.udp.net.clients.get_mut(&CONN).unwrap();
    for (_,bytes) in session.conn.flush_net(0.0) {
        client.received_packet_without_ack(&bytes,0.0).unwrap();
    }
    session.conn.queued_bits=-8000;
    net.udp.poll_inputs(1.0).unwrap();
    for id in 1..=2 {
        net.udp.net.clients.get_mut(&CONN).unwrap().conn.queue_ack(id);
        net.rpc_queue.lock().unwrap().push_back(PendingRpc::ServerMove {
            connection_id:CONN, actor_guid:pawn,
            input:ServerMoveInput {
                timestamp:id as f32*0.02, in_accel:ark_movement::Vec3::ZERO,
                client_loc:server.gameplay.players[&CONN].movement.location,
                compressed_flags:CompressedFlags::NONE,client_roll:0,view:0,
                client_movement_base:None,client_movement_mode:1,
            },
        });
    }
    server.debug_drain_rpcs(1.0).unwrap();
    server.network.as_mut().unwrap().udp.replicate_and_flush(1.0/30.0,1.0).unwrap();
    let mut buf=[0u8;2048];
    let n=socket.recv(&mut buf).unwrap();
    let packet=client.received_packet_without_ack(&buf[..n],1.0).unwrap();
    assert_eq!(packet.acked_packets,vec![1,2]);
    assert_eq!(packet.delivered_bunches.len(),1);
    assert!(server.gameplay.players[&CONN].prediction.pending_adjustment.is_none());
}

#[test]
fn identical_movement_packets_can_follow_different_replication_passes() {
    use ark_movement::{CompressedFlags, ServerMoveInput};
    use ark_server::net_bridge::PendingRpc;
    use ark_server_net::packet::NetConnection;
    use ark_server_net::server::ClientSession;

    // ASE SendAck does not mark the buffer TimeSensitive. Without a data
    // bunch, even two distinct passes can share a first receipt packet.
    let replay = |tag, separate: bool, limited: bool| {
        let mut server = before_join(tag);
        let mut session = ClientSession::new(CONN, "127.0.0.1:1".parse().unwrap(), 1);
        session.conn = NetConnection::new_ark_server();
        server.network.as_mut().unwrap().udp.net.clients.insert(CONN, session);
        server.debug_join_player(CONN, STEAM_ID, "Movement").unwrap();
        let pawn = player_guid(&server).character;
        let mut client = NetConnection::new_ark_client();
        let session = server.network.as_mut().unwrap().udp.net.clients.get_mut(&CONN).unwrap();
        for (_, bytes) in session.conn.flush_net(0.0) {
            client.received_packet_without_ack(&bytes, 0.0).unwrap();
        }
        let mut packets = Vec::new();
        for (id, timestamp) in [(1, 0.02), (2, 0.04)] {
            let now = if separate && id == 1 { 1.0 } else { 1.02 };
            let net = server.network.as_mut().unwrap();
            let conn = &mut net.udp.net.clients.get_mut(&CONN).unwrap().conn;
            conn.queue_ack(id);
            conn.queued_bits = if limited && id == 1 { 0 } else { -8000 };
            net.rpc_queue.lock().unwrap().push_back(PendingRpc::ServerMove {
                connection_id: CONN,
                actor_guid: pawn,
                input: ServerMoveInput {
                    timestamp,
                    in_accel: ark_movement::Vec3::ZERO,
                    client_loc: server.gameplay.players[&CONN].movement.location,
                    compressed_flags: CompressedFlags::NONE,
                    client_roll: 0,
                    view: 0,
                    client_movement_base: None,
                    client_movement_mode: 1,
                },
            });
            server.debug_drain_rpc_batch(now, false).unwrap();
            assert_eq!(
                server.gameplay.players[&CONN].prediction.pending_adjustment,
                Some(ark_movement::ClientAdjustment::AckGoodMove { timestamp })
            );
            if separate || id == 2 {
                server.debug_send_movement_replies();
                assert!(server.gameplay.players[&CONN].prediction.pending_adjustment.is_none());
                let conn = &mut server.network.as_mut().unwrap().udp.net.clients.get_mut(&CONN).unwrap().conn;
                if conn.has_pending_data() {
                    for (_, bytes) in conn.flush_net(now) {
                        let received = client.received_packet_without_ack(&bytes, now).unwrap();
                        assert_eq!(received.delivered_bunches.len(), 1);
                        packets.push((received.acked_packets, bytes));
                    }
                }
            }
        }
        assert_eq!(server.gameplay.players[&CONN].server_moves_processed, 2);
        packets
    };
    let combined = replay("combined", false, false);
    assert_eq!(combined.len(), 1);
    assert_eq!(combined[0].0, [1, 2]);
    assert_eq!(replay("limited", true, true), combined);
    assert_eq!(replay("unlimited", true, false).len(), 2);
}

#[test]
fn movement_replies_use_the_latest_checked_move_per_replication_pass() {
    use ark_server_net::packet::{NetConnection, build_ark_preconnect};
    use ark_server_net::server::ClientSession;
    use ark_server_net::wire_proxy::{DecodeStats, PassiveDecoder, WireDir, WireValue};
    let mut server = before_join("move_replies");
    let peer = "127.0.0.1:1".parse().unwrap();
    let mut session = ClientSession::new(CONN, peer, 1);
    session.conn = NetConnection::new_ark_server();
    server.network.as_mut().unwrap().udp.net.clients.insert(CONN, session);
    server.debug_join_player(CONN, STEAM_ID, "Movement").unwrap();
    let pawn = player_guid(&server).character;
    let mut decoder = PassiveDecoder::new();
    let mut stats = DecodeStats::default();
    decoder.observe(
        WireDir::C2S,
        &build_ark_preconnect(1),
        peer,
        0,
        &mut stats,
        &mut Vec::new(),
    );
    let mut previous = 0.0;
    let mut replicate = |timestamps: &[f32], now: f64, ack_credit_bytes: Option<i64>| {
        let session = server.network.as_mut().unwrap().udp.net.clients.get_mut(&CONN).unwrap();
        if now > previous {
            session.conn.tick_bandwidth(now - previous);
        }
        if let Some(bytes) = ack_credit_bytes {
            session.conn.queue_ack(34);
            session.conn.queued_bits = -bytes * 8;
        }
        previous = now;
        for &timestamp in timestamps {
            let pos = server.gameplay.players[&CONN].movement.location;
            let net = server.network.as_mut().unwrap();
            let handled = net
                .udp
                .net
                .rpc_router
                .dispatch(
                    "CharacterMovementComponent",
                    &RpcContext {
                        connection_id: CONN,
                        actor_guid: pawn,
                        target_guid: NetworkGuid::INVALID,
                    },
                    &DecodedRpc {
                        function_name: "ServerMove".into(),
                        field_net_index: 0,
                        reliable: false,
                        direction: RpcDirection::Server,
                        args: vec![
                            PropValue::Float(timestamp),
                            PropValue::Vector(Vec3::ZERO),
                            PropValue::Vector(Vec3::new(pos.x, pos.y, pos.z)),
                            PropValue::Byte(0),
                            PropValue::Byte(0),
                            PropValue::UInt32(0),
                            PropValue::Object(NetworkGuid::INVALID),
                            PropValue::Name(NetName::Hardcoded(0)),
                            PropValue::Byte(1),
                        ],
                    },
                )
                .unwrap();
            assert!(handled);
        }
        server.debug_drain_rpcs(now).unwrap();
        let mut events = Vec::new();
        let session = server.network.as_mut().unwrap().udp.net.clients.get_mut(&CONN).unwrap();
        for (_, bytes) in session.conn.flush_net(now) {
            decoder.observe(
                WireDir::S2C,
                &bytes,
                peer,
                (now * 1000.0) as u64,
                &mut stats,
                &mut events,
            );
        }
        events
            .into_iter()
            .filter_map(|e| {
                let name = e.name?;
                if !matches!(
                    name.as_str(),
                    "ClientAckGoodMove" | "ClientAdjustPosition" | "ClientVeryShortAdjustPosition"
                ) {
                    return None;
                }
                let WireValue::Float(t) = e.args[0].1 else {
                    panic!("missing timestamp")
                };
                Some((name, t as f32))
            })
            .collect::<Vec<_>>()
    };
    let mut pass = |moves: &[f32], now| replicate(moves, now, None);
    assert!(pass(&[], 0.0).is_empty());
    // The join packets spent the connection's initial credit. Still process
    // the move, discard its unreliable reply and never retry it on recovery.
    assert!(pass(&[0.01], 0.0).is_empty());
    assert!(pass(&[], 0.5).is_empty());
    assert_eq!(pass(&[0.02, 0.04], 1.0), [("ClientAckGoodMove".into(), 0.04)]);
    assert!(pass(&[], 1.01).is_empty());
    assert_eq!(pass(&[0.06], 1.02), [("ClientAckGoodMove".into(), 0.06)]);
    assert_eq!(pass(&[0.08], 1.04), [("ClientAckGoodMove".into(), 0.08)]);
    // A stale input that produced no decision cannot erase a newer pending reply.
    assert_eq!(pass(&[0.10, 0.08], 1.06), [("ClientAckGoodMove".into(), 0.10)]);
    // Only a transport ACK is buffered. At three bytes of credit the
    // gameplay reply is discarded. At four the next move is acknowledged.
    assert!(replicate(&[0.12], 1.08, Some(3)).is_empty());
    assert!(replicate(&[], 1.09, None).is_empty());
    assert_eq!(replicate(&[0.14], 1.10, Some(4)), [("ClientAckGoodMove".into(), 0.14)]);
    // A later pass containing only stale inputs must not resend the last reply.
    assert!(replicate(&[0.14, 0.12], 1.12, None).is_empty());
    assert_eq!(replicate(&[0.16], 1.14, None), [("ClientAckGoodMove".into(), 0.16)]);
    assert_eq!(server.gameplay.players[&CONN].server_moves_processed, 12);
}

#[test]
fn routed_moves_match_the_movement_implementations_with_distinct_pending_input() {
    use ark_movement::{CompressedFlags, ServerMoveDualInput, ServerMoveInput, ServerMoveOldInput};
    let mut server = boot_server("movement_route");
    let pawn = player_guid(&server).character;
    let player = &server.gameplay.players[&CONN];
    let mut model = player.movement.clone();
    model.config.character_speed_multiplier = player.effective_max_walk_speed() / model.config.max_walk_speed;
    let mut prediction = player.prediction.clone();
    let config = server.gameplay.net_move_config.clone();
    let world_time = server.world.clock().world_time_seconds();
    let pos = model.location;
    // Use the existing movement implementation as a routing oracle. The
    // first sample accelerates on a different axis and has a different view.
    let dual = ServerMoveDualInput {
        time_stamp0: 0.02,
        in_accel0: ark_movement::Vec3::new(1024.0, 0.0, 0.0),
        pending_flags: CompressedFlags(0),
        view0: 123,
        current: ServerMoveInput {
            timestamp: 0.04,
            in_accel: ark_movement::Vec3::new(0.0, 2048.0, 0.0),
            client_loc: pos,
            compressed_flags: CompressedFlags(0),
            client_roll: 3,
            view: 456,
            client_movement_base: None,
            client_movement_mode: 1,
        },
    };
    model.server_move_dual(dual, 1.0, world_time, &mut prediction, &config, &server.physics);
    dispatch_to_actor(
        &mut server, "CharacterMovementComponent", pawn, "ServerMoveDual",
        vec![
            PropValue::Float(dual.time_stamp0), PropValue::Vector(Vec3::new(1024.0, 0.0, 0.0)),
            PropValue::Byte(0), PropValue::UInt32(dual.view0),
            PropValue::Float(dual.current.timestamp), PropValue::Vector(Vec3::new(0.0, 2048.0, 0.0)),
            PropValue::Vector(Vec3::new(pos.x, pos.y, pos.z)), PropValue::Byte(0), PropValue::Byte(3),
            PropValue::UInt32(dual.current.view), PropValue::Object(NetworkGuid::INVALID),
            PropValue::Name(NetName::Hardcoded(0)), PropValue::Byte(1),
        ], 1.0,
    );
    let actual = &server.gameplay.players[&CONN];
    assert_eq!(actual.server_moves_processed, 2);
    // The standalone simulation stops before the runtime sends the reply.
    prediction.pending_adjustment = None;
    assert_eq!(actual.prediction, prediction);
    assert_eq!(actual.movement.location, model.location);
    assert_eq!(actual.movement.velocity, model.velocity);
    // A recovered move has no client location. It must not trigger a
    // correction toward the world origin. A repeated delivery is stale.
    for time in [1.02, 1.04] {
        let old = ServerMoveOldInput {
            old_timestamp: 0.06,
            old_accel: ark_movement::Vec3::new(0.0, 256.0, 0.0),
            old_move_flags: CompressedFlags(0),
        };
        model.server_move_old(old, time, world_time, &mut prediction, &config, &server.physics);
        dispatch_to_actor(
            &mut server, "CharacterMovementComponent", pawn, "ServerMoveOld",
            vec![PropValue::Float(old.old_timestamp), PropValue::Vector(Vec3::new(0.0, 256.0, 0.0)),
                 PropValue::Byte(0)], time,
        );
        let actual = &server.gameplay.players[&CONN];
        assert_eq!(actual.prediction, prediction);
        assert_eq!(actual.movement.location, model.location);
        assert_eq!(actual.movement.velocity, model.velocity);
    }
    server.network.as_mut().unwrap().shutdown();
}

fn player_guid(server: &BootedServer) -> ark_server_net::server::PostJoinPlayerGuids {
    *server
        .network
        .as_ref()
        .expect("live network")
        .player_guids
        .get(&CONN)
        .expect("player guids")
}

#[test]
fn survival_loop_craft_eat_split_place_and_save_persist() {
    let mut server = boot_server("e2e");

    // Seed crafting ingredients + set a level-1 survivor with enough EP to learn both engrams.
    for (class_name, qty) in [
        ("PrimalItemResource_Stone_C", 64),
        ("PrimalItemResource_Wood_C", 64),
        ("PrimalItemResource_Thatch_C", 64),
        ("PrimalItemResource_Flint_C", 16),
    ] {
        add_item(&mut server, class_name, qty, false);
    }
    {
        let player = server.gameplay.players.get_mut(&CONN).unwrap();
        player.engram_points_remaining = 100;
    }
    assert!(
        server
            .gameplay
            .unlock_engram(CONN, "PrimalItem_WeaponStonePick_C"),
        "Stone Pick engram unlocks"
    );
    assert!(
        server
            .gameplay
            .unlock_engram(CONN, "PrimalItemStructure_Campfire_C"),
        "Campfire engram unlocks"
    );

    let inv_guid = player_guid(&server).inventory_component;
    let weight_before = player_weight(&server);
    let xp_before = server.gameplay.players[&CONN].status.experience_points;

    // --- 1. Craft Stone Pick + Campfire through unlocked-engram default blueprint IDs.
    for class_name in [
        "PrimalItem_WeaponStonePick_C",
        "PrimalItemStructure_Campfire_C",
    ] {
        let engram_id = engram_blueprint_item_id(class_name);
        dispatch_rpc(
            &mut server,
            "ShooterPlayerController",
            "ServerCraftItem",
            vec![PropValue::Object(inv_guid), item_id_struct(engram_id)],
        );
    }
    assert_eq!(
        inventory_quantity(&server, "PrimalItem_WeaponStonePick_C", false),
        1,
        "crafted Stone Pick"
    );
    assert_eq!(
        inventory_quantity(&server, "PrimalItemStructure_Campfire_C", false),
        1,
        "crafted Campfire"
    );
    assert!(inventory_quantity(&server, "PrimalItemResource_Stone_C", true) < 64);
    assert!(inventory_quantity(&server, "PrimalItemResource_Wood_C", true) < 64);
    assert!(inventory_quantity(&server, "PrimalItemResource_Thatch_C", true) < 64);
    assert!(inventory_quantity(&server, "PrimalItemResource_Flint_C", true) < 16);
    let weight_after_craft = player_weight(&server);
    assert!(
        (weight_after_craft - weight_before).abs() > 0.01,
        "crafting must update carried weight ({weight_before} -> {weight_after_craft})"
    );
    assert!(
        server.gameplay.players[&CONN]
            .status
            .experience_points
            > xp_before,
        "crafting grants XP"
    );
    let character_guid = player_guid(&server).character;
    let replicated_weight = actor_float(&server, character_guid, "ReplicatedWeight")
        .expect("ReplicatedWeight replicated on character");
    assert!(
        (replicated_weight - weight_after_craft).abs() < 1e-3,
        "client weight synced live: wire={replicated_weight} server={weight_after_craft}"
    );

    // Unknown and un-unlocked engram IDs reject cleanly (no items, no resource change).
    let resources_before = (
        inventory_quantity(&server, "PrimalItemResource_Stone_C", true),
        inventory_quantity(&server, "PrimalItemResource_Wood_C", true),
    );
    dispatch_rpc(
        &mut server,
        "ShooterPlayerController",
        "ServerCraftItem",
        vec![
            PropValue::Object(inv_guid),
            PropValue::Struct(vec![PropValue::UInt32(0xDEAD_BEEF), PropValue::UInt32(0x1234)]),
        ],
    );
    let locked_hatchet = engram_blueprint_item_id("PrimalItem_WeaponStoneHatchet_C");
    dispatch_rpc(
        &mut server,
        "ShooterPlayerController",
        "ServerCraftItem",
        vec![
            PropValue::Object(inv_guid),
            item_id_struct(locked_hatchet),
        ],
    );
    assert_eq!(
        inventory_quantity(&server, "PrimalItem_WeaponStoneHatchet_C", true),
        0,
        "un-unlocked engram ID must not craft"
    );
    assert_eq!(
        resources_before,
        (
            inventory_quantity(&server, "PrimalItemResource_Stone_C", true),
            inventory_quantity(&server, "PrimalItemResource_Wood_C", true),
        ),
        "rejected crafts consume nothing"
    );

    // Physical blueprint item path works too.
    let physical_bp = add_item(&mut server, "PrimalItem_WeaponTorch_C", 1, true);
    dispatch_rpc(
        &mut server,
        "ShooterPlayerController",
        "ServerCraftItem",
        vec![
            PropValue::Object(inv_guid),
            item_id_struct(physical_bp),
        ],
    );
    assert_eq!(
        inventory_quantity(&server, "PrimalItem_WeaponTorch_C", false),
        1,
        "physical blueprint item crafts its output"
    );

    // --- 2. Eat a Mejoberry via ServerRequestInventoryUseItem.
    let berry_id = add_item(
        &mut server,
        "PrimalItemConsumable_Berry_Mejoberry_C",
        5,
        false,
    );
    let food_index = Stat::Food.index();
    let food_before = {
        let player = server.gameplay.players.get_mut(&CONN).unwrap();
        let max = player.status.max_values[food_index];
        player.status.current_values[food_index] = max * 0.25;
        player.status.current_values[food_index]
    };
    let weight_before_eat = player_weight(&server);
    dispatch_rpc(
        &mut server,
        "ShooterPlayerController",
        "ServerRequestInventoryUseItem",
        vec![PropValue::Object(inv_guid), item_id_struct(berry_id)],
    );
    let player = server.gameplay.players.get(&CONN).unwrap();
    assert!(
        player.status.current_values[food_index] > food_before,
        "Mejoberry restores Food ({} -> {})",
        food_before,
        player.status.current_values[food_index]
    );
    assert_eq!(
        inventory_quantity(&server, "PrimalItemConsumable_Berry_Mejoberry_C", false),
        4,
        "eating decrements the stack quantity by one"
    );
    let weight_after_eat = player_weight(&server);
    assert!((weight_after_eat - weight_before_eat).abs() > 0.001);
    let replicated_eat_weight = actor_float(&server, character_guid, "ReplicatedWeight")
        .expect("ReplicatedWeight after eating");
    assert!((replicated_eat_weight - weight_after_eat).abs() < 1e-3);

    // Structure items are not consumed or equipped by UseItem (placement consumes them).
    let campfire_item_id = server.gameplay.players[&CONN]
        .inventory
        .items
        .iter()
        .find(|it| it.class_name == "PrimalItemStructure_Campfire_C")
        .map(|it| it.id)
        .expect("crafted campfire item");
    dispatch_rpc(
        &mut server,
        "ShooterPlayerController",
        "ServerRequestInventoryUseItem",
        vec![
            PropValue::Object(inv_guid),
            item_id_struct(campfire_item_id),
        ],
    );
    assert_eq!(
        inventory_quantity(&server, "PrimalItemStructure_Campfire_C", false),
        1,
        "UseItem must not consume a placement structure item"
    );
    assert_ne!(
        server.gameplay.players[&CONN].equipped_item_id,
        Some(campfire_item_id),
        "structure item is not equipped as a weapon"
    );

    // --- 3. Split a stack via ServerSplitItemStack (PrimalInventoryComponent RPC).
    let hide_id = add_item(&mut server, "PrimalItemResource_Hide_C", 50, false);
    let weight_before_split = player_weight(&server);
    let (h1, h2) = split_item_id(hide_id);
    dispatch_rpc(
        &mut server,
        "PrimalInventoryComponent",
        "ServerSplitItemStack",
        vec![
            PropValue::Struct(vec![PropValue::UInt32(h1), PropValue::UInt32(h2)]),
            PropValue::Int32(7),
        ],
    );
    let hide_stacks: Vec<(u64, u32)> = server.gameplay.players[&CONN]
        .inventory
        .items
        .iter()
        .filter(|it| it.class_name == "PrimalItemResource_Hide_C")
        .map(|it| (it.id, it.quantity))
        .collect();
    assert_eq!(hide_stacks.len(), 2, "split produces exactly two stacks: {hide_stacks:?}");
    assert!(
        hide_stacks.contains(&(hide_id, 43)) && hide_stacks.iter().any(|(id, q)| *id != hide_id && *q == 7),
        "split yields 43+7 with a fresh stack id: {hide_stacks:?}"
    );
    assert!((player_weight(&server) - weight_before_split).abs() < 1e-3);

    // --- 4. Place the Campfire via ServerRequestPlaceStructure.
    let build_location = [512.0f32, 256.0, 10.0];
    let build_rotation = [0.0f32, 90.0, 0.0];
    let struct_count_before = server.gameplay.structures.len();
    let live_struct_count_before = server.network.as_ref().unwrap().live.structure_world.structures.len();
    dispatch_rpc(
        &mut server,
        "ShooterPlayerController",
        "ServerRequestPlaceStructure",
        vec![
            PropValue::Int32(0),
            PropValue::Vector(Vec3::new(
                build_location[0],
                build_location[1],
                build_location[2],
            )),
            PropValue::Rotator(Rotator::new(
                build_rotation[0],
                build_rotation[1],
                build_rotation[2],
            )),
            PropValue::Rotator(Rotator::ZERO),
            PropValue::Object(NetworkGuid::INVALID),
            PropValue::Object(NetworkGuid::INVALID),
            PropValue::Object(NetworkGuid::INVALID),
            PropValue::Name(NetName::Hardcoded(0)),
            item_id_struct(campfire_item_id),
            PropValue::Bool(false),
            PropValue::Bool(false),
            PropValue::Bool(false),
            PropValue::Int32(0),
        ],
    );
    assert!(
        !server.gameplay.players[&CONN]
            .inventory
            .items
            .iter()
            .any(|it| it.id == campfire_item_id),
        "placed structure consumes its item"
    );
    assert_eq!(
        server.gameplay.structures.len(),
        struct_count_before + 1,
        "placed structure registered in GameplayWorld"
    );
    let (placed_world_id, placed_structure) = server
        .gameplay
        .structures
        .iter()
        .find(|(_, st)| st.class_name == "Campfire_C")
        .map(|(id, st)| (*id, st.clone()))
        .expect("placed Campfire_C in GameplayWorld");
    assert!((placed_structure.location.x - build_location[0]).abs() < 1.0);
    assert!((placed_structure.location.y - build_location[1]).abs() < 1.0);
    assert!((placed_structure.location.z - build_location[2]).abs() < 1.0);
    let weight_after_place = player_weight(&server);
    assert!(
        weight_after_place < weight_before_eat,
        "consuming the campfire item lowers carried weight ({weight_before_eat} -> {weight_after_place})"
    );
    let replicated_place_weight = actor_float(&server, character_guid, "ReplicatedWeight")
        .expect("ReplicatedWeight after placement");
    assert!((replicated_place_weight - weight_after_place).abs() < 1e-3);

    let player_team = server.gameplay.players[&CONN].targeting_team;
    let player_name = server.gameplay.players[&CONN].player_name.clone();
    let net = server.network.as_ref().expect("live network");
    assert_eq!(
        net.live.structure_world.structures.len(),
        live_struct_count_before + 1,
        "placed structure registered in live.structure_world"
    );
    let live_structure = net
        .live
        .structure_world
        .structures
        .get(&placed_structure.id)
        .expect("live structure_world entry");
    assert_eq!(live_structure.class_name, "Campfire_C");
    assert_eq!(
        net.live.structure_world_ids.get(&placed_structure.id),
        Some(&placed_world_id)
    );
    assert_eq!(live_structure.targeting_team, player_team);
    assert_eq!(live_structure.owner_name, player_name);
    assert!(live_structure.health > 0.0 && live_structure.max_health > 0.0);

    // --- 5. Save export + cold reparse preserves the placed structure.
    let save_bytes = server.debug_export_save_bytes();
    let (mut reparsed, _) =
        World::load_save_bytes(&save_bytes).expect("exported .ark v9 must reparse");
    let mut found = None;
    for id in reparsed.objects().iter_ids() {
        let Some(class_ref) = reparsed.objects().class_of(id) else {
            continue;
        };
        let class_name = reparsed.names().resolve(class_ref);
        if class_name == "Campfire_C" {
            found = reparsed.objects().location_of(id);
            if found.is_some() {
                break;
            }
        }
    }
    let loc = found.expect("Campfire_C survives .ark save export/reparse");
    assert!(
        (loc[0] - build_location[0]).abs() < 1.0
            && (loc[1] - build_location[1]).abs() < 1.0
            && (loc[2] - build_location[2]).abs() < 1.0,
        "reparsed structure remains at BuildLocation: {loc:?}"
    );
    let mut hydrated = GameplayWorld::new(ServerRules::default());
    let report = hydrated.hydrate_from_world(&mut reparsed, 15.0);
    assert!(
        report.structures_hydrated >= 1,
        "reparsed .ark hydrates the placed Campfire_C"
    );

    if let Some(net) = server.network.as_mut() {
        net.shutdown();
    }
}

#[test]
fn hydrated_container_transfer_remote_craft_and_door_toggle_e2e() {
    let dir = temp_dir("container_door");
    let save_dir = dir.join("SavedArks");
    std::fs::create_dir_all(&save_dir).unwrap();

    // Build a stock-shaped save with a StorageBox (container with inventory component + Stone/Wood/Thatch)
    // and a Door_Stone_C owned by the player's team.
    let mut w = World::new();
    let box_actor = w.spawn_actor("StorageBox_Small_C", [100.0, 0.0, 100.0, 0.0, 0.0, 0.0]);
    let box_inv = w
        .spawn_component(box_actor, "PrimalInventoryBP_StorageBox_Small_C", "PrimalInventoryBP_StorageBox_Small_C_1")
        .expect("spawn box inventory");
    let mut owner_ref_bytes = Vec::with_capacity(8);
    owner_ref_bytes.extend_from_slice(&0i32.to_le_bytes());
    owner_ref_bytes.extend_from_slice(&(box_inv.index as i32).to_le_bytes());
    for (cls, qty) in [
        ("PrimalItemResource_Stone_C", 20u32),
        ("PrimalItemResource_Wood_C", 10u32),
        ("PrimalItemResource_Thatch_C", 20u32),
    ] {
        let item_oid = w.spawn_actor(cls, [100.0, 0.0, 100.0, 0.0, 0.0, 0.0]);
        w.objects_mut().set_outer(item_oid, box_inv);
        let n_qty = w.names_mut().intern("ItemQuantity");
        let ty_u32 = w.names_mut().intern("UInt32Property");
        w.objects_mut().set_property(
            item_oid,
            ue_archive::tagged::Property {
                name: n_qty,
                ty: ty_u32,
                size: 4,
                index: 0,
                tag: ue_archive::tagged::Tag::None,
                value: qty.to_le_bytes().to_vec(),
            },
        );
        let n_owner = w.names_mut().intern("OwnerInventory");
        let ty_obj = w.names_mut().intern("ObjectProperty");
        w.objects_mut().set_property(
            item_oid,
            ue_archive::tagged::Property {
                name: n_owner,
                ty: ty_obj,
                size: 8,
                index: 0,
                tag: ue_archive::tagged::Tag::None,
                value: owner_ref_bytes.clone(),
            },
        );
    }

    let door_actor = w.spawn_actor("Door_Stone_C", [200.0, 0.0, 100.0, 0.0, 0.0, 0.0]);
    let frame = w.spawn_actor("Doorframe_Stone_C", [200.0, 0.0, 95.0, 0.0, 0.0, 0.0]);
    let n_team = w.names_mut().intern("TargetingTeam");
    let ty_i32 = w.names_mut().intern("IntProperty");
    for oid in [box_actor, door_actor, frame] {
        w.objects_mut().set_property(
            oid,
            ue_archive::tagged::Property {
                name: n_team,
                ty: ty_i32,
                size: 4,
                index: 0,
                tag: ue_archive::tagged::Tag::None,
                value: 50_000i32.to_le_bytes().to_vec(),
            },
        );
    }

    let save_file = save_dir.join("TheIsland.ark");
    std::fs::write(&save_file, w.export_save_bytes()).unwrap();
    let args = vec![
        "TheIsland?listen".to_string(),
        "-Port=0".to_string(),
        "-QueryPort=0".to_string(),
        "-RCONPort=0".to_string(),
        "--bind".into(),
        "127.0.0.1".into(),
        "--save-file".into(),
        save_file.to_string_lossy().into_owned(),
        "--save-out".into(),
        save_dir.join("out.ark").to_string_lossy().into_owned(),
        "--steam-id".into(),
        "90200014600000002".into(),
        "--tick-hz".into(),
        "30".into(),
        "--no-physics-submaps".into(),
        "--no-steam-auth".into(),
    ];
    let cfg = LaunchConfig::parse_args(args).expect("parse launch config");
    let mut server = BootedServer::boot(cfg).expect("boot server");
    if let Some(net) = server.network.as_mut() {
        let rep = ark_server::live_world_sync::hydrate_live_dispatchers_from_world(
            &server.world,
            &server.gameplay.profiles,
            &server.gameplay.tribe_files,
            &server.gameplay.tribes,
            &mut net.live,
        );
        assert!(
            rep.container_inventories >= 1 && rep.container_items >= 3,
            "PrimalInventoryBP_StorageBox_Small_C must hydrate as a container (not a structure): {rep:?}"
        );
    }
    // Drain the same serialized responses a client would see, without a game process.
    use ark_server_net::packet::{NetConnection, build_ark_preconnect};
    use ark_server_net::server::ClientSession;
    use ark_server_net::wire_proxy::{DecodeStats, PassiveDecoder, WireDir, WireValue};
    let peer = "127.0.0.1:1".parse().unwrap();
    let mut session = ClientSession::new(CONN, peer, 1);
    session.conn = NetConnection::new_ark_server();
    server.network.as_mut().unwrap().udp.net.clients.insert(CONN, session);
    let mut decoder = PassiveDecoder::new();
    let mut stats = DecodeStats::default();
    decoder.observe(WireDir::C2S, &build_ark_preconnect(1), peer, 0, &mut stats, &mut Vec::new());
    let mut messages = |server: &mut BootedServer| {
        let session = server.network.as_mut().unwrap().udp.net.clients.get_mut(&CONN).unwrap();
        let mut events = Vec::new();
        for (_, bytes) in session.conn.flush_net(1.0) {
            decoder.observe(WireDir::S2C, &bytes, peer, 1000, &mut stats, &mut events);
        }
        events
    };
    let inventory_messages = |events: Vec<ark_server_net::wire_proxy::WireEvent>| {
        events.into_iter().filter(|e| matches!(e.name.as_deref(),
            Some("ClientRemoveActorItem" | "ClientUpdateItemQuantity" | "ClientAddActorItem"
                | "ClientStartReceivingActorItems" | "ClientFinishedReceivingActorItems" | "NetAddItemToSlot")
        )).collect::<Vec<_>>()
    };
    server.debug_join_player(CONN, STEAM_ID, "ContainerTester").expect("join player");
    // Place the player right next to the structures and sync nearby world actors onto the wire.
    if let Some(p) = server.gameplay.players.get_mut(&CONN) {
        p.targeting_team = 50_000;
        p.movement.location.x = 150.0;
        p.movement.location.y = 0.0;
        p.movement.location.z = 100.0;
        p.saved_engram_items.push(ark_server::gameplay_world::SavedEngram {
                class: "PrimalItem_WeaponStonePick_C".into(), id: 99_887_766, ..Default::default()
            });
    }
    if let Some(net) = server.network.as_mut() {
        net.sync_nearby_world_actors(&server.world, &server.gameplay);
    }

    // Locate the replicated storage box actor, its hydrated container inventory, and the door actor.
    let (box_actor_guid, box_inv_guid, box_inv_oid, stone_id_in_box, door_guid, door_world_id) = {
        let net = server.network.as_ref().expect("live network");
        let (&b_oid, &b_guid) = net
            .world_to_net_guid
            .iter()
            .find(|&(&oid, _)| {
                server
                    .world
                    .objects()
                    .class_of(oid)
                    .map(|c| server.world.names().resolve(c))
                    .as_deref()
                    == Some("StorageBox_Small_C")
            })
            .expect("StorageBox_Small_C replicated");
        let b_inv_guid = *net.world_to_inv_guid.get(&b_oid).expect("box inv guid");
        let b_inv_oid = *net.inv_guid_to_world.get(&b_inv_guid).expect("box inv oid");
        let container = net
            .live
            .container_inventories
            .get(&b_inv_oid)
            .expect("hydrated container inventory in net.live");
        let stone_id = container
            .inv
            .items
            .iter()
            .find(|it| it.class_name == "PrimalItemResource_Stone_C")
            .expect("hydrated Stone in box")
            .id;
        let (&d_oid, &d_guid) = net
            .world_to_net_guid
            .iter()
            .find(|&(&oid, _)| {
                server
                    .world
                    .objects()
                    .class_of(oid)
                    .map(|c| server.world.names().resolve(c))
                    .as_deref()
                    == Some("Door_Stone_C")
            })
            .expect("Door_Stone_C replicated");
        (b_guid, b_inv_guid, b_inv_oid, stone_id, d_guid, d_oid)
    };

    inventory_messages(messages(&mut server));
    let player_inv = player_guid(&server).inventory_component;
    let player = server.gameplay.players.get_mut(&CONN).unwrap();
    let player_slots = player.inventory.max_slots;
    player.inventory.max_slots = player.inventory.items.len();
    dispatch_rpc(
        &mut server, "ShooterPlayerController", "ServerTransferFromRemoteInventory",
        vec![PropValue::Object(box_inv_guid), item_id_struct(stone_id_in_box),
             PropValue::Int32(5), PropValue::Int32(2), PropValue::Bool(true)],
    );
    assert!(inventory_messages(messages(&mut server)).is_empty());
    assert_eq!(inventory_quantity(&server, "PrimalItemResource_Stone_C", false), 0);
    assert_eq!(server.network.as_ref().unwrap().live.container_inventories[&box_inv_oid]
        .inv.count_item("PrimalItemResource_Stone_C"), 20);
    server.gameplay.players.get_mut(&CONN).unwrap().inventory.max_slots = player_slots;

    // 1. Transfer 5 Stone from hydrated container -> player inventory.
    dispatch_rpc(
        &mut server,
        "ShooterPlayerController",
        "ServerTransferFromRemoteInventory",
        vec![
            PropValue::Object(box_inv_guid),
            item_id_struct(stone_id_in_box),
            PropValue::Int32(5),
            PropValue::Int32(-1),
            PropValue::Bool(false),
        ],
    );
    assert_eq!(inventory_quantity(&server, "PrimalItemResource_Stone_C", false), 5);
    {
        let net = server.network.as_ref().unwrap();
        let rem_stone: u32 = net.live.container_inventories[&box_inv_oid]
            .inv
            .items
            .iter()
            .filter(|it| it.class_name == "PrimalItemResource_Stone_C")
            .map(|it| it.quantity)
            .sum();
        assert_eq!(rem_stone, 15, "hydrated box lost 5 stone");
    }

    let received = inventory_messages(messages(&mut server));
    assert_eq!(received.len(), 2, "{received:?}");
    assert_eq!(received[0].name.as_deref(), Some("ClientUpdateItemQuantity"));
    assert_eq!(received[0].args[0].1, WireValue::Guid(box_inv_guid.0));
    assert_eq!(received[0].args[2].1, WireValue::Int(15));
    assert_eq!(received[1].name.as_deref(), Some("ClientAddActorItem"));
    assert_eq!(received[1].args[0].1, WireValue::Guid(player_inv.0));

    // 2. Transfer a fresh Fiber stack from player -> hydrated container and verify CurrentItemCount updates.
    let fiber_id = add_item(&mut server, "PrimalItemResource_Fibers_C", 12, false);
    // A rejected deposit must not remove the player's stack or its hotbar link.
    let container = &mut server.network.as_mut().unwrap().live.container_inventories.get_mut(&box_inv_oid).unwrap().inv;
    let slots = container.max_slots;
    container.max_slots = container.items.len();
    server.gameplay.players.get_mut(&CONN).unwrap().hotbar_slots.insert(fiber_id, 4);
    server.gameplay.players.get_mut(&CONN).unwrap().default_slot_classes[3] =
        Some("BlueprintGeneratedClass /Game/Items/PrimalItemResource_Fibers.PrimalItemResource_Fibers_Other_C".into());
    server.gameplay.players.get_mut(&CONN).unwrap().default_slot_classes[4] =
        Some("BlueprintGeneratedClass /Game/Items/PrimalItemResource_Fibers.PrimalItemResource_Fibers_C".into());
    dispatch_rpc(
        &mut server, "ShooterPlayerController", "ServerTransferToRemoteInventory",
        vec![PropValue::Object(box_inv_guid), item_id_struct(fiber_id), PropValue::Bool(false), PropValue::Int32(12)],
    );
    assert_eq!(inventory_quantity(&server, "PrimalItemResource_Fibers_C", false), 12, "full box lost the source stack");
    assert!(inventory_messages(messages(&mut server)).is_empty());
    assert_eq!(server.gameplay.players[&CONN].hotbar_slots.get(&fiber_id), Some(&4));
    let container = &mut server.network.as_mut().unwrap().live.container_inventories.get_mut(&box_inv_oid).unwrap().inv;
    assert!(!container.items.iter().any(|i| i.id == fiber_id));
    container.max_slots = slots;
    dispatch_rpc(
        &mut server,
        "ShooterPlayerController",
        "ServerTransferToRemoteInventory",
        vec![
            PropValue::Object(box_inv_guid),
            item_id_struct(fiber_id),
            PropValue::Bool(false),
            PropValue::Int32(12),
        ],
    );
    assert_eq!(inventory_quantity(&server, "PrimalItemResource_Fibers_C", false), 0);
    assert!(!server.gameplay.players[&CONN].hotbar_slots.contains_key(&fiber_id));
    {
        let net = server.network.as_ref().unwrap();
        let box_items = &net.live.container_inventories[&box_inv_oid].inv.items;
        assert!(
            box_items
                .iter()
                .any(|it| it.class_name == "PrimalItemResource_Fibers_C" && it.quantity == 12),
            "hydrated container received Fiber"
        );
        let actor = net.udp.net.actors.get(&box_actor_guid).expect("box actor");
        let layout = net.udp.net.layouts.get(&actor.class_name).expect("box layout");
        assert_eq!(
            layout.get_by_name(&actor.properties, "CurrentItemCount"),
            Some(&PropValue::Int32(box_items.len() as i32)),
            "CurrentItemCount replicated on container wire actor"
        );
    }

    let sent = inventory_messages(messages(&mut server));
    assert_eq!(sent.len(), 3, "{sent:?}");
    let (lo, hi) = split_item_id(fiber_id);
    assert_eq!(sent[0].name.as_deref(), Some("ClientUpdateItemQuantity"));
    assert_eq!(sent[0].args[0].1, WireValue::Guid(player_inv.0));
    assert_eq!(sent[0].args[1].1, WireValue::Array(vec![WireValue::UInt(lo.into()), WireValue::UInt(hi.into())]));
    assert_eq!(sent[0].args[2].1, WireValue::Int(0));
    assert_eq!(sent[1].name.as_deref(), Some("ClientRemoveActorItem"));
    assert_eq!(sent[1].args[0].1, sent[0].args[0].1);
    assert_eq!(sent[1].args[1].1, sent[0].args[1].1);
    assert_eq!(sent[1].args[2].1, WireValue::Bool(true));
    assert_eq!(sent[2].name.as_deref(), Some("ClientAddActorItem"));
    assert_eq!(sent[2].args[0].1, WireValue::Guid(box_inv_guid.0));
    assert_eq!(sent[2].args[2].1, WireValue::Bool(false));
    assert_eq!(sent[2].args[3].1, WireValue::Bool(true));
    let (saved, _) = World::load_save_bytes(&server.debug_export_save_bytes()).unwrap();
    let objects = saved.objects();
    let owners: Vec<_> = objects.iter_ids().filter(|&id| objects.is_active(id)
        && objects.get_item_net_id(id, saved.names()) == Some((lo, hi)))
        .map(|id| {
            let Some(ark_world::store::SavedObjRef::Index(index)) =
                objects.get_obj_ref(id, saved.names(), "OwnerInventory")
            else {
                panic!("missing saved owner for transferred item");
            };
            let inv = objects.resolve_save_index(index).expect("owner inventory must resolve");
            (saved.names().resolve(objects.class_of(inv).unwrap()), objects.get_u32(id, saved.names(), "ItemQuantity"))
        }).collect();
    assert_eq!(owners, vec![("PrimalInventoryBP_StorageBox_Small_C".to_string(), Some(12))]);

    // Return the complete saved stack through the client's normal action.
    // A partial withdrawal above left the source and sent no removal.
    dispatch_rpc(
        &mut server, "ShooterPlayerController", "ServerTransferFromRemoteInventory",
        vec![PropValue::Object(box_inv_guid), item_id_struct(fiber_id),
            PropValue::Int32(12), PropValue::Int32(-1), PropValue::Bool(false)],
    );
    let back = inventory_messages(messages(&mut server));
    assert_eq!(back.len(), 4, "{back:?}");
    for (i, event) in back[..3].iter().enumerate() {
        assert_eq!(event.name, sent[i].name);
        let owner = if i == 2 { player_inv } else { box_inv_guid };
        assert_eq!(event.args[0].1, WireValue::Guid(owner.0));
        if i < 2 {
            assert_eq!(event.args[1].1, sent[i].args[1].1);
        }
        assert_eq!(event.args[2..], sent[i].args[2..]);
    }
    assert_eq!(server.gameplay.players[&CONN].hotbar_slots.get(&fiber_id), Some(&4));
    assert_eq!(back[3].name, back[2].name);
    assert_eq!(back[3].args[0], back[2].args[0]);
    assert_eq!(back[3].args[2..], back[2].args[2..]);
    let WireValue::Str(base) = &back[2].args[1].1 else { panic!("missing item info") };
    assert!(base.contains("slot_index: 0,"));
    assert_eq!(back[3].args[1].1, WireValue::Str(base.replace("slot_index: 0,", "slot_index: 5,")));
    assert_eq!(inventory_quantity(&server, "PrimalItemResource_Fibers_C", false), 12);
    assert!(!server.network.as_ref().unwrap().live.container_inventories[&box_inv_oid]
        .inv.items.iter().any(|it| it.id == fiber_id));

    // 3. Remote crafting inside the hydrated container using a saved `.ark` engram item ID!
    dispatch_rpc(
        &mut server,
        "ShooterPlayerController",
        "ServerCraftItem",
        vec![PropValue::Object(box_inv_guid), item_id_struct(99_887_766)],
    );
    {
        let net = server.network.as_ref().unwrap();
        let box_items = &net.live.container_inventories[&box_inv_oid].inv.items;
        assert!(
            box_items
                .iter()
                .any(|it| it.class_name == "PrimalItem_WeaponStonePick_C"),
            "remote craft via saved engram ID created Stone Pick inside hydrated container: {box_items:?}"
        );
    }

    // 4. No fabricated actor layout. The closed door defaults to locked.
    // A seat in the tribe for the temporary connection ID grants no access.
    inventory_messages(messages(&mut server));
    let mut door_states = |server: &mut BootedServer| {
        messages(server)
            .into_iter()
            .filter(|event| event.guid == Some(door_guid.0))
            .flat_map(|event| event.props)
            .filter_map(|(name, value)| (name == "DoorOpenState").then_some(value))
            .collect::<Vec<_>>()
    };
    let net = server.network.as_mut().unwrap();
    let actor = &net.udp.net.actors[&door_guid];
    assert_eq!(actor.class_name, "PrimalStructureDoor");
    let layout = &net.udp.net.layouts[&actor.class_name];
    assert_eq!(
        layout.get_by_name(&actor.properties, "bIsLocked"),
        Some(&PropValue::Bool(true))
    );
    let frame = server.world.objects().resolve_save_index(frame.index as i32).unwrap();
    let frame_guid = net.world_to_net_guid[&frame];
    assert_eq!(net.udp.net.actors[&frame_guid].class_name, "PrimalStructure");
    net.live
        .tribes
        .create_tribe(50_000, "Builders", u64::from(CONN), Default::default());
    let survivor = net.live.survivor_ids[&CONN];
    assert_ne!(survivor, u64::from(CONN));
    dispatch_rpc(
        &mut server,
        "ShooterPlayerController",
        "ServerMultiUse",
        vec![PropValue::Object(door_guid), PropValue::Int32(500)],
    );
    assert_eq!(
        server
            .world
            .objects()
            .get_i8(door_world_id, server.world.names(), "DoorOpenState"),
        None
    );
    let net = server.network.as_mut().unwrap();
    assert!(net.live.tribes.add_member(50_000, survivor, false, 10));
    for (guid, index) in [(frame_guid, 500), (door_guid, 600)] {
        dispatch_rpc(
            &mut server,
            "ShooterPlayerController",
            "ServerMultiUse",
            vec![PropValue::Object(guid), PropValue::Int32(index)],
        );
    }
    assert_eq!(
        server
            .world
            .objects()
            .get_i8(frame, server.world.names(), "DoorOpenState"),
        None
    );
    assert_eq!(
        server
            .world
            .objects()
            .get_i8(door_world_id, server.world.names(), "DoorOpenState"),
        None
    );
    assert!(door_states(&mut server).is_empty());
    dispatch_rpc(
        &mut server,
        "ShooterPlayerController",
        "ServerMultiUse",
        vec![PropValue::Object(door_guid), PropValue::Int32(500)],
    );
    assert_eq!(
        server
            .world
            .objects()
            .get_i8(door_world_id, server.world.names(), "DoorOpenState"),
        Some(1),
        "DoorOpenState persisted to World"
    );
    {
        let net = server.network.as_ref().unwrap();
        let actor = net.udp.net.actors.get(&door_guid).expect("door actor");
        let layout = net.udp.net.layouts.get(&actor.class_name).expect("door layout");
        assert_eq!(
            layout.get_by_name(&actor.properties, "DoorOpenState"),
            Some(&PropValue::Int8(1)),
            "DoorOpenState replicated on PrimalStructureDoor wire actor"
        );
    }
    assert_eq!(door_states(&mut server), [WireValue::Int(1)]);
    let (saved, _) = World::load_save_bytes(&server.debug_export_save_bytes()).unwrap();
    let find_door = |saved: &World| {
        saved
            .objects()
            .iter_ids()
            .find(|&oid| {
                saved
                    .objects()
                    .class_of(oid)
                    .is_some_and(|class| saved.names().resolve(class) == "Door_Stone_C")
            })
            .unwrap()
    };
    let door = find_door(&saved);
    assert_eq!(saved.objects().get_i8(door, saved.names(), "DoorOpenState"), Some(1));
    assert_eq!(
        saved.objects().get_bool(door, saved.names(), "bContainerActivated"),
        None
    );
    // Owner-only access restricts a ranked member too. Closing an open
    // door must survive a second export as an explicit zero.
    let name = server.world.names_mut().intern("bAdminOnlyAccess");
    let ty = server.world.names_mut().intern("BoolProperty");
    server.world.objects_mut().set_property(
        door_world_id,
        ue_archive::tagged::Property {
            name,
            ty,
            size: 0,
            index: 0,
            tag: ue_archive::tagged::Tag::Bool(1),
            value: vec![],
        },
    );
    let use_door = |server: &mut BootedServer| {
        dispatch_rpc(
            server,
            "ShooterPlayerController",
            "ServerMultiUse",
            vec![PropValue::Object(door_guid), PropValue::Int32(500)],
        );
        server
            .world
            .objects()
            .get_i8(door_world_id, server.world.names(), "DoorOpenState")
    };
    assert_eq!(use_door(&mut server), Some(1));
    assert!(door_states(&mut server).is_empty());
    let net = server.network.as_mut().unwrap();
    net.live.tribes.tribes.get_mut(&50_000).unwrap().owner_id = survivor;
    assert_eq!(use_door(&mut server), Some(0));
    assert_eq!(door_states(&mut server), [WireValue::Int(0)]);
    let (closed, _) = World::load_save_bytes(&server.debug_export_save_bytes()).unwrap();
    assert_eq!(
        closed
            .objects()
            .get_i8(find_door(&closed), closed.names(), "DoorOpenState"),
        Some(0)
    );
    server.gameplay.players.get_mut(&CONN).unwrap().movement.location.x = 250.0;
    assert_eq!(use_door(&mut server), Some(2));
    assert_eq!(door_states(&mut server), [WireValue::Int(2)]);

    // A stale fallback must not refill a chest after the last withdrawal.
    inventory_messages(messages(&mut server));
    let live = &mut server.network.as_mut().unwrap().live.container_inventories.get_mut(&box_inv_oid).unwrap().inv;
    assert!(!live.items.is_empty());
    server.gameplay.inventories.insert(box_inv_oid, live.clone());
    live.items.clear();
    dispatch_rpc(&mut server, "ShooterPlayerController", "ServerRequestActorItems",
        vec![PropValue::Object(box_inv_guid), PropValue::Bool(true), PropValue::Bool(false)]);
    let empty = inventory_messages(messages(&mut server));
    assert_eq!(empty.iter().filter_map(|m| m.name.as_deref()).collect::<Vec<_>>(),
        ["ClientStartReceivingActorItems", "ClientFinishedReceivingActorItems"]);

    // Queue a second response behind a multi-tick one. A temporarily unavailable
    // client must stall the first item rather than consuming it or losing finish.
    let p = server.gameplay.players.get_mut(&CONN).unwrap();
    p.inventory.items.clear();
    p.saved_engram_items = (1..=32).map(|id| ark_server::gameplay_world::SavedEngram {
        class: "PrimalItem_WeaponStonePick_C".into(), id, ..Default::default()
    }).collect();
    p.hotbar_slots.clear();
    p.hotbar_slots.insert(32, 9);
    for first in [true, false] {
        dispatch_rpc(&mut server, "ShooterPlayerController", "ServerRequestActorItems",
            vec![PropValue::Object(player_inv), PropValue::Bool(true), PropValue::Bool(first)]);
    }
    let mut replies = inventory_messages(messages(&mut server));
    assert!(replies.len() <= 24);
    let net = server.network.as_mut().unwrap();
    assert!(net.inventory_snapshot_pending(CONN));
    let session = net.udp.net.clients.remove(&CONN).unwrap();
    net.pump_inventory_snapshots();
    net.udp.net.clients.insert(CONN, session);
    for _ in 0..5 {
        server.network.as_mut().unwrap().pump_inventory_snapshots();
        replies.extend(inventory_messages(messages(&mut server)));
    }
    assert!(!server.network.as_ref().unwrap().inventory_snapshot_pending(CONN));
    let mut events = replies.iter();
    for first in [true, false] {
        assert_eq!(events.next().unwrap().name.as_deref(), Some("ClientStartReceivingActorItems"));
        for id in 1..=32 {
            let item = events.next().unwrap();
            assert_eq!(item.name.as_deref(), Some("ClientAddActorItem"));
            assert_eq!(item.args[3].1, WireValue::Bool(first));
            let (lo, hi) = split_item_id(id);
            assert!(item.to_json_line().contains(&format!("item_id1: {lo}, item_id2: {hi},")));
        }
        assert_eq!(events.next().unwrap().name.as_deref(), Some("ClientFinishedReceivingActorItems"));
    }
    assert_eq!(events.next().unwrap().name.as_deref(), Some("NetAddItemToSlot"));
    assert!(events.next().is_none());

    if let Some(net) = server.network.as_mut() {
        net.shutdown();
    }
}

#[test]
fn a_pending_switch_uses_the_latest_slot_without_extending_or_reviving_a_dropped_item() {
    let mut server = boot_server("switch_timer");
    let bow = add_item(&mut server, "PrimalItem_WeaponCrossbow_C", 1, false);
    let pick = add_item(&mut server, "PrimalItem_WeaponMetalPick_C", 1, false);
    let inv = player_guid(&server).inventory_component;
    let select = |s: &mut BootedServer, id, now| {
        dispatch_rpc_at(
            s, "ShooterPlayerController", "ServerRequestInventoryUseItem",
            vec![PropValue::Object(inv), item_id_struct(id)], now,
        );
    };
    let fists = server.network.as_ref().unwrap().player_weapon_guids[&CONN];
    select(&mut server, bow, 1.0);
    select(&mut server, pick, 1.2);
    assert_eq!(server.network.as_ref().unwrap().player_weapon_guids[&CONN], fists);
    server.debug_drain_rpcs(1.35).unwrap();
    assert_eq!(server.gameplay.players[&CONN].equipped_item_id, Some(pick));
    assert!(server.debug_weapon_switch_deadline(CONN).is_none());
    select(&mut server, bow, 2.0);
    server.gameplay.players.get_mut(&CONN).unwrap().inventory.items.retain(|it| it.id != bow);
    server.debug_drain_rpcs(2.35).unwrap();
    let player = &server.gameplay.players[&CONN];
    assert!(player.equipped_item_id.is_none());
    assert!(!player.inventory.items.iter().any(|it| it.id == bow));
}

#[test]
fn restored_crossbow_uses_its_own_clip_then_saves_empty_and_reloads_once() {
    let mut server = boot_server("weapon_clip");
    let bow = "PrimalItem_WeaponCrossbow_C";
    let arrows = "PrimalItemAmmo_ArrowStone_C";
    let loaded = add_item(&mut server, bow, 1, false);
    let empty = add_item(&mut server, bow, 1, false);
    assert_ne!(loaded, empty);
    add_item(&mut server, arrows, 4, false);
    let player = server.gameplay.players.get_mut(&CONN).unwrap();
    player
        .inventory
        .items
        .iter_mut()
        .find(|it| it.id == loaded)
        .unwrap()
        .weapon_clip_ammo = 1;
    let inv = player_guid(&server).inventory_component;
    let select = |s: &mut BootedServer, id, now| {
        let previous = s.gameplay.players[&CONN].equipped_item_id;
        dispatch_rpc_at(
            s,
            "ShooterPlayerController",
            "ServerRequestInventoryUseItem",
            vec![PropValue::Object(inv), item_id_struct(id)],
            now,
        );
        s.debug_drain_rpcs(now + 0.349).unwrap();
        assert_eq!(s.gameplay.players[&CONN].equipped_item_id, previous);
        s.debug_drain_rpcs(now + 0.350).unwrap();
        assert_eq!(s.gameplay.players[&CONN].equipped_item_id, Some(id));
    };
    let clip = |s: &BootedServer, id| {
        s.gameplay.players[&CONN]
            .inventory
            .items
            .iter()
            .find(|item| item.id == id)
            .unwrap()
            .weapon_clip_ammo
    };
    let saved_clip = |s: &mut BootedServer, id| {
        let (world, _) = World::load_save_bytes(&s.debug_export_save_bytes()).unwrap();
        let survivor = s.gameplay.find_saved_player(&world, STEAM_ID).expect("saved player");
        assert_eq!(survivor.restored_weapon_item_id, s.gameplay.players[&CONN].equipped_item_id);
        let actors = world.objects().iter_ids().filter(|&oid| {
            world.objects().class_of(oid).is_some_and(|c| world.names().resolve(c) == "WeapCrossbow_C")
        }).count();
        assert_eq!(actors, usize::from(survivor.restored_weapon_item_id.is_some()));
        survivor
            .items
            .iter()
            .find(|(item, _, _)| item.id == id)
            .expect("saved bow")
            .0
            .weapon_clip_ammo
    };
    select(&mut server, loaded, 1.0);
    assert_eq!(saved_clip(&mut server, loaded), 1);
    dispatch_rpc_at(&mut server, "ShooterWeapon", "ServerStartFire", vec![], 2.0);
    assert_eq!(
        inventory_quantity(&server, arrows, false),
        4,
        "loaded shot debited twice"
    );
    dispatch_rpc_at(
        &mut server,
        "ShooterWeapon_Projectile",
        "ServerFireProjectile",
        vec![
            PropValue::Vector(Vec3::new(0.0, 0.0, 200.0)),
            PropValue::Vector(Vec3::new(1.0, 0.0, 0.0)),
        ],
        2.0,
    );
    assert_eq!(clip(&server, loaded), 0);
    assert_eq!(saved_clip(&mut server, loaded), 0);
    select(&mut server, empty, 3.0);
    dispatch_rpc_at(&mut server, "ShooterWeapon", "ServerStartReload", vec![], 4.0);
    // A duplicate request while reloading must not clear the original debit.
    dispatch_rpc_at(&mut server, "ShooterWeapon", "ServerStartReload", vec![], 4.1);
    server.debug_step_combat_and_taming(0.05, 10.0, false);
    assert_eq!(clip(&server, empty), 1);
    assert_eq!(inventory_quantity(&server, arrows, false), 3);
    assert_eq!(saved_clip(&mut server, empty), 1);
    select(&mut server, loaded, 11.0);
    assert_eq!(saved_clip(&mut server, loaded), 0);
    assert_eq!(saved_clip(&mut server, empty), 1);
    // A holster cancels the timer. It cannot spend from the next item.
    dispatch_rpc_at(&mut server, "ShooterWeapon", "ServerStartReload", vec![], 12.0);
    dispatch_rpc_at(&mut server, "ShooterCharacter", "ServerGiveDefaultWeapon", vec![], 12.1);
    server.debug_step_combat_and_taming(0.05, 16.0, false);
    assert_eq!(inventory_quantity(&server, arrows, false), 3);
    assert_eq!(saved_clip(&mut server, loaded), 0);
    select(&mut server, loaded, 17.0);
    dispatch_rpc_at(&mut server, "ShooterWeapon", "ServerStartReload", vec![], 18.0);
    server
        .gameplay
        .players
        .get_mut(&CONN)
        .unwrap()
        .inventory
        .items
        .retain(|it| it.class_name != arrows);
    let first = server.network.as_ref().unwrap().live.outbound.len();
    server.debug_step_combat_and_taming(0.05, 22.0, false);
    use ark_server::{live_world_sync::OutboundClientEvent::Combat, rpc_combat::CombatClientEvent::*};
    let notifications: Vec<_> = server.network.as_ref().unwrap().live.outbound.iter().skip(first)
        .filter_map(|(_, event)| match event {
            Combat(ReloadCompleted { loaded_ammo, .. }) => Some((*loaded_ammo, None)),
            Combat(AmmoUpdated { loaded_ammo, reserve_ammo, .. }) => Some((*loaded_ammo, Some(*reserve_ammo))),
            _ => None,
        }).collect();
    assert_eq!(notifications, [(0, None), (0, Some(0))], "ammo reported to the client");
    assert_eq!(clip(&server, loaded), 0, "reserve removed during reload");
    assert_eq!(
        server.network.as_ref().unwrap().live.combat.players[&u64::from(CONN)]
            .weapon
            .loaded_ammo,
        0
    );
}

#[test]
fn tranq_crossbow_knockout_feed_tame_saddle_mount_ride_dismount_e2e() {
    let dir = temp_dir("item4_dino_loop");
    let save_dir = dir.join("SavedArks");
    std::fs::create_dir_all(&save_dir).unwrap();

    // Seed a wild Parasaur 500 cm east of origin with its inventory & status components.
    let mut w = World::new();
    let para = w.spawn_actor("Para_Character_BP_C", [500.0, 0.0, 100.0, 0.0, 180.0, 0.0]);
    let _para_inv = w
        .spawn_component(para, "PrimalInventoryComponent", "MyInventoryComponent")
        .expect("spawn para inventory");
    let _para_status = w
        .spawn_component(
            para,
            "DinoCharacterStatusComponent_BP_Para_C",
            "MyCharacterStatusComponent",
        )
        .expect("spawn para status");

    let save_file = save_dir.join("TheIsland.ark");
    std::fs::write(&save_file, w.export_save_bytes()).unwrap();
    let args = vec![
        "TheIsland?listen?TamingSpeedMultiplier=15.0".to_string(),
        "-Port=0".to_string(),
        "-QueryPort=0".to_string(),
        "-RCONPort=0".to_string(),
        "--bind".into(),
        "127.0.0.1".into(),
        "--save-file".into(),
        save_file.to_string_lossy().into_owned(),
        "--save-out".into(),
        save_dir.join("out.ark").to_string_lossy().into_owned(),
        "--steam-id".into(),
        "90200014600000004".into(),
        "--tick-hz".into(),
        "30".into(),
        "--no-physics-submaps".into(),
        "--no-steam-auth".into(),
    ];
    let cfg = LaunchConfig::parse_args(args).expect("parse launch config");
    let mut server = BootedServer::boot(cfg).expect("boot server");
    server.gameplay.rules.taming_speed_multiplier = 15.0;
    if let Some(net) = server.network.as_mut() {
        let rep = ark_server::live_world_sync::hydrate_live_dispatchers_from_world(
            &server.world,
            &server.gameplay.profiles,
            &server.gameplay.tribe_files,
            &server.gameplay.tribes,
            &mut net.live,
        );
        assert!(rep.dinos >= 1, "wild Parasaur hydrated into live combat/dinos: {rep:?}");
    }
    server
        .debug_join_player(CONN, STEAM_ID, "DinoHunter")
        .expect("join player");

    // Position player at [0, 0, 100] facing east (yaw=0) directly at the Parasaur [500, 0, 100],
    // equip a 155.4% Apprentice Crossbow + Tranq Arrows + Mejoberries + Para Saddle.
    let xbow_id = add_item(&mut server, "PrimalItem_WeaponCrossbow_C", 1, false);
    let _tranq_id = add_item(&mut server, "PrimalItemAmmo_ArrowTranq_C", 20, false);
    let berry_id = add_item(&mut server, "PrimalItemConsumable_Berry_Mejoberry_C", 20, false);
    let saddle_id = add_item(&mut server, "PrimalItemArmor_ParaSaddle_C", 1, false);
    if let Some(p) = server.gameplay.players.get_mut(&CONN) {
        p.movement.location.x = 0.0;
        p.movement.location.y = 0.0;
        p.movement.location.z = 100.0;
        p.movement.rotation.yaw = 0.0;
        p.movement.rotation.pitch = -8.0;
        p.equipped_item_id = Some(xbow_id);
        if let Some(it) = p.inventory.items.iter_mut().find(|i| i.id == xbow_id) {
            it.stat_values[ark_gameplay::inventory::ItemStat::WeaponDamagePercent.index()] = 5540;
        }
    }
    if let Some(net) = server.network.as_mut() {
        net.blueprint_archetypes
            .insert("Para_Character_BP_C".into(), net.archetype_dino);
        net.sync_nearby_world_actors(&server.world, &server.gameplay);
    }

    let (para_oid, para_guid, para_inv_guid, para_inv_oid) = {
        let net = server.network.as_ref().expect("live network");
        let (&oid, &guid) = net
            .world_to_net_guid
            .iter()
            .find(|&(&oid, _)| {
                server
                    .world
                    .objects()
                    .class_of(oid)
                    .map(|c| server.world.names().resolve(c))
                    .as_deref()
                    == Some("Para_Character_BP_C")
            })
            .expect("Para_Character_BP_C replicated");
        let inv_guid = *net.world_to_inv_guid.get(&oid).expect("para inv guid");
        let inv_oid = *net.inv_guid_to_world.get(&inv_guid).expect("para inv oid");
        (oid, guid, inv_guid, inv_oid)
    };

    // 1. Fire Tranq Crossbow shots until the wild Parasaur passes out (`bIsSleeping = true`),
    // verifying the shooter never self-hits!
    let player_hp_before = server.gameplay.players[&CONN].status.current_values[0];
    let mut now = 2.0f64;
    for _shot in 0..4 {
        {
            let net = server.network.as_mut().expect("live network");
            let handled = net
                .udp
                .net
                .rpc_router
                .dispatch(
                    "ShooterWeapon",
                    &RpcContext {
                        connection_id: CONN,
                        actor_guid: NetworkGuid::INVALID,
                        target_guid: NetworkGuid::INVALID,
                    },
                    &DecodedRpc {
                        function_name: "ServerStartFire".into(),
                        field_net_index: 0,
                        reliable: true,
                        direction: RpcDirection::Server,
                        args: Vec::new(),
                    },
                )
                .expect("dispatch ServerStartFire");
            assert!(handled);
        }
        server.debug_drain_rpcs(now).expect("drain ServerStartFire");
        // Stock projectile weapons fire a second RPC carrying the shot vector.
        let pitch = (-8.0_f32).to_radians();
        dispatch_rpc_at(&mut server, "ShooterWeapon_Projectile", "ServerFireProjectile", vec![
            PropValue::Vector(Vec3::new(0.0, 0.0, 200.0)),
            PropValue::Vector(Vec3::new(pitch.cos(), 0.0, pitch.sin())),
        ], now);
        for _tick in 0..35 {
            now += 0.05;
            server.debug_step_combat_and_taming(0.05, now, false);
        }
        now += 1.5;
        server.debug_step_combat_and_taming(1.5, now, false);
        if server
            .world
            .objects()
            .get_bool(para_oid, server.world.names(), "bIsSleeping")
            == Some(true)
        {
            break;
        }
    }
    assert_eq!(
        server.gameplay.players[&CONN].status.current_values[0],
        player_hp_before,
        "shooter must never self-hit from own projectile"
    );
    let diag_str = {
        let net = server.network.as_ref().unwrap();
        let d_states: Vec<_> = net
            .live
            .combat
            .players
            .iter()
            .map(|(k, v)| (k, v.combatant.position, v.combatant.status.current_values[0], v.combatant.status.current_values[2], v.combatant.status.max_values[2], v.combatant.status.flags.unconscious, v.weapon.def.name, v.weapon.loaded_ammo))
            .collect();
        format!("projs={} players={d_states:?} dino_world_ids={:?}", net.live.combat.projectiles.len(), net.live.dino_world_ids)
    };
    assert_eq!(
        server
            .world
            .objects()
            .get_bool(para_oid, server.world.names(), "bIsSleeping"),
        Some(true),
        "tranq crossbow shots knocked out wild Parasaur (bIsSleeping=true); {diag_str}"
    );
    {
        let net = server.network.as_ref().unwrap();
        let actor = net.udp.net.actors.get(&para_guid).expect("para actor");
        let layout = net.udp.net.layouts.get(&actor.class_name).expect("para layout");
        assert_eq!(
            layout.get_by_name(&actor.properties, "bIsSleeping"),
            Some(&PropValue::Bool(true)),
            "bIsSleeping=true replicated on PrimalDinoCharacter wire actor"
        );
    }

    // 2. Transfer Mejoberries into unconscious Parasaur -> 1 Hz feeding loop tames it!
    dispatch_rpc(
        &mut server,
        "ShooterPlayerController",
        "ServerTransferToRemoteInventory",
        vec![
            PropValue::Object(para_inv_guid),
            item_id_struct(berry_id),
            PropValue::Bool(false),
            PropValue::Int32(10),
        ],
    );
    for _sec in 0..6 {
        now += 1.0;
        server.debug_step_combat_and_taming(1.0, now, true);
        if server.gameplay.dino_stubs[&para_oid].is_tamed {
            break;
        }
    }
    assert!(
        server.gameplay.dino_stubs[&para_oid].is_tamed,
        "unconscious Parasaur finished taming from Mejoberries in its inventory"
    );
    assert_eq!(
        server
            .world
            .objects()
            .get_bool(para_oid, server.world.names(), "bIsSleeping"),
        Some(false),
        "tamed Parasaur woke up"
    );

    // 3. Equip Para Saddle onto the tamed Parasaur (`also_equip = true`).
    dispatch_rpc(
        &mut server,
        "ShooterPlayerController",
        "ServerTransferToRemoteInventory",
        vec![
            PropValue::Object(para_inv_guid),
            item_id_struct(saddle_id),
            PropValue::Bool(true),
            PropValue::Int32(1),
        ],
    );
    {
        let net = server.network.as_ref().unwrap();
        assert!(
            net.live.container_inventories[&para_inv_oid]
                .inv
                .equipped
                .iter()
                .any(|it| it.class_name == "PrimalItemArmor_ParaSaddle_C"),
            "saddle landed in dino's equipped slots"
        );
    }

    // 4. Mount (`ServerMultiUse` UseIndex=100) -> verify PC.Pawn & MountedDino -> Dismount (`ServerClearRider`).
    // Stock CanRide gates on AllowRidingMaxDistance (100 cm ctor default):
    // step next to the Para (spawned 500 cm east of origin) first.
    server.gameplay.players.get_mut(&CONN).unwrap().movement.location.x = 450.0;
    dispatch_rpc(
        &mut server,
        "ShooterPlayerController",
        "ServerMultiUse",
        vec![PropValue::Object(para_guid), PropValue::Int32(100)],
    );
    assert_eq!(server.gameplay.players[&CONN].mounted_dino, Some(para_oid));
    {
        let net = server.network.as_ref().unwrap();
        let g = net.player_guids[&CONN];
        let pc_actor = net.udp.net.actors.get(&g.player_controller).unwrap();
        let pc_layout = net.udp.net.layouts.get(&pc_actor.class_name).unwrap();
        assert_eq!(
            pc_layout.get_by_name(&pc_actor.properties, "Pawn"),
            Some(&PropValue::Object(para_guid)),
            "PlayerController.Pawn switched to mounted dino"
        );
    }

    // Concrete dino RPC registrations must not shadow the sprint handler on
    // PrimalCharacter. A delayed command for a different pawn cannot toggle the rider.
    for class in ["PrimalDinoCharacter", "Dino_Character_BP_C"] {
        for running in [true, false] {
            dispatch_to_actor(
                &mut server, class, para_guid, "ServerSetRunning", vec![PropValue::Bool(running)], 2.0,
            );
            let rider = &server.gameplay.players[&CONN];
            assert_eq!(rider.mounted_state.as_ref().unwrap().running, running, "{class}");
            assert!(!rider.is_running);
        }
    }
    dispatch_rpc(&mut server, "PrimalDinoCharacter", "ServerClearRider", vec![]);
    assert_eq!(server.gameplay.players[&CONN].mounted_dino, None);
    dispatch_to_actor(
        &mut server, "PrimalDinoCharacter", para_guid, "ServerSetRunning", vec![PropValue::Bool(true)], 3.0,
    );
    assert!(!server.gameplay.players[&CONN].is_running);
    {
        let net = server.network.as_ref().unwrap();
        let g = net.player_guids[&CONN];
        let pc_actor = net.udp.net.actors.get(&g.player_controller).unwrap();
        let pc_layout = net.udp.net.layouts.get(&pc_actor.class_name).unwrap();
        assert_eq!(
            pc_layout.get_by_name(&pc_actor.properties, "Pawn"),
            Some(&PropValue::Object(g.character)),
            "PlayerController.Pawn restored to survivor on dismount"
        );
    }

    if let Some(net) = server.network.as_mut() {
        net.shutdown();
    }
}

#[test]
fn queued_bed_respawn_keeps_gear_in_one_cache_across_repeated_saves() {
    use ark_gameplay::structures::{Structure, StructureMaterial};
    use ark_gameplay::structures_full::{Bed, BedKind};
    const CLASS: &str = "PrimalItemResource_Stone_C";
    for save_first in [false, true] {
        let mut s = boot_server(if save_first { "saved_death" } else { "same_tick_death" });
        let stone = add_item(&mut s, CLASS, 7, false);
        s.world.clock_mut().advance(0.1);
        let now = s.world.clock().world_time_seconds();
        let live = &mut s.network.as_mut().unwrap().live;
        live.survivor_ids.insert(CONN, 700777);
        for sid in [10, 11] {
            live.structures.beds.insert(sid, Bed::new(BedKind::SimpleBed, 0, 700777));
            live.structures.bed_ids.insert(sid, 71);
            live.structure_world.structures.insert(sid, Structure::new(
                sid, "SimpleBed_C", StructureMaterial::Wood, ark_gameplay::Vec3::new(101., 202., 333.),
                0, 700777, 1000., false, 0.,
            ));
        }
        let request = |s: &mut BootedServer, point| dispatch_rpc_at(s, "ShooterPlayerController",
            "ServerRequestRespawnAtPoint", vec![PropValue::Int32(point), PropValue::Int32(-1)], 850.0);
        request(&mut s, 71);
        assert_eq!(inventory_quantity(&s, CLASS, false), 7);
        dispatch_rpc(&mut s, "ShooterPlayerController", "ServerSuicide", vec![]);
        request(&mut s, 71);
        assert!(s.network.as_ref().unwrap().live.combat.players[&1].combatant.dead);
        s.network.as_mut().unwrap().live.structures.bed_ids.insert(11, 72);
        if save_first {
            s.debug_export_save_bytes();
        }
        request(&mut s, 72);
        assert_eq!(s.gameplay.players[&CONN].movement.location.z, 428.);
        let live = &s.network.as_ref().unwrap().live;
        assert!(!live.combat.players[&1].combatant.dead);
        assert_eq!(live.structures.beds[&10].last_used_at, None);
        assert_eq!(live.structures.beds[&11].last_used_at, Some(now));
        assert_eq!(inventory_quantity(&s, CLASS, false), 0);
        request(&mut s, 71);
        assert_eq!(s.network.as_ref().unwrap().live.structures.beds[&10].last_used_at, None);
        for _ in 0..2 {
            let bytes = s.debug_export_save_bytes();
            let (w, _) = World::load_save_bytes(&bytes).unwrap();
            let mut restored = ark_server::net_bridge::LiveDispatchers::new();
            ark_server::live_world_sync::hydrate_live_dispatchers_from_world(
                &w, &Default::default(), &Default::default(), &Default::default(), &mut restored);
            let copies: Vec<_> = restored.container_inventories.iter()
                .filter_map(|(&oid, inv)| inv.find_item(stone).map(|item| (oid, item.quantity))).collect();
            assert_eq!(copies.len(), 1, "lost or duplicated stack after death");
            assert_eq!(copies[0].1, 7);
            let bag = w.objects().outer_of(copies[0].0).unwrap();
            assert_eq!(w.get_prop_str(bag, "OpenArkDeathBagOwner").as_deref(), Some("1"));
        }
    }
}

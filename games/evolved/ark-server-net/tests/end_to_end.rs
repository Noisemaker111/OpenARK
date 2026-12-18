//! End-to-end simulation & live loopback tests for `ark-server-net` (Modules 3b & 10).

use ark_package::fields::{Class, Field, PropertyExtra, StructPart, write_field};
use ark_package::script::Script;
use ark_package::summary::{ChunkIds, EngineVersion, PACKAGE_FILE_TAG, Summary};
use ark_package::{Export, Import, Package, VER_ARK_64BIT_EXPORT_SERIAL};
use ark_server_net::a2s::{
    ARK_STEAM_APP_ID, A2sState, A2sUdpServer, parse_a2s_info, parse_a2s_players, parse_a2s_rules,
    reassemble_a2s_split,
};
use ark_server_net::actor_channel::{ActorBunchBlock, ActorChannel};
use ark_server_net::bitstream::{
    BitWriter, Guid, RepMovement, Rotator, UniqueNetIdRepl, Vec3,
};
use ark_server_net::control::{ControlMessage, HandshakeConfig, HandshakeState};
use ark_server_net::netguid::{NetGuidCache, NetworkGuid, PackageMapClient};
use ark_server_net::packet::{Bunch, ChannelType, NetConnection};
use ark_server_net::rcon::{
    RconPacket, RconServer, SERVERDATA_AUTH, SERVERDATA_AUTH_RESPONSE, SERVERDATA_EXECCOMMAND,
    SERVERDATA_RESPONSE_VALUE, rcon_client_command,
};
use ark_server_net::relevancy::NetDormancy;
use ark_server_net::replayout::{
    ClassNetCache, LifetimeCondition, PropType, PropValue, RepLayout, RepState, ReplicationFlags,
    RpcFunctionDef, cpf, func_flags,
};
use ark_server_net::server::{DedicatedNetServer, ServerEvent, UdpGameServer};
use std::net::{SocketAddr, TcpStream, UdpSocket};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use ue_archive::{ArkStr, NameRef, Writer};

/// Builds a valid, round-trip-checked cooked UE 4.5 / ARK `.uasset` package in memory containing
/// a `BlueprintGeneratedClass` (`Dodo_Character_BP_C`) with replicated `CPF_Net` properties
/// (`Health`, `bTamed`, `InventoryIds`, `ReplicatedMovement`) and a `FUNC_Net | FUNC_NetReliable | FUNC_NetServer`
/// RPC (`ServerPetDino(IntProperty Power, BoolProperty bForce)`).
fn build_cooked_dodo_package() -> (Package, Vec<u8>) {
    let names: Vec<ArkStr> = [
        "None",                    // 0
        "/Script/CoreUObject",     // 1
        "/Script/Engine",          // 2
        "Package",                 // 3
        "Class",                   // 4
        "BlueprintGeneratedClass", // 5
        "FloatProperty",           // 6
        "BoolProperty",            // 7
        "ArrayProperty",           // 8
        "IntProperty",             // 9
        "StructProperty",          // 10
        "Function",                // 11
        "RepMovement",             // 12
        "Dodo_Character_BP_C",     // 13
        "Health",                  // 14
        "OnRep_Health",            // 15
        "bTamed",                  // 16
        "InventoryIds",            // 17
        "InventoryIds_Inner",      // 18
        "ReplicatedMovement",      // 19
        "ServerPetDino",           // 20
        "Power",                   // 21
        "bForce",                  // 22
    ]
    .into_iter()
    .map(ArkStr::new)
    .collect();

    let n = |idx: i32| NameRef { index: idx, instance: 0 };

    // Imports (negative 1-based indices):
    // -1: /Script/CoreUObject (Package)
    // -2: /Script/Engine (Package)
    // -3: BlueprintGeneratedClass (in -2)
    // -4: FloatProperty (in -1)
    // -5: BoolProperty (in -1)
    // -6: ArrayProperty (in -1)
    // -7: IntProperty (in -1)
    // -8: StructProperty (in -1)
    // -9: Function (in -1)
    // -10: RepMovement (in -2)
    let imports = vec![
        Import { class_package: n(1), class_name: n(3), outer: 0, object_name: n(1) },
        Import { class_package: n(1), class_name: n(3), outer: 0, object_name: n(2) },
        Import { class_package: n(1), class_name: n(4), outer: -2, object_name: n(5) },
        Import { class_package: n(1), class_name: n(4), outer: -1, object_name: n(6) },
        Import { class_package: n(1), class_name: n(4), outer: -1, object_name: n(7) },
        Import { class_package: n(1), class_name: n(4), outer: -1, object_name: n(8) },
        Import { class_package: n(1), class_name: n(4), outer: -1, object_name: n(9) },
        Import { class_package: n(1), class_name: n(4), outer: -1, object_name: n(10) },
        Import { class_package: n(1), class_name: n(4), outer: -1, object_name: n(11) },
        Import { class_package: n(1), class_name: n(4), outer: -2, object_name: n(12) },
    ];

    let empty_script = Script { memory_size: 0, exprs: Vec::new() };
    let encode_export_body = |is_uclass: bool, field: &Field| -> Vec<u8> {
        let mut w = Writer::default();
        if !is_uclass {
            w.name(n(0)); // Empty tagged-property list ended by None
        }
        w.u32(0); // FLazyObjectPtr GUID flag = 0
        write_field(&mut w, field);
        w.into_vec()
    };

    // Exports (1-based indices):
    // 1: Dodo_Character_BP_C (BlueprintGeneratedClass, children -> 2)
    // 2: Health (FloatProperty, CPF_Net | CPF_RepNotify, next -> 3)
    // 3: bTamed (BoolProperty, CPF_Net, next -> 4)
    // 4: InventoryIds (ArrayProperty, CPF_Net, inner -> 5, next -> 6)
    // 5: InventoryIds_Inner (IntProperty, inner of 4)
    // 6: ReplicatedMovement (StructProperty(RepMovement), CPF_Net, next -> 7)
    // 7: ServerPetDino (Function, FUNC_Net | FUNC_NetReliable | FUNC_NetServer, children -> 8, next -> 0)
    // 8: Power (IntProperty, CPF_Parm, next -> 9)
    // 9: bForce (BoolProperty, CPF_Parm, next -> 0)
    let bodies: Vec<(i32, i32, i32, Vec<u8>)> = vec![
        (
            -3,
            0,
            13,
            encode_export_body(
                false,
                &Field::Class(Box::new(Class {
                    st: StructPart { next: 0, super_struct: 0, children: 2, script: empty_script.clone() },
                    func_map: vec![(n(20), 7)],
                    flags: 0,
                    within: 0,
                    config_name: n(0),
                    generated_by: 0,
                    interfaces: Vec::new(),
                    unused: 0,
                    unused_name: n(0),
                    cooked: 1,
                    default_object: 0,
                })),
            ),
        ),
        (
            -4,
            1,
            14,
            encode_export_body(
                false,
                &Field::Property {
                    next: 3,
                    array_dim: 1,
                    flags: cpf::NET | cpf::REP_NOTIFY,
                    rep_notify: n(15),
                    extra: PropertyExtra::None,
                },
            ),
        ),
        (
            -5,
            1,
            16,
            encode_export_body(
                false,
                &Field::Property {
                    next: 4,
                    array_dim: 1,
                    flags: cpf::NET,
                    rep_notify: n(0),
                    extra: PropertyExtra::Bool { size: 1, native: 1 },
                },
            ),
        ),
        (
            -6,
            1,
            17,
            encode_export_body(
                false,
                &Field::Property {
                    next: 6,
                    array_dim: 1,
                    flags: cpf::NET,
                    rep_notify: n(0),
                    extra: PropertyExtra::Object(5),
                },
            ),
        ),
        (
            -7,
            4,
            18,
            encode_export_body(
                false,
                &Field::Property {
                    next: 0,
                    array_dim: 1,
                    flags: 0,
                    rep_notify: n(0),
                    extra: PropertyExtra::None,
                },
            ),
        ),
        (
            -8,
            1,
            19,
            encode_export_body(
                false,
                &Field::Property {
                    next: 7,
                    array_dim: 1,
                    flags: cpf::NET,
                    rep_notify: n(0),
                    extra: PropertyExtra::Object(-10),
                },
            ),
        ),
        (
            -9,
            1,
            20,
            encode_export_body(
                false,
                &Field::Function {
                    st: StructPart { next: 0, super_struct: 0, children: 8, script: empty_script },
                    flags: func_flags::NET | func_flags::NET_RELIABLE | func_flags::NET_SERVER,
                    rep_offset: Some(0),
                },
            ),
        ),
        (
            -7,
            7,
            21,
            encode_export_body(
                false,
                &Field::Property {
                    next: 9,
                    array_dim: 1,
                    flags: cpf::PARM,
                    rep_notify: n(0),
                    extra: PropertyExtra::None,
                },
            ),
        ),
        (
            -5,
            7,
            22,
            encode_export_body(
                false,
                &Field::Property {
                    next: 0,
                    array_dim: 1,
                    flags: cpf::PARM,
                    rep_notify: n(0),
                    extra: PropertyExtra::Bool { size: 1, native: 1 },
                },
            ),
        ),
    ];

    // Serialize header tables so we know exact offsets.
    let mut names_buf = Writer::default();
    for s in &names {
        names_buf.string(s);
    }
    let mut imports_buf = Writer::default();
    for i in &imports {
        imports_buf.name(i.class_package);
        imports_buf.name(i.class_name);
        imports_buf.i32(i.outer);
        imports_buf.name(i.object_name);
    }

    let make_summary = |name_off: i32, import_off: i32, export_off: i32, header_size: i32, bulk_off: i64| Summary {
        legacy_file_version: -6,
        legacy_ue3_version: Some(864),
        file_version_ue4: VER_ARK_64BIT_EXPORT_SERIAL,
        file_version_licensee_ue4: 10,
        custom_versions: Vec::new(),
        total_header_size: header_size,
        folder_name: ArkStr::new("None"),
        package_flags: 0,
        name_count: names.len() as i32,
        name_offset: name_off,
        export_count: bodies.len() as i32,
        export_offset: export_off,
        import_count: imports.len() as i32,
        import_offset: import_off,
        depends_offset: 0,
        string_asset_refs: Some((0, 0)),
        thumbnail_table_offset: 0,
        guid: [0x11; 16],
        generations: vec![(bodies.len() as i32, names.len() as i32)],
        engine_version: EngineVersion { major: 4, minor: 5, patch: 1, changelist: 0, branch: ArkStr::Empty },
        compression_flags: 0,
        compressed_chunks: Vec::new(),
        package_source: 0,
        package_id: Some(0x1234),
        additional_packages_to_cook: Vec::new(),
        texture_allocations: Some(0),
        asset_registry_data_offset: Some(0),
        bulk_data_start_offset: Some(bulk_off),
        world_tile_info_data_offset: Some(0),
        chunk_ids: ChunkIds::Array(Vec::new()),
    };

    let mut probe_sum = Writer::default();
    make_summary(0, 0, 0, 0, 0).write(&mut probe_sum);
    let summary_len = probe_sum.len() as i32;
    let name_off = summary_len;
    let import_off = name_off + names_buf.len() as i32;
    let export_off = import_off + imports_buf.len() as i32;
    let export_table_len = (bodies.len() * 76) as i32;
    let header_size = export_off + export_table_len;

    let mut cur_off = i64::from(header_size);
    let mut exports = Vec::with_capacity(bodies.len());
    for (cls, outer, name_idx, body) in &bodies {
        exports.push(Export {
            class: *cls,
            super_index: 0,
            outer: *outer,
            object_name: n(*name_idx),
            object_flags: 0,
            serial_size: body.len() as i64,
            serial_offset: cur_off,
            forced_export: 0,
            not_for_client: 0,
            not_for_server: 0,
            package_guid: [0; 16],
            package_flags: 0,
            not_for_editor_game: 0,
        });
        cur_off += body.len() as i64;
    }

    let mut raw = Writer::default();
    make_summary(name_off, import_off, export_off, header_size, cur_off).write(&mut raw);
    raw.bytes(names_buf.as_slice());
    raw.bytes(imports_buf.as_slice());
    for e in &exports {
        raw.i32(e.class);
        raw.i32(e.super_index);
        raw.i32(e.outer);
        raw.name(e.object_name);
        raw.u32(e.object_flags);
        raw.i64(e.serial_size);
        raw.i64(e.serial_offset);
        raw.i32(e.forced_export);
        raw.i32(e.not_for_client);
        raw.i32(e.not_for_server);
        raw.bytes(&e.package_guid);
        raw.u32(e.package_flags);
        raw.i32(e.not_for_editor_game);
    }
    for (_, _, _, body) in &bodies {
        raw.bytes(body);
    }
    raw.u32(PACKAGE_FILE_TAG);
    let bytes = raw.into_vec();
    let pkg = Package::read(&bytes).expect("synthetic cooked package must parse cleanly");
    assert!(pkg.check(&bytes).ok(), "cooked package header/tiling/tag must check ok");
    (pkg, bytes)
}

#[test]
fn end_to_end_handshake_replication_rpcs_and_packet_loss_recovery() {
    // 1. Extract FRepLayout & ClassNetCache directly from a cooked ark-package class!
    let (pkg, pkg_bytes) = build_cooked_dodo_package();
    let (dodo_layout, dodo_net_cache) =
        RepLayout::from_package_class(&pkg, &pkg_bytes, 1).expect("RepLayout from cooked package");
    assert_eq!(dodo_layout.class_name, "Dodo_Character_BP_C");
    assert_eq!(dodo_layout.properties.len(), 4);
    assert_eq!(dodo_layout.properties[0].name, "Health");
    assert_eq!(dodo_layout.properties[0].rep_notify.as_deref(), Some("OnRep_Health"));
    assert_eq!(dodo_layout.properties[1].name, "bTamed");
    assert_eq!(dodo_layout.properties[2].name, "InventoryIds");
    assert_eq!(dodo_layout.properties[3].name, "ReplicatedMovement");
    assert_eq!(dodo_net_cache.functions.len(), 1);
    assert_eq!(dodo_net_cache.functions[0].name, "ServerPetDino");

    // Also add a Client RPC class for bidirectional RPC testing.
    let mut pc_builder = RepLayout::builder("AShooterPlayerController");
    pc_builder
        .add("PlayerName", PropType::Str, LifetimeCondition::OwnerOnly, None)
        .add("Role", PropType::Byte, LifetimeCondition::None, None)
        .add("RemoteRole", PropType::Byte, LifetimeCondition::None, None);
    let pc_layout = pc_builder.build();
    let pc_net_cache = ClassNetCache::new(
        "AShooterPlayerController",
        1,
        vec![
            RpcFunctionDef {
                name: "ServerSendChat".into(),
                flags: func_flags::NET | func_flags::NET_RELIABLE | func_flags::NET_SERVER,
                params: vec![("Text".into(), PropType::Str)],
            },
            RpcFunctionDef {
                name: "ClientNotify".into(),
                flags: func_flags::NET | func_flags::NET_RELIABLE | func_flags::NET_CLIENT,
                params: vec![("Code".into(), PropType::Int32), ("Message".into(), PropType::Str)],
            },
        ],
    );

    // 2. Configure DedicatedNetServer.
    let mod_guid = Guid([0xE3E2E416, 0x44CFFFCC, 0x8E42AA8B, 0x8D748948]);
    let mut server = DedicatedNetServer::new(HandshakeConfig {
        server_password: Some("arkpass".into()),
        expected_checksum: Some(0xCAFE_BABE),
        active_mods: vec![(731604991, mod_guid)],
        ..Default::default()
    });
    server.register_class(dodo_layout.clone(), dodo_net_cache.clone());
    server.register_class(pc_layout.clone(), pc_net_cache.clone());

    let pet_hits = Arc::new(Mutex::new(Vec::<(i32, bool)>::new()));
    let pet_hits_bg = Arc::clone(&pet_hits);
    server.rpc_router.register("Dodo_Character_BP_C", "ServerPetDino", move |_ctx, args| {
        if let [PropValue::Int32(power), PropValue::Bool(force)] = args {
            pet_hits_bg.lock().unwrap().push((*power, *force));
        }
        Ok(())
    });

    let chat_hits = Arc::new(Mutex::new(Vec::<String>::new()));
    let chat_hits_bg = Arc::clone(&chat_hits);
    server.rpc_router.register("AShooterPlayerController", "ServerSendChat", move |_ctx, args| {
        if let [PropValue::Str(s)] = args {
            chat_hits_bg.lock().unwrap().push(s.clone());
        }
        Ok(())
    });

    let dodo_arch = server.guid_cache.register_static_path(
        "/Game/PrimalEarth/Dinos/Dodo/Dodo_Character_BP.Dodo_Character_BP_C",
        Guid([1, 2, 3, 4]),
    );
    let dodo_guid = server
        .spawn_actor(
            "Dodo_Character_BP_C",
            dodo_arch,
            "Dodo_Character_BP_C_0",
            Vec3::new(500.0, 200.0, 100.0),
            Rotator::new(0.0, 45.0, 0.0),
        )
        .unwrap();
    {
        let dodo = server.actors.get_mut(&dodo_guid).unwrap();
        dodo.properties[0] = PropValue::Float(120.0);
        dodo.properties[1] = PropValue::Bool(true);
        dodo.properties[2] = PropValue::Array(vec![PropValue::Int32(101), PropValue::Int32(202)]);
        dodo.properties[3] = PropValue::RepMovement(RepMovement {
            simulated_physic_sleep: false,
            rep_physics: false,
            location: Vec3::new(500.0, 200.0, 100.0),
            rotation: Rotator::new(0.0, 45.0, 0.0),
            linear_velocity: Vec3::new(10.0, 0.0, 0.0),
            angular_velocity: Vec3::ZERO,
            ..RepMovement::default()
        });
    }

    // 3. Simulated stock ARK client connecting over UDP loopback (with simulated packet drops).
    let client_addr: SocketAddr = "127.0.0.1:41234".parse().unwrap();
    let mut client_conn = NetConnection::new();
    let mut client_pm = PackageMapClient::new();
    let mut client_cache = NetGuidCache::new();
    let mut sim_t = 1.0f64;

    // Step A: Client sends NMT_Hello.
    client_conn
        .send_bunch(
            ControlMessage::Hello {
                is_little_endian: 1,
                client_info: "Mods=731604991".into(),
                remote_network_version: server.config.network_version,
                remote_network_features: server.config.network_features,
                checksum_guid: Guid::ZERO,
                client_checksum: 0xCAFE_BABE,
            }
            .to_bunch(true),
        )
        .unwrap();

    let mut client_ctrl_inbox = Vec::new();
    for (_pid, pkt) in client_conn.flush_net(sim_t) {
        sim_t += 0.02;
        let (replies, _) = server.on_udp_packet(client_addr, &pkt, sim_t).unwrap();
        for (_addr, r) in replies {
            let res = client_conn.received_packet(&r, sim_t + 0.02).unwrap();
            for b in res.delivered_bunches {
                client_ctrl_inbox.extend(ControlMessage::decode_bunch(&b).unwrap());
            }
        }
    }
    assert!(
        matches!(client_ctrl_inbox.as_slice(), [ControlMessage::Challenge { .. }]),
        "expected Challenge after Hello, got {client_ctrl_inbox:?}"
    );
    client_ctrl_inbox.clear();

    // Step B: Client sends NMT_Login (SteamID + password + name).
    client_conn
        .send_bunch(
            ControlMessage::Login {
                client_response: "ok".into(),
                request_url: "TheIsland?Name=Jon?Password=arkpass".into(),
                unique_id: UniqueNetIdRepl::steam(76561198012345678),
                flags: 0,
            }
            .to_bunch(false),
        )
        .unwrap();
    for (_pid, pkt) in client_conn.flush_net(sim_t) {
        sim_t += 0.02;
        let (replies, _) = server.on_udp_packet(client_addr, &pkt, sim_t).unwrap();
        for (_addr, r) in replies {
            let res = client_conn.received_packet(&r, sim_t + 0.02).unwrap();
            for b in res.delivered_bunches {
                client_ctrl_inbox.extend(ControlMessage::decode_bunch(&b).unwrap());
            }
        }
    }
    assert!(client_ctrl_inbox.iter().any(|m| matches!(m, ControlMessage::ArkModInfo { mod_id: 731604991, .. })));
    assert!(client_ctrl_inbox.iter().any(|m| matches!(m, ControlMessage::Welcome { level_name, .. } if level_name.contains("TheIsland"))));

    // Step C: Client sends NMT_Netspeed + NMT_Join -> spawns PlayerController!
    client_conn
        .send_bunch(ControlMessage::Netspeed { net_speed: 65_000 }.to_bunch(false))
        .unwrap();
    client_conn
        .send_bunch(ControlMessage::Join { join_token: 0xABCD_1234 }.to_bunch(false))
        .unwrap();
    let mut joined_events = Vec::new();
    for (_pid, pkt) in client_conn.flush_net(sim_t) {
        sim_t += 0.02;
        let (replies, evs) = server.on_udp_packet(client_addr, &pkt, sim_t).unwrap();
        joined_events.extend(evs);
        for (_addr, r) in replies {
            let _ = client_conn.received_packet(&r, sim_t + 0.02).unwrap();
        }
    }
    let cid = match joined_events.as_slice() {
        [ServerEvent::PlayerJoined { connection_id, steam_id: 76561198012345678, player_name, join_token: 0xABCD_1234 }]
            if player_name == "Jon" =>
        {
            *connection_id
        }
        other => panic!("expected PlayerJoined event, got {other:?}"),
    };
    assert_eq!(server.clients[&cid].handshake.state, HandshakeState::Joined);
    // Stock `UWorld::NotifyControlMessage` clamps NMT_Netspeed to `[14_000, 60_000]`.
    assert_eq!(server.clients[&cid].conn.current_net_speed, 60_000);

    // Spawn PlayerController owned by this client.
    let pc_arch = server.guid_cache.register_static_path(
        "/Script/ShooterGame.ShooterPlayerController",
        Guid([5, 6, 7, 8]),
    );
    let pc_guid = server
        .spawn_actor("AShooterPlayerController", pc_arch, "PC_Jon", Vec3::ZERO, Rotator::ZERO)
        .unwrap();
    {
        let pc = server.actors.get_mut(&pc_guid).unwrap();
        pc.meta.owner_connection = Some(cid);
        pc.meta.only_relevant_to_owner = true;
        pc.meta.net_priority = 3.0;
        pc.properties[0] = PropValue::Str("Jon".into());
        pc.properties[1] = PropValue::Byte(3); // Authority
        pc.properties[2] = PropValue::Byte(2); // AutonomousProxy
    }

    // 4. Server ticks replication -> client receives actor channel opens & initial FRepLayout properties.
    // Stock client sends `ServerReceivedPlayerControllerAck` when its PC
    // spawn arrives, flipping `bAcknowledgedClientReceivedActor`; in
    // production net_bridge's RPC handler sets these two fields. Set them
    // here so the non-owned Dodo is relevant this tick, exactly as stock
    // `IsNetRelevantFor` behaves after the ack (the gate itself is pinned
    // in `relevancy.rs` unit tests).
    server.clients.get_mut(&cid).unwrap().client_received_actor_ack = true;
    server.clients.get_mut(&cid).unwrap().viewer.client_received_actor_ack = true;
    sim_t += 0.1;
    let rep_packets = server.tick_replicate(0.1, sim_t).unwrap();
    assert!(!rep_packets.is_empty());

    let mut client_dodo_props = dodo_layout.default_values();
    let mut client_pc_props = pc_layout.default_values();
    let mut client_ch_to_guid: std::collections::HashMap<u32, NetworkGuid> = Default::default();
    let mut dodo_ch_idx = None;
    let mut pc_ch_idx = None;

    for (_addr, pkt) in rep_packets {
        let res = client_conn.received_packet(&pkt, sim_t + 0.02).unwrap();
        for bunch in res.delivered_bunches {
            if bunch.ch_type != ChannelType::Actor {
                continue;
            }
            // Peek spawn header to tell which class this channel carries.
            let known_guid = client_ch_to_guid.get(&bunch.ch_index).copied();
            let is_dodo = if let Some(g) = known_guid {
                g == dodo_guid
            } else {
                // Skip leading UE 4.5 `ReceiveNetGUIDBunch` export block (when `has_guids`) before
                // reading `ActorSpawnHeader`'s leading actor NetGUID.
                let mut peek = bunch.reader().unwrap();
                if bunch.has_guids {
                    let mut tmp_pm = PackageMapClient::new();
                    let mut tmp_cache = NetGuidCache::new();
                    let _ = tmp_pm.read_export_block(&mut peek, &mut tmp_cache).unwrap();
                }
                NetworkGuid(peek.read_u32().unwrap()) == dodo_guid
            };
            if is_dodo {
                let dec = ActorChannel::process_bunch(
                    &bunch,
                    dodo_guid,
                    &dodo_layout,
                    &dodo_net_cache,
                    &mut client_dodo_props,
                    &mut client_pm,
                    &mut client_cache,
                )
                .unwrap();
                if let Some(sp) = dec.spawn {
                    assert_eq!(sp.actor_guid, dodo_guid);
                    assert_eq!(sp.archetype_guid, dodo_arch);
                    assert_eq!(
                        client_cache.full_path(sp.archetype_guid).as_deref(),
                        Some("/Game/PrimalEarth/Dinos/Dodo/Dodo_Character_BP.Dodo_Character_BP_C")
                    );
                    client_ch_to_guid.insert(bunch.ch_index, sp.actor_guid);
                    dodo_ch_idx = Some(bunch.ch_index);
                }
            } else {
                let dec = ActorChannel::process_bunch(
                    &bunch,
                    pc_guid,
                    &pc_layout,
                    &pc_net_cache,
                    &mut client_pc_props,
                    &mut client_pm,
                    &mut client_cache,
                )
                .unwrap();
                if let Some(sp) = dec.spawn {
                    assert_eq!(sp.actor_guid, pc_guid);
                    client_ch_to_guid.insert(bunch.ch_index, sp.actor_guid);
                    pc_ch_idx = Some(bunch.ch_index);
                }
            }
        }
    }

    assert_eq!(client_dodo_props[0], PropValue::Float(120.0));
    assert_eq!(client_dodo_props[1], PropValue::Bool(true));
    assert_eq!(client_dodo_props[2], PropValue::Array(vec![PropValue::Int32(101), PropValue::Int32(202)]));
    assert_eq!(client_pc_props[0], PropValue::Str("Jon".into()));
    assert_eq!(client_pc_props[1], PropValue::Byte(2), "PC Role swapped to AutonomousProxy");
    assert_eq!(client_pc_props[2], PropValue::Byte(3), "PC RemoteRole swapped to Authority");

    // 5. Delta property update: mutate Dodo health & append item to InventoryIds.
    server.set_actor_property(dodo_guid, "Health", PropValue::Float(85.5));
    server.set_actor_property(
        dodo_guid,
        "InventoryIds",
        PropValue::Array(vec![PropValue::Int32(101), PropValue::Int32(202), PropValue::Int32(303)]),
    );
    sim_t += 0.1;
    let delta_pkts = server.tick_replicate(0.1, sim_t).unwrap();
    let mut rep_notifies = Vec::new();
    for (_addr, pkt) in delta_pkts {
        let res = client_conn.received_packet(&pkt, sim_t + 0.02).unwrap();
        for bunch in res.delivered_bunches {
            if Some(bunch.ch_index) == dodo_ch_idx {
                let dec = ActorChannel::process_bunch(
                    &bunch,
                    dodo_guid,
                    &dodo_layout,
                    &dodo_net_cache,
                    &mut client_dodo_props,
                    &mut client_pm,
                    &mut client_cache,
                )
                .unwrap();
                for blk in dec.blocks {
                    if let ActorBunchBlock::Properties { result, .. } = blk {
                        rep_notifies.extend(result.rep_notifies);
                    }
                }
            }
        }
    }
    assert_eq!(client_dodo_props[0], PropValue::Float(85.5));
    assert_eq!(
        client_dodo_props[2],
        PropValue::Array(vec![PropValue::Int32(101), PropValue::Int32(202), PropValue::Int32(303)])
    );
    assert_eq!(rep_notifies, vec!["OnRep_Health"]);

    // 6. Client -> Server RPC round-trips (Dodo::ServerPetDino + PC::ServerSendChat) with packet loss!
    let client_dodo_ch = ActorChannel::new(dodo_ch_idx.unwrap(), dodo_guid, &dodo_layout);
    let (pet_bunch, _) = client_dodo_ch
        .build_rpc_bunch(
            &dodo_net_cache,
            dodo_guid,
            "ServerPetDino",
            &[PropValue::Int32(42), PropValue::Bool(true)],
            &mut client_pm,
            &client_cache,
        )
        .unwrap();
    let client_pc_ch = ActorChannel::new(pc_ch_idx.unwrap(), pc_guid, &pc_layout);
    let (chat_bunch, _) = client_pc_ch
        .build_rpc_bunch(
            &pc_net_cache,
            pc_guid,
            "ServerSendChat",
            &[PropValue::Str("gg ez".into())],
            &mut client_pm,
            &client_cache,
        )
        .unwrap();

    // Send pet_bunch in packet A, drop packet A on the wire, send chat_bunch in packet B ->
    // server ACKs packet B, client NAKs packet A and retransmits pet_bunch!
    client_conn.send_bunch(pet_bunch).unwrap();
    let dropped_pkts = client_conn.flush_net(sim_t);
    assert_eq!(dropped_pkts.len(), 1); // intentionally dropped!

    client_conn.send_bunch(chat_bunch).unwrap();
    let kept_pkts = client_conn.flush_net(sim_t + 0.01);
    for (_pid, pkt) in kept_pkts {
        sim_t += 0.02;
        let (replies, _) = server.on_udp_packet(client_addr, &pkt, sim_t).unwrap();
        for (_addr, r) in replies {
            let rx = client_conn.received_packet(&r, sim_t + 0.02).unwrap();
            assert!(!rx.naked_packets.is_empty(), "dropped RPC packet must be NAKed");
        }
    }
    // Client flushes retransmit of dropped ServerPetDino RPC!
    for (_pid, pkt) in client_conn.flush_net(sim_t + 0.03) {
        sim_t += 0.02;
        let (replies, _) = server.on_udp_packet(client_addr, &pkt, sim_t).unwrap();
        for (_addr, r) in replies {
            let _ = client_conn.received_packet(&r, sim_t + 0.02).unwrap();
        }
    }
    assert_eq!(*pet_hits.lock().unwrap(), vec![(42, true)]);
    assert_eq!(*chat_hits.lock().unwrap(), vec!["gg ez".to_string()]);

    // 7. Server -> Client RPC (`ClientNotify`).
    server
        .send_client_rpc(cid, pc_guid, "ClientNotify", &[PropValue::Int32(200), PropValue::Str("Welcome Survivor!".into())])
        .unwrap();
    sim_t += 0.05;
    let mut got_client_rpc = None;
    for (_addr, pkt) in server.tick_replicate(0.05, sim_t).unwrap() {
        let res = client_conn.received_packet(&pkt, sim_t + 0.02).unwrap();
        for b in res.delivered_bunches {
            if Some(b.ch_index) == pc_ch_idx {
                let dec = ActorChannel::process_bunch(
                    &b,
                    pc_guid,
                    &pc_layout,
                    &pc_net_cache,
                    &mut client_pc_props,
                    &mut client_pm,
                    &mut client_cache,
                )
                .unwrap();
                for blk in dec.blocks {
                    if let ActorBunchBlock::Rpc { rpc, .. } = blk {
                        got_client_rpc = Some(rpc);
                    }
                }
            }
        }
    }
    let rpc = got_client_rpc.expect("client must receive Server -> Client RPC");
    assert_eq!(rpc.function_name, "ClientNotify");
    assert_eq!(rpc.args, vec![PropValue::Int32(200), PropValue::Str("Welcome Survivor!".into())]);

    // 8. Move Dodo beyond NetCullDistanceSquared -> server closes its actor channel!
    server.actors.get_mut(&dodo_guid).unwrap().meta.location = Vec3::new(999_999.0, 0.0, 0.0);
    server.actors.get_mut(&dodo_guid).unwrap().meta.dormancy = NetDormancy::Awake;
    sim_t += 0.1;
    let mut closed = Vec::new();
    for (_addr, pkt) in server.tick_replicate(0.1, sim_t).unwrap() {
        let res = client_conn.received_packet(&pkt, sim_t + 0.02).unwrap();
        closed.extend(res.closed_channels);
    }
    assert!(closed.iter().any(|&(idx, _)| Some(idx) == dodo_ch_idx));
}

#[test]
fn live_loopback_udp_a2s_info_player_and_split_rules() {
    let mut state = A2sState {
        server_name: "OpenARK - The Island".into(),
        map_name: "TheIsland".into(),
        game_port: 7777,
        server_steam_id: 90155555555555555,
        max_players: 70,
        password_protected: true,
        max_packet_size: 256, // force multi-packet split on 12 mods!
        ..Default::default()
    };
    state.players.push(ark_server_net::a2s::A2sPlayer {
        name: "Jon".into(),
        score: 42,
        duration_secs: 123.5,
    });
    for i in 0..12u64 {
        state.mods.push((
            731604991 + i,
            Guid([0xE3E2E416 + i as u32, 0x44CFFFCC, 0x8E42AA8B, 0x8D748948]),
        ));
    }
    state
        .extra_rules
        .insert("ARKSTREAM_s".into(), "v1|https://cdn.example|12345".into());

    let mut a2s_srv = A2sUdpServer::bind("127.0.0.1:0", state).unwrap();
    let srv_addr = a2s_srv.local_addr();

    let sock = UdpSocket::bind("127.0.0.1:0").unwrap();
    sock.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    sock.connect(srv_addr).unwrap();
    let mut buf = [0u8; 4096];

    // 1. A2S_INFO
    sock.send(b"\xff\xff\xff\xffTSource Engine Query\0").unwrap();
    let n = sock.recv(&mut buf).unwrap();
    let info = parse_a2s_info(&buf[..n]).expect("valid A2S_INFO");
    assert_eq!(info.server_name, "OpenARK - The Island");
    assert_eq!(info.map_name, "TheIsland");
    assert_eq!(info.app_id, 0);
    assert_eq!(info.game_id, Some(ARK_STEAM_APP_ID));
    assert_eq!(info.players, 1);
    assert_eq!(info.max_players, 70);
    assert!(info.password_protected);
    assert_eq!(info.game_port, Some(7777));
    assert_eq!(info.server_steam_id, Some(90155555555555555));

    // 2. A2S_PLAYER (challenge -> reply)
    sock.send(b"\xff\xff\xff\xffU\xff\xff\xff\xff").unwrap();
    let _n = sock.recv(&mut buf).unwrap();
    assert_eq!(&buf[..5], b"\xff\xff\xff\xffA");
    let mut player_req = b"\xff\xff\xff\xffU".to_vec();
    player_req.extend_from_slice(&buf[5..9]);
    sock.send(&player_req).unwrap();
    let n = sock.recv(&mut buf).unwrap();
    let players = parse_a2s_players(&buf[..n]).expect("valid A2S_PLAYER");
    assert_eq!(players.len(), 1);
    assert_eq!(players[0].name, "Jon");
    assert_eq!(players[0].score, 42);

    // 3. A2S_RULES (challenge -> multi-packet FF FF FF FE split -> reassemble)
    sock.send(b"\xff\xff\xff\xffV\xff\xff\xff\xff").unwrap();
    let _n = sock.recv(&mut buf).unwrap();
    assert_eq!(&buf[..5], b"\xff\xff\xff\xffA");
    let mut rules_req = b"\xff\xff\xff\xffV".to_vec();
    rules_req.extend_from_slice(&buf[5..9]);
    sock.send(&rules_req).unwrap();

    let mut parts = Vec::new();
    let first_n = sock.recv(&mut buf).unwrap();
    assert_eq!(&buf[..4], b"\xff\xff\xff\xfe", "expected split A2S_RULES reply");
    let total_parts = usize::from(buf[8]);
    assert!(total_parts >= 3);
    parts.push(buf[..first_n].to_vec());
    for _ in 1..total_parts {
        let k = sock.recv(&mut buf).unwrap();
        parts.push(buf[..k].to_vec());
    }
    let full = reassemble_a2s_split(&parts).expect("split reassembly");
    let rules = parse_a2s_rules(&full).expect("valid A2S_RULES");
    assert!(rules.iter().any(|(k, v)| k == "HASACTIVEMODS_i" && v == "1"));
    assert!(rules.iter().any(|(k, v)| k == "MOD0_s" && v == "731604991:E3E2E41644CFFFCC8E42AA8B8D748948"));
    assert!(rules.iter().any(|(k, v)| k == "MOD11_s" && v.starts_with("731605002:")));
    assert!(rules.iter().any(|(k, v)| k == "ARKSTREAM_s" && v == "v1|https://cdn.example|12345"));

    a2s_srv.stop();
}

#[test]
fn live_loopback_tcp_source_rcon_auth_commands_and_chunking() {
    let server = Arc::new(Mutex::new(DedicatedNetServer::new(HandshakeConfig::default())));
    // Inject a joined player into the server so ListPlayers returns a real entry.
    {
        let mut s = server.lock().unwrap();
        let peer: SocketAddr = "127.0.0.1:50001".parse().unwrap();
        let mut cc = NetConnection::new();
        cc.send_bunch(
            ControlMessage::Hello {
                is_little_endian: 1,
                client_info: String::new(),
                remote_network_version: s.config.network_version,
                remote_network_features: 0,
                checksum_guid: Guid::ZERO,
                client_checksum: 0,
            }
            .to_bunch(true),
        )
        .unwrap();
        for (_, p) in cc.flush_net(0.1) {
            let _ = s.on_udp_packet(peer, &p, 0.1).unwrap();
        }
        cc.send_bunch(
            ControlMessage::Login {
                client_response: String::new(),
                request_url: "TheIsland?Name=SurvivorOne".into(),
                unique_id: UniqueNetIdRepl::steam(76561198099999999),
                flags: 0,
            }
            .to_bunch(false),
        )
        .unwrap();
        cc.send_bunch(ControlMessage::Join { join_token: 1 }.to_bunch(false)).unwrap();
        for (_, p) in cc.flush_net(0.2) {
            let _ = s.on_udp_packet(peer, &p, 0.2).unwrap();
        }
    }

    let srv_ref = Arc::clone(&server);
    let custom_calls = Arc::new(AtomicUsize::new(0));
    let custom_calls_bg = Arc::clone(&custom_calls);
    let mut rcon = RconServer::bind("127.0.0.1:0", "supersecret", move |cmd| {
        if cmd == "BigDump" {
            custom_calls_bg.fetch_add(1, Ordering::Relaxed);
            return "X".repeat(5200);
        }
        srv_ref.lock().unwrap().handle_rcon_command(cmd)
    })
    .unwrap();
    let addr = rcon.local_addr();
    let timeout = Duration::from_secs(2);

    // 1. Wrong password is refused with id == -1.
    let bad = rcon_client_command(addr, "wrong", "ListPlayers", timeout);
    assert!(bad.is_err());

    // 2. Valid auth + ListPlayers + ServerChat + GetChat + SaveWorld (exact stock `" \n "` trailers).
    let players = rcon_client_command(addr, "supersecret", "ListPlayers", timeout).unwrap();
    assert_eq!(players, "0. SurvivorOne, 76561198099999999\n \n ");

    let _ = rcon_client_command(addr, "supersecret", "ServerChat Hello Island", timeout).unwrap();
    let chat = rcon_client_command(addr, "supersecret", "GetChat", timeout).unwrap();
    assert_eq!(chat, "SERVER: Hello Island\n \n ");
    assert_eq!(
        rcon_client_command(addr, "supersecret", "SaveWorld", timeout).unwrap(),
        "World Saved \n "
    );

    // 3. Multi-packet (>4KB) chunked response.
    let mut tcp = TcpStream::connect_timeout(&addr, timeout).unwrap();
    tcp.set_read_timeout(Some(timeout)).unwrap();
    RconPacket::new(10, SERVERDATA_AUTH, "supersecret").write_to(&mut tcp).unwrap();
    loop {
        let p = RconPacket::read_from(&mut tcp).unwrap();
        if p.id == 10 && p.kind == SERVERDATA_AUTH_RESPONSE {
            break;
        }
    }
    RconPacket::new(11, SERVERDATA_EXECCOMMAND, "BigDump").write_to(&mut tcp).unwrap();
    let p1 = RconPacket::read_from(&mut tcp).unwrap();
    let p2 = RconPacket::read_from(&mut tcp).unwrap();
    assert_eq!(p1.kind, SERVERDATA_RESPONSE_VALUE);
    assert_eq!(p2.kind, SERVERDATA_RESPONSE_VALUE);
    assert_eq!(p1.body.len() + p2.body.len(), 5200);
    assert_eq!(custom_calls.load(Ordering::Relaxed), 1);

    // 4. KickPlayer removes the player from ListPlayers.
    let kick = rcon_client_command(addr, "supersecret", "KickPlayer 76561198099999999", timeout).unwrap();
    assert_eq!(kick, "Kicked 76561198099999999");
    let after = rcon_client_command(addr, "supersecret", "ListPlayers", timeout).unwrap();
    assert_eq!(after, "No Players Connected \n ");

    rcon.stop();
}

#[test]
fn partial_bunch_multi_packet_stress_under_25_percent_random_loss() {
    let mut sender = NetConnection::new();
    let mut receiver = NetConnection::new();

    // Send 5 large reliable bunches (1,200 bytes each -> 15+ partial chunks total).
    let mut expected = Vec::new();
    for msg_idx in 0..5u32 {
        let mut w = BitWriter::new();
        for k in 0..300u32 {
            w.write_u32(msg_idx.wrapping_mul(10000) ^ k);
        }
        expected.push((w.num_bits(), w.as_bytes().to_vec()));
        let b = Bunch::new(3, ChannelType::Actor, true, w);
        sender.send_bunch(b).unwrap();
    }

    let mut received = Vec::new();
    let mut rng: u64 = 0x5EED_CAFE_1234_5678;
    let mut next_rand = || {
        rng ^= rng << 13;
        rng ^= rng >> 7;
        rng ^= rng << 17;
        rng
    };

    let mut t = 0.0f64;
    for _round in 0..60 {
        t += 0.05;
        let pkts = sender.flush_net(t);
        if pkts.is_empty() && sender.has_unacked_reliable() {
            // Send a keepalive to provoke an ACK & NAK of any dropped tail packet.
            let (_, ka) = sender.send_keepalive(t);
            let res = receiver.received_packet(&ka, t + 0.01).unwrap();
            received.extend(res.delivered_bunches);
        }
        for (_, pkt) in pkts {
            // Drop ~25% of packets deterministically.
            if (next_rand() % 4) == 0 {
                continue;
            }
            let res = receiver.received_packet(&pkt, t + 0.01).unwrap();
            received.extend(res.delivered_bunches);
        }
        for (_, ack_pkt) in receiver.flush_net(t + 0.02) {
            let _ = sender.received_packet(&ack_pkt, t + 0.03).unwrap();
        }
        if received.len() == expected.len() && !sender.has_unacked_reliable() {
            break;
        }
    }

    assert_eq!(received.len(), expected.len(), "all 5 multi-KB reliable bunches must arrive");
    assert!(sender.stats.bunches_retransmitted > 0, "expected retransmits under 25% loss");
    for (got, (exp_bits, exp_bytes)) in received.iter().zip(expected.iter()) {
        assert_eq!(got.num_bits, *exp_bits);
        assert_eq!(got.data, *exp_bytes);
    }
}

#[test]
fn sequence_wraparound_ark_ack_hash_and_subobject_replication() {
    // 1. Test packet ID wraparound across MAX_PACKET_ID (0x4000) and ch_sequence across 0x2000,
    //    with ARK's 16th-packet ACK ping hash enabled.
    let mut server = NetConnection::new();
    let mut client = NetConnection::new();
    server.ark_ack_hash_enabled = true;
    client.ark_ack_hash_enabled = true;
    server.out_packet_id = 0x3FF8;
    server.out_ack_packet_id = 0x3FF7;
    client.in_packet_id = 0x3FF7;
    client.open_channel(5, ChannelType::Actor).in_reliable = 0x1FFC;
    server.open_channel(5, ChannelType::Actor).out_reliable = 0x1FFC;

    let mut delivered_count = 0usize;
    for i in 0..24u32 {
        let mut w = BitWriter::new();
        w.write_u32(i);
        server.send_bunch(Bunch::new(5, ChannelType::Actor, true, w)).unwrap();
        let t = f64::from(i) * 0.05;
        for (_, pkt) in server.flush_net(t) {
            let rx = client.received_packet(&pkt, t + 0.01).unwrap();
            for b in rx.delivered_bunches {
                let mut r = b.reader().unwrap();
                assert_eq!(r.read_u32().unwrap(), i);
                delivered_count += 1;
            }
        }
        for (_, ack) in client.flush_net(t + 0.02) {
            let _ = server.received_packet(&ack, t + 0.03).unwrap();
        }
    }
    assert_eq!(delivered_count, 24);
    assert!(server.out_packet_id > 0x4000, "crossed MAX_PACKET_ID wraparound");
    assert!(client.channel(5).unwrap().in_reliable > 0x2000, "crossed MAX_CH_SEQUENCE wraparound");

    // 2. Test subobject property replication (bIsActor = false) + dynamic array shrink & clear.
    let mut inv_builder = RepLayout::builder("UPrimalInventoryComponent");
    inv_builder.add(
        "ItemIds",
        PropType::DynamicArray(Box::new(PropType::Int32)),
        LifetimeCondition::None,
        Some("OnRep_Items".into()),
    );
    let inv_layout = inv_builder.build();
    let inv_cache = ClassNetCache::new("UPrimalInventoryComponent", 1, Vec::new());

    let mut scache = NetGuidCache::new();
    let mut ccache = NetGuidCache::new();
    let mut spm = PackageMapClient::new();
    let mut cpm = PackageMapClient::new();
    let actor_guid = scache.assign_dynamic(NetworkGuid::INVALID, "PlayerPawn_0");
    let inv_guid = scache.assign_dynamic(actor_guid, "MyInventoryComponent");

    let ch = ActorChannel::new(2, actor_guid, &inv_layout);
    let mut shadow = RepState::new(&inv_layout);
    let mut client_inv = inv_layout.default_values();

    // Initial 3 items -> shrink to 1 -> clear to 0.
    for (step, items) in [vec![1, 2, 3], vec![1], vec![]].into_iter().enumerate() {
        let live = vec![PropValue::Array(items.iter().copied().map(PropValue::Int32).collect())];
        let (bunch, _) = ch
            .replicate_subobject_properties(
                inv_guid,
                &inv_layout,
                &live,
                &mut shadow,
                ReplicationFlags { net_initial: step == 0, net_owner: true, ..Default::default() },
                &mut spm,
                &scache,
            )
            .unwrap()
            .expect("subobject delta expected");
        let dec = ActorChannel::process_bunch(
            &bunch,
            actor_guid,
            &inv_layout,
            &inv_cache,
            &mut client_inv,
            &mut cpm,
            &mut ccache,
        )
        .unwrap();
        assert!(matches!(
            dec.blocks.as_slice(),
            [ActorBunchBlock::Properties { target_guid, result }]
                if *target_guid == inv_guid && result.rep_notifies == vec!["OnRep_Items"]
        ));
        assert_eq!(client_inv, live);
    }
}

#[test]
fn live_udp_game_server_loopback_and_a2s_info_challenge() {
    // 1. Live non-blocking UDP game server loopback handshake.
    let mut srv = UdpGameServer::bind("127.0.0.1:0", HandshakeConfig::default()).unwrap();
    let srv_addr = srv.local_addr().unwrap();

    let sock = UdpSocket::bind("127.0.0.1:0").unwrap();
    sock.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    sock.connect(srv_addr).unwrap();

    let mut client_conn = NetConnection::new();
    client_conn
        .send_bunch(
            ControlMessage::Hello {
                is_little_endian: 1,
                client_info: String::new(),
                remote_network_version: srv.net.config.network_version,
                remote_network_features: 0,
                checksum_guid: Guid::ZERO,
                client_checksum: 0,
            }
            .to_bunch(true),
        )
        .unwrap();
    for (_, pkt) in client_conn.flush_net(0.1) {
        sock.send(&pkt).unwrap();
    }
    let _ = srv.poll_and_tick(0.05, 0.15).unwrap();

    let mut buf = [0u8; 2048];
    let n = sock.recv(&mut buf).unwrap();
    let rx = client_conn.received_packet(&buf[..n], 0.16).unwrap();
    let msgs = ControlMessage::decode_bunch(&rx.delivered_bunches[0]).unwrap();
    assert!(matches!(msgs.as_slice(), [ControlMessage::Challenge { .. }]));

    // Complete Login + Join over real UDP sockets.
    client_conn
        .send_bunch(
            ControlMessage::Login {
                client_response: "ok".into(),
                request_url: "TheIsland?Name=UdpTester".into(),
                unique_id: UniqueNetIdRepl::steam(76561198077777777),
                flags: 0,
            }
            .to_bunch(false),
        )
        .unwrap();
    client_conn.send_bunch(ControlMessage::Join { join_token: 99 }.to_bunch(false)).unwrap();
    for (_, pkt) in client_conn.flush_net(0.2) {
        sock.send(&pkt).unwrap();
    }
    let evs = srv.poll_and_tick(0.05, 0.25).unwrap();
    assert!(evs.iter().any(|e| matches!(
        e,
        ServerEvent::PlayerJoined { steam_id: 76561198077777777, player_name, join_token: 99, .. }
            if player_name == "UdpTester"
    )));

    // 2. A2S_INFO with require_info_challenge = true (Steam anti-reflection challenge round-trip).
    let state = A2sState {
        server_name: "Challenge Server".into(),
        require_info_challenge: true,
        ..Default::default()
    };
    let mut a2s = A2sUdpServer::bind("127.0.0.1:0", state).unwrap();
    let qsock = UdpSocket::bind("127.0.0.1:0").unwrap();
    qsock.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    qsock.connect(a2s.local_addr()).unwrap();
    qsock.send(b"\xff\xff\xff\xffTSource Engine Query\0").unwrap();
    let n = qsock.recv(&mut buf).unwrap();
    assert_eq!(n, 9);
    assert_eq!(&buf[..5], b"\xff\xff\xff\xffA", "must challenge first when require_info_challenge=true");
    let mut req2 = b"\xff\xff\xff\xffTSource Engine Query\0".to_vec();
    req2.extend_from_slice(&buf[5..9]);
    qsock.send(&req2).unwrap();
    let n = qsock.recv(&mut buf).unwrap();
    let info = parse_a2s_info(&buf[..n]).expect("valid A2S_INFO after challenge");
    assert_eq!(info.server_name, "Challenge Server");
    a2s.stop();
}

//! Stage 151-A: real UE 4.5 actor-bunch RPC decode E2E + EXTRA stock class caches +
//! clean 20-group `ClientRefreshDinoOrderGroup` wire output + post-join pawn/status props.

use ark_gameplay::ServerRules;
use ark_gameplay::status::Stat;
use ark_server::gameplay_world::GameplayWorld;
use ark_server::net_bridge::{NetworkRuntime, PendingRpc};
use ark_server::physics_bridge::PhysicsWorld;
use ark_server_net::actor_channel::ActorChannel;
use ark_world::World;
use ark_server_net::bitstream::{Guid, Rotator, UniqueNetIdRepl, Vec3};
use ark_server_net::control::ControlMessage;
use ark_server_net::netguid::{NetGuidCache, NetworkGuid, PackageMapClient};
use ark_server_net::packet::NetConnection;
use ark_server_net::replayout::{DecodedRpc, PropValue, RpcContext, RpcDirection};
use ark_server_net::server::{PostJoinPlayerConfig, ServerEvent};
use std::collections::HashSet;
use std::net::SocketAddr;

fn bind_test_runtime() -> NetworkRuntime {
    NetworkRuntime::bind(
        "127.0.0.1",
        0,
        0,
        0,
        false,
        String::new(),
        "OpenARK Stage151A Test".into(),
        "TheIsland".into(),
        "/Game/Maps/TheIslandSubMaps/TheIsland".into(),
        None,
        10,
        true,
        false,
        &[],
    )
    .expect("bind NetworkRuntime")
}

fn join_client(
    srv: &mut NetworkRuntime,
    peer_port: u16,
    steam_id: u64,
    name: &str,
) -> (SocketAddr, NetConnection, u32, f64) {
    let peer: SocketAddr = format!("127.0.0.1:{peer_port}").parse().unwrap();
    let mut client = NetConnection::new();
    let mut t = 1.0f64;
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
                request_url: format!("TheIsland?Name={name}"),
                unique_id: UniqueNetIdRepl::steam(steam_id),
                flags: 0,
            }
            .to_bunch(false),
        )
        .unwrap();
    client
        .send_bunch(ControlMessage::Netspeed { net_speed: 60_000 }.to_bunch(false))
        .unwrap();
    client.send_bunch(ControlMessage::Join { join_token: 99 }.to_bunch(false)).unwrap();
    let mut cid = None;
    for (_, pkt) in client.flush_net(t) {
        t += 0.01;
        let (replies, evs) = srv.udp.net.on_udp_packet(peer, &pkt, t).unwrap();
        for (_, r) in replies {
            let _ = client.received_packet(&r, t).unwrap();
        }
        for ev in evs {
            if let ServerEvent::PlayerJoined { connection_id, .. } = ev {
                cid = Some(connection_id);
            }
        }
    }
    let cid = cid.expect("PlayerJoined");
    (peer, client, cid, t)
}

fn spawn_player(srv: &mut NetworkRuntime, cid: u32, steam_id: u64, name: &str) -> ark_server_net::server::PostJoinPlayerGuids {
    let guids = srv
        .spawn_stock_post_join_player(&PostJoinPlayerConfig {
            connection_id: cid,
            steam_id,
            player_id: 7,
            player_name: name.into(),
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
    srv.player_guids.insert(cid, guids);
    guids
}

fn collect_strings(v: &PropValue, out: &mut Vec<String>) {
    match v {
        PropValue::Str(s) => out.push(s.clone()),
        PropValue::Struct(fields) | PropValue::Array(fields) => {
            for f in fields {
                collect_strings(f, out);
            }
        }
        _ => {}
    }
}

#[test]
fn extra_gen_classes_caches_and_layouts_are_mounted() {
    let mut srv = bind_test_runtime();
    for name in [
        "ShooterWeapon",
        "PrimalWeaponBow",
        "PrimalStructureTurret",
        "PrimalStructureDoor",
        "PrimalStructureBed",
    ] {
        assert!(srv.udp.net.net_caches.contains_key(name), "EXTRA cache {name} mounted");
        assert!(srv.udp.net.layouts.contains_key(name), "EXTRA layout {name} mounted");
    }
    let weapon_cache = srv.udp.net.net_caches.get("ShooterWeapon").unwrap();
    // Independent recorded indices. Encoding and decoding with the same
    // stale table previously passed while stock fire decoded as reload.
    assert_eq!(weapon_cache.max_field_index(), 56);
    assert_eq!(weapon_cache.index_of("ServerStartReload"), Some(49));
    assert_eq!(srv.udp.net.net_caches["ShooterWeapon_Projectile"].index_of("ServerFireProjectile"), Some(58));
    assert_eq!(weapon_cache.index_of("ServerStartFire"), Some(48));
    assert_eq!(weapon_cache.get_by_index(48).map(|d| d.name.as_str()), Some("ServerStartFire"));
    assert_eq!(weapon_cache.index_of("ServerStopFire"), Some(52));
    assert_eq!(weapon_cache.get_by_index(52).map(|d| d.name.as_str()), Some("ServerStopFire"));
    let bow_cache = srv.udp.net.net_caches.get("PrimalWeaponBow").unwrap();
    assert_eq!(bow_cache.index_of("ServerSetPullString"), Some(62));
    assert_eq!(
        bow_cache.get_by_index(62).map(|d| d.name.as_str()),
        Some("ServerSetPullString")
    );
    srv.a2s.stop();
}

#[test]
fn subclass_rpc_dispatch_falls_back_to_shooter_weapon_handler() {
    let mut srv = bind_test_runtime();
    for class_name in ["ShooterWeapon_Melee", "WeapFists_C"] {
        let handled = srv
            .udp
            .net
            .rpc_router
            .dispatch(
                class_name,
                &RpcContext {
                    connection_id: 9,
                    actor_guid: NetworkGuid(777),
                    target_guid: NetworkGuid::INVALID,
                },
                &DecodedRpc {
                    function_name: "ServerStartFire".to_string(),
                    field_net_index: 48,
                    reliable: true,
                    direction: RpcDirection::Server,
                    args: Vec::new(),
                },
            )
            .expect("subclass dispatch");
        assert!(handled, "{class_name}::ServerStartFire must fall back to ShooterWeapon");
    }
    let queued: Vec<PendingRpc> = srv.drain_rpcs();
    assert_eq!(
        queued
            .iter()
            .filter(|r| matches!(
                r,
                PendingRpc::WeaponFire { connection_id: 9, weapon_guid, alt_fire: false }
                    if *weapon_guid == NetworkGuid(777)
            ))
            .count(),
        2,
        "both subclass calls must route as typed WeaponFire, got {queued:?}"
    );
    srv.a2s.stop();
}

#[test]
fn crossbow_receives_the_native_projectile_call_only_on_its_owners_channel() {
    let mut srv = bind_test_runtime();
    let steam = 76561198000015101;
    let (peer, mut client, cid, mut t) = join_client(&mut srv, 59026, steam, "Archer");
    spawn_player(&mut srv, cid, steam, "Archer");
    let bow = ark_gameplay::inventory::PrimalItem::resource(42, "PrimalItem_WeaponCrossbow_C", 1, 1, 2.0);
    let guid = srv.equip_player_weapon(cid, &bow, 10.0).unwrap();
    let actor = &srv.udp.net.actors[&guid];
    assert_eq!(actor.class_name, "ShooterWeapon_Projectile");
    let cache = srv.udp.net.net_caches[&actor.class_name].clone();
    assert_eq!(cache.max_field_index(), 61);
    assert_eq!(cache.index_of("ServerFireProjectile"), Some(58));
    assert_eq!(srv.udp.net.net_caches["ShooterWeapon"].index_of("ServerFireProjectile"), None);
    let channel = ActorChannel::new(srv.udp.net.clients[&cid].actor_channels[&guid].ch_index, guid,
        &srv.udp.net.layouts[&actor.class_name]);
    let args = [PropValue::Vector(Vec3::new(12.5, -10.0, 100.0)), PropValue::Vector(Vec3::new(1.0, 0.0, 0.0))];
    for owner in [cid + 1, cid] {
        srv.udp.net.actors.get_mut(&guid).unwrap().meta.owner_connection = Some(owner);
        let (bunch, _) = channel.build_rpc_bunch(&cache, guid, "ServerFireProjectile", &args,
            &mut PackageMapClient::new(), &NetGuidCache::new()).unwrap();
        client.send_bunch(bunch).unwrap();
        for (_, pkt) in client.flush_net(t) {
            t += 0.01;
            srv.udp.net.on_udp_packet(peer, &pkt, t).unwrap();
        }
        let shots = srv.drain_rpcs().into_iter().filter(|r| matches!(r, PendingRpc::StockServerRpc {
            connection_id, rpc_name, args: decoded, ..
        } if *connection_id == cid && rpc_name == "ServerFireProjectile" && decoded.as_slice() == args)).count();
        assert_eq!(shots, usize::from(owner == cid));
    }
    srv.a2s.stop();
}

#[test]
fn real_actor_bunch_decodes_weapon_fire_and_stop_rpcs() {
    let mut srv = bind_test_runtime();
    let steam_id = 76561198000015101u64;
    let (peer, mut client, cid, mut t) = join_client(&mut srv, 59021, steam_id, "WireRpcTester");
    let guids = spawn_player(&mut srv, cid, steam_id, "WireRpcTester");

    let weapon_guid = srv
        .equip_player_fists(cid, 10.0)
        .expect("equip_player_fists spawns WeapFists_C / ShooterWeapon actor");
    let weapon_ch_idx = srv.udp.net.clients[&cid].actor_channels[&weapon_guid].ch_index;
    let weapon_layout = srv.udp.net.layouts.get("ShooterWeapon").unwrap().clone();
    let weapon_cache = srv.udp.net.net_caches.get("ShooterWeapon").unwrap().clone();
    let mut client_pm = PackageMapClient::new();
    let client_guid_cache = NetGuidCache::new();
    let ch = ActorChannel::new(weapon_ch_idx, weapon_guid, &weapon_layout);

    let (start_bunch, _) = ch
        .build_rpc_bunch(
            &weapon_cache,
            weapon_guid,
            "ServerStartFire",
            &[],
            &mut client_pm,
            &client_guid_cache,
        )
        .expect("encode ServerStartFire actor bunch");
    client.send_bunch(start_bunch).unwrap();
    for (_, pkt) in client.flush_net(t) {
        t += 0.01;
        let _ = srv.udp.net.on_udp_packet(peer, &pkt, t).unwrap();
    }

    let (stop_bunch, _) = ch
        .build_rpc_bunch(
            &weapon_cache,
            weapon_guid,
            "ServerStopFire",
            &[],
            &mut client_pm,
            &client_guid_cache,
        )
        .expect("encode ServerStopFire actor bunch");
    client.send_bunch(stop_bunch).unwrap();
    for (_, pkt) in client.flush_net(t) {
        t += 0.01;
        let _ = srv.udp.net.on_udp_packet(peer, &pkt, t).unwrap();
    }

    let pending = srv.drain_rpcs();
    assert!(
        pending.iter().any(|r| matches!(
            r,
            PendingRpc::WeaponFire { connection_id, weapon_guid: wg, alt_fire: false }
                if *connection_id == cid && *wg == weapon_guid
        )),
        "real actor-bunch ServerStartFire must decode to PendingRpc::WeaponFire, got {pending:?}"
    );
    assert!(
        pending.iter().any(|r| matches!(
            r,
            PendingRpc::WeaponStopFire { connection_id, weapon_guid: wg, alt_fire: false }
                if *connection_id == cid && *wg == weapon_guid
        )),
        "real actor-bunch ServerStopFire must decode to PendingRpc::WeaponStopFire, got {pending:?}"
    );
    let state = srv.connection_rpc_state(cid).expect("rpc state");
    assert_eq!(state.weapon_fire_count, 2);
    let _ = guids;
    srv.a2s.stop();
}

#[test]
fn post_join_props_status_and_20_clean_order_groups_on_wire() {
    let mut srv = bind_test_runtime();
    let steam_id = 76561198000015102u64;
    let (_peer, mut client, cid, mut t) = join_client(&mut srv, 59022, steam_id, "PostJoinTester");
    let guids = spawn_player(&mut srv, cid, steam_id, "PostJoinTester");

    // Post-join pawn identity/appearance fields.
    let char_actor = srv.udp.net.actors.get(&guids.character).expect("character actor");
    let char_layout = srv.udp.net.layouts.get(&char_actor.class_name).unwrap();
    let prop = |name: &str| char_layout.get_by_name(&char_actor.properties, name).cloned();
    assert_eq!(prop("bPlaySpawnAnim"), Some(PropValue::Bool(false)));
    assert_eq!(prop("PlatformProfileName"), Some(PropValue::Str("PostJoinTester".into())));
    assert_eq!(prop("UniqueNetIdTypeHash"), Some(PropValue::UInt32(steam_id as u32)));
    assert_eq!(prop("PercentOfFullFacialHairGrowth"), Some(PropValue::Float(0.25)));
    assert_eq!(prop("PercentOfFullHeadHairGrowth"), Some(PropValue::Float(0.25)));
    // Stock PlayerState spawn identity fields.
    let ps_actor = srv.udp.net.actors.get(&guids.player_state).expect("player state actor");
    let ps_layout = srv.udp.net.layouts.get(&ps_actor.class_name).unwrap();
    let ps_prop = |name: &str| ps_layout.get_by_name(&ps_actor.properties, name).cloned();
    assert!(matches!(ps_prop("StartTime"), Some(PropValue::Int32(v)) if v > 0), "StartTime must be non-zero");
    assert_eq!(
        ps_prop("MyPlayerDataStruct.SavedNetworkAddress"),
        Some(PropValue::Str("127.0.0.1".into()))
    );
    assert!(matches!(prop("UploadEarliestValidTime"), Some(PropValue::Double(v)) if v >= 0.0));
    assert_eq!(prop("BodyColors.R"), Some(PropValue::Float(0.9)));
    assert_eq!(prop("BodyColors.G"), Some(PropValue::Float(1.0)));
    assert_eq!(prop("BodyColors.B"), Some(PropValue::Float(1.0)));
    assert_eq!(prop("BodyColors.A"), Some(PropValue::Float(1.0)));
    assert_eq!(prop("BodyColors.R[1]"), Some(PropValue::Float(0.31)));
    assert_eq!(prop("BodyColors.G[1]"), Some(PropValue::Float(0.192)));
    assert_eq!(prop("BodyColors.B[1]"), Some(PropValue::Float(0.16)));
    assert_eq!(prop("BodyColors.A[1]"), Some(PropValue::Float(1.0)));
    assert_eq!(prop("BodyColors.R[2]"), Some(PropValue::Float(0.08)));
    assert_eq!(prop("BodyColors.G[2]"), Some(PropValue::Float(0.08152)));
    assert_eq!(prop("BodyColors.B[2]"), Some(PropValue::Float(0.055545)));
    assert_eq!(prop("BodyColors.A[2]"), Some(PropValue::Float(1.0)));

    // Post-join status temperature state.
    let status_actor = srv.udp.net.actors.get(&guids.character).unwrap();
    let status_sub = status_actor
        .subobjects
        .iter()
        .find(|s| s.guid == guids.status_component)
        .expect("status subobject");
    let status_layout = srv.udp.net.layouts.get(&status_sub.class_name).unwrap();
    assert_eq!(
        status_layout.get_by_name(&status_sub.properties, "CurrentStatusStates[6]"),
        Some(&PropValue::Int8(-2))
    );

    // Trigger `ServerRequestDinoOrderGroups` -> live event -> 20-group stock burst.
    srv.live.handle_stock_rpc(cid, "ServerRequestDinoOrderGroups", &[], 20.0);
    let emitted = ark_server::live_world_sync::emit_queued_client_events(&mut srv, cid, 20.0);
    assert!(emitted >= 1, "order-group response event emitted");

    // Flush server->client packets and decode the PlayerState actor-channel RPCs.
    let ps_guid = guids.player_state;
    let ps_ch_idx = srv.udp.net.clients[&cid].actor_channels[&ps_guid].ch_index;
    let ps_layout = srv.udp.net.layouts.get("ShooterPlayerState").unwrap().clone();
    let ps_cache = srv.udp.net.net_caches.get("ShooterPlayerState").unwrap().clone();
    let server_packets = srv.udp.net.clients.get_mut(&cid).unwrap().conn.flush_net(t + 0.1);
    let mut delivered = Vec::new();
    for (_, pkt) in server_packets {
        t += 0.01;
        if let Ok(res) = client.received_packet(&pkt, t) {
            delivered.extend(res.delivered_bunches);
        }
    }

    let mut decode_pm = PackageMapClient::new();
    let mut decode_cache = NetGuidCache::new();
    let mut order_groups: Vec<(i32, PropValue, i32)> = Vec::new();
    let mut all_strings: Vec<String> = Vec::new();
    for bunch in delivered {
        if bunch.ch_index != ps_ch_idx || bunch.open {
            continue;
        }
        let mut props = ps_layout.default_values();
        let decoded = ActorChannel::process_bunch(
            &bunch,
            ps_guid,
            &ps_layout,
            &ps_cache,
            &mut props,
            &mut decode_pm,
            &mut decode_cache,
        )
        .expect("decode outbound PlayerState actor bunch");
        for block in decoded.blocks {
            if let ark_server_net::actor_channel::ActorBunchBlock::Rpc { rpc, .. } = block
                && rpc.function_name == "ClientRefreshDinoOrderGroup"
            {
                let group_index = match rpc.args.first() {
                    Some(PropValue::Int32(v)) => *v,
                    other => panic!("groupIndex must be Int32, got {other:?}"),
                };
                let group_data = rpc.args.get(1).cloned().expect("groupData");
                let selected = match rpc.args.get(2) {
                    Some(PropValue::Int32(v)) => *v,
                    other => panic!("UseCurrentlySelectedGroup must be Int32, got {other:?}"),
                };
                collect_strings(&group_data, &mut all_strings);
                order_groups.push((group_index, group_data, selected));
            }
        }
    }
    order_groups.sort_by_key(|(idx, _, _)| *idx);
    assert_eq!(order_groups.len(), 10, "must emit stock's 10 order groups (0..=9; >=10 crashes client), got {order_groups:?}");
    let empty_group = PropValue::Struct(vec![
        PropValue::Str(String::new()),
        PropValue::Array(Vec::new()),
        PropValue::Array(Vec::new()),
    ]);
    for (expected_idx, (idx, data, selected)) in order_groups.iter().enumerate() {
        assert_eq!(*idx, expected_idx as i32);
        assert!(*idx < 10, "groupIndex >= 10 overflows ShooterGame's 10-slot TameOrderingGroups");
        assert_eq!(data, &empty_group, "empty group {idx} must be [\"\", [], []]");
        assert_eq!(*selected, 0);
    }
    let unique: HashSet<&String> = all_strings.iter().collect();
    assert!(
        unique.iter().all(|s| s.is_empty()),
        "no fabricated group/dino names may reach the wire, got {all_strings:?}"
    );
    let _ = guids.character;
    srv.a2s.stop();
}

#[test]
fn stage_152c_coel_status_knockout_and_taming_sync_on_wire() {
    let mut srv = bind_test_runtime();
    let steam_id = 76561198000015103u64;
    let (_peer, _client, cid, _t) = join_client(&mut srv, 59023, steam_id, "Stage152CTamer");
    let guids = spawn_player(&mut srv, cid, steam_id, "Stage152CTamer");

    let mut world = World::new();
    let coel = world.spawn_actor("Coel_Character_BP_Ocean_C", [100.0, 200.0, -400.0, 0.0, 0.0, 0.0]);
    let coel_status = world
        .spawn_component(coel, "DinoCharacterStatusComponent_BP_Coel_C", "MyCharacterStatusComponent")
        .expect("coel status component");
    let dodo = world.spawn_actor("Dodo_Character_BP_C", [130.0, 200.0, 98.0, 0.0, 0.0, 0.0]);
    let dodo_status = world
        .spawn_component(dodo, "DinoCharacterStatusComponent_BP_Dodo_C", "MyCharacterStatusComponent")
        .expect("dodo status component");
    let para = world.spawn_actor("Para_Character_BP_C", [150.0, 200.0, 98.0, 0.0, 0.0, 0.0]);
    let _para_status = world
        .spawn_component(para, "DinoCharacterStatusComponent_BP_Para_C", "MyCharacterStatusComponent")
        .expect("para status component");
    let extra_classes = [
        "Salmon_Character_BP_C",
        "Megalodon_Character_BP_C",
        "Trilobite_Character_C",
        "Piranha_Character_BP_C",
        "Trike_Character_BP_C",
        "Raptor_Character_BP_C",
    ];
    let mut extra_ids = Vec::new();
    for (i, cls) in extra_classes.iter().enumerate() {
        let x = 170.0 + i as f32 * 10.0;
        let z = if cls.contains("Salmon") || cls.contains("Megalodon") || cls.contains("Piranha") {
            -350.0
        } else {
            98.0
        };
        extra_ids.push(world.spawn_actor(cls, [x, 200.0, z, 0.0, 0.0, 0.0]));
    }

    let mut gp = GameplayWorld::new(ServerRules::default());
    gp.hydrate_from_world(&mut world, 15.0);
    gp.spawn_player_for_connection(
        &mut world,
        cid,
        steam_id,
        "Stage152CTamer".into(),
        guids.player_controller,
        guids.character,
        [0.0, 200.0, 98.0],
    );

    let replicated = srv.sync_nearby_world_actors(&world, &gp);
    assert!(
        replicated >= 3 + extra_classes.len(),
        "all nearby wild/aquatic dinos must replicate, got {replicated}"
    );

    let actor_prop = |srv: &NetworkRuntime, guid: NetworkGuid, prop: &str| {
        let actor = srv.udp.net.actors.get(&guid).expect("actor");
        let layout = srv.udp.net.layouts.get(&actor.class_name).expect("layout");
        layout.get_by_name(&actor.properties, prop).cloned()
    };

    // Coelacanth gets its species status subobject attached and hydrated.
    let coel_guid = *srv.world_to_net_guid.get(&coel).expect("coel replicated");
    let coel_status_guid = *srv
        .world_to_status_guid
        .get(&coel)
        .expect("coel status subobject attached");
    let coel_actor = srv.udp.net.actors.get(&coel_guid).expect("coel actor");
    let coel_sub = coel_actor
        .subobjects
        .iter()
        .find(|s| s.guid == coel_status_guid)
        .expect("coel status subobject on actor");
    assert_eq!(coel_sub.class_name, "PrimalCharacterStatusComponent");
    assert_eq!(
        srv.udp.net
            .guid_cache
            .get(coel_status_guid)
            .expect("coel status guid cache")
            .path_name,
        "DinoCharacterStatus_BP_Coel_C1"
    );
    let status_layout = srv.udp.net.layouts.get("PrimalCharacterStatusComponent").unwrap();
    assert!(matches!(
        status_layout.get_by_name(&coel_sub.properties, "BaseCharacterLevel"),
        Some(PropValue::Int32(l)) if *l >= 1
    ));
    assert!(matches!(
        actor_prop(&srv, coel_guid, "ReplicatedCurrentHealth"),
        Some(PropValue::Float(v)) if v > 0.0
    ));
    assert_eq!(
        status_layout.get_by_name(&coel_sub.properties, "ReplicatedCurrentStatusValues"),
        Some(&PropValue::Float(0.0)), "player-only array on a wild creature"
    );
    let _ = coel_status;

    // Every other wild/aquatic species carries its hydrated status subobject too.
    for id in &extra_ids {
        let dino_guid = *srv.world_to_net_guid.get(id).expect("extra dino replicated");
        let status_guid = *srv
            .world_to_status_guid
            .get(id)
            .unwrap_or_else(|| panic!("dino {:?} status subobject missing", id));
        let actor = srv.udp.net.actors.get(&dino_guid).expect("dino actor");
        let layout = srv.udp.net.layouts.get(&actor.class_name).unwrap();
        assert_eq!(layout.get_by_name(&actor.properties, "Instigator"), Some(&PropValue::Object(dino_guid)));
        let sub = actor
            .subobjects
            .iter()
            .find(|s| s.guid == status_guid && s.class_name == "PrimalCharacterStatusComponent")
            .expect("status subobject attached");
        assert!(matches!(
            status_layout.get_by_name(&sub.properties, "BaseCharacterLevel"),
            Some(PropValue::Int32(l)) if *l >= 1
        ));
        assert!(matches!(
            actor_prop(&srv, dino_guid, "ReplicatedCurrentHealth"),
            Some(PropValue::Float(v)) if v > 0.0
        ));
        assert_eq!(
            status_layout.get_by_name(&sub.properties, "ReplicatedCurrentStatusValues"),
            Some(&PropValue::Float(0.0)), "player-only array on a wild creature"
        );
    }

    // Unconscious wild dino: live torpor/sleep/health must reach the wire on update.
    let dodo_guid = *srv.world_to_net_guid.get(&dodo).expect("dodo replicated");
    let (max_torp, damaged_hp) = {
        let st = gp.statuses.get_mut(&dodo_status).expect("dodo status hydrated");
        let max_torp = st.max_values[Stat::Torpidity.index()];
        st.current_values[Stat::Torpidity.index()] = max_torp;
        st.flags.unconscious = true;
        let max_hp = st.max_values[Stat::Health.index()];
        st.current_values[Stat::Health.index()] = max_hp * 0.5;
        (max_torp, max_hp * 0.5)
    };
    let _ = srv.sync_nearby_world_actors(&world, &gp);
    assert_eq!(actor_prop(&srv, dodo_guid, "bIsSleeping"), Some(PropValue::Bool(true)));
    assert!(matches!(
        actor_prop(&srv, dodo_guid, "ReplicatedCurrentTorpor"),
        Some(PropValue::Float(v)) if (v - max_torp).abs() < 0.01
    ));
    assert!(matches!(
        actor_prop(&srv, dodo_guid, "ReplicatedMaxTorpor"),
        Some(PropValue::Float(v)) if v > 0.0
    ));
    assert!(matches!(
        actor_prop(&srv, dodo_guid, "ReplicatedCurrentHealth"),
        Some(PropValue::Float(v)) if (v - damaged_hp).abs() < 0.01
    ));
    assert!(matches!(
        actor_prop(&srv, dodo_guid, "ReplicatedMaxHealth"),
        Some(PropValue::Float(v)) if v > damaged_hp
    ));
    assert_eq!(actor_prop(&srv, dodo_guid, "bCheatForceTameRide"), Some(PropValue::Bool(false)));
    assert_eq!(actor_prop(&srv, dodo_guid, "TargetingTeam"), Some(PropValue::Int32(1)));

    // Tame transition on the live wire actor: wild team/flags -> tamed tribe + Tamer/Tribe name.
    let para_guid = *srv.world_to_net_guid.get(&para).expect("para replicated");
    assert_eq!(actor_prop(&srv, para_guid, "bCheatForceTameRide"), Some(PropValue::Bool(false)));
    gp.players.get_mut(&cid).unwrap().tribe_name = "Stage152CTribe".into();
    let physics = PhysicsWorld::empty_with_fallback_floor(0.0);
    let outcome = gp
        .tame_dino(&mut world, &physics, cid, Some(para), Some("TamedPara"))
        .expect("tame transition");
    let _ = srv.sync_nearby_world_actors(&world, &gp);
    assert_eq!(
        actor_prop(&srv, para_guid, "TargetingTeam"),
        Some(PropValue::Int32(outcome.targeting_team))
    );
    assert!(
        outcome.targeting_team >= 50_000,
        "tamed team must be in tribe band, got {}",
        outcome.targeting_team
    );
    assert_eq!(
        actor_prop(&srv, para_guid, "TamerString"),
        Some(PropValue::Str(outcome.tamer_string.clone()))
    );
    assert_eq!(
        actor_prop(&srv, para_guid, "TribeName"),
        Some(PropValue::Str("Stage152CTribe".into()))
    );
    assert_eq!(
        actor_prop(&srv, para_guid, "TamedName"),
        Some(PropValue::Str("TamedPara".into()))
    );
    assert_eq!(actor_prop(&srv, para_guid, "bCheatForceTameRide"), Some(PropValue::Bool(true)));

    srv.a2s.stop();
}

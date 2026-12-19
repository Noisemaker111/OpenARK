//! Four simulated survivors sharing one in-process server.
//! Exercise shared crafting, combat, riding and movement across 320 ticks.
//! Audit intermediate saves and check actor and inventory counts.

use ark_gameplay::ServerRules;
use ark_server::boot::BootedServer;
use ark_server::cli::LaunchConfig;
use ark_server::gameplay_world::GameplayWorld;
use ark_server::net_bridge::split_item_id;
use ark_server::wire_audit::audit_world_wire_contracts;

use ark_server_net::netguid::NetworkGuid;
use ark_server_net::replayout::{DecodedRpc, PropValue, RpcContext, RpcDirection};
use ark_world::World;
use std::net::{TcpListener, UdpSocket};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

const CONN_A: u32 = 1;
const CONN_B: u32 = 2;
const CONN_C: u32 = 3;
const CONN_D: u32 = 4;
const STEAM_A: u64 = 76561198000001101;
const STEAM_B: u64 = 76561198000001102;
const STEAM_C: u64 = 76561198000001103;
const STEAM_D: u64 = 76561198000001104;
const TRIBE_TEAM: i32 = 50_001;
const SERVER_STEAM_ID: u64 = 90200014600000008;
const CRAFTED_PICK_ID: u64 = 99_887_767;

static TMP_COUNTER: AtomicU64 = AtomicU64::new(1);

fn temp_dir(tag: &str) -> PathBuf {
    let n = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("openark-soak-{tag}-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn free_udp_port() -> u16 {
    UdpSocket::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

fn free_tcp_port() -> u16 {
    TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

fn item_id_struct(id: u64) -> PropValue {
    let (id1, id2) = split_item_id(id);
    PropValue::Struct(vec![PropValue::UInt32(id1), PropValue::UInt32(id2)])
}

fn add_item(server: &mut BootedServer, conn: u32, class_name: &str, quantity: u32) -> u64 {
    let id = server.gameplay.alloc_item_id();
    let item = server.gameplay.make_item(id, class_name, quantity);
    let spoil = server.gameplay.rules.global_spoiling_time_multiplier;
    let player = server.gameplay.players.get_mut(&conn).expect("joined player");
    player.inventory.add_item(item, spoil);
    player
        .inventory
        .items
        .iter()
        .rev()
        .find(|it| it.class_name == class_name)
        .map(|it| it.id)
        .expect("item added to inventory")
}

fn qty_anywhere(server: &BootedServer, class_name: &str) -> u32 {
    let in_players: u32 = server
        .gameplay
        .players
        .values()
        .flat_map(|p| p.inventory.items.iter())
        .filter(|it| it.class_name == class_name)
        .map(|it| it.quantity)
        .sum();
    let in_containers: u32 = server
        .network
        .as_ref()
        .map(|net| {
            net.live
                .container_inventories
                .values()
                .flat_map(|c| c.inv.items.iter())
                .filter(|it| it.class_name == class_name)
                .map(|it| it.quantity)
                .sum()
        })
        .unwrap_or(0);
    in_players + in_containers
}

fn has_exact_id(server: &BootedServer, item_id: u64) -> bool {
    server.gameplay.players.values().any(|p| {
        p.inventory.items.iter().any(|it| it.id == item_id) || p.inventory.equipped.iter().any(|it| it.id == item_id)
    })
}

fn dispatch_rpc(
    server: &mut BootedServer,
    conn: u32,
    class_name: &str,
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
                    connection_id: conn,
                    actor_guid: NetworkGuid::INVALID,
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

fn set_team_and_pos(server: &mut BootedServer, conn: u32, loc: [f32; 3], yaw: f32, pitch: f32) {
    let p = server.gameplay.players.get_mut(&conn).expect("player");
    p.targeting_team = TRIBE_TEAM;
    p.movement.location.x = loc[0];
    p.movement.location.y = loc[1];
    p.movement.location.z = loc[2];
    p.movement.rotation.yaw = yaw;
    p.movement.rotation.pitch = pitch;
}

fn forge_wire_item_count(server: &BootedServer, forge_actor_guid: NetworkGuid) -> i32 {
    let net = server.network.as_ref().expect("live network");
    let actor = net.udp.net.actors.get(&forge_actor_guid).expect("forge actor");
    let layout = net.udp.net.layouts.get(&actor.class_name).expect("forge layout");
    match layout.get_by_name(&actor.properties, "CurrentItemCount") {
        Some(&PropValue::Int32(n)) => n,
        other => panic!("CurrentItemCount must replicate as Int32, got {other:?}"),
    }
}

fn audit_export(server: &mut BootedServer, label: &str) -> World {
    let bytes = server.debug_export_save_bytes();
    let (world, _) = World::load_save_bytes(&bytes).expect("exported .ark v9 must reparse");
    let report = audit_world_wire_contracts(&world, None);
    eprintln!("soak audit [{label}] {}", report.format_summary());
    assert!(
        report.hard_failures.is_empty(),
        "[{label}] wire_audit hard failures must be 0: {:?}",
        report.hard_failures
    );
    assert_eq!(report.orphan_items, 0, "[{label}] orphan items must be 0");
    assert!(report.objects > 0, "[{label}] reparsed world must hold objects");
    world
}

fn count_class(world: &World, class_name: &str) -> usize {
    world
        .objects()
        .iter_ids()
        .filter(|id| {
            world
                .objects()
                .class_of(*id)
                .map(|c| world.names().resolve(c))
                .as_deref()
                == Some(class_name)
        })
        .count()
}

#[test]
fn four_survivor_soak_forge_combat_ride_save_restore() {
    let wall = Instant::now();
    let dir = temp_dir("soak");
    let save_dir = dir.join("SavedArks");
    std::fs::create_dir_all(&save_dir).unwrap();

    // Seed: tribe Refining Forge (with craft mats) + wild Parasaur 500cm east.
    let mut w = World::new();
    let forge = w.spawn_actor("Forge_C", [100.0, 0.0, 100.0, 0.0, 0.0, 0.0]);
    let forge_inv = w
        .spawn_component(forge, "PrimalInventoryBP_Forge_C", "PrimalInventoryBP_Forge_C1")
        .expect("forge inventory component");
    let n_team = w.names_mut().intern("TargetingTeam");
    let ty_i32 = w.names_mut().intern("IntProperty");
    w.objects_mut().set_property(
        forge,
        ue_archive::tagged::Property {
            name: n_team,
            ty: ty_i32,
            size: 4,
            index: 0,
            tag: ue_archive::tagged::Tag::None,
            value: TRIBE_TEAM.to_le_bytes().to_vec(),
        },
    );
    let mut owner_ref_bytes = Vec::with_capacity(8);
    owner_ref_bytes.extend_from_slice(&0i32.to_le_bytes());
    owner_ref_bytes.extend_from_slice(&(forge_inv.index as i32).to_le_bytes());
    for (cls, qty) in [
        ("PrimalItemResource_Stone_C", 20u32),
        ("PrimalItemResource_Wood_C", 10u32),
        ("PrimalItemResource_Thatch_C", 20u32),
        // Seeded raw-metal stack: live container additions flush quantities
        // onto hydrated world items, so the deposit below merges into this stack.
        ("PrimalItemResource_Metal_C", 5u32),
    ] {
        let item_oid = w.spawn_actor(cls, [100.0, 0.0, 100.0, 0.0, 0.0, 0.0]);
        w.objects_mut().set_outer(item_oid, forge_inv);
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
    let para = w.spawn_actor("Para_Character_BP_C", [500.0, 0.0, 100.0, 0.0, 180.0, 0.0]);
    let _para_inv = w
        .spawn_component(para, "PrimalInventoryComponent", "MyInventoryComponent")
        .expect("para inventory");
    let _para_status = w
        .spawn_component(
            para,
            "DinoCharacterStatusComponent_BP_Para_C",
            "DinoCharacterStatus_BP_Para_C1",
        )
        .expect("para status");

    let save_file = save_dir.join("TheIsland.ark");
    std::fs::write(&save_file, w.export_save_bytes()).unwrap();
    let (game_port, query_port, rcon_port) = (free_udp_port(), free_udp_port(), free_tcp_port());
    let args = vec![
        "TheIsland?listen?TamingSpeedMultiplier=15.0".to_string(),
        format!("-Port={game_port}"),
        format!("-QueryPort={query_port}"),
        format!("-RCONPort={rcon_port}"),
        "--bind".into(),
        "127.0.0.1".into(),
        "--save-file".into(),
        save_file.to_string_lossy().into_owned(),
        "--save-out".into(),
        save_dir.join("out.ark").to_string_lossy().into_owned(),
        "--steam-id".into(),
        SERVER_STEAM_ID.to_string(),
        "--tick-hz".into(),
        "30".into(),
        "--no-physics-submaps".into(),
        // Headless in-process clients present no Steam ticket: explicit
        // Goldberg opt-in (secure Steam-auth default otherwise).
        "--no-steam-auth".into(),
    ];
    let cfg = LaunchConfig::parse_args(args).expect("parse launch config");
    assert!(cfg.no_steam_auth, "explicit --no-steam-auth opt-in for headless clients");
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
        assert!(
            rep.container_inventories >= 1,
            "forge must hydrate as container: {rep:?}"
        );
        assert!(rep.dinos >= 1, "wild Para must hydrate: {rep:?}");
    }

    // --- 4 simultaneous survivors, one tribe ---------------------------------
    for (conn, steam, name) in [
        (CONN_A, STEAM_A, "SoakA"),
        (CONN_B, STEAM_B, "SoakB"),
        (CONN_C, STEAM_C, "SoakC"),
        (CONN_D, STEAM_D, "SoakD"),
    ] {
        server.debug_join_player(conn, steam, name).expect("join player");
    }
    set_team_and_pos(&mut server, CONN_A, [0.0, 0.0, 100.0], 0.0, 0.0);
    set_team_and_pos(&mut server, CONN_B, [0.0, 0.0, 100.0], 0.0, -8.0);
    set_team_and_pos(&mut server, CONN_C, [-200.0, 100.0, 100.0], 0.0, -8.0);
    set_team_and_pos(&mut server, CONN_D, [-200.0, -100.0, 100.0], 0.0, -8.0);
    if let Some(p) = server.gameplay.players.get_mut(&CONN_B) {
        p.saved_engram_items
            .push(ark_server::gameplay_world::SavedEngram {
                class: "PrimalItem_WeaponStonePick_C".into(), id: CRAFTED_PICK_ID, ..Default::default()
            });
    }
    if let Some(net) = server.network.as_mut() {
        net.blueprint_archetypes
            .insert("Para_Character_BP_C".into(), net.archetype_dino);
        net.blueprint_archetypes
            .insert("Forge_C".into(), net.archetype_structure);
        net.sync_nearby_world_actors(&server.world, &server.gameplay);
    }

    let (forge_actor_guid, forge_inv_guid, forge_inv_oid, para_oid, para_guid, para_inv_guid, para_inv_oid) = {
        let net = server.network.as_ref().expect("live network");
        let (&f_oid, &f_guid) = net
            .world_to_net_guid
            .iter()
            .find(|&(&oid, _)| {
                server
                    .world
                    .objects()
                    .class_of(oid)
                    .map(|c| server.world.names().resolve(c))
                    .as_deref()
                    == Some("Forge_C")
            })
            .expect("Forge_C replicated");
        let f_inv_guid = *net.world_to_inv_guid.get(&f_oid).expect("forge inv guid");
        let f_inv_oid = *net.inv_guid_to_world.get(&f_inv_guid).expect("forge inv oid");
        let (&p_oid, &p_guid) = net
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
            .expect("Para replicated");
        let p_inv_guid = *net.world_to_inv_guid.get(&p_oid).expect("para inv guid");
        let p_inv_oid = *net.inv_guid_to_world.get(&p_inv_guid).expect("para inv oid");
        (f_guid, f_inv_guid, f_inv_oid, p_oid, p_guid, p_inv_guid, p_inv_oid)
    };

    // --- Gear: A deposits the 155.4% Apprentice Crossbow + raw metal --------
    let xbow_a_id = add_item(&mut server, CONN_A, "PrimalItem_WeaponCrossbow_C", 1);
    let metal_id = add_item(&mut server, CONN_A, "PrimalItemResource_Metal_C", 20);
    if let Some(p) = server.gameplay.players.get_mut(&CONN_A) {
        if let Some(it) = p.inventory.items.iter_mut().find(|i| i.id == xbow_a_id) {
            it.stat_values[ark_gameplay::inventory::ItemStat::WeaponDamagePercent.index()] = 5540;
        }
    }
    let tranq_b = add_item(&mut server, CONN_B, "PrimalItemAmmo_ArrowTranq_C", 20);
    let berry_b = add_item(&mut server, CONN_B, "PrimalItemConsumable_Berry_Mejoberry_C", 20);
    let saddle_b = add_item(&mut server, CONN_B, "PrimalItemArmor_ParaSaddle_C", 1);
    let xbow_c_id = add_item(&mut server, CONN_C, "PrimalItem_WeaponCrossbow_C", 1);
    let _tranq_c = add_item(&mut server, CONN_C, "PrimalItemAmmo_ArrowTranq_C", 10);
    let xbow_d_id = add_item(&mut server, CONN_D, "PrimalItem_WeaponCrossbow_C", 1);
    let _tranq_d = add_item(&mut server, CONN_D, "PrimalItemAmmo_ArrowTranq_C", 10);

    let mut now = 2.0f64;
    dispatch_rpc(
        &mut server,
        CONN_A,
        "ShooterPlayerController",
        "ServerTransferToRemoteInventory",
        vec![
            PropValue::Object(forge_inv_guid),
            item_id_struct(xbow_a_id),
            PropValue::Bool(false),
            PropValue::Int32(1),
        ],
        now,
    );
    dispatch_rpc(
        &mut server,
        CONN_A,
        "ShooterPlayerController",
        "ServerTransferToRemoteInventory",
        vec![
            PropValue::Object(forge_inv_guid),
            item_id_struct(metal_id),
            PropValue::Bool(false),
            PropValue::Int32(20),
        ],
        now,
    );
    // Destination inventories allocate their own ItemNetID on transfer (stock
    // per-inventory NetIDs), so conservation is tracked per-hop: read the
    // forge-side ID of A's deposited crossbow and use exactly that to withdraw.
    let xbow_forge_id = {
        let net = server.network.as_ref().unwrap();
        let items = &net.live.container_inventories[&forge_inv_oid].inv.items;
        let forge_xbow = items
            .iter()
            .find(|i| i.class_name == "PrimalItem_WeaponCrossbow_C" && i.quantity == 1)
            .expect("forge holds A's deposited crossbow");
        assert_eq!(
            forge_xbow.stat_values[ark_gameplay::inventory::ItemStat::WeaponDamagePercent.index()],
            5540,
            "155.4% stat survives the deposit hop"
        );
        assert_eq!(
            items
                .iter()
                .filter(|i| i.class_name == "PrimalItemResource_Metal_C")
                .map(|i| i.quantity)
                .sum::<u32>(),
            25,
            "seeded 5 + deposited 20 merge in the forge"
        );
        assert_eq!(
            forge_wire_item_count(&server, forge_actor_guid),
            items.len() as i32,
            "CurrentItemCount accurate for both sides"
        );
        forge_xbow.id
    };
    assert_eq!(
        qty_anywhere(&server, "PrimalItem_WeaponCrossbow_C"),
        3,
        "3 crossbows total (A-deposit + C + D), zero dupes/vanishings"
    );
    assert_eq!(qty_anywhere(&server, "PrimalItemResource_Metal_C"), 25);

    // --- B withdraws the exact crossbow and crafts inside the shared forge --
    dispatch_rpc(
        &mut server,
        CONN_B,
        "ShooterPlayerController",
        "ServerTransferFromRemoteInventory",
        vec![
            PropValue::Object(forge_inv_guid),
            item_id_struct(xbow_forge_id),
            PropValue::Int32(1),
            PropValue::Int32(-1),
            PropValue::Bool(false),
        ],
        now,
    );
    let xbow_b_id = {
        let b = server.gameplay.players[&CONN_B]
            .inventory
            .items
            .iter()
            .find(|i| i.class_name == "PrimalItem_WeaponCrossbow_C" && i.quantity == 1)
            .expect("B withdrew A's crossbow from the forge");
        assert_eq!(
            b.stat_values[ark_gameplay::inventory::ItemStat::WeaponDamagePercent.index()],
            5540,
            "155.4% stat preserved across forge round-trip"
        );
        let net = server.network.as_ref().unwrap();
        let items = &net.live.container_inventories[&forge_inv_oid].inv.items;
        assert!(
            !items.iter().any(|i| i.id == xbow_forge_id),
            "crossbow left the forge exactly once"
        );
        assert_eq!(forge_wire_item_count(&server, forge_actor_guid), items.len() as i32);
        b.id
    };
    let stone_before = qty_anywhere(&server, "PrimalItemResource_Stone_C");
    dispatch_rpc(
        &mut server,
        CONN_B,
        "ShooterPlayerController",
        "ServerCraftItem",
        vec![PropValue::Object(forge_inv_guid), item_id_struct(CRAFTED_PICK_ID)],
        now,
    );
    {
        let net = server.network.as_ref().unwrap();
        let items = &net.live.container_inventories[&forge_inv_oid].inv.items;
        assert!(
            items.iter().any(|i| i.class_name == "PrimalItem_WeaponStonePick_C"),
            "remote craft inside shared forge produced the pick: {items:?}"
        );
        assert_eq!(forge_wire_item_count(&server, forge_actor_guid), items.len() as i32);
    }
    assert!(
        qty_anywhere(&server, "PrimalItemResource_Stone_C") < stone_before,
        "craft consumed forge stone"
    );
    assert_eq!(
        qty_anywhere(&server, "PrimalItemResource_Metal_C"),
        25,
        "metal untouched by craft"
    );
    assert_eq!(qty_anywhere(&server, "PrimalItem_WeaponCrossbow_C"), 3);

    // B withdraws the forged pick into his own inventory (player-persist path).
    let pick_forge_id = {
        let net = server.network.as_ref().unwrap();
        net.live.container_inventories[&forge_inv_oid]
            .inv
            .items
            .iter()
            .find(|i| i.class_name == "PrimalItem_WeaponStonePick_C")
            .expect("crafted pick in forge")
            .id
    };
    dispatch_rpc(
        &mut server,
        CONN_B,
        "ShooterPlayerController",
        "ServerTransferFromRemoteInventory",
        vec![
            PropValue::Object(forge_inv_guid),
            item_id_struct(pick_forge_id),
            PropValue::Int32(1),
            PropValue::Int32(-1),
            PropValue::Bool(false),
        ],
        now,
    );
    assert!(
        server.gameplay.players[&CONN_B]
            .inventory
            .items
            .iter()
            .any(|i| i.class_name == "PrimalItem_WeaponStonePick_C"),
        "B withdrew the forged pick"
    );
    assert_eq!(
        qty_anywhere(&server, "PrimalItem_WeaponStonePick_C"),
        1,
        "exactly one forged pick exists"
    );

    assert_ne!(xbow_c_id, xbow_d_id, "different survivors must retain distinct weapon IDs");
    assert_ne!(xbow_b_id, xbow_c_id);
    assert_ne!(xbow_b_id, xbow_d_id);
    // --- Concurrent combat: C and D fire on the wild Para, B finishes KO ----
    for (conn, xbow) in [(CONN_B, xbow_b_id), (CONN_C, xbow_c_id), (CONN_D, xbow_d_id)] {
        if let Some(p) = server.gameplay.players.get_mut(&conn) {
            p.equipped_item_id = Some(xbow);
        }
    }
    let hp_before: Vec<f32> = [CONN_A, CONN_B, CONN_C, CONN_D]
        .iter()
        .map(|c| server.gameplay.players[c].status.current_values[0])
        .collect();
    let mut shots_fired: u32 = 0;
    let fire = |server: &mut BootedServer, conn: u32, now: &mut f64, shots: &mut u32| {
        dispatch_rpc(server, conn, "ShooterWeapon", "ServerStartFire", Vec::new(), *now);
        let p = &server.gameplay.players[&conn].movement;
        let (loc, yaw, pitch) = (p.location, p.rotation.yaw.to_radians(), p.rotation.pitch.to_radians());
        use ark_server_net::bitstream::Vec3;
        dispatch_rpc(server, conn, "ShooterWeapon_Projectile", "ServerFireProjectile", vec![
            PropValue::Vector(Vec3::new(loc.x, loc.y, loc.z + 100.0)),
            PropValue::Vector(Vec3::new(pitch.cos()*yaw.cos(), pitch.cos()*yaw.sin(), pitch.sin())),
        ], *now);
        *shots += 1;
        for _ in 0..35 {
            *now += 0.05;
            server.debug_step_combat_and_taming(0.05, *now, false);
        }
        *now += 1.5;
        server.debug_step_combat_and_taming(1.5, *now, false);
    };
    fire(&mut server, CONN_C, &mut now, &mut shots_fired);
    fire(&mut server, CONN_D, &mut now, &mut shots_fired);
    for _ in 0..4 {
        fire(&mut server, CONN_B, &mut now, &mut shots_fired);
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
        server
            .world
            .objects()
            .get_bool(para_oid, server.world.names(), "bIsSleeping"),
        Some(true),
        "concurrent tranq fire knocked out the wild Para after {shots_fired} shots"
    );
    {
        let net = server.network.as_ref().unwrap();
        let actor = net.udp.net.actors.get(&para_guid).expect("para actor");
        let layout = net.udp.net.layouts.get(&actor.class_name).expect("para layout");
        assert_eq!(
            layout.get_by_name(&actor.properties, "bIsSleeping"),
            Some(&PropValue::Bool(true))
        );
    }
    for (idx, conn) in [CONN_A, CONN_B, CONN_C, CONN_D].iter().enumerate() {
        assert_eq!(
            server.gameplay.players[conn].status.current_values[0], hp_before[idx],
            "conn {conn} must never self-hit or friendly-fire itself during the KO volley"
        );
    }

    // --- Feed/tame, saddle, mount ---------------------------------------------
    dispatch_rpc(
        &mut server,
        CONN_B,
        "ShooterPlayerController",
        "ServerTransferToRemoteInventory",
        vec![
            PropValue::Object(para_inv_guid),
            item_id_struct(berry_b),
            PropValue::Bool(false),
            PropValue::Int32(10),
        ],
        now,
    );
    for _ in 0..6 {
        now += 1.0;
        server.debug_step_combat_and_taming(1.0, now, true);
        if server.gameplay.dino_stubs[&para_oid].is_tamed {
            break;
        }
    }
    assert!(
        server.gameplay.dino_stubs[&para_oid].is_tamed,
        "Para tamed from berries in its inventory"
    );
    assert_eq!(
        server
            .world
            .objects()
            .get_bool(para_oid, server.world.names(), "bIsSleeping"),
        Some(false)
    );

    dispatch_rpc(
        &mut server,
        CONN_B,
        "ShooterPlayerController",
        "ServerTransferToRemoteInventory",
        vec![
            PropValue::Object(para_inv_guid),
            item_id_struct(saddle_b),
            PropValue::Bool(true),
            PropValue::Int32(1),
        ],
        now,
    );
    {
        let net = server.network.as_ref().unwrap();
        assert!(
            net.live.container_inventories[&para_inv_oid]
                .inv
                .equipped
                .iter()
                .any(|it| it.class_name == "PrimalItemArmor_ParaSaddle_C"),
            "saddle equipped on Para"
        );
    }
    // Stock CanRide gates on AllowRidingMaxDistance (100 cm ctor default):
    // B must stand next to the Para (spawned 250 cm east) to mount.
    server.gameplay.players.get_mut(&CONN_B).unwrap().movement.location.x = 450.0;
    dispatch_rpc(
        &mut server,
        CONN_B,
        "ShooterPlayerController",
        "ServerMultiUse",
        vec![PropValue::Object(para_guid), PropValue::Int32(100)],
        now,
    );
    assert_eq!(
        server.gameplay.players[&CONN_B].mounted_dino,
        Some(para_oid),
        "B mounted the Para"
    );

    // --- 320-tick concurrent-movement soak with mid-soak save audit -----------
    let baseline_actors = server.network.as_ref().unwrap().udp.net.actors.len();
    let baseline_containers = server.network.as_ref().unwrap().live.container_inventories.len();
    let c_start = (
        server.gameplay.players[&CONN_C].movement.location.x,
        server.gameplay.players[&CONN_C].movement.location.y,
    );
    let d_start = (
        server.gameplay.players[&CONN_D].movement.location.x,
        server.gameplay.players[&CONN_D].movement.location.y,
    );
    let soak_start = Instant::now();
    let mut tick_ms_total = 0.0f64;
    const SOAK_TICKS: u32 = 320;
    for tick in 0..SOAK_TICKS {
        // Concurrent movement: A paces by the forge, C/D patrol, B rides east.
        let t = tick as f32;
        if let Some(p) = server.gameplay.players.get_mut(&CONN_A) {
            p.movement.location.x = (t * 0.02).sin() * 50.0;
            p.movement.location.y = (t * 0.013).cos() * 30.0;
        }
        if let Some(p) = server.gameplay.players.get_mut(&CONN_C) {
            p.movement.location.x = -200.0 + t * 0.7;
            p.movement.location.y = 100.0 + (t * 0.05).sin() * 40.0;
        }
        if let Some(p) = server.gameplay.players.get_mut(&CONN_D) {
            p.movement.location.x = -200.0 + t * 0.6;
            p.movement.location.y = -100.0 + (t * 0.04).cos() * 40.0;
        }
        if let Some(p) = server.gameplay.players.get_mut(&CONN_B) {
            p.movement.location.x += 2.0; // riding east under B
        }
        let step_started = Instant::now();
        now += 0.05;
        server.debug_step_combat_and_taming(0.05, now, tick % 20 == 0);
        tick_ms_total += step_started.elapsed().as_secs_f64() * 1000.0;
        if tick == 159 {
            let mid = audit_export(&mut server, "mid-soak tick 160");
            assert_eq!(count_class(&mid, "Forge_C"), 1, "forge survives mid-soak save");
            assert_eq!(
                count_class(&mid, "Para_Character_BP_C"),
                1,
                "tamed Para survives mid-soak save"
            );
            assert_eq!(
                count_class(&mid, "PrimalItem_WeaponCrossbow_C"),
                3,
                "all 3 crossbows persist mid-soak (one per shooter), zero dupes/vanishings"
            );
        }
    }
    let soak_ms = soak_start.elapsed().as_secs_f64() * 1000.0;
    let mean_tick_ms = tick_ms_total / SOAK_TICKS as f64;
    eprintln!(
        "soak metrics: ticks={SOAK_TICKS} shots_fired={shots_fired} step_mean_ms={mean_tick_ms:.3} soak_loop_ms={soak_ms:.1} actors_baseline={baseline_actors}"
    );
    assert_eq!(
        server.gameplay.players[&CONN_B].mounted_dino,
        Some(para_oid),
        "B still mounted after 320 ticks"
    );
    let net = server.network.as_ref().unwrap();
    assert_eq!(
        net.udp.net.actors.len(),
        baseline_actors,
        "no actor leak across {SOAK_TICKS} ticks (baseline {baseline_actors} -> {})",
        net.udp.net.actors.len()
    );
    assert_eq!(
        net.live.container_inventories.len(),
        baseline_containers,
        "no container leak"
    );
    assert!(mean_tick_ms < 50.0, "bounded tick time: mean step {mean_tick_ms:.3} ms");
    // Report timings above separately from correctness under parallel test load.
    let c_end = (
        server.gameplay.players[&CONN_C].movement.location.x,
        server.gameplay.players[&CONN_C].movement.location.y,
    );
    let d_end = (
        server.gameplay.players[&CONN_D].movement.location.x,
        server.gameplay.players[&CONN_D].movement.location.y,
    );
    assert!(c_end != c_start, "C moved concurrently ({c_start:?} -> {c_end:?})");
    assert!(d_end != d_start, "D moved concurrently ({d_start:?} -> {d_end:?})");

    // --- Dismount + post-soak save/restore ------------------------------------
    dispatch_rpc(
        &mut server,
        CONN_B,
        "PrimalDinoCharacter",
        "ServerClearRider",
        Vec::new(),
        now,
    );
    assert_eq!(
        server.gameplay.players[&CONN_B].mounted_dino, None,
        "B dismounted cleanly"
    );
    {
        let net = server.network.as_ref().unwrap();
        let g = net.player_guids[&CONN_B];
        let pc_actor = net.udp.net.actors.get(&g.player_controller).unwrap();
        let pc_layout = net.udp.net.layouts.get(&pc_actor.class_name).unwrap();
        assert_eq!(
            pc_layout.get_by_name(&pc_actor.properties, "Pawn"),
            Some(&PropValue::Object(g.character))
        );
    }

    let reparsed = audit_export(&mut server, "post-soak");
    assert_eq!(count_class(&reparsed, "Forge_C"), 1);
    assert_eq!(count_class(&reparsed, "Para_Character_BP_C"), 1);
    assert_eq!(
        count_class(&reparsed, "PrimalItem_WeaponCrossbow_C"),
        3,
        "post-soak crossbow conservation in .ark"
    );
    assert_eq!(
        count_class(&reparsed, "PrimalItemResource_Metal_C"),
        1,
        "raw metal stack persists in forge; metal-ish classes: {:?}",
        reparsed
            .objects()
            .iter_ids()
            .filter_map(|id| reparsed.objects().class_of(id).map(|c| reparsed.names().resolve(c)))
            .filter(|n| n.contains("Metal"))
            .collect::<Vec<_>>()
    );
    assert_eq!(
        count_class(&reparsed, "PrimalItem_WeaponStonePick_C"),
        1,
        "forge-crafted pick persists"
    );

    let mut hydrated = GameplayWorld::new(ServerRules::default());
    let mut reparsed_mut = reparsed;
    let report = hydrated.hydrate_from_world(&mut reparsed_mut, 15.0);
    assert!(
        report.structures_hydrated >= 1,
        "reparsed .ark hydrates the forge: {report:?}"
    );

    // Final in-memory conservation: every survivor's gear intact, all alive.
    assert_eq!(qty_anywhere(&server, "PrimalItem_WeaponCrossbow_C"), 3);
    assert_eq!(qty_anywhere(&server, "PrimalItemResource_Metal_C"), 25);
    assert_eq!(qty_anywhere(&server, "PrimalItem_WeaponStonePick_C"), 1);
    assert!(
        has_exact_id(&server, xbow_c_id) && has_exact_id(&server, xbow_d_id),
        "C and D crossbows survive the whole soak in their owners' inventories"
    );
    {
        // B's crossbow went A -> forge -> B: exactly one 155.4% crossbow, owned by B.
        let b_xbows: Vec<_> = server.gameplay.players[&CONN_B]
            .inventory
            .items
            .iter()
            .filter(|i| i.class_name == "PrimalItem_WeaponCrossbow_C")
            .collect();
        assert_eq!(b_xbows.len(), 1, "B holds exactly one crossbow post-soak");
        assert_eq!(
            b_xbows[0].stat_values[ark_gameplay::inventory::ItemStat::WeaponDamagePercent.index()],
            5540
        );
        // ItemNetIDs are per-inventory (stock): each shooter holds exactly one
        // crossbow in his own inventory, never two.
        for conn in [CONN_B, CONN_C, CONN_D] {
            let n = server.gameplay.players[&conn]
                .inventory
                .items
                .iter()
                .filter(|i| i.class_name == "PrimalItem_WeaponCrossbow_C")
                .count();
            assert_eq!(n, 1, "conn {conn} holds exactly one crossbow");
        }
    }
    assert!(has_exact_id(&server, tranq_b), "B tranq stack survives");
    for conn in [CONN_A, CONN_B, CONN_C, CONN_D] {
        assert!(
            server.gameplay.players[&conn].status.current_values[0] > 0.0,
            "conn {conn} alive post-soak"
        );
    }
    // Per-inventory ItemNetID uniqueness (IDs are scoped to one inventory).
    for conn in [CONN_A, CONN_B, CONN_C, CONN_D] {
        let p = &server.gameplay.players[&conn];
        let mut seen = std::collections::HashSet::new();
        for it in p.inventory.items.iter().chain(p.inventory.equipped.iter()) {
            assert!(seen.insert(it.id), "conn {conn} has duplicate ItemNetID {}", it.id);
        }
    }

    eprintln!(
        "soak PASS ticks={SOAK_TICKS} shots={shots_fired} mean_step_ms={mean_tick_ms:.3} wall_s={:.2}",
        wall.elapsed().as_secs_f64()
    );
    if let Some(net) = server.network.as_mut() {
        net.shutdown();
    }
    let _ = std::fs::remove_dir_all(&dir);
}

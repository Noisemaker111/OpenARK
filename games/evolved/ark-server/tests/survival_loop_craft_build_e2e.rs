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
use std::net::{TcpListener, UdpSocket};
use std::path::PathBuf;

const CONN: u32 = 1;
const STEAM_ID: u64 = 76561198000015201;

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "openark_survival_loop_{tag}_{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn free_udp_port() -> u16 {
    UdpSocket::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn free_tcp_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn boot_server(tag: &str) -> BootedServer {
    let dir = temp_dir(tag);
    let save_dir = dir.join("save");
    std::fs::create_dir_all(&save_dir).unwrap();
    let save_file = save_dir.join("TheIsland.ark");
    std::fs::write(&save_file, World::new().export_save_bytes()).unwrap();
    let (game_port, query_port, rcon_port) =
        (free_udp_port(), free_udp_port(), free_tcp_port());
    let args = vec![
        "TheIsland?listen".to_string(),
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
        "90200014600000001".into(),
        "--tick-hz".into(),
        "30".into(),
        "--no-physics-submaps".into(),
    ];
    let cfg = LaunchConfig::parse_args(args).expect("parse launch config");
    let mut server = BootedServer::boot(cfg).expect("boot server");
    server
        .debug_join_player(CONN, STEAM_ID, "SurvivalLoopTester")
        .expect("join player");
    server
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
    let handled = {
        let net = server.network.as_mut().expect("live network");
        net.udp
            .net
            .rpc_router
            .dispatch(
                class_name,
                &RpcContext {
                    connection_id: CONN,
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
        .debug_drain_rpcs(1.0)
        .unwrap_or_else(|e| panic!("process {class_name}::{rpc_name}: {e}"));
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

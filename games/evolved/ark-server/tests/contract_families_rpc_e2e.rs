//! Stage 153 Track 3 E2E proof: every ported `Server*` RPC across the five
//! contract families (`rpc_combat.rs`, `rpc_dinos_cluster.rs`, `rpc_inventory.rs`,
//! `rpc_structures.rs`, `rpc_tribe_social.rs`) is driven through the real wire
//! entry point (`LiveDispatchers::handle_stock_rpc`, the same function the
//! runtime `StockServerRpc` arm calls) with positional `gen_layouts` args.
//!
//! Each flow asserts:
//! - real authoritative state mutation (dispatcher fields / world tables),
//! - typed outbound events queued for wire emission,
//! - zero parse/dispatch rejections (`rejection_log` stays empty),
//! - all 114 target RPC names were actually handled.

use ark_gameplay::combat_full::ExplosiveDef;
use ark_gameplay::dinos_breeding_cluster::{DinoRecord, Sex};
use ark_gameplay::inventory::{ContainerSpoilPreset, PrimalItem};
use ark_gameplay::inventory_ops::FullInventory;
use ark_gameplay::structures::{Structure, StructureMaterial};
use ark_gameplay::structures_full::{Bed, BedKind};
use ark_gameplay::Vec3 as GameVec3;
use ark_server::net_bridge::LiveDispatchers;
use ark_server::rpc_combat::PlacedCharge;
use ark_server_net::bitstream::Vec3 as NetVec3;
use ark_server_net::netguid::NetworkGuid;
use ark_server_net::replayout::PropValue;
use ark_world::store::ObjectId;

const ADMIN_PW: &str = "adminpw";

const COMBAT_RPCS: [&str; 23] = [
    "ServerFireProjectile",
    "ServerFireProjectileEx",
    "ServerHit",
    "ServerPreFire",
    "ServerNotifyShotOrigin",
    "ServerToggleAccessory",
    "ServerCancelActivation",
    "ServerSwitchAmmoType",
    "ServerSetTargeting",
    "ServerSetPullString",
    "ServerDetonateExplosives",
    "ServerBeginShootFX",
    "ServerTickShootFX",
    "ServerStopShootFX",
    "ServerStartReload",
    "ServerNotifyShot",
    "ServerStopWeaponFire",
    "ServerStopWeaponAltFire",
    "ServerActivateWeapon",
    "ServerSetCharging",
    "ServerRequestToggleWeapon",
    "ServerGiveDefaultWeapon",
    "ServerClearSwitchingWeapon",
];

const DINO_RPCS: [&str; 22] = [
    "ServerToClientsPlayAttackAnimation",
    "ServerUpdateAttackTargets",
    "ServerRequestToggleFlight",
    "ServerInterruptLanding",
    "ServerFinishedLanding",
    "ServerRequestWaterSurfaceJump",
    "ServerTryPoop",
    "ServerRequestBraking",
    "ServerCaptureDermis",
    "ServerRequestDrag",
    "ServerClearRider",
    "ServerRequestAttack",
    "ServerToggleCharging",
    "ServerSetRiderMountedWeaponRotation",
    "ServerDinoOrder",
    "ServerLaunchMountedDino",
    "ServerPrepareMountedDinoForLaunch",
    "ServerRemovePassenger",
    "ServerRequestDinoCharStats",
    "ServerRequestDinoAncestors",
    "ServerRequestTamingInfoList",
    "ServerRequestRemoveDinoFromTamingListByID",
];

const INVENTORY_RPCS: [&str; 15] = [
    "ServerRemovePawnItem",
    "ServerRequestConsumeFuel",
    "ServerSetColorizeRegion",
    "ServerSetItemBalloonLocation",
    "ServerCheckDrinkingWater",
    "ServerRequestInventorySwapItems",
    "ServerRequestRemoveWeaponAccessoryOnly",
    "ServerRequestRemoveWeaponClipAmmo",
    "ServerRequestForceInventoryRefresh",
    "ServerSelectedCustomItemAction",
    "ServerSetDefaultItemSlotClass",
    "ServerAddItemFromArkInventory",
    "ServerAddItemToArkInventory",
    "ServerLoadArkInventoryItems",
    "ServerAsyncLoadArkInventoryItems",
];

const STRUCTURE_RPCS: [&str; 12] = [
    "ServerNotifyEditText",
    "ServerNetEndClimbingLadder",
    "ServerReleaseClimbingAnchor",
    "ServerRequestClimbMove",
    "ServerPerformTurn",
    "ServerSetClimbingLeftArm",
    "ServerVerifyStructurePlacementItemData",
    "ServerRequestStructuresPlacedOnFloor",
    "ServerRequestFastTravelToPoint",
    "ServerSeatingStructureAction",
    "ServerReleaseSeatingStructure",
    "ServerRequestPlaceStructure",
];

const SOCIAL_RPCS: [&str; 42] = [
    "ServerRestartPlayer",
    "ServerChangeName",
    "ServerCheckUnfreeze",
    "ServerJumpOutOfWater",
    "ServerGetOriginalHairColor",
    "ServerUnlockPerMapExplorerNote",
    "ServerSendDirectMessage",
    "ServerListPlayers",
    "ServerKickPlayer",
    "ServerBanPlayer",
    "ServerUnbanPlayer",
    "ServerAllowPlayerToJoinNoCheck",
    "ServerDisallowPlayerToJoinNoCheck",
    "ServerGetAllPlayerNamesAndLocations",
    "ServerGetAlivePlayerConnectedData",
    "ServerGetPlayerConnectedData",
    "ServerGetServerOptions",
    "ServerGetPlayerBannedData",
    "ServerGetPlayerWhiteListedData",
    "ServerStopSpectating",
    "ServerCycleSpectator",
    "ServerSpectateToPlayerByID",
    "ServerSetSpectatorLocation",
    "ServerRecieveSpectatorLocationAndRotation",
    "ServerViewNextPlayer",
    "ServerViewPrevPlayer",
    "ServerViewSelf",
    "ServerCamera",
    "ServerVerifyViewTarget",
    "ServerCheckClientPossession",
    "ServerUpdateState",
    "ServerUpdateLevelVisibility",
    "ServerPause",
    "Server_Ping",
    "Server_RespondToPing",
    "ServerMutePlayer",
    "ServerUnmutePlayer",
    "ServerSetIsVoiceActive",
    "ServerUpdateCurrentVoiceModeAsUInt32",
    "ServerDeclareTribeWar",
    "ServerAcceptTribeWar",
    "ServerRejectTribeWar",
];

fn vec3(x: f32, y: f32, z: f32) -> PropValue {
    PropValue::Vector(NetVec3::new(x, y, z))
}

fn gov_struct() -> PropValue {
    PropValue::Struct(vec![
        PropValue::Int32(0),
        PropValue::Int32(0),
        PropValue::Int32(0),
        PropValue::Int32(0),
        PropValue::Int32(0),
    ])
}

fn outbound_texts(live: &LiveDispatchers) -> Vec<String> {
    live.outbound
        .iter()
        .map(|(_, e)| match e {
            ark_server::live_world_sync::OutboundClientEvent::BpNotification(t) => t.clone(),
            other => other.describe(),
        })
        .collect()
}

fn assert_all_handled(live: &LiveDispatchers, names: &[&str]) {
    for name in names {
        let count = live.handled_counts.get(*name).copied().unwrap_or(0);
        assert!(count >= 1, "{name} was not routed through handle_stock_rpc");
    }
    assert!(
        live.rejection_log.is_empty(),
        "unexpected parse/dispatch rejections: {:?}",
        live.rejection_log
    );
}

fn call(live: &mut LiveDispatchers, conn: u32, name: &str, args: &[PropValue], now: f64) -> u64 {
    let n = live.handle_stock_rpc(conn, name, args, now);
    assert!(n >= 1, "{name} produced no events");
    n
}

#[test]
fn contract_family_1_combat_weapon_surface() {
    let mut live = LiveDispatchers::new();
    live.combat.charges.push(PlacedCharge {
        id: 77,
        owner: 1,
        pos: ark_gameplay::Vec3::new(10.0, 20.0, 30.0),
        def: ExplosiveDef::c4(),
    });

    call(&mut live, 1, "ServerFireProjectile", &[vec3(0.0, 0.0, 100.0), vec3(1.0, 0.0, 0.0)], 1.0);
    assert_eq!(live.combat.projectiles.len(), 1);

    call(
        &mut live,
        1,
        "ServerFireProjectileEx",
        &[vec3(0.0, 0.0, 100.0), vec3(0.0, 1.0, 0.0), PropValue::Float(500.0), PropValue::Int32(7)],
        10.0,
    );
    assert_eq!(live.combat.projectiles.len(), 2);
    let contract = live.combat.weapon_contracts.get(&1).unwrap();
    assert_eq!(contract.last_projectile_speed, Some(500.0));
    assert_eq!(contract.last_projectile_seed, Some(7));
    let _ = contract;

    call(&mut live, 1, "ServerHit", &[], 11.0);
    assert_eq!(live.combat.weapon_contracts[&1].hit_ticks, 1);

    call(&mut live, 1, "ServerPreFire", &[vec3(1.0, 2.0, 3.0), vec3(4.0, 5.0, 6.0)], 12.0);
    assert_eq!(live.combat.weapon_contracts[&1].pre_fire, Some(([1.0, 2.0, 3.0], [4.0, 5.0, 6.0])));

    call(
        &mut live,
        1,
        "ServerNotifyShotOrigin",
        &[
            vec3(0.0, 0.0, 50.0),
            PropValue::Array(vec![PropValue::UInt32(1)]),
            PropValue::Array(vec![PropValue::UInt32(1), PropValue::UInt32(2)]),
        ],
        13.0,
    );
    assert_eq!(live.combat.weapon_contracts[&1].last_shot_origin, Some([0.0, 0.0, 50.0]));
    assert_eq!(live.combat.weapon_contracts[&1].last_impacts, 1);
    assert_eq!(live.combat.weapon_contracts[&1].last_shoot_dirs, 2);
    assert_eq!(live.combat.weapon_contracts[&1].shots_notified, 1);

    // Other-combat RPC exact-name surface (pre-dispatch).
    call(&mut live, 1, "ServerToggleAccessory", &[], 14.0);
    assert!(live.combat.weapon_contracts[&1].accessory_active);
    call(&mut live, 1, "ServerActivateWeapon", &[PropValue::Bool(true), PropValue::Int32(3)], 14.0);
    assert!(live.combat.weapon_contracts[&1].activated);
    assert_eq!(live.combat.weapon_contracts[&1].activation_id, 3);
    call(&mut live, 1, "ServerCancelActivation", &[], 14.0);
    assert!(!live.combat.weapon_contracts[&1].activated);
    assert_eq!(live.combat.weapon_contracts[&1].activation_id, 0);
    call(&mut live, 1, "ServerSwitchAmmoType", &[], 14.0);
    assert_eq!(live.combat.weapon_contracts[&1].ammo_type_index, 1);
    call(&mut live, 1, "ServerSetTargeting", &[PropValue::Bool(true)], 14.0);
    assert!(live.combat.weapon_contracts[&1].targeting);
    call(&mut live, 1, "ServerSetPullString", &[PropValue::Bool(true)], 14.0);
    assert!(live.combat.weapon_contracts[&1].pull_string);
    call(&mut live, 1, "ServerSetCharging", &[PropValue::Double(1.5)], 14.0);
    assert!(live.combat.weapon_contracts[&1].charging);
    assert_eq!(live.combat.weapon_contracts[&1].charging_start_time, 1.5);

    call(&mut live, 1, "ServerDetonateExplosives", &[], 15.0);
    assert!(live.combat.charges.is_empty(), "owned C4 detonated and consumed");
    assert_eq!(live.combat.weapon_contracts[&1].detonated_charges, 1);
    assert_eq!(live.combat.weapon_contracts[&1].toggle_weapon_requests, 0);
    call(&mut live, 1, "ServerRequestToggleWeapon", &[], 15.0);
    assert_eq!(live.combat.weapon_contracts[&1].toggle_weapon_requests, 1);
    assert!(!live.combat.weapon_contracts[&1].targeting);
    call(&mut live, 1, "ServerGiveDefaultWeapon", &[], 15.0);
    assert_eq!(live.combat.weapon_contracts[&1].default_weapon_count, 1);
    call(
        &mut live,
        1,
        "ServerClearSwitchingWeapon",
        &[PropValue::Bool(true), PropValue::Bool(true)],
        15.0,
    );
    assert!(live.combat.weapon_contracts[&1].switching_cleared);
    assert_eq!(live.combat.weapon_contracts[&1].switching_next_weapon_requests, 1);

    call(&mut live, 1, "ServerStopWeaponFire", &[], 15.0);
    call(&mut live, 1, "ServerStopWeaponAltFire", &[], 15.0);
    assert!(!live.combat.players[&1].firing);

    call(&mut live, 1, "ServerBeginShootFX", &[], 16.0);
    assert!(live.combat.weapon_contracts[&1].shoot_fx_active);
    call(&mut live, 1, "ServerTickShootFX", &[], 16.0);
    assert_eq!(live.combat.weapon_contracts[&1].shoot_fx_ticks, 1);
    call(&mut live, 1, "ServerStopShootFX", &[], 16.0);
    assert!(!live.combat.weapon_contracts[&1].shoot_fx_active);

    call(&mut live, 1, "ServerNotifyShot", &[
        PropValue::Array(vec![PropValue::UInt32(1)]),
        PropValue::Array(vec![PropValue::UInt32(1)]),
    ], 17.0);
    assert_eq!(live.combat.weapon_contracts[&1].shots_notified, 2);

    call(&mut live, 1, "ServerStartReload", &[], 18.0);
    let texts = outbound_texts(&live);
    assert!(
        texts.iter().any(|t| t.contains("ReloadStarted")),
        "reload event missing: {texts:?}"
    );
    assert!(
        texts.iter().any(|t| t.contains("Explosion") || t.contains("C4Detonated")),
        "detonate events missing: {texts:?}"
    );

    assert_all_handled(&live, &COMBAT_RPCS);
}

#[test]
fn contract_family_2_dino_combat_flight_taming() {
    let mut live = LiveDispatchers::new();
    let mut rex = DinoRecord::new(10, "Rex_Character_BP_C", Sex::Female);
    rex.tamed = true;
    rex.owner_player_id = 1;
    rex.tribe_id = 0;
    rex.has_rider = true;
    rex.level = 50;
    live.dinos.dinos.push(rex);
    let mut wild = DinoRecord::new(50, "Trike_Character_BP_C", Sex::Male);
    wild.unconscious = true;
    live.dinos.dinos.push(wild);
    // A second owned dino for DinoOrder target resolution.
    let guid = NetworkGuid(1000);
    let oid = ObjectId { index: 10, generation: 0 };
    live.net_guid_to_world.insert(guid, oid);
    live.dino_world_ids.insert(10, oid);

    call(&mut live, 1, "ServerRequestAttack", &[PropValue::Int32(1)], 1.0);
    assert_eq!(live.dinos.contract_states[&10].last_attack_index, Some(1));
    assert_eq!(live.dinos.dinos.iter().find(|d| d.id == 10).unwrap().attack_target_id, Some(1));

    call(
        &mut live,
        1,
        "ServerToClientsPlayAttackAnimation",
        &[PropValue::Byte(0), PropValue::Byte(1), PropValue::Float(1.0)],
        2.0,
    );
    assert_eq!(live.dinos.contract_states[&10].attack_animation, Some((0, 1, 1.0)));

    call(
        &mut live,
        1,
        "ServerUpdateAttackTargets",
        &[PropValue::Object(guid), vec3(1.0, 2.0, 3.0)],
        3.0,
    );
    assert_eq!(live.dinos.contract_states[&10].attack_location, Some([1.0, 2.0, 3.0]));
    assert_eq!(live.dinos.dinos.iter().find(|d| d.id == 10).unwrap().attack_target_id, Some(10));

    call(
        &mut live,
        1,
        "ServerDinoOrder",
        &[PropValue::Object(guid), PropValue::Byte(2), PropValue::Object(guid)],
        4.0,
    );
    assert_eq!(live.dinos.contract_states[&10].last_order_type, Some(2));
    assert_eq!(
        live.dinos.dinos.iter().find(|d| d.id == 10).unwrap().aggression,
        ark_gameplay::dinos_breeding_cluster::AggressionLevel::Aggressive
    );

    call(&mut live, 1, "ServerRequestToggleFlight", &[], 5.0);
    assert!(live.dinos.contract_states[&10].flying);
    assert!(!live.dinos.dinos.iter().find(|d| d.id == 10).unwrap().landed);
    call(&mut live, 1, "ServerInterruptLanding", &[], 5.0);
    assert!(!live.dinos.contract_states[&10].landing);
    call(&mut live, 1, "ServerFinishedLanding", &[], 6.0);
    assert!(!live.dinos.contract_states[&10].flying);
    assert!(live.dinos.dinos.iter().find(|d| d.id == 10).unwrap().landed);

    call(&mut live, 1, "ServerRequestWaterSurfaceJump", &[], 6.0);
    assert_eq!(live.dinos.contract_states[&10].water_jumps, 1);
    call(&mut live, 1, "ServerTryPoop", &[], 42.0);
    assert_eq!(live.dinos.contract_states[&10].poop_count, 1);
    assert_eq!(live.dinos.contract_states[&10].last_poop_at, 42.0);
    call(&mut live, 1, "ServerToggleCharging", &[], 7.0);
    assert!(live.dinos.contract_states[&10].charging);
    call(&mut live, 1, "ServerRequestBraking", &[PropValue::Bool(true)], 7.0);
    assert!(live.dinos.contract_states[&10].wants_to_brake);

    call(
        &mut live,
        1,
        "ServerPrepareMountedDinoForLaunch",
        &[vec3(1.0, 0.0, 0.0), vec3(0.0, 0.0, 1.0)],
        8.0,
    );
    assert!(live.dinos.contract_states[&10].launch_prepared);
    call(&mut live, 1, "ServerLaunchMountedDino", &[], 9.0);
    assert_eq!(live.dinos.contract_states[&10].launch_count, 1);
    assert!(!live.dinos.contract_states[&10].launch_prepared);

    call(
        &mut live,
        1,
        "ServerSetRiderMountedWeaponRotation",
        &[vec3(10.0, 20.0, 30.0)],
        9.0,
    );
    assert_eq!(live.dinos.contract_states[&10].rider_weapon_rotation, [10.0, 20.0, 30.0]);

    call(&mut live, 1, "ServerRequestDinoCharStats", &[PropValue::Object(guid)], 10.0);
    assert_eq!(live.dinos.contract_states[&10].char_stats_requests, 1);
    call(&mut live, 1, "ServerRequestDinoAncestors", &[PropValue::Object(guid)], 10.0);
    assert_eq!(live.dinos.contract_states[&10].ancestor_requests, 1);

    call(&mut live, 1, "ServerRequestTamingInfoList", &[], 11.0);
    assert_eq!(live.dinos.taming_list, vec![50]);
    assert_eq!(live.dinos.taming_list_requests, vec![1]);
    call(
        &mut live,
        1,
        "ServerRequestRemoveDinoFromTamingListByID",
        &[PropValue::UInt32(50), PropValue::Int32(0)],
        11.0,
    );
    assert!(live.dinos.taming_list.is_empty());
    assert_eq!(live.dinos.removed_from_taming, vec![50]);

    call(&mut live, 1, "ServerCaptureDermis", &[PropValue::Object(guid)], 12.0);
    assert_eq!(live.dinos.contract_states[&10].dermis_captures, 1);
    call(&mut live, 1, "ServerRequestDrag", &[], 12.0);
    assert_eq!(live.dinos.contract_states[&10].drag_requests, 1);

    call(&mut live, 1, "ServerRemovePassenger", &[], 13.0);
    assert!(!live.dinos.dinos.iter().find(|d| d.id == 10).unwrap().has_rider);
    call(&mut live, 1, "ServerClearRider", &[PropValue::Int32(0)], 13.0);
    assert_eq!(live.dinos.contract_states[&10].clear_rider_count, 2);

    let texts = outbound_texts(&live);
    assert!(texts.iter().any(|t| t.contains("ServerRequestDinoCharStats:taming_list")), "dino taming info payload missing");
    assert_all_handled(&live, &DINO_RPCS);
}

#[test]
fn contract_family_3_inventory_gear_fuel_container() {
    let mut live = LiveDispatchers::new();
    // Player inventory seeded with fuel + an equipped weapon.
    let mut inv = FullInventory::new(50, 500.0, ContainerSpoilPreset::PlayerOrGround);
    let mut fuel = PrimalItem::resource(11, "Gasoline_C", 2, 100, 0.1);
    fuel.fuel_burn_secs = 30.0;
    inv.inv.items.push(fuel);
    let equipped = PrimalItem::resource(20, "SimplePistol", 1, 1, 1.0);
    inv.inv.equipped.push(equipped);
    inv.weapon = Some(20);
    live.inventories.insert(1, inv);

    // Remote container resolved by wire Object@0.
    let c_oid = ObjectId { index: 900, generation: 0 };
    let c_guid = NetworkGuid(900);
    live.net_guid_to_world.insert(c_guid, c_oid);
    let mut container = FullInventory::new(50, 1000.0, ContainerSpoilPreset::PlayerOrGround);
    container.inv.items.push(PrimalItem::resource(7, "Stone_C", 5, 100, 0.5));
    container.inv.items.push(PrimalItem::resource(8, "Wood_C", 10, 100, 0.5));
    live.container_inventories.insert(c_oid, container);

    call(
        &mut live,
        1,
        "ServerRequestInventorySwapItems",
        &[PropValue::Object(c_guid), PropValue::UInt32(7), PropValue::UInt32(8)],
        1.0,
    );
    assert_eq!(live.inventory.swap_count, 1);
    assert_eq!(live.container_inventories[&c_oid].inv.items[0].id, 8);

    call(
        &mut live,
        1,
        "ServerRequestRemoveWeaponAccessoryOnly",
        &[PropValue::Object(c_guid), PropValue::UInt32(7)],
        1.0,
    );
    assert_eq!(live.inventory.removed_accessories, 1);
    call(
        &mut live,
        1,
        "ServerRequestRemoveWeaponClipAmmo",
        &[PropValue::Object(c_guid), PropValue::UInt32(7)],
        1.0,
    );
    assert_eq!(live.inventory.removed_clip_ammo, 1);

    call(&mut live, 1, "ServerRequestForceInventoryRefresh", &[], 2.0);
    assert_eq!(live.inventory.inventory_refreshes, 1);

    call(
        &mut live,
        1,
        "ServerSelectedCustomItemAction",
        &[PropValue::Object(c_guid), PropValue::UInt32(7), PropValue::Str("Use".into())],
        2.0,
    );
    assert_eq!(live.inventory.selected_custom_actions, vec![(1, 7, "Use".to_string())]);

    call(
        &mut live,
        1,
        "ServerSetDefaultItemSlotClass",
        &[PropValue::Int32(2), PropValue::Str("SimplePistol".into()), PropValue::Bool(true)],
        2.0,
    );
    assert_eq!(
        live.inventory.default_slot_classes[&1][2].as_deref(),
        Some("SimplePistol")
    );
    assert!(live.inventory.default_slot_engrams[&1][2]);

    live.inventory.ark_inventory.insert(900, ("Metal_C".to_string(), 10));
    call(
        &mut live,
        1,
        "ServerAddItemFromArkInventory",
        &[PropValue::Object(c_guid), PropValue::UInt32(900), PropValue::Int32(2)],
        3.0,
    );
    assert!(live.container_inventories[&c_oid].inv.items.iter().any(|i| i.id == 900 && i.quantity == 2));
    assert_eq!(live.inventory.ark_inventory[&900].1, 8);

    call(
        &mut live,
        1,
        "ServerAddItemToArkInventory",
        &[PropValue::Object(c_guid), PropValue::UInt32(8), PropValue::Int32(1)],
        3.0,
    );
    assert_eq!(live.inventory.ark_inventory.get(&8).map(|(c, q)| (c.as_str(), *q)), Some(("Wood_C", 1)));
    assert_eq!(live.container_inventories[&c_oid].inv.items.iter().find(|i| i.id == 8).map(|i| i.quantity), Some(9));

    call(
        &mut live,
        1,
        "ServerLoadArkInventoryItems",
        &[
            PropValue::Array(vec![PropValue::UInt32(1), PropValue::UInt32(2)]),
            PropValue::Bool(true),
        ],
        4.0,
    );
    call(
        &mut live,
        1,
        "ServerAsyncLoadArkInventoryItems",
        &[PropValue::Array(vec![PropValue::UInt32(3)]), PropValue::Bool(false)],
        4.0,
    );
    assert_eq!(live.inventory.ark_inventory_loads, 2);
    assert!(!live.inventory.ark_inventory_last_final_batch);

    call(&mut live, 1, "ServerRemovePawnItem", &[PropValue::UInt32(20)], 5.0);
    assert!(live.inventories[&1].weapon.is_none());
    assert!(live.inventories[&1].find_item(20).is_some(), "unequipped item returned to inventory pool");

    call(&mut live, 1, "ServerRequestConsumeFuel", &[PropValue::Bool(true)], 5.0);
    assert_eq!(live.inventory.fuel_consumptions, 1);
    assert!(live.inventory.fuel_b_give_item);
    let gasoline = live.inventories[&1].inv.items.iter().find(|i| i.id == 11).expect("fuel stack remains");
    assert_eq!(gasoline.quantity, 1);

    call(&mut live, 1, "ServerSetColorizeRegion", &[PropValue::Int32(1), PropValue::Bool(true)], 6.0);
    assert_eq!(live.inventory.colorize_regions[&1], [false, true, false, false, false, false]);

    call(
        &mut live,
        1,
        "ServerSetItemBalloonLocation",
        &[
            PropValue::Str("Pin".into()),
            PropValue::Struct(vec![
                PropValue::Float(1.0),
                PropValue::Float(2.0),
                PropValue::Float(3.0),
            ]),
        ],
        6.0,
    );
    assert_eq!(live.inventory.balloon_locations[&1], [1.0, 2.0, 3.0]);

    call(&mut live, 1, "ServerCheckDrinkingWater", &[], 7.0);
    assert_eq!(live.inventory.water_checks, 1);
    assert!(
        outbound_texts(&live).iter().any(|t| t.contains("ServerCheckDrinkingWater:checks=1")),
        "water check payload missing"
    );
    assert_all_handled(&live, &INVENTORY_RPCS);
}

#[test]
fn contract_family_4_structure_placement_travel_seating_ladder() {
    let mut live = LiveDispatchers::new();
    live.structure_world.structures.insert(
        1,
        Structure::new(
            1,
            "Foundation",
            StructureMaterial::Wood,
            GameVec3::ZERO,
            0,
            1,
            1000.0,
            true,
            0.0,
        ),
    );
    live.structures.beds.insert(1, Bed::new(BedKind::SimpleBed, 0, 1));
    live.structures.beds.insert(2, Bed::new(BedKind::BunkBed, 0, 1));
    live.structures.player_inventory.insert(1, vec!["Rifle".to_string()]);

    call(&mut live, 1, "ServerVerifyStructurePlacementItemData", &[PropValue::UInt32(123)], 1.0);
    assert_eq!(live.structures.verified_placements.get(&123), Some(&true));
    assert_eq!(live.structures.placement_verifications, 1);

    call(
        &mut live,
        1,
        "ServerRequestStructuresPlacedOnFloor",
        &[PropValue::Array(vec![PropValue::UInt32(1)])],
        1.0,
    );
    assert_eq!(live.structures.floor_lists[&1], vec![1]);

    // Spawn-point IDs are independent of structure IDs. Ambiguous points
    // never travel, consume inventory or start either bed's cooldown.
    live.structures.bed_ids.extend([(1, 51), (2, 51)]);
    call(&mut live, 1, "ServerRequestFastTravelToPoint", &[PropValue::Int32(51), PropValue::Int32(52)], 100.0);
    assert!(live.structures.beds[&1].last_used_at.is_none());
    assert_eq!(live.structures.player_inventory[&1], ["Rifle"]);
    live.structures.bed_ids.insert(2, 52);
    call(&mut live, 1, "ServerRequestMySpawnPoints", &[PropValue::Int32(51), PropValue::Object(NetworkGuid::INVALID)], 100.0);
    assert_eq!(live.pending_spawn_point_lists[&1], [2]);
    call(&mut live, 1, "ServerRequestFastTravelToPoint", &[PropValue::Int32(51), PropValue::Int32(52)], 100.0);
    assert!(live.structures.beds[&1].last_used_at.is_some());
    assert!(live.structures.beds[&2].last_used_at.is_some());
    assert!(live.structures.player_inventory[&1].is_empty());
    let texts = outbound_texts(&live);
    assert!(texts.iter().any(|t| t.contains("FastTravelCompleted")), "fast-travel event missing: {texts:?}");

    call(
        &mut live,
        1,
        "ServerNotifyEditText",
        &[
            PropValue::Str("Welcome".into()),
            PropValue::Bool(false),
            PropValue::Str("Sign".into()),
            PropValue::UInt32(1),
            PropValue::UInt32(0),
        ],
        2.0,
    );
    assert_eq!(live.structures.sign_texts.get(&1).map(String::as_str), Some("Welcome"));
    call(
        &mut live,
        1,
        "ServerNotifyEditText",
        &[
            PropValue::Str("LooseNote".into()),
            PropValue::Bool(false),
            PropValue::Str("Sign".into()),
            PropValue::UInt32(999),
            PropValue::UInt32(5),
        ],
        2.0,
    );
    assert_eq!(live.structures.edited_texts.get(&(999, 5)).map(String::as_str), Some("LooseNote"));

    live.structures.seating.insert(1, (Some(77), 0));
    call(&mut live, 1, "ServerSeatingStructureAction", &[PropValue::Byte(2)], 3.0);
    assert_eq!(live.structures.seating[&1], (Some(77), 2));
    call(&mut live, 1, "ServerReleaseSeatingStructure", &[], 3.0);
    assert!(!live.structures.seating.contains_key(&1));
    assert_eq!(live.structures.released_seating[&1], 1);

    call(
        &mut live,
        1,
        "ServerNetEndClimbingLadder",
        &[PropValue::Bool(true), vec3(1.0, 2.0, 3.0), PropValue::Float(0.5)],
        4.0,
    );
    let ladder = &live.structures.ladder_state[&1];
    assert!(!ladder.climbing);
    assert!(ladder.climb_over);
    assert_eq!(ladder.climb_over_loc, [1.0, 2.0, 3.0]);
    assert_eq!(ladder.right_dir, 0.5);

    call(
        &mut live,
        1,
        "ServerReleaseClimbingAnchor",
        &[PropValue::Bool(true), vec3(0.0, 0.0, 1.0), PropValue::Bool(true)],
        4.0,
    );
    let ladder = &live.structures.ladder_state[&1];
    assert!(ladder.climbing);
    assert_eq!(ladder.anchor_normal, [0.0, 0.0, 1.0]);
    assert!(ladder.immediate);

    call(
        &mut live,
        1,
        "ServerRequestClimbMove",
        &[PropValue::Byte(3), vec3(4.0, 5.0, 6.0), PropValue::Bool(false)],
        4.0,
    );
    let ladder = &live.structures.ladder_state[&1];
    assert!(ladder.climbing);
    assert_eq!(ladder.climbing_mode, 3);
    assert_eq!(ladder.move_location, [4.0, 5.0, 6.0]);
    assert!(!ladder.immediate);

    call(&mut live, 1, "ServerPerformTurn", &[PropValue::Bool(true)], 5.0);
    assert!(live.structures.ladder_state[&1].turn_left);
    call(&mut live, 1, "ServerSetClimbingLeftArm", &[PropValue::Bool(true)], 5.0);
    assert!(live.structures.ladder_state[&1].left_arm);

    let place_args = vec![
        PropValue::Int32(1),
        vec3(10.0, 20.0, 30.0),
        vec3(0.0, 90.0, 0.0),
        PropValue::Int32(0),
        PropValue::Bool(false),
        PropValue::UInt32(0),
        PropValue::Object(NetworkGuid::INVALID),
        PropValue::Str(String::new()),
        PropValue::UInt32(55),
        PropValue::Bool(true),
    ];
    call(&mut live, 1, "ServerRequestPlaceStructure", &place_args, 6.0);
    assert_eq!(live.structures.placement_requests, 1);
    let texts = outbound_texts(&live);
    assert!(texts.iter().any(|t| t.contains("Placed")), "place-structure event missing: {texts:?}");
    assert_all_handled(&live, &STRUCTURE_RPCS);
}

#[test]
fn contract_family_5_tribe_social_admin_spectator_voice() {
    let mut live = LiveDispatchers::new();
    live.tribe_social.server_admin_password = Some(ADMIN_PW.to_string());
    live.tribe_social.note_online(2);

    // Admin-required RPCs fail closed before CheckCheatsPassword.
    call(&mut live, 1, "ServerListPlayers", &[], 1.0);
    assert!(
        outbound_texts(&live)
            .iter()
            .any(|t| t.contains("requires admin authentication")),
        "non-admin ListPlayers should be rejected: {:?}",
        outbound_texts(&live)
    );
    assert!(live.tribe_social.admins.is_empty());

    // Authenticate player 1 as server admin.
    call(&mut live, 1, "CheckCheatsPassword", &[PropValue::Str(ADMIN_PW.into())], 1.0);
    assert!(live.tribe_social.is_admin(1));
    let texts = outbound_texts(&live);
    assert!(texts.iter().any(|t| t.contains("AdminAuthenticated:player=1")), "admin auth payload missing");

    call(&mut live, 1, "ServerRestartPlayer", &[], 2.0);
    assert_eq!(live.tribe_social.restarts.get(&1), Some(&1));
    call(&mut live, 1, "ServerChangeName", &[PropValue::Str("Alice".into())], 2.0);
    assert_eq!(live.tribe_social.name_changes.get(&1).map(String::as_str), Some("Alice"));
    call(&mut live, 1, "ServerCheckUnfreeze", &[], 2.0);
    assert_eq!(live.tribe_social.unfreeze_checks, 1);
    call(
        &mut live,
        1,
        "ServerJumpOutOfWater",
        &[vec3(1.0, 2.0, 3.0), PropValue::Byte(2)],
        2.0,
    );
    assert_eq!(live.tribe_social.last_jump_locations[&1], ([1.0, 2.0, 3.0], 2));
    call(&mut live, 1, "ServerGetOriginalHairColor", &[], 2.0);
    assert_eq!(live.tribe_social.hair_color_requests, 1);
    assert!(live.tribe_social.hair_colors.contains_key(&1));
    call(
        &mut live,
        1,
        "ServerUnlockPerMapExplorerNote",
        &[PropValue::Int32(7), PropValue::Bool(true)],
        2.0,
    );
    assert_eq!(live.tribe_social.explorer_notes[&1], vec![7]);

    call(&mut live, 1, "ServerSendDirectMessage", &[PropValue::Str("steam:2".into()), PropValue::Str("hi".into())], 3.0);
    assert_eq!(live.tribe_social.direct_messages.len(), 1);

    call(&mut live, 1, "ServerListPlayers", &[], 3.0);
    assert!(outbound_texts(&live).iter().any(|t| t.contains("Alice")),
        "player list should include renamed player: {:?}", outbound_texts(&live));

    call(&mut live, 1, "ServerAllowPlayerToJoinNoCheck", &[PropValue::Str("76561".into())], 3.0);
    assert!(live.tribe_social.whitelisted_players.contains("76561"));
    call(&mut live, 1, "ServerGetPlayerWhiteListedData", &[], 3.0);
    assert!(outbound_texts(&live).iter().any(|t| t.contains("WhiteListData") && t.contains("76561")));
    call(&mut live, 1, "ServerBanPlayer", &[PropValue::Str("Bob".into()), PropValue::Str("76561".into())], 3.0);
    assert!(live.tribe_social.banned_players.contains("76561"));
    assert!(!live.tribe_social.whitelisted_players.contains("76561"), "ban removes whitelist entry");
    call(&mut live, 1, "ServerGetPlayerBannedData", &[], 3.0);
    assert!(outbound_texts(&live).iter().any(|t| t.contains("BannedList") && t.contains("76561")));
    call(&mut live, 1, "ServerUnbanPlayer", &[PropValue::Str("Bob".into()), PropValue::Str("76561".into())], 3.0);
    assert!(!live.tribe_social.banned_players.contains("76561"));
    call(&mut live, 1, "ServerDisallowPlayerToJoinNoCheck", &[PropValue::Str("76561".into())], 3.0);
    assert!(!live.tribe_social.whitelisted_players.contains("76561"));
    call(&mut live, 1, "ServerKickPlayer", &[PropValue::Str("Bob".into()), PropValue::Str("76562".into())], 3.0);
    assert!(live.tribe_social.kicked_players.contains("76562"));

    call(&mut live, 1, "ServerPause", &[], 4.0);
    assert!(live.tribe_social.paused);
    call(&mut live, 1, "ServerGetServerOptions", &[], 4.0);
    assert!(outbound_texts(&live).iter().any(|t| t.contains("Paused=true") && t.contains("MaxPlayers=2")));

    call(&mut live, 1, "ServerGetAllPlayerNamesAndLocations", &[], 4.0);
    assert!(outbound_texts(&live).iter().any(|t| t.contains("Alice|1")));
    call(&mut live, 1, "ServerGetAlivePlayerConnectedData", &[], 4.0);
    assert!(outbound_texts(&live).iter().any(|t| t.contains("1:online") && t.contains("2:online")));
    call(&mut live, 1, "ServerGetPlayerConnectedData", &[], 4.0);

    // Spectator/camera surface.
    call(&mut live, 1, "ServerSpectateToPlayerByID", &[PropValue::UInt64(2)], 5.0);
    assert!(live.tribe_social.spectator_states[&1].active);
    assert_eq!(live.tribe_social.spectator_states[&1].target_player, Some(2));
    call(&mut live, 1, "ServerSetSpectatorLocation", &[vec3(10.0, 20.0, 30.0)], 5.0);
    assert_eq!(live.tribe_social.spectator_states[&1].location, [10.0, 20.0, 30.0]);
    call(
        &mut live,
        1,
        "ServerRecieveSpectatorLocationAndRotation",
        &[vec3(4.0, 5.0, 6.0), vec3(7.0, 8.0, 9.0)],
        5.0,
    );
    assert_eq!(live.tribe_social.spectator_states[&1].location, [4.0, 5.0, 6.0]);
    assert_eq!(live.tribe_social.spectator_states[&1].rotation, [7.0, 8.0, 9.0]);
    call(&mut live, 1, "ServerCycleSpectator", &[PropValue::Bool(true)], 5.0);
    assert_eq!(live.tribe_social.spectator_states[&1].target_player, Some(1));
    assert!(live.tribe_social.spectator_states[&1].cycling);
    call(&mut live, 1, "ServerViewNextPlayer", &[], 5.0);
    assert_eq!(live.tribe_social.spectator_states[&1].target_player, Some(2));
    call(&mut live, 1, "ServerViewPrevPlayer", &[], 5.0);
    assert_eq!(live.tribe_social.spectator_states[&1].target_player, Some(1));
    call(&mut live, 1, "ServerCamera", &[PropValue::Str("Free".into())], 5.0);
    assert_eq!(live.tribe_social.spectator_states[&1].camera_mode, "Free");
    call(&mut live, 1, "ServerVerifyViewTarget", &[], 5.0);
    call(&mut live, 1, "ServerCheckClientPossession", &[], 5.0);
    call(&mut live, 1, "ServerViewSelf", &[], 6.0);
    assert_eq!(live.tribe_social.spectator_states[&1].target_player, None);
    assert!(!live.tribe_social.spectator_states[&1].active);
    call(&mut live, 1, "ServerSpectateToPlayerByID", &[PropValue::UInt64(2)], 6.0);
    call(&mut live, 1, "ServerStopSpectating", &[], 6.0);
    assert!(!live.tribe_social.spectator_states[&1].active);
    assert_eq!(live.tribe_social.spectator_states[&1].target_player, None);

    call(
        &mut live,
        1,
        "ServerUpdateState",
        &[
            PropValue::Float(0.5),
            PropValue::Float(0.25),
            PropValue::Float(0.1),
            PropValue::Float(0.0),
            PropValue::Int32(3),
        ],
        7.0,
    );
    assert_eq!(live.tribe_social.vehicle_states[&1].gear, 3);
    call(&mut live, 1, "ServerUpdateLevelVisibility", &[PropValue::Str("Level_Main".into()), PropValue::Bool(true)], 7.0);
    assert_eq!(
        live.tribe_social.level_visibility[&1],
        vec![("Level_Main".to_string(), true)]
    );

    call(&mut live, 1, "Server_Ping", &[PropValue::Struct(vec![PropValue::UInt32(55), PropValue::Float(12.5)])], 7.0);
    assert_eq!(live.tribe_social.pings_received, 1);
    assert_eq!(live.tribe_social.last_ping_data, "55,12.5");
    call(&mut live, 1, "Server_RespondToPing", &[PropValue::Struct(vec![PropValue::Str("pong".into())])], 7.0);
    assert_eq!(live.tribe_social.pings_responded, 1);
    assert_eq!(live.tribe_social.last_ping_data, "pong");

    call(&mut live, 1, "ServerMutePlayer", &[PropValue::Struct(vec![PropValue::Str("76561".into())])], 8.0);
    assert!(live.tribe_social.muted_players.contains("76561"));
    call(&mut live, 1, "ServerUnmutePlayer", &[PropValue::Struct(vec![PropValue::Str("76561".into())])], 8.0);
    assert!(!live.tribe_social.muted_players.contains("76561"));
    call(&mut live, 1, "ServerSetIsVoiceActive", &[PropValue::Bool(true)], 8.0);
    assert!(live.tribe_social.voice_states[&1].active);
    call(&mut live, 1, "ServerUpdateCurrentVoiceModeAsUInt32", &[PropValue::UInt32(3)], 8.0);
    assert_eq!(live.tribe_social.voice_states[&1].mode, 3);

    // Two tribes for the tribe-war contract (player1 = tribe 1, player2 = tribe 2).
    call(&mut live, 1, "ServerRequestCreateNewTribe", &[PropValue::Str("Alpha".into()), gov_struct()], 9.0);
    call(&mut live, 2, "ServerRequestCreateNewTribe", &[PropValue::Str("Beta".into()), gov_struct()], 9.0);
    assert_eq!(live.tribes.tribe_of(1), Some(1));
    assert_eq!(live.tribes.tribe_of(2), Some(2));

    call(
        &mut live,
        1,
        "ServerDeclareTribeWar",
        &[
            PropValue::Int32(2),
            PropValue::Int32(1),
            PropValue::Int32(5),
            PropValue::Float(100.0),
            PropValue::Float(200.0),
        ],
        10.0,
    );
    let war = live.tribe_social.tribe_wars.get(&(1, 2)).expect("declared war");
    assert!(!war.accepted);
    assert_eq!((war.start_day, war.end_day), (1, 5));
    call(&mut live, 2, "ServerRejectTribeWar", &[PropValue::Int32(1)], 10.0);
    assert!(!live.tribe_social.tribe_wars.contains_key(&(1, 2)), "rejected war removed");
    call(
        &mut live,
        1,
        "ServerDeclareTribeWar",
        &[
            PropValue::Int32(2),
            PropValue::Int32(1),
            PropValue::Int32(5),
            PropValue::Float(100.0),
            PropValue::Float(200.0),
        ],
        11.0,
    );
    call(&mut live, 2, "ServerAcceptTribeWar", &[PropValue::Int32(1)], 11.0);
    assert!(live.tribe_social.tribe_wars[&(1, 2)].accepted);
    let texts = outbound_texts(&live);
    assert!(texts.iter().any(|t| t.contains("TribeWarDeclared")), "war declared event missing");
    assert!(texts.iter().any(|t| t.contains("TribeWarAccepted")), "war accepted event missing");
    assert!(texts.iter().any(|t| t.contains("TribeWarRejected")), "war rejected event missing");

    assert_all_handled(&live, &SOCIAL_RPCS);
}

#[test]
fn blueprint_server_rpc_fallback_and_telemetry() {
    use ark_bp_thunks::ArkNativeHost;
    use ark_bpvm::{
        ClassDef, CompiledArg, CompiledExpr, CompiledFunction, Opcode, Value as VmValue,
    };
    use ark_server::bp_rpc_bridge::{BpRpcBridge, BpRpcDispatchOutcome};
    use ark_world::World;
    use std::collections::{BTreeMap, HashMap};
    use std::rc::Rc;

    fn expr(token: Opcode, args: Vec<CompiledArg>) -> CompiledExpr {
        CompiledExpr { token: token as u8, mem_offset: 0, args }
    }
    let offset_to_stmt: HashMap<u32, usize> = (0..2).map(|i| (i as u32, i)).collect();
    let f = Rc::new(CompiledFunction {
        name: "ServerBpEcho".into(),
        owner_class: "SPlusPull_C".into(),
        function_flags: 0,
        params: vec![],
        locals: vec![],
        memory_size: 64,
        stmts: vec![
            expr(Opcode::Return, vec![CompiledArg::Expr(Box::new(expr(Opcode::True, vec![])))]),
            expr(Opcode::EndOfScript, vec![]),
        ],
        offset_to_stmt,
    });
    let mut world = World::new();
    let player = world.spawn_actor("ShooterPlayerController", [0.0; 6]);
    let target = world.spawn_actor("SPlusPull_C", [0.0; 6]);
    let mut host = ArkNativeHost::new();
    let mut functions = HashMap::new();
    functions.insert(f.name.to_ascii_lowercase(), f);
    host.memory.register_class(ClassDef {
        name: "SPlusPull_C".into(),
        super_class: Some("Actor".into()),
        interfaces: vec![],
        defaults: BTreeMap::new(),
        functions,
    });
    let bridge = BpRpcBridge::new();
    let outcome = bridge.dispatch_server_rpc(
        &world,
        &mut host,
        player,
        Some(target),
        "ServerBpEcho",
        &[],
        None,
        None,
    );
    assert!(
        matches!(outcome, BpRpcDispatchOutcome::Handled { ref function, return_value: VmValue::Bool(true) } if function == "ServerBpEcho"),
        "blueprint RPC should resolve and return true: {outcome:?}"
    );
    let telemetry = bridge.telemetry();
    assert_eq!(telemetry.attempts, 1);
    assert_eq!(telemetry.blueprint_hits, 1);
    assert_eq!(telemetry.fallback_no_script, 0);
    assert_eq!(telemetry.last_rpc.as_deref(), Some("ServerBpEcho"));

    let missing = bridge.dispatch_server_rpc(
        &world,
        &mut host,
        player,
        Some(target),
        "ServerNoSuchBlueprintRpc",
        &[],
        None,
        None,
    );
    assert!(
        matches!(missing, BpRpcDispatchOutcome::NoBlueprintScript { ref rpc_name } if rpc_name == "ServerNoSuchBlueprintRpc"),
        "missing blueprint script should fall back gracefully: {missing:?}"
    );
    let no_target = bridge.dispatch_server_rpc(
        &world,
        &mut host,
        player,
        None,
        "ServerBpEcho",
        &[],
        None,
        None,
    );
    assert!(matches!(no_target, BpRpcDispatchOutcome::NoTargetActor { .. }));
    let telemetry = bridge.telemetry();
    assert_eq!(telemetry.attempts, 3);
    assert_eq!(telemetry.blueprint_hits, 1);
    assert_eq!(telemetry.fallback_no_script, 2);
    assert_eq!(telemetry.call_errors, 0);
    assert_eq!(telemetry.last_rpc.as_deref(), Some("ServerBpEcho"));
}

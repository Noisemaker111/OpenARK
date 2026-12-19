//! Stage 88.47: live world-sync E2E proof (< 5 s headless wall; server phase ~1-2 s).
//!
//! Phase A (in-process): builds a stock-shaped `.ark` fixture (foundation, generator,
//! outlet, auto-turret, door, simple bed, storage box, tamed Parasaur, survivor pawn with
//! saved items), hydrates `LiveDispatchers` from it, mutates every subsystem through the
//! typed dispatchers (PIN+unlock door, turret range, item split/hotbar, dino rename/whistle,
//! cryopod capture/release, suicide death bag, new campfire placement), flushes back into
//! `World`, exports `.ark` bytes and cold-reloads them asserting 0 lost mutations.
//!
//! Phase B (real loopback UDP): boots the real `ark-server` from the same fixture +
//! `.arkprofile`/`.arktribe`, joins a headless UE4 client (4096-byte buffers, >= the
//! 2048-byte Windows `WSAEMSGSIZE` floor), drives stock RPCs, decodes real outbound
//! `Client*` wire RPCs on the client, then RCON `SaveWorld` + cold reload verifies the
//! world persisted cleanly.

use ark_gameplay::ServerRules;
use ark_gameplay::dinos_breeding_cluster::{Cryopod, Whistle};
use ark_gameplay::inventory_ops::FullInventory;
use ark_gameplay::structures::{Structure, StructureMaterial, TribeRegistry};
use ark_gameplay::structures_full::TurretRange;
use ark_gameplay::{Rotator, Vec3};
use ark_mods_runtime::profiles::{ArkProfile, ArkTribe};
use ark_server::LaunchConfig;
use ark_server::gameplay_world::GameplayWorld;
use ark_server::live_world_sync::{
    OutboundClientEvent, cryo_release_fallback, emit_client_events, emit_queued_client_events, flush_live_mutations_to_world,
    flush_tribes_to_dir, hydrate_live_dispatchers_from_world, hydrate_player_into_live,
};
use ark_server::net_bridge::{LiveDispatchers, NetworkRuntime};
use ark_server_net::server::PostJoinPlayerConfig;
use ark_server::rpc_combat::CombatServerRpc;
use ark_server::rpc_dinos_cluster::DinoClusterRequest;
use ark_server::rpc_inventory::InventoryServerRpc;
use ark_server::rpc_structures::StructureServerRpc;
use ark_server_net::actor_channel::{ActorChannel, ActorSpawnHeader, ContentBlockHeader};
use ark_server_net::bitstream::{BitReader, Guid, UniqueNetIdRepl};
use ark_server_net::control::{ControlMessage, HandshakeConfig};
use ark_server_net::gen_layouts::find_gen_class;
use ark_server_net::netguid::{NetGuidCache, NetworkGuid, PackageMapClient};
use ark_server_net::packet::{CONTROL_CHANNEL_INDEX, ChannelType, NetConnection};
use ark_server_net::replayout::{ClassNetCache, PropValue, RepLayout};
use ark_server_net::stock_layouts::SHOOTER_PLAYER_CONTROLLER;
use ark_world::World;
use ark_world::store::ObjectId;
use std::collections::HashMap;
use std::net::{SocketAddr, UdpSocket};

#[path = "support/loopback.rs"]
mod loopback;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

const RECV_BUF: usize = 4096;
const JOIN_PASSWORD: &str = "testpw";
const ADMIN_PASSWORD: &str = "adminpw";
const STEAM_ID: u64 = 76561198000009999;
const PLAYER_DATA_ID: u64 = 424242;
const TRIBE_ID: i32 = 1001;
const SERVER_STEAM_ID: u64 = 90200014700000001;

static TMP_COUNTER: AtomicU64 = AtomicU64::new(1);

fn temp_dir(tag: &str) -> PathBuf {
    let n = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("openark-live-sync-{tag}-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

// --- tagged-property setters on a fixture World (intern first, then set; sequential borrows)
fn set_i32(w: &mut World, id: ObjectId, name: &str, v: i32) {
    let n = w.names_mut().intern(name);
    let ty = w.names_mut().intern("IntProperty");
    w.objects_mut().set_property(id, ue_archive::tagged::Property { name: n, ty, size: 4, index: 0, tag: ue_archive::tagged::Tag::None, value: v.to_le_bytes().to_vec() });
}
fn set_u32(w: &mut World, id: ObjectId, name: &str, v: u32) {
    let n = w.names_mut().intern(name);
    let ty = w.names_mut().intern("UInt32Property");
    w.objects_mut().set_property(id, ue_archive::tagged::Property { name: n, ty, size: 4, index: 0, tag: ue_archive::tagged::Tag::None, value: v.to_le_bytes().to_vec() });
}
fn set_u64(w: &mut World, id: ObjectId, name: &str, v: u64) {
    let n = w.names_mut().intern(name);
    let ty = w.names_mut().intern("UInt64Property");
    w.objects_mut().set_property(id, ue_archive::tagged::Property { name: n, ty, size: 8, index: 0, tag: ue_archive::tagged::Tag::None, value: v.to_le_bytes().to_vec() });
}
fn set_f32(w: &mut World, id: ObjectId, name: &str, v: f32) {
    let n = w.names_mut().intern(name);
    let ty = w.names_mut().intern("FloatProperty");
    w.objects_mut().set_property(id, ue_archive::tagged::Property { name: n, ty, size: 4, index: 0, tag: ue_archive::tagged::Tag::None, value: v.to_le_bytes().to_vec() });
}
fn set_str(w: &mut World, id: ObjectId, name: &str, v: &str) {
    let n = w.names_mut().intern(name);
    let ty = w.names_mut().intern("StrProperty");
    let mut wr = ue_archive::Writer::default();
    wr.string(&ue_archive::ArkStr::new(v));
    let bytes = wr.into_vec();
    let size = i32::try_from(bytes.len()).unwrap_or(0);
    w.objects_mut().set_property(id, ue_archive::tagged::Property { name: n, ty, size, index: 0, tag: ue_archive::tagged::Tag::None, value: bytes });
}

struct FixtureIds {
    door: ObjectId,
    turret: ObjectId,
    dino: ObjectId,
}

fn build_fixture() -> (World, FixtureIds) {
    let mut w = World::new();
    let loc = |x: f32| [x, 0.0, 100.0, 0.0, 0.0, 0.0];
    let foundation = w.spawn_actor("Floor_Wood_C", loc(0.0));
    let generator = w.spawn_actor("Generator_C", loc(0.0));
    let _outlet = w.spawn_actor("ElectricOutlet_C", loc(1000.0));
    let turret = w.spawn_actor("TurretAuto_C", loc(2000.0));
    let door = w.spawn_actor("Door_Wood_C", loc(300.0));
    let bed = w.spawn_actor("SimpleBed_C", loc(400.0));
    let storage = w.spawn_actor("StorageBox_Small_C", loc(500.0));
    for (id, cls) in [
        (foundation, "foundation"),
        (generator, "gen"),
        (turret, "turret"),
        (door, "door"),
        (bed, "bed"),
        (storage, "storage"),
    ] {
        let _ = cls;
        set_i32(&mut w, id, "TargetingTeam", TRIBE_ID);
        set_f32(&mut w, id, "Health", 9000.0);
        set_f32(&mut w, id, "MaxHealth", 10000.0);
        set_u32(&mut w, id, "OriginalPlacerPlayerID", PLAYER_DATA_ID as u32);
        set_str(&mut w, id, "OwnerName", "SyncSurvivor");
    }
    set_i32(&mut w, door, "CurrentPinCode", 1111);
    set_i32(&mut w, turret, "TurretAmmoCount", 42);

    let dino = w.spawn_actor("Para_Character_BP_C", loc(600.0));
    set_i32(&mut w, dino, "TargetingTeam", 50_000 + TRIBE_ID);
    set_str(&mut w, dino, "TamedName", "Perry");
    set_f32(&mut w, dino, "TamedTimeStamp", 10.0);
    set_f32(&mut w, dino, "BabyAge", 1.0);
    set_i32(&mut w, dino, "TameOrderGroup", 2);
    set_u32(&mut w, dino, "TamerPlayerID", PLAYER_DATA_ID as u32);

    let pawn = w.spawn_actor("PlayerPawnTest_Male_C", loc(100.0));
    set_u64(&mut w, pawn, "LinkedPlayerDataID", PLAYER_DATA_ID);
    set_str(&mut w, pawn, "OpenArkSteamId", &STEAM_ID.to_string());
    let inv = w.spawn_component(pawn, "PrimalInventoryBP_Player_C", "PrimalInventoryBP_Player_C_1").expect("spawn inventory component");
    w.spawn_component(pawn, "PrimalCharacterStatusComponent_C", "StatusComp_C").expect("survivor status");

    let stone = w.spawn_actor("PrimalItemResource_Stone_C", loc(100.0));
    w.objects_mut().set_outer(stone, inv);
    set_u32(&mut w, stone, "ItemQuantity", 50);
    set_str(&mut w, stone, "OpenArkItemId", "777001");
    let hatchet = w.spawn_actor("PrimalItemWeapon_StoneHatchet_C", loc(100.0));
    w.objects_mut().set_outer(hatchet, inv);
    set_u32(&mut w, hatchet, "ItemQuantity", 1);
    set_str(&mut w, hatchet, "OpenArkItemId", "777002");
    set_f32(&mut w, hatchet, "ItemDurability", 38.0);
    set_i32(&mut w, hatchet, "SlotIndex", 0);

    let _ = pawn;
    (w, FixtureIds { door, turret, dino })
}

fn make_profile() -> ArkProfile {
    ArkProfile::new_minimal(&STEAM_ID.to_string(), PLAYER_DATA_ID, "SyncSurvivor", "SyncSurvivor", Some(TRIBE_ID), "TheIsland")
}
fn make_tribe() -> ArkTribe {
    ArkTribe::new_minimal(TRIBE_ID, "SyncTribe", PLAYER_DATA_ID as u32, "SyncSurvivor", "TheIsland")
}

fn props_snapshot(world: &World) -> std::collections::HashMap<ObjectId, Vec<(String, i32, Vec<u8>)>> {
    let mut snap = std::collections::HashMap::new();
    for id in world.objects().iter_ids() {
        if !world.objects().is_active(id) {
            continue;
        }
        let mut props = Vec::new();
        if let Some(list) = world.objects().properties_of(id) {
            for p in list {
                props.push((world.names().resolve(p.name), p.index, world.objects().property_bytes(p).to_vec()));
            }
        }
        snap.insert(id, props);
    }
    snap
}

fn set_obj_ref(w: &mut World, id: ObjectId, name: &str, target: ObjectId) {
    let n = w.names_mut().intern(name);
    let ty = w.names_mut().intern("ObjectProperty");
    w.objects_mut().set_property(id, ue_archive::tagged::Property { name: n, ty, size: 4, index: 0, tag: ue_archive::tagged::Tag::None, value: (target.index as i32).to_le_bytes().to_vec() });
}
fn set_indexed_f32(w: &mut World, id: ObjectId, name: &str, index: i32, v: f32) {
    let n = w.names_mut().intern(name);
    let ty = w.names_mut().intern("FloatProperty");
    w.objects_mut().set_property(id, ue_archive::tagged::Property { name: n, ty, size: 4, index, tag: ue_archive::tagged::Tag::None, value: v.to_le_bytes().to_vec() });
}

fn find_by_class(world: &World, needle: &str) -> Option<ObjectId> {
    world.objects().iter_ids().find(|&id| {
        world.objects().is_active(id)
            && world.objects().class_of(id).is_some_and(|c| world.names().resolve(c).to_ascii_lowercase().contains(needle))
    })
}

#[test]
fn live_world_sync_hydrate_mutate_flush_reload_and_udp_wire() {
    let wall = Instant::now();

    // ---------------- Phase A: hydrate -> mutate -> flush -> cold reload ----------------
    let (mut world, fx) = build_fixture();
    let profiles: HashMap<String, ArkProfile> = [(STEAM_ID.to_string(), make_profile())].into_iter().collect();
    let tribe_files: HashMap<i32, ArkTribe> = [(TRIBE_ID, make_tribe())].into_iter().collect();
    let mut live = LiveDispatchers::new();
    let report = hydrate_live_dispatchers_from_world(&world, &profiles, &tribe_files, &TribeRegistry::new(), &mut live);
    assert!(report.structures >= 7, "fixture base structures hydrated: {report:?}");
    assert_eq!(report.turrets, 1);
    assert_eq!(report.beds, 1);
    assert_eq!(report.powered_turrets, 1, "generator->outlet BFS must power the turret");
    assert!(report.dinos >= 1 && report.tamed_dinos >= 1, "tamed Parasaur hydrated: {report:?}");
    assert!(live.tribes.tribes.contains_key(&TRIBE_ID), "tribe registry hydrated from .arktribe");
    assert_eq!(live.tribes.tribe_of(PLAYER_DATA_ID), Some(TRIBE_ID));
    let door_sid = fx.door.index + 1;
    let turret_sid = fx.turret.index + 1;
    assert_eq!(live.structure_world.structures.get(&door_sid).and_then(|s| s.pin_code), Some(1111), "door PIN hydrated");

    // Player join hydration: saved stone + hatchet land in the live FullInventory.
    let mut gp = GameplayWorld::new(ServerRules::default());
    gp.profiles.insert(STEAM_ID.to_string(), make_profile());
    let seeded = hydrate_player_into_live(&world, &gp, 1, STEAM_ID, &mut live);
    assert!(seeded >= 2, "saved player items seeded into live inventory, got {seeded}");
    let stone_id = live.inventories[&1].inv.items.iter().find(|i| i.class_name.contains("Stone") && !i.class_name.contains("Hatchet")).expect("stone stack").id;

    // Mutations across all four subsystems through the typed dispatchers.
    let ev = live.structures.handle(
        StructureServerRpc::SetPin { player_id: PLAYER_DATA_ID, structure_id: door_sid, pin: Some(4321) },
        &live.tribes.clone(),
        &mut live.structure_world,
        10.0,
    );
    assert!(matches!(ev.first(), Some(ark_server::rpc_structures::StructureClientEvent::PinSet { .. })), "door PIN set: {ev:?}");
    assert!(live.structure_locked[&door_sid], "native door default is locked");
    let ev = live.structures.handle(
        StructureServerRpc::ToggleLock { player_id: PLAYER_DATA_ID, structure_id: door_sid, locked: false },
        &live.tribes.clone(),
        &mut live.structure_world,
        11.0,
    );
    assert!(matches!(ev.first(), Some(ark_server::rpc_structures::StructureClientEvent::LockToggled { locked: false, .. })));
    // ToggleLock stores no Structure field; emit_client_events records it into
    // structure_locked (exercised over the wire in Phase B). Record it the same way here.
    live.structure_locked.insert(door_sid, false);

    let ev = live.structures.handle(
        StructureServerRpc::SetTurretRange { player_id: PLAYER_DATA_ID, structure_id: turret_sid, range: TurretRange::High },
        &live.tribes.clone(),
        &mut live.structure_world,
        12.0,
    );
    assert!(matches!(ev.first(), Some(ark_server::rpc_structures::StructureClientEvent::TurretConfigUpdated { .. })));
    assert_eq!(live.structures.turrets[&turret_sid].range, TurretRange::High);

    let ev = live.inventory.dispatch(live.inventories.get_mut(&1).expect("live inv"), None, &InventoryServerRpc::SplitItemStack { item_id: stone_id, amount: 10 }).expect("split stone");
    assert!(ev.iter().any(|e| matches!(e, ark_server::rpc_inventory::InventoryClientEvent::ItemAdded { .. })));
    let ev = live.inventory.dispatch(live.inventories.get_mut(&1).expect("live inv"), None, &InventoryServerRpc::SetHotbarSlot { slot: 0, item_id: stone_id }).expect("hotbar stone");
    assert!(!ev.is_empty());

    let dino_id = u64::from(fx.dino.index + 1);
    // Stage 88.48: hydration copied the exact `.ark` transform onto the record.
    assert_eq!(live.dinos.dino(dino_id).map(|d| d.location), Some([600.0, 0.0, 100.0]), "hydrated dino location from World");
    let ev = live.dinos.handle(DinoClusterRequest::Rename { dino_id, name: "Perry II".into() });
    assert!(matches!(ev.first(), Some(ark_server::rpc_dinos_cluster::DinoClusterClientEvent::Renamed { .. })), "dino renamed: {ev:?}");
    let ev = live.dinos.handle(DinoClusterRequest::Whistle { commander: PLAYER_DATA_ID, tribe_id: TRIBE_ID as u64, group: None, whistle: Whistle::FollowAll, single_target: None });
    assert!(ev.iter().any(|e| matches!(e, ark_server::rpc_dinos_cluster::DinoClusterClientEvent::Whistled { .. })), "whistle applied: {ev:?}");

    // Place a new campfire on the foundation (live-only object until flush spawns it).
    let campfire = Structure::new(9999, "Campfire_C", StructureMaterial::Wood, Vec3::new(100.0, 0.0, 100.0), TRIBE_ID, PLAYER_DATA_ID, 500.0, false, 0.0);
    let ev = live.structures.handle(
        StructureServerRpc::Place { structure: Box::new(campfire), link_to: None, is_ceiling: false },
        &live.tribes.clone(),
        &mut live.structure_world,
        13.0,
    );
    assert!(matches!(ev.first(), Some(ark_server::rpc_structures::StructureClientEvent::Placed { structure_id: 9999 })), "campfire placed: {ev:?}");

    // Cryopod capture -> flush destroys the world dino; release -> flush respawns it.
    live.dinos.add_pod(Cryopod::new(55, PLAYER_DATA_ID));
    let ev = live.dinos.handle(DinoClusterRequest::CryopodCapture { dino_id, pod_id: 55, now: 20.0 });
    assert!(matches!(ev.first(), Some(ark_server::rpc_dinos_cluster::DinoClusterClientEvent::CryopodCaptured { .. })), "cryo capture: {ev:?}");
    let flush1 = flush_live_mutations_to_world(&mut world, &mut live);
    assert!(flush1.dinos_destroyed >= 1, "captured dino removed from World: {flush1:?}");
    assert!(find_by_class(&world, "para_character").is_none(), "no live Parasaur in World after cryo capture");

    let ev = live.dinos.handle(DinoClusterRequest::cryopod_release_at(55, PLAYER_DATA_ID, 21.0, [1234.5, -678.25, 900.75], [0.0, 135.0, 0.0]));
    assert!(matches!(ev.first(), Some(ark_server::rpc_dinos_cluster::DinoClusterClientEvent::CryopodReleased { .. })), "cryo release: {ev:?}");
    assert_eq!(live.dinos.dinos.iter().filter(|d| d.id == dino_id).map(|d| (d.location, d.rotation)).next_back(), Some(([1234.5_f32, -678.25, 900.75], [0.0_f32, 135.0, 0.0])), "released dino carries exact impact transform");
    assert!(live.dinos.dino(dino_id).is_some());
    // Fallback math: yaw 0 = +X, 250 cm ahead, grounded Z preserved, never origin.
    let (floc, frot) = cryo_release_fallback([100.0, 200.0, 50.0], 0.0);
    assert_eq!(floc, [350.0, 200.0, 50.0]);
    assert_eq!(frot, [0.0, 0.0, 0.0]);
    let (floc90, _) = cryo_release_fallback([100.0, 200.0, 50.0], 90.0);
    assert!((floc90[0] - 100.0).abs() < 1e-3 && (floc90[1] - 450.0).abs() < 1e-3 && floc90[2] == 50.0, "yaw-90 fallback: {floc90:?}");

    // Suicide -> death bag must land in World on flush.
    let _ = live.combat.dispatch(CombatServerRpc::Suicide { player: 1 }, 22.0);
    live.combat.players.get_mut(&1).unwrap().combatant.status.experience_points = 123.5;
    let flush2 = flush_live_mutations_to_world(&mut world, &mut live);
    assert!(flush2.death_bags_spawned >= 1, "death bag spawned into World: {flush2:?}");
    assert!(flush1.structures_spawned >= 1, "placed campfire spawned into World on first flush: {flush1:?}");
    assert!(flush1.items_spawned + flush1.items_updated >= 1, "split item persisted on first flush: {flush1:?}");
    assert_eq!(flush2.dinos_spawned, 1, "cryo release: {flush2:?}");
    assert_eq!(flush2.player_status_updated, 1, "survivor status: {flush2:?}");
    let _ = world.flush_pending_kill();

    // Cold reload: every mutation persisted byte-cleanly.
    let bytes = world.export_save_bytes();
    let (reloaded, _stats) = World::load_save_bytes(&bytes).expect("cold reload of flushed .ark");
    let door2 = find_by_class(&reloaded, "door_wood").expect("door after reload");
    assert_eq!(reloaded.objects().get_i32(door2, reloaded.names(), "CurrentPinCode"), Some(4321), "door PIN persisted");
    assert_eq!(reloaded.objects().get_bool(door2, reloaded.names(), "bIsLocked"), Some(false), "explicit unlock persisted");
    let turret2 = find_by_class(&reloaded, "turretauto").expect("turret after reload");
    assert_eq!(reloaded.objects().get_f32(turret2, reloaded.names(), "TurretRange"), Some(6300.0), "turret High range persisted");
    let dino2 = find_by_class(&reloaded, "para_character").expect("released dino after reload");
    assert_eq!(reloaded.objects().get_str(dino2, reloaded.names(), "TamedName").as_deref(), Some("Perry II"), "dino rename persisted");
    assert_eq!(reloaded.objects().get_i32(dino2, reloaded.names(), "TargetingTeam"), Some(50_000 + TRIBE_ID), "dino team persisted as stock >=50_000 team");
    assert_eq!(reloaded.objects().get_f32(dino2, reloaded.names(), "TamedTimeStamp"), Some(10.0), "real TamedTimeStamp preserved, never clobbered with 1.0");
    // Stage 88.48: exact release coordinates survive SaveWorld + cold reload
    // within < 1 cm, and no newly spawned dino/structure sits at `[0,0,0]`.
    let dino_loc = reloaded.objects().location_of(dino2).expect("released dino location");
    let expect_loc = [1234.5_f32, -678.25, 900.75];
    for (got, want) in dino_loc[..3].iter().zip(expect_loc.iter()) {
        assert!((got - want).abs() < 1.0, "released dino exact coord: got {dino_loc:?} want {expect_loc:?}");
    }
    assert!((dino_loc[4] - 135.0).abs() < 1.0, "released dino yaw persisted: {dino_loc:?}");
    // Zero-origin spawn invariant over the whole reloaded world: every
    // active structure/dino at `[0,0,0]` must be a fixture object legitimately
    // placed there (foundation/generator at x=0,z=100 in build_fixture are
    // NOT origin — z=100), so any exact-origin actor is a flush-spawn bug.
    for id in reloaded.objects().iter_ids() {
        if !reloaded.objects().is_active(id) {
            continue;
        }
        let Some(c) = reloaded.objects().class_of(id) else { continue };
        let lower = reloaded.names().resolve(c).to_ascii_lowercase();
        let is_actor = lower.contains("para_character") || lower.contains("campfire") || lower.contains("droppeditem");
        if !is_actor {
            continue;
        }
        let loc = reloaded.objects().location_of(id).unwrap_or([f32::NAN; 6]);
        assert!(loc[..3].iter().any(|v| v.abs() > 1e-6), "zero-origin spawn guard: {lower} at {loc:?}");
    }
    assert!(find_by_class(&reloaded, "campfire").is_some(), "placed campfire persisted");
    assert!(find_by_class(&reloaded, "droppeditem").is_some(), "death bag persisted");
    let pawn2 = find_by_class(&reloaded, "playerpawn").expect("pawn after reload");
    assert!(reloaded.objects().iter_ids().any(|id| reloaded.objects().outer_of(id) == Some(pawn2)
        && reloaded.objects().get_f32(id, reloaded.names(), "ExperiencePoints") == Some(123.5)));
    // LinkedPlayerDataID preserved verbatim (stock C++ handover identity).
    let linked = reloaded.objects().find_property(pawn2, reloaded.names(), "LinkedPlayerDataID", 0).map(|p| {
        let b = reloaded.objects().property_bytes(&p);
        let mut arr = [0u8; 8];
        arr.copy_from_slice(&b[..8.min(b.len())]);
        u64::from_le_bytes(arr)
    });
    assert_eq!(linked, Some(PLAYER_DATA_ID), "LinkedPlayerDataID preserved");
    let mut stone_total: u32 = 0;
    for id in reloaded.objects().iter_ids() {
        if !reloaded.objects().is_active(id) {
            continue;
        }
        if let Some(c) = reloaded.objects().class_of(id)
            && reloaded.names().resolve(c).contains("PrimalItemResource_Stone")
        {
            stone_total += reloaded.objects().get_u32(id, reloaded.names(), "ItemQuantity").unwrap_or(0);
        }
    }
    assert_eq!(stone_total, 50, "split must conserve the stone stack (10 + 40)");

    drop((live, gp));

    // ---------------- Phase B: real server + UDP client + SaveWorld ----------------
    let dir = temp_dir("e2e");
    let save_dir = dir.join("save");
    std::fs::create_dir_all(&save_dir).unwrap();
    {
        let (fixture_world, _fx) = build_fixture();
        std::fs::write(save_dir.join("TheIsland.ark"), fixture_world.export_save_bytes()).unwrap();
    }
    std::fs::write(save_dir.join(format!("{STEAM_ID}.arkprofile")), make_profile().write()).unwrap();
    std::fs::write(save_dir.join(format!("{TRIBE_ID}.arktribe")), make_tribe().write()).unwrap();
    let trace_path = dir.join("net-trace.jsonl");
    let save_out = save_dir.join("out.ark");
    let args = vec![
        "TheIsland?listen".to_string(),
        "-Port=0".to_string(),
        "-QueryPort=0".to_string(),
        "-RCONPort=0".to_string(),
        format!("-ServerPassword={JOIN_PASSWORD}"),
        format!("-ServerAdminPassword={ADMIN_PASSWORD}"),
        "--bind".into(),
        "127.0.0.1".into(),
        "--save-file".into(),
        save_dir.join("TheIsland.ark").to_string_lossy().into_owned(),
        "--save-out".into(),
        save_out.to_string_lossy().into_owned(),
        "--steam-id".into(),
        SERVER_STEAM_ID.to_string(),
        "--tick-hz".into(),
        "240".into(),
        "--no-physics-submaps".into(),
        "--no-steam-auth".into(),
        "--net-trace".into(),
        trace_path.to_string_lossy().into_owned(),
    ];
    let cfg = LaunchConfig::parse_args(args).expect("parse launch");
    let (server, bound) = loopback::spawn(cfg);
    let game_addr = bound.game_udp;
    wait_server_up(bound.query_udp);

    let mut client = HeadlessClient::connect(game_addr, STEAM_ID, "SyncSurvivor");
    let join_deadline = Instant::now() + Duration::from_secs(3);
    while !client.joined() {
        assert!(Instant::now() < join_deadline, "headless client must join < 3 s");
        client.pump_step();
        std::thread::sleep(Duration::from_millis(2));
    }
    // Let post-join replication + inventory snapshot + live-sync hydration settle.
    pump_for(&mut client, Duration::from_millis(400));

    // Drive stock RPCs across subsystems; server decodes + live-dispatches + emits wire.
    for name in ["ServerRequestSetPin", "ServerSuicide", "ServerRequestRespawnAtPoint", "ServerSendChatMessage"] {
        client.send_stock_rpc(name);
    }
    pump_for(&mut client, Duration::from_millis(400));

    let received = client.received_rpc_names.clone();
    let expected_any = ["ClientMessage", "ClientNotifyPlayerDeath", "ClientNotifyRespawned", "ClientAddActorItem", "ClientStartReceivingActorItems", "ClientFinishedReceivingActorItems", "ClientUpdateLinkedStructures"];
    assert!(
        received.iter().any(|n| expected_any.contains(&n.as_str())),
        "client must decode real outbound Client* wire RPCs, got {received:?}"
    );

    // RCON SaveWorld flushes live state into .ark v9, then clean exit.
    let rcon_addr = bound.rcon_tcp.expect("bound RCON listener");
    let reply = ark_server_net::rcon::rcon_client_command(rcon_addr, ADMIN_PASSWORD, "SaveWorld", Duration::from_secs(3));
    assert!(reply.unwrap_or_default().contains("World Saved"), "SaveWorld reply");
    pump_for(&mut client, Duration::from_millis(150));
    let _ = ark_server_net::rcon::rcon_client_command(rcon_addr, ADMIN_PASSWORD, "DoExit", Duration::from_secs(3));
    let summary = server.join().expect("server thread").expect("server run");
    assert_eq!(summary.players_joined_total, 1);

    let out_bytes = std::fs::read(&save_out).expect("saved .ark written");
    let (saved_world, _stats) = World::load_save_bytes(&out_bytes).expect("cold reload of server-saved .ark");
    let door_saved = find_by_class(&saved_world, "door_wood").expect("door in server save");
    assert_eq!(saved_world.objects().get_i32(door_saved, saved_world.names(), "CurrentPinCode"), Some(1111), "fixture door PIN survived server hydration/flush untouched");
    assert!(find_by_class(&saved_world, "para_character").is_some(), "tamed Parasaur survived server save");
    assert!(find_by_class(&saved_world, "turretauto").is_some(), "turret survived server save");

    let trace = std::fs::read_to_string(&trace_path).unwrap_or_default();
    for name in ["ServerRequestSetPin", "ServerSuicide"] {
        assert!(trace.contains(&format!("::{name}")), "server decoded inbound {name}");
    }

    let elapsed = wall.elapsed().as_secs_f64();
    eprintln!("live_world_sync_e2e wall={elapsed:.3}s received_client_rpcs={} flush1={flush1:?} flush2={flush2:?}", received.len());
    assert!(elapsed < 5.0, "live world-sync E2E must finish < 5 s, took {elapsed:.3} s");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Stage 88.52 regression proof (in-process, no server boot): wild-baby guard,
/// OwnerInventory-only container hydration, disjoint combatant ids, turret
/// power without a generator, death-bag loot transfer, and the indexed
/// MyCharacterStatusComponent round-trip.
#[test]
fn stage8852_p0_live_world_sync_regressions() {
    use ark_server::live_world_sync::{DINO_COMBATANT_ID_OFFSET, TAMED_TEAM_BASE};
    let mut w = World::new();
    let loc = |x: f32| [x, 0.0, 100.0, 0.0, 0.0, 0.0];

    // Turret with NO generator anywhere in the save.
    let turret = w.spawn_actor("TurretAuto_C", loc(0.0));
    set_i32(&mut w, turret, "TargetingTeam", TRIBE_ID);
    set_i32(&mut w, turret, "TurretAmmoCount", 5);
    // Tamed Parasaur (>=50_000) + wild baby Kairuku (team 1, BabyAge 0.3).
    let tamed = w.spawn_actor("Para_Character_BP_C", loc(100.0));
    set_i32(&mut w, tamed, "TargetingTeam", TAMED_TEAM_BASE + TRIBE_ID);
    set_str(&mut w, tamed, "TamedName", "Perry");
    set_f32(&mut w, tamed, "TamedTimeStamp", 42.0);
    set_f32(&mut w, tamed, "BabyAge", 1.0);
    let baby = w.spawn_actor("Kairuku_Character_BP_C", loc(200.0));
    set_i32(&mut w, baby, "TargetingTeam", 1);
    set_f32(&mut w, baby, "BabyAge", 0.3);
    // Storage structure + its inventory component (no pawn outer).
    let storage = w.spawn_actor("StorageBox_Small_C", loc(300.0));
    let storage_inv = w.spawn_component(storage, "PrimalInventoryBP_Container_C", "ContainerInv_C").expect("container inventory");
    // OwnerInventory-only item: NO outer link at all.
    let stone = w.spawn_actor("PrimalItemResource_Stone_C", loc(300.0));
    set_u32(&mut w, stone, "ItemQuantity", 9);
    set_obj_ref(&mut w, stone, "OwnerInventory", storage_inv);
    assert!(w.objects().outer_of(stone).is_none(), "fixture: stone has no Outer");
    // Survivor pawn + status component with indexed current values.
    let pawn = w.spawn_actor("PlayerPawnTest_Male_C", loc(50.0));
    set_u64(&mut w, pawn, "LinkedPlayerDataID", PLAYER_DATA_ID);
    set_str(&mut w, pawn, "OpenArkSteamId", &STEAM_ID.to_string());
    let inv = w.spawn_component(pawn, "PrimalInventoryBP_Player_C", "PrimalInventoryBP_Player_C_1").expect("player inventory");
    let status_comp = w.spawn_component(pawn, "PrimalCharacterStatusComponent_C", "StatusComp_C").expect("status component");
    set_indexed_f32(&mut w, status_comp, "CurrentStatusValues", 0, 77.0);
    set_indexed_f32(&mut w, status_comp, "CurrentStatusValues", 1, 66.0);
    let hatchet = w.spawn_actor("PrimalItemWeapon_StoneHatchet_C", loc(50.0));
    w.objects_mut().set_outer(hatchet, inv);
    set_u32(&mut w, hatchet, "ItemQuantity", 1);
    set_str(&mut w, hatchet, "OpenArkItemId", "880001");
    set_str(&mut w, hatchet, "OpenArkEquipSlot", "Weapon");

    let before = props_snapshot(&w);
    let profiles: HashMap<String, ArkProfile> = [(STEAM_ID.to_string(), make_profile())].into_iter().collect();
    let mut live = LiveDispatchers::new();
    let report = hydrate_live_dispatchers_from_world(&w, &profiles, &HashMap::new(), &TribeRegistry::new(), &mut live);
    // Turret power: no generator -> unpowered.
    assert_eq!(report.powered_turrets, 0, "no generator: zero powered turrets");
    assert!(live.structures.turrets.values().all(|t| !t.powered), "turret.powered=false without generator");
    // Wild baby never tracked; only the tamed Parasaur is a dino record.
    assert_eq!(report.dinos, 2, "telemetry counts every seen dino: {report:?}");
    assert_eq!(report.tamed_dinos, 1);
    assert_eq!(live.dinos.dinos.len(), 1, "only the tamed dino enters DinoClusterState");
    assert!(live.dinos.dinos.iter().all(|d| !d.species.to_ascii_lowercase().contains("kairuku")), "wild baby Kairuku not in DinoClusterState");
    assert!(live.dino_world_ids.values().all(|&oid| oid != baby), "wild baby has no dino world mapping");
    // Disjoint combatant ids: dino in the offset range, player in 1..1e9.
    let dino_record_id = live.dinos.dinos[0].id;
    assert!(live.combat.players.contains_key(&(DINO_COMBATANT_ID_OFFSET + dino_record_id)), "dino combatant offset");
    // OwnerInventory-only stone landed in the storage container.
    assert!(live.container_inventories.contains_key(&storage_inv), "storage inventory hydrated");
    assert!(live.container_inventories[&storage_inv].inv.items.iter().any(|i| i.class_name.contains("Stone") && i.quantity == 9), "OwnerInventory-only item hydrated into container");

    // Player join: indexed status read + real equipped weapon (hatchet, not pistol).
    let mut gp = GameplayWorld::new(ServerRules::default());
    gp.profiles.insert(STEAM_ID.to_string(), make_profile());
    let _seeded = hydrate_player_into_live(&w, &gp, 1, STEAM_ID, &mut live);
    let player_state = &live.combat.players[&1u64];
    assert_eq!(player_state.combatant.status.current_values[0], 77.0, "indexed CurrentStatusValues[0] read from status comp");
    assert_eq!(player_state.combatant.status.current_values[1], 66.0, "indexed CurrentStatusValues[1] read from status comp");
    assert_ne!(player_state.weapon.def.name, "SimplePistol", "equipped hatchet must not become a hardcoded pistol");
    assert!(player_state.weapon.def.name.to_ascii_lowercase().contains("hatchet"), "real equipped weapon hydrated: {}", player_state.weapon.def.name);

    // Suicide -> flush: death bag carries real loot; status round-trips indexed.
    let events = live.combat.dispatch(CombatServerRpc::Suicide { player: 1 }, 30.0);
    assert!(events.iter().any(|e| matches!(e, ark_server::rpc_combat::CombatClientEvent::DeathBagSpawned { .. })), "death bag event: {events:?}");
    let flush = flush_live_mutations_to_world(&mut w, &mut live);
    assert!(flush.death_bags_spawned >= 1, "death bag spawned: {flush:?}");
    assert!(flush.player_status_updated >= 1, "player status flushed: {flush:?}");
    assert!(find_by_class(&w, "droppeditem").is_some(), "death bag actor in World");
    // Loot: the hatchet item object now lives under the death-bag inventory.
    let mut bag_has_hatchet = false;
    for id in w.objects().iter_ids() {
        if !w.objects().is_active(id) {
            continue;
        }
        let Some(c) = w.objects().class_of(id) else { continue };
        if !w.names().resolve(c).contains("StoneHatchet") {
            continue;
        }
        let outer = w.objects().outer_of(id);
        let via_ref = w.objects().get_obj_ref(id, w.names(), "OwnerInventory");
        if outer.is_some() || via_ref.is_some() {
            bag_has_hatchet = true;
        }
    }
    assert!(bag_has_hatchet, "death bag contains the dead player's hatchet loot");
    // Baby untouched: 0 property diffs after hydrate+join+flush.
    let after = props_snapshot(&w);
    assert_eq!(before.get(&baby), after.get(&baby), "wild baby Kairuku properties must be byte-identical after flush");
    assert_eq!(w.objects().get_i32(baby, w.names(), "TargetingTeam"), Some(1), "wild baby TargetingTeam untouched");
    // Tamed team + timestamp survive flush.
    assert_eq!(w.objects().get_i32(tamed, w.names(), "TargetingTeam"), Some(TAMED_TEAM_BASE + TRIBE_ID), "tamed team >=50_000 after flush");
    assert_eq!(w.objects().get_f32(tamed, w.names(), "TamedTimeStamp"), Some(42.0), "TamedTimeStamp preserved after flush");
    // Status round-trip: indexed props on the component, no invented pawn props.
    let read_back = |idx: i32| {
        w.objects().find_property(status_comp, w.names(), "CurrentStatusValues", idx).map(|p| {
            let b = w.objects().property_bytes(&p);
            f32::from_le_bytes([b[0], b[1], b[2], b[3]])
        })
    };
    assert_eq!(read_back(0), Some(77.0), "CurrentStatusValues[0] round-trips on status comp");
    assert_eq!(read_back(1), Some(66.0), "CurrentStatusValues[1] round-trips on status comp");
    assert!(w.objects().find_property(pawn, w.names(), "CurrentStatusValues_0", 0).is_none(), "no invented CurrentStatusValues_0 on pawn");
}

fn wait_server_up(query_addr: SocketAddr) {
    let sock = UdpSocket::bind("127.0.0.1:0").expect("bind A2S probe");
    sock.set_read_timeout(Some(Duration::from_millis(80))).expect("probe timeout");
    let req = b"\xff\xff\xff\xffTSource Engine Query\0";
    let mut buf = [0u8; RECV_BUF];
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        let _ = sock.send_to(req, query_addr);
        if sock.recv_from(&mut buf).is_ok() {
            return;
        }
    }
    panic!("server at {query_addr} never answered A2S probe");
}

fn pump_for(client: &mut HeadlessClient, dur: Duration) {
    let deadline = Instant::now() + dur;
    while Instant::now() < deadline {
        client.pump_step();
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn client_pc_cache() -> ClassNetCache {
    let mut cache = SHOOTER_PLAYER_CONTROLLER.build_class_net_cache();
    let inherited = find_gen_class("ShooterPlayerController").expect("gen ShooterPlayerController").build_inherited_class_net_cache();
    for def in &inherited.functions {
        if let Some(idx) = inherited.index_of(&def.name)
            && cache.index_of(&def.name).is_none()
            && cache.get_by_index(idx).is_none()
        {
            cache.add_alias_or_rpc(def.name.clone(), idx, def.clone());
        }
    }
    cache
}

struct HeadlessClient {
    sock: UdpSocket,
    conn: NetConnection,
    pm: PackageMapClient,
    guid_cache: NetGuidCache,
    pc_layout: RepLayout,
    pc_cache: ClassNetCache,
    started: Instant,
    hello_sent: bool,
    steam_id: u64,
    player_name: String,
    got_challenge: bool,
    sent_join: bool,
    pc_guid: Option<NetworkGuid>,
    pc_channel: Option<u32>,
    received_rpc_names: Vec<String>,
}

impl HeadlessClient {
    fn connect(addr: SocketAddr, steam_id: u64, player_name: &str) -> Self {
        let sock = UdpSocket::bind("127.0.0.1:0").expect("bind client UDP");
        sock.connect(addr).expect("connect client UDP");
        sock.set_nonblocking(true).expect("nonblocking client UDP");
        Self {
            sock,
            conn: NetConnection::new(),
            pm: PackageMapClient::new(),
            guid_cache: NetGuidCache::new(),
            pc_layout: SHOOTER_PLAYER_CONTROLLER.build_rep_layout(),
            pc_cache: client_pc_cache(),
            started: Instant::now(),
            hello_sent: false,
            steam_id,
            player_name: player_name.to_string(),
            got_challenge: false,
            sent_join: false,
            pc_guid: None,
            pc_channel: None,
            received_rpc_names: Vec::new(),
        }
    }

    fn joined(&self) -> bool {
        self.sent_join && self.pc_guid.is_some()
    }

    fn flush(&mut self) -> Result<(), String> {
        let now = self.started.elapsed().as_secs_f64();
        for (_pid, pkt) in self.conn.flush_net(now) {
            self.sock.send(&pkt).map_err(|e| format!("client UDP send: {e}"))?;
        }
        Ok(())
    }

    fn send_hello(&mut self) -> Result<(), String> {
        self.hello_sent = true;
        self.conn.send_bunch(
            ControlMessage::Hello {
                is_little_endian: 1,
                client_info: "OpenARKLiveSyncClient".to_string(),
                remote_network_version: HandshakeConfig::default().network_version,
                remote_network_features: HandshakeConfig::default().network_features,
                checksum_guid: Guid::ZERO,
                client_checksum: 0,
            }
            .to_bunch(true),
        )?;
        self.flush()
    }

    fn pump_step(&mut self) {
        if !self.hello_sent {
            let _ = self.send_hello();
        }
        let mut buf = [0u8; RECV_BUF];
        match self.sock.recv(&mut buf) {
            Ok(n) => {
                let now = self.started.elapsed().as_secs_f64();
                if let Ok(res) = self.conn.received_packet(&buf[..n], now) {
                    for bunch in res.delivered_bunches {
                        if let Err(e) = self.handle_bunch(bunch) {
                            panic!("headless client decode: {e}");
                        }
                    }
                }
            }
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut | std::io::ErrorKind::ConnectionRefused | std::io::ErrorKind::Interrupted
                ) => {}
            Err(e) => panic!("headless client recv: {e}"),
        }
        let _ = self.flush();
    }

    fn handle_bunch(&mut self, bunch: ark_server_net::packet::Bunch) -> Result<(), String> {
        if bunch.ch_index == CONTROL_CHANNEL_INDEX && bunch.ch_type == ChannelType::Control {
            for msg in ControlMessage::decode_bunch(&bunch)? {
                match msg {
                    ControlMessage::Challenge { .. } if !self.got_challenge => {
                        self.got_challenge = true;
                        let url = format!("/TheIsland?Name={}?Password={}", self.player_name, JOIN_PASSWORD);
                        self.conn.send_bunch(
                            ControlMessage::Login {
                                client_response: "OK".into(),
                                request_url: url,
                                unique_id: UniqueNetIdRepl::steam(self.steam_id),
                                flags: 0,
                            }
                            .to_bunch(false),
                        )?;
                        self.flush()?;
                    }
                    ControlMessage::Welcome { .. } if !self.sent_join => {
                        self.sent_join = true;
                        self.conn.send_bunch(ControlMessage::Netspeed { net_speed: 65_536 }.to_bunch(false))?;
                        self.conn.send_bunch(ControlMessage::Join { join_token: 42 }.to_bunch(false))?;
                        self.flush()?;
                    }
                    ControlMessage::Failure { error_msg } => panic!("server rejected handshake: {error_msg}"),
                    _ => {}
                }
            }
            return Ok(());
        }
        if bunch.ch_type != ChannelType::Actor {
            return Ok(());
        }
        let Ok(mut r) = bunch.reader() else { return Ok(()) };
        if bunch.has_guids {
            let _ = self.pm.read_export_block(&mut r, &mut self.guid_cache);
        }
        if bunch.has_must_be_mapped_guids && let Ok(cnt) = r.read_u16() {
            for _ in 0..cnt {
                let _ = r.read_u32();
            }
        }
        let mut cur_actor = self.pc_guid.unwrap_or(NetworkGuid::INVALID);
        if bunch.open
            && let Ok(spawn) = ActorSpawnHeader::read_from(&mut r, &mut self.pm, &mut self.guid_cache)
        {
            cur_actor = spawn.actor_guid;
            let path = self.guid_cache.full_path(spawn.actor_guid).unwrap_or_default();
            if self.pc_guid.is_none() && path.contains("ShooterPlayerController") {
                self.pc_guid = Some(spawn.actor_guid);
                self.pc_channel = Some(bunch.ch_index);
            }
        }
        // Drain content blocks; decode RPC blocks with the PC cache and record names.
        // Property blocks and subobject blocks are skipped payload-wise (best effort:
        // subobject RPCs belong to other caches and simply don't decode here).
        while r.bits_left() >= 2 {
            let Ok(hdr) = ContentBlockHeader::read_from(&mut r, cur_actor, &mut self.pm, &mut self.guid_cache) else {
                break;
            };
            if hdr.is_deleted_subobject() {
                continue;
            }
            let Ok(payload_bits) = r.read_int_packed() else { break };
            let Ok(payload) = r.read_bits(payload_bits as usize) else { break };
            if !hdr.has_rep_layout && let Ok(mut pr) = BitReader::new(&payload, payload_bits as usize)
                && let Ok(rpc) = self.pc_cache.decode_rpc(&mut pr, &mut self.pm, &mut self.guid_cache)
            {
                self.received_rpc_names.push(rpc.function_name);
            }
        }
        Ok(())
    }

    fn send_stock_rpc(&mut self, rpc_name: &str) {
        let (ch_idx, pc_guid) = (self.pc_channel.expect("pc channel known"), self.pc_guid.expect("pc guid known"));
        let def = self.pc_cache.get_by_index(self.pc_cache.index_of(rpc_name).unwrap_or(u32::MAX)).cloned();
        let args: Vec<PropValue> = match &def {
            Some(def) => def.params.iter().map(|(_, ty)| ty.default_value()).collect(),
            None => Vec::new(),
        };
        let ch = ActorChannel::new(ch_idx, pc_guid, &self.pc_layout);
        match ch.build_rpc_bunch(&self.pc_cache, pc_guid, rpc_name, &args, &mut self.pm, &self.guid_cache) {
            Ok((bunch, _)) => {
                self.conn.send_bunch(bunch).expect("queue rpc bunch");
                self.flush().expect("flush rpc bunch");
            }
            Err(e) => panic!("client encode {rpc_name}: {e}"),
        }
    }
}

#[allow(dead_code)]
fn _unused(_: FullInventory, _: Rotator) {}

/// Stage 88.58 strict zero-encode-failure proof (in-process `NetworkRuntime`):
/// EVERY outbound `Client*` emitter category returns `true` through the real
/// `send_stock_client_rpc` -> `ClassNetCache::encode_rpc` path (0 fallbacks),
/// the un-shadowed `ServerRequestMySpawnPoints`/`ServerRequestDinoOrderGroups`
/// reach `LiveDispatchers` over the real router/UDP packet path, and
/// `flush_tribes_to_dir` persists tribe + TribeSocial state to `.arktribe`.
#[test]
fn every_outbound_client_rpc_encodes_with_exact_stock_params() {
    use ark_gameplay::inventory::{ContainerSpoilPreset, PrimalItem};
    use ark_gameplay::structures_full::Bed;
    use ark_server::rpc_inventory::InventoryClientEvent as InvE;
    use ark_server::rpc_structures::StructureClientEvent as StructE;

    let mut srv = NetworkRuntime::bind(
        "127.0.0.1",
        0,
        0,
        0,
        false,
        String::new(),
        "OpenARK Stage88.58 Test".into(),
        "TheIsland".into(),
        "/Game/Maps/TheIslandSubMaps/TheIsland".into(),
        None,
        10,
        true,
        false,
        &[],
    )
    .expect("bind NetworkRuntime");

    // Real handshake in-process (Hello/Login/Netspeed/Join -> PlayerJoined).
    let peer: SocketAddr = "127.0.0.1:59058".parse().unwrap();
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
                request_url: "TheIsland?Name=EncodeTester".into(),
                unique_id: UniqueNetIdRepl::steam(76561198000005858),
                flags: 0,
            }
            .to_bunch(false),
        )
        .unwrap();
    client.send_bunch(ControlMessage::Netspeed { net_speed: 60_000 }.to_bunch(false)).unwrap();
    client.send_bunch(ControlMessage::Join { join_token: 58 }.to_bunch(false)).unwrap();
    let mut cid = None;
    for (_, pkt) in client.flush_net(t) {
        t += 0.01;
        let (replies, evs) = srv.udp.net.on_udp_packet(peer, &pkt, t).unwrap();
        for (_, r) in replies {
            let _ = client.received_packet(&r, t).unwrap();
        }
        for ev in evs {
            if let ark_server_net::server::ServerEvent::PlayerJoined { connection_id, .. } = ev {
                cid = Some(connection_id);
            }
        }
    }
    let cid = cid.expect("PlayerJoined");
    let guids = srv
        .spawn_stock_post_join_player(&PostJoinPlayerConfig {
            connection_id: cid,
            steam_id: 76561198000005858,
            player_id: 58,
            player_name: "EncodeTester".into(),
            tribe_name: "EncodeTribe".into(),
            targeting_team: 50_058,
            spawn_location: ark_server_net::bitstream::Vec3::new(10.0, 20.0, 96.0),
            spawn_rotation: ark_server_net::bitstream::Rotator::ZERO,
            max_health: 100.0,
            current_health: 100.0,
            max_inventory_weight: 200.0,
            base_character_level: 1,
            include_unique_id: true,
        })
        .expect("spawn post-join player");
    srv.player_guids.insert(cid, guids);
    let _ = srv.udp.net.tick_replicate(0.05, t + 0.05);

    // Inherited lookup + loud arity failure (no silent zero-arg degrade).
    assert!(
        srv.send_stock_client_rpc(cid, guids.player_controller, "ShooterPlayerController", "ClientMessage", &[
            PropValue::Str("hi".into()),
            PropValue::Name(ark_server_net::bitstream::NetName::Dynamic { name: "Event".into(), number: 0 }),
            PropValue::Float(6.0),
        ])
        .is_ok(),
        "inherited PlayerController::ClientMessage must encode on ShooterPlayerController"
    );
    let bad = srv.send_stock_client_rpc(cid, guids.player_controller, "ShooterPlayerController", "ClientMessage", &[PropValue::Str("hi".into())]);
    assert!(bad.is_err() && bad.as_ref().unwrap_err().contains("arity mismatch"), "1-arg ClientMessage must fail loudly: {bad:?}");

    // Seed live state: combatant, inventory (armor-slot item), bed, structure actor.
    let player = u64::from(cid.max(1));
    {
        use ark_gameplay::status::{CharacterStatus, STAT_COUNT, StatMultipliers, StatusSpeciesDefaults};
        let status = CharacterStatus::new(StatusSpeciesDefaults::human_player(), [0; STAT_COUNT], false, &StatMultipliers::official_defaults());
        let combatant = ark_gameplay::combat_full::Combatant::new(player, "EncodeTester", "Player", status);
        srv.live.combat.register_player(combatant, ark_gameplay::combat_full::WeaponDef::simple_pistol(), 24, 100.0);
    }
    let mut inv = FullInventory::new(120, 300.0, ContainerSpoilPreset::PlayerOrGround);
    inv.inv.add_item(PrimalItem::resource(0, "Thatch_C", 50, 100, 0.1), 1.0);
    let item_id = inv.inv.items[0].id;
    inv.armor[2] = Some(item_id);
    srv.live.inventories.insert(cid, inv);
    srv.live.structures.beds.insert(77, Bed::new(ark_gameplay::structures_full::BedKind::SimpleBed, TRIBE_ID, player));
    srv.live.tribes.create_tribe(TRIBE_ID, "EncodeTribe", player, ark_gameplay::structures::TribeGovernance::default());
    srv.live.tribes.add_member(TRIBE_ID, player, true, 10);
    let struct_oid = ObjectId { index: 4242, generation: 0 };
    let struct_guid = srv
        .udp
        .net
        .spawn_actor(
            "PrimalStructure",
            srv.archetype_structure,
            "EncodeStructure_4242",
            ark_server_net::bitstream::Vec3::new(100.0, 0.0, 100.0),
            ark_server_net::bitstream::Rotator::ZERO,
        )
        .expect("spawn structure actor");
    srv.world_to_net_guid.insert(struct_oid, struct_guid);
    srv.net_guid_to_world.insert(struct_guid, struct_oid);
    srv.live.structure_world_ids.insert(77, struct_oid);

    // Stage 142 regression (Jon's live TheIsland join, beds = 8): pending
    // spawn-point list with 8 beds; ClientReceiveSpawnPoints must encode 8
    // REAL FSpawnPointInfo elements, not 8 empty structs (0 bits -> EOF).
    for sid in 80..87u32 {
        srv.live.structures.beds.insert(sid, Bed::new(ark_gameplay::structures_full::BedKind::SimpleBed, 9999, 9999));
    }
    srv.live.pending_spawn_point_lists.insert(cid, vec![77, 80, 81, 82, 83, 84, 85, 86]);

    // EVERY outbound category must encode (emit returns true per event).
    let pos = ark_gameplay::Vec3::new(10.0, 0.0, 100.0);
    let events: Vec<OutboundClientEvent> = vec![
        OutboundClientEvent::BpNotification("plain note".into()),
        OutboundClientEvent::BpNotification("ClientReceiveSpawnPoints:beds=8".into()),
        OutboundClientEvent::BpNotification("ClientDoMultiUse: wheel".into()),
        OutboundClientEvent::BpNotification("ClientReceiveTribeLog:tribe=1001:line-1".into()),
        OutboundClientEvent::BpNotification("ClientStartReceivingTribeLog:tribe=1001".into()),
        OutboundClientEvent::BpNotification("ClientEndReceivingTribeLog:tribe=1001".into()),
        OutboundClientEvent::BpNotification("ClientReceiveMyTribeOnlineList:tribe=1001:count=1:[7]".into()),
        OutboundClientEvent::BpNotification("ClientGetMessageOfTheDay:hello survivors".into()),
        OutboundClientEvent::BpNotification("ClientInviteToAlliance:alliance=3:name=Alpha:from=1001:to=1002".into()),
        OutboundClientEvent::BpNotification("SendTribeInviteData:invite-payload".into()),
        OutboundClientEvent::BpNotification("ClientSetArkTributeLimits:limitItems=true,limitDinos=false,limitCharacters=true,maxItems=10,maxDinos=20,maxCharacters=30,allowElementTransfer=true".into()),
        OutboundClientEvent::BpNotification("ClientUploadedDinosLoaded:count=2;a;b".into()),
        OutboundClientEvent::BpNotification("ClientUploadedCharactersLoaded:count=1;7".into()),
        OutboundClientEvent::BpNotification("ClientDownloadDinoRequestFinished:success=true".into()),
        OutboundClientEvent::BpNotification("ClientNotifyPaintFinished:PaintBatch { finished: true }".into()),
        OutboundClientEvent::BpNotification("ClientShowPaintingUI:PaintingStarted { char_id: 7 }".into()),
        OutboundClientEvent::BpNotification("PlayEmoteAnimation:EmotePlayed { emote_index: 7 }".into()),
        OutboundClientEvent::Inventory(InvE::ItemAdded { id: item_id, class: "Thatch_C".into(), quantity: 50 }),
        OutboundClientEvent::Inventory(InvE::ItemQuantityUpdated { id: item_id, quantity: 49 }),
        OutboundClientEvent::Inventory(InvE::ItemRemoved { id: item_id }),
        OutboundClientEvent::Inventory(InvE::EquipmentChanged { item_id }),
        OutboundClientEvent::Inventory(InvE::HotbarChanged { slot: 0, item_id: Some(item_id) }),
        OutboundClientEvent::Inventory(InvE::CraftQueueUpdated { entries: 2 }),
        OutboundClientEvent::Inventory(InvE::CraftCompleted { instant: true }),
        OutboundClientEvent::Inventory(InvE::FolderChanged { name: "Tools".into() }),
        OutboundClientEvent::Inventory(InvE::RemoteInventoryOpened),
        OutboundClientEvent::Inventory(InvE::Transferred { item_id, quantity: 4, to_remote: true }),
        OutboundClientEvent::Structure(StructE::Placed { structure_id: 77 }),
        OutboundClientEvent::Structure(StructE::Demolished { structure_id: 77, destroyed: vec![77], returned_items: vec![] }),
        OutboundClientEvent::Structure(StructE::BedSpawnAllowed { structure_id: 77, player_id: player }),
        OutboundClientEvent::Structure(StructE::FastTravelCompleted { player_id: player, from: 77, to: 78, dropped_at_origin: vec![] }),
        OutboundClientEvent::Combat(ark_server::rpc_combat::CombatClientEvent::WeaponFiredMulticast { player, weapon: "Pistol", pellets: 1 }),
        OutboundClientEvent::Combat(ark_server::rpc_combat::CombatClientEvent::ProjectileSpawned { id: 9, owner: player, pos }),
        OutboundClientEvent::Combat(ark_server::rpc_combat::CombatClientEvent::Explosion { pos, damage: 10.0, radius_cm: 300.0 }),
        OutboundClientEvent::Combat(ark_server::rpc_combat::CombatClientEvent::GrappleAttached { player, anchor: pos, rope_length_cm: 500.0 }),
        OutboundClientEvent::Combat(ark_server::rpc_combat::CombatClientEvent::HitNotify { attacker: player, target: player, damage: 12.0, instant_torpor: 0.0, over_time_torpor: 0.0, armor_durability_loss: 0.0 }),
        OutboundClientEvent::Combat(ark_server::rpc_combat::CombatClientEvent::Died { player, tribe_log_entry: "EncodeTester died".into() }),
        OutboundClientEvent::Combat(ark_server::rpc_combat::CombatClientEvent::Respawned { player }),
        OutboundClientEvent::Combat(ark_server::rpc_combat::CombatClientEvent::LevelUpApplied { player, stat: ark_gameplay::status::Stat::Health, new_level: 3 }),
        OutboundClientEvent::DinoCluster(ark_server::rpc_dinos_cluster::DinoClusterClientEvent::OrderGroupSet { dino_id: 42, group: 2 }),
        OutboundClientEvent::DinoCluster(ark_server::rpc_dinos_cluster::DinoClusterClientEvent::UploadedDino { key: "rex#42".into() }),
        OutboundClientEvent::DinoCluster(ark_server::rpc_dinos_cluster::DinoClusterClientEvent::UploadedDinosListing { keys: vec!["a".into(), "b".into()] }),
        OutboundClientEvent::DinoCluster(ark_server::rpc_dinos_cluster::DinoClusterClientEvent::UploadedCharactersListing { player_ids: vec![player] }),
        OutboundClientEvent::DinoCluster(ark_server::rpc_dinos_cluster::DinoClusterClientEvent::DownloadedDino { key: "rex#42".into(), dino_id: 42 }),
        OutboundClientEvent::DinoCluster(ark_server::rpc_dinos_cluster::DinoClusterClientEvent::ArkTributeLimits { no_tribute_downloads: true, allow_element_transfer: false }),
        // Stage 150-B unified-tick emitters (must also encode with 0 failures).
        OutboundClientEvent::Inventory(InvE::ItemRemoved { id: item_id }),
        OutboundClientEvent::Structure(StructE::TurretWarning { structure_id: 77, target_id: Some(player), remaining_secs: 1.5 }),
        OutboundClientEvent::Combat(ark_server::rpc_combat::CombatClientEvent::TurretFired { structure_id: 77, target: player, damage: 15.0, ammo_spent: 1 }),
        OutboundClientEvent::Combat(ark_server::rpc_combat::CombatClientEvent::AmmoUpdated { player, loaded_ammo: 5, reserve_ammo: 19 }),
        OutboundClientEvent::Combat(ark_server::rpc_combat::CombatClientEvent::BuffExpired { target: player, class: "PrimalBuff_Bola_C".into() }),
        OutboundClientEvent::DinoCluster(ark_server::rpc_dinos_cluster::DinoClusterClientEvent::EggLaid { species: "Dodo_C".into() }),
        OutboundClientEvent::DinoCluster(ark_server::rpc_dinos_cluster::DinoClusterClientEvent::EggHatched { dino_id: 4242, species: "Para_Character_BP_C".into() }),
        OutboundClientEvent::DinoCluster(ark_server::rpc_dinos_cluster::DinoClusterClientEvent::GestationStarted { species: "Equus_C".into(), duration_secs: 3600.0 }),
        OutboundClientEvent::DinoCluster(ark_server::rpc_dinos_cluster::DinoClusterClientEvent::BabyBorn { dino_id: 4243, species: "Equus_C".into() }),
        OutboundClientEvent::DinoCluster(ark_server::rpc_dinos_cluster::DinoClusterClientEvent::BabyGrown { dino_id: 4244 }),
    ];
    let sent = emit_client_events(&mut srv, cid, &events, 30.0);
    assert_eq!(sent, events.len(), "0 encode failures: every outbound emitter must return true ({sent}/{} encoded)", events.len());

    // Stage 142: every struct-array RPC param resolves to a non-empty struct
    // schema whose default element encodes STRICTLY POSITIVE bits (the old
    // empty-struct placeholder encoded exactly 0 bits per element).
    {
        use ark_server_net::bitstream::BitWriter;
        use ark_server_net::gen_layouts::{gen_param_prop_type, resolve_struct_type};
        use ark_server_net::replayout::{PropType, write_prop_value};
        assert_eq!(srv.live.pending_spawn_point_lists[&cid].len(), 8, "8-bed pending list retained for ClientReceiveSpawnPoints");
        let cases: &[(&str, &str, &str)] = &[
            ("ShooterPlayerState", "ClientReceiveSpawnPoints", "SpawnPointInfo"),
            ("ShooterPlayerController", "ClientUpdateInventoryCraftQueue", "ItemCraftQueueEntry"),
            ("ShooterPlayerController", "ClientSendFolderData", "ServerCustomFolder"),
            ("ShooterPlayerController", "ClientUploadedDinosLoaded", "ARKTributeDinoListing"),
            ("ShooterPlayerController", "ClientUploadedCharactersLoaded", "ArkTributePlayerDataListing"),
        ];
        for (class, rpc_name, struct_name) in cases {
            let resolved = resolve_struct_type(struct_name).unwrap_or_else(|| panic!("{struct_name} must resolve to a PDB schema"));
            assert!(resolved.empty_struct_name().is_none(), "{struct_name} schema must be non-empty");
            let spec = find_gen_class(class).unwrap_or_else(|| panic!("gen class {class}"));
            let rpc = spec.rpcs.iter().find(|r| r.name == *rpc_name).unwrap_or_else(|| panic!("{class}::{rpc_name}"));
            let array_param = rpc
                .params
                .iter()
                .map(gen_param_prop_type)
                .find(|ty| matches!(ty, PropType::DynamicArray(inner) if matches!(**inner, PropType::Struct { .. })))
                .unwrap_or_else(|| panic!("{class}::{rpc_name} must carry an Array<Struct> param"));
            let PropType::DynamicArray(elem_ty) = &array_param else { unreachable!() };
            let mut w = BitWriter::new();
            let mut pm = PackageMapClient::new();
            let cache = NetGuidCache::new();
            write_prop_value(&mut w, elem_ty, &elem_ty.default_value(), &mut pm, &cache)
                .unwrap_or_else(|e| panic!("{class}::{rpc_name} element {struct_name} must encode cleanly: {e}"));
            assert!(w.num_bits() > 0, "{class}::{rpc_name} {struct_name} element encodes 0 bits (silent struct)");
            // Non-empty array of 8 real elements also encodes cleanly end-to-end (8-bed live case).
            let eight = PropValue::Array(vec![elem_ty.default_value(); 8]);
            let mut w8 = BitWriter::new();
            write_prop_value(&mut w8, &array_param, &eight, &mut pm, &cache).expect("8-element struct array encodes");
            assert!(w8.num_bits() > 8 * w.num_bits(), "8 real {struct_name} elements must exceed 8x single-element bits incl. u16 count");
        }
        // The empty-field guard itself: encoding a schema-less struct errors, never 0 bits.
        let bogus = PropType::Struct { name: "NoSuchStruct".into(), fields: Vec::new() };
        let mut w = BitWriter::new();
        let mut pm = PackageMapClient::new();
        let cache = NetGuidCache::new();
        let err = write_prop_value(&mut w, &bogus, &PropValue::Struct(Vec::new()), &mut pm, &cache);
        assert!(err.as_ref().is_err_and(|e| e.contains("NoSuchStruct")), "empty struct must be refused loudly: {err:?}");
    }

    // Un-shadowed over the real router: ServerRequestMySpawnPoints sent on
    // the PlayerState channel queues a StockServerRpc (not a counter-only
    // handler) and LiveDispatchers answers with the hydrated bed list.
    srv.live.outbound.clear();
    let ps_ch_idx = srv.udp.net.clients[&cid].actor_channels[&guids.player_state].ch_index;
    let ps_layout = ark_server_net::stock_layouts::SHOOTER_PLAYER_STATE.build_rep_layout();
    let ps_cache = find_gen_class("ShooterPlayerState").expect("gen ShooterPlayerState").build_inherited_class_net_cache();
    let mut cpm = PackageMapClient::new();
    let ccache = NetGuidCache::new();
    let ps_ch = ActorChannel::new(ps_ch_idx, guids.player_state, &ps_layout);
    let (bunch, _) = ps_ch
        .build_rpc_bunch(&ps_cache, guids.player_state, "ServerRequestMySpawnPoints", &[PropValue::Int32(-1), PropValue::Object(NetworkGuid::INVALID)], &mut cpm, &ccache)
        .expect("client encodes ServerRequestMySpawnPoints");
    client.send_bunch(bunch).unwrap();
    srv.rpc_queue.lock().unwrap().clear();
    for (_, pkt) in client.flush_net(t + 1.0) {
        let _ = srv.udp.net.on_udp_packet(peer, &pkt, t + 1.01).unwrap();
    }
    let queued: Vec<String> = srv
        .rpc_queue
        .lock()
        .unwrap()
        .iter()
        .map(|r| match r {
            ark_server::net_bridge::PendingRpc::StockServerRpc { rpc_name, .. } => rpc_name.clone(),
            other => format!("{other:?}"),
        })
        .collect();
    assert!(queued.iter().any(|n| n == "ServerRequestMySpawnPoints"), "un-shadowed spawn-points request must queue StockServerRpc, got {queued:?}");

    // Runtime leg: handle_stock_rpc collects only the owned/tribe bed and
    // the queued emit encodes ClientReceiveSpawnPoints on PlayerState.
    srv.live.handle_stock_rpc(cid, "ServerRequestMySpawnPoints", &[PropValue::Int32(-1), PropValue::Object(NetworkGuid::INVALID)], 31.0);
    assert_eq!(srv.live.pending_spawn_point_lists.get(&cid).cloned(), Some(vec![77]), "hydrated bed returned");
    let emitted = emit_queued_client_events(&mut srv, cid, 31.0);
    assert!(emitted >= 1, "spawn-points response emitted: {emitted}");

    // Un-shadowed order groups: a tracked tamed dino yields a real refresh.
    let mut dino = ark_gameplay::dinos_breeding_cluster::DinoRecord::new(42, "Para_Character_BP_C", ark_gameplay::dinos_breeding_cluster::Sex::Female);
    dino.tamed = true;
    dino.tribe_id = TRIBE_ID as u64;
    dino.owner_player_id = player;
    dino.ordering_group = 2;
    srv.live.dinos.dinos.push(dino);
    let n = srv.live.handle_stock_rpc(cid, "ServerRequestDinoOrderGroups", &[], 32.0);
    assert!(n >= 1, "order-group request answered from live dinos");
    let emitted = emit_queued_client_events(&mut srv, cid, 32.0);
    assert!(emitted >= 1, "ClientRefreshDinoOrderGroup emitted: {emitted}");

    // TribeSocial flush: rename + governance + log persist to .arktribe.
    srv.live.tribes.tribes.get_mut(&TRIBE_ID).expect("tribe").name = "EncodeTribePrime".into();
    srv.live.tribe_social.governments.insert(
        TRIBE_ID,
        ark_server::rpc_tribe_social::TribeGovernmentState { pin_code_mode: 1, dino_ownership_mode: 2, structure_ownership_mode: 1, dino_taming_mode: 0, dino_unclaim_admin_only: 1 },
    );
    for i in 0..5 {
        srv.live.tribe_social.handle(
            ark_server::rpc_tribe_social::TribeSocialRequest::AppendLog { tribe: TRIBE_ID, line: format!("flush-line-{i}") },
            &mut srv.live.tribes,
        );
    }
    let dir = temp_dir("tribe-flush");
    let written = flush_tribes_to_dir(&srv.live, &dir).expect("flush tribes");
    assert_eq!(written, 1);
    let bytes = std::fs::read(dir.join(format!("{TRIBE_ID}.arktribe"))).expect(".arktribe written");
    let parsed = ArkTribe::read(&bytes).expect(".arktribe parses");
    assert_eq!(parsed.tribe_name().as_deref(), Some("EncodeTribePrime"), "tribe rename persisted");
    assert_eq!(parsed.members_player_data_ids(), vec![player as u32], "membership persisted");
    assert_eq!(parsed.tribe_log().len(), 5, "tribe log persisted: {:?}", parsed.tribe_log());
    assert_eq!(parsed.set_government(), Some(true), "government persisted");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Stage 150-B E2E (in-process, no UDP boot): `tick_all_subsystems` drives the
/// whole split-brain set — powered turret fires/consumes ammo/damages/emits,
/// unpowered turret stays silent, fertilized egg incubates & hatches, mating
/// lays an egg, a powered fridge spoils meat far slower than unpowered
/// inventory, and a queued craft completes with `CraftCompleted` + added item.
#[test]
fn stage150b_tick_all_subsystems_drives_every_engine() {
    use ark_gameplay::dinos_breeding_cluster::{DinoRecord, FertilizedEgg, Sex};
    use ark_gameplay::inventory::{ContainerSpoilPreset, PrimalItem};
    use ark_gameplay::status::{CharacterStatus, STAT_COUNT, Stat, StatMultipliers, StatusSpeciesDefaults};
    use ark_gameplay::structures_full::{TargetCategory, TurretTarget};
    use ark_server::live_world_sync::OutboundClientEvent as ObE;
    use ark_server::rpc_combat::CombatClientEvent as CombatE;

    let (mut world, fx) = build_fixture();
    let profiles: HashMap<String, ArkProfile> = [(STEAM_ID.to_string(), make_profile())].into_iter().collect();
    let tribe_files: HashMap<i32, ArkTribe> = [(TRIBE_ID, make_tribe())].into_iter().collect();
    let mut live = LiveDispatchers::new();
    let report = hydrate_live_dispatchers_from_world(&world, &profiles, &tribe_files, &TribeRegistry::new(), &mut live);
    assert_eq!(report.powered_turrets, 1, "fixture generator powers the turret at hydration");
    let mut gp = GameplayWorld::new(ServerRules::default());
    gp.profiles.insert(STEAM_ID.to_string(), make_profile());
    let _ = hydrate_player_into_live(&world, &gp, 1, STEAM_ID, &mut live);

    let turret_sid = fx.turret.index + 1;
    let gen_sid = live
        .structure_world
        .structures
        .iter()
        .find(|(_, s)| s.class_name.to_ascii_lowercase().contains("generator"))
        .map(|(id, _)| *id)
        .expect("fixture generator");
    let enemy_pos = Vec3::new(2_500.0, 0.0, 100.0);
    {
        let status = CharacterStatus::new(StatusSpeciesDefaults::human_player(), [0; STAT_COUNT], false, &StatMultipliers::official_defaults());
        let mut enemy = ark_gameplay::combat_full::Combatant::new(2, "Enemy", "Player", status);
        enemy.position = enemy_pos;
        live.combat.register_player(enemy, ark_gameplay::combat_full::WeaponDef::simple_pistol(), 24, 100.0);
    }
    let full_health = live.combat.players[&2].combatant.status.current_values[Stat::Health.index()];
    let targets = [TurretTarget::new(2, TargetCategory::PlayerOnFoot, 0, enemy_pos, true)];
    let ammo0 = live.structures.turrets[&turret_sid].ammo;
    assert!(ammo0 > 0, "fixture turret loaded");

    let mut now = 100.0f64;
    // Tick 1: Medium range warning is counting down (or already fired).
    live.outbound.clear();
    let ev1 = live.tick_all_subsystems(&mut world, 1.0, now, &targets);
    assert_eq!(live.outbound.len(), ev1.len(), "tick events queued 1:1 for emit_queued_client_events");
    now += 1.0;
    let ev2 = live.tick_all_subsystems(&mut world, 1.0, now, &targets);
    let fired: Vec<_> = ev1.iter().chain(ev2.iter()).filter(|e| matches!(e, ObE::Combat(CombatE::TurretFired { .. }))).collect();
    assert!(!fired.is_empty(), "powered turret must fire at the enemy within 2 ticks: {ev1:?} {ev2:?}");
    assert!(live.structures.turrets[&turret_sid].powered, "turret powered after grid solve");
    assert!(live.structures.powered_structures.contains(&turret_sid), "powered set contains turret");
    let ammo1 = live.structures.turrets[&turret_sid].ammo;
    assert!(ammo1 < ammo0, "turret consumed ammo: {ammo0} -> {ammo1}");
    let hp = live.combat.players[&2].combatant.status.current_values[Stat::Health.index()];
    assert!(hp < full_health && hp > 0.0, "turret damaged the enemy: {full_health} -> {hp}");

    // Unpower the generator: the grid solve unpowers the turret and it goes silent.
    let ev = live.structures.handle(
        StructureServerRpc::ToggleActivation { player_id: PLAYER_DATA_ID, structure_id: gen_sid, active: false },
        &live.tribes.clone(),
        &mut live.structure_world,
        now,
    );
    assert!(matches!(ev.first(), Some(ark_server::rpc_structures::StructureClientEvent::ActivationToggled { active: false, .. })), "{ev:?}");
    assert!(live.structures.grid_dirty, "generator toggle dirty-flags the grid");
    now += 1.0;
    let ev3 = live.tick_all_subsystems(&mut world, 1.0, now, &targets);
    now += 1.0;
    let ev4 = live.tick_all_subsystems(&mut world, 1.0, now, &targets);
    assert!(!live.structures.turrets[&turret_sid].powered, "unpowered generator: turret.powered=false after solve");
    assert_eq!(live.structures.turrets[&turret_sid].ammo, ammo1, "unpowered turret consumes no ammo");
    assert!(
        !ev3.iter().chain(&ev4).any(|e| matches!(e, ObE::Combat(CombatE::TurretFired { .. }))),
        "unpowered turret stays silent"
    );

    // Repower: firing resumes.
    let _ = live.structures.handle(
        StructureServerRpc::ToggleActivation { player_id: PLAYER_DATA_ID, structure_id: gen_sid, active: true },
        &live.tribes.clone(),
        &mut live.structure_world,
        now,
    );
    now += 1.0;
    let _ = live.tick_all_subsystems(&mut world, 1.0, now, &targets);
    assert!(live.structures.turrets[&turret_sid].ammo < ammo1, "repowered turret fires again");

    // --- Breeding: near-hatch egg incubates & hatches; mating pair lays an egg.
    live.dinos.eggs.push(FertilizedEgg {
        species: "Para_Character_BP_C".into(),
        sex: Sex::Female,
        incubation_progress: 0.9999,
        incubation_remaining_secs: 0.5,
        health: 1.0,
        temp_min: 20.0,
        temp_max: 30.0,
        mother_wild_points: [1; STAT_COUNT],
        father_wild_points: [1; STAT_COUNT],
        baby_wild_points: [1; STAT_COUNT],
        mother_colors: [0; 6],
        father_colors: [0; 6],
        baby_colors: [0; 6],
        inherited_computed: true,
        mutations_female: 0,
        mutations_male: 0,
        owner_player_id: PLAYER_DATA_ID,
        tribe_id: TRIBE_ID as u64,
        spoiled: false,
        egg_class: String::new(),
        location: [2_600.0, 0.0, 100.0],
        rotation: [0.0; 3],
    });
    let mk = |id: u64, sex: Sex, progress: f32| {
        let mut d = DinoRecord::new(id, "Dodo_C", sex);
        d.tamed = true;
        d.owner_player_id = PLAYER_DATA_ID;
        d.tribe_id = TRIBE_ID as u64;
        d.enable_mating = true;
        d.mating_progress = progress;
        d.location = [2_600.0, 0.0, 100.0];
        d
    };
    live.dinos.add_dino(mk(5001, Sex::Female, 0.99));
    live.dinos.add_dino(mk(5002, Sex::Male, 0.0));
    now += 1.0;
    let evb = live.tick_all_subsystems(&mut world, 1.0, now, &[]);
    assert!(
        evb.iter().any(|e| matches!(e, ObE::DinoCluster(ark_server::rpc_dinos_cluster::DinoClusterClientEvent::EggHatched { species, .. }) if species == "Para_Character_BP_C")),
        "fertilized egg hatched over ticks: {evb:?}"
    );
    assert!(
        live.dinos.dinos.iter().any(|d| d.species == "Para_Character_BP_C" && d.is_baby),
        "hatched baby entered the live dino registry"
    );
    assert!(
        evb.iter().any(|e| matches!(e, ObE::DinoCluster(ark_server::rpc_dinos_cluster::DinoClusterClientEvent::EggLaid { .. }))
            || !live.dinos.eggs.is_empty()),
        "mating pair laid an egg: {evb:?} eggs={:?}", live.dinos.eggs.len()
    );

    // --- Crafting: queued craft completes over ticks and adds the output item.
    {
        let inv = live.inventories.get_mut(&1).expect("player inventory");
        let recipe = ark_gameplay::inventory::CraftingRecipe {
            output_class: "StoneHatchet_C".into(),
            output_quantity: 1,
            output_max_stack: 1,
            output_weight: 1.0,
            craft_time_secs: 2.0,
            crafting_xp: 4.0,
            requires_active_fuel: false,
            requirements: vec![ark_gameplay::inventory::CraftingRequirement {
                item_class: "PrimalItemResource_Stone_C".into(),
                quantity: 3,
            }],
        };
        assert!(inv.inv.queue_craft_two_way(None, recipe, 1), "craft queued against held stone");
    }
    let mut completed = false;
    let mut added = false;
    for _ in 0..6 {
        now += 1.0;
        let evc = live.tick_all_subsystems(&mut world, 1.0, now, &[]);
        completed |= evc.iter().any(|e| matches!(e, ObE::Inventory(ark_server::rpc_inventory::InventoryClientEvent::CraftCompleted { instant: false })));
        added |= evc.iter().any(|e| matches!(e, ObE::Inventory(ark_server::rpc_inventory::InventoryClientEvent::ItemAdded { class, .. }) if class == "StoneHatchet_C"));
        if completed {
            break;
        }
    }
    assert!(completed, "queued craft completed over ticks");
    assert!(added, "craft completion emitted ItemAdded (ClientAddActorItem delta)");
    assert!(
        live.inventories[&1].inv.items.iter().any(|i| i.class_name == "StoneHatchet_C"),
        "crafted hatchet is in the live inventory"
    );

    // --- Spoilage: powered fridge (100x spoil time) vs unpowered (1x). ---
    let meat = |active: bool| {
        let mut inv = FullInventory::new(50, 500.0, ContainerSpoilPreset::Refrigerator);
        inv.inv.container_active = active;
        let mut m = PrimalItem::resource(0, "PrimalItemConsumable_RawMeat_C", 10, 100, 0.5);
        m.base_spoiling_time = 100.0;
        inv.inv.add_item(m, 1.0);
        inv.inv.items[0].remaining_spoil_time = 5.0;
        inv
    };
    let (powered_key, plain_key) = (
        ObjectId { index: 9001, generation: 0 },
        ObjectId { index: 9002, generation: 0 },
    );
    live.container_inventories.insert(powered_key, meat(true));
    live.container_inventories.insert(plain_key, meat(false));
    assert_eq!(
        live.container_inventories[&powered_key].inv.effective_spoil_multiplier("PrimalItemConsumable_RawMeat_C", 1.0),
        100.0,
        "powered fridge multiplier"
    );
    assert_eq!(
        live.container_inventories[&plain_key].inv.effective_spoil_multiplier("PrimalItemConsumable_RawMeat_C", 1.0),
        1.0,
        "unpowered multiplier"
    );
    now += 150.0;
    let _ = live.tick_all_subsystems(&mut world, 150.0, now, &[]);
    let powered_qty = live.container_inventories[&powered_key].inv.items.first().map_or(0, |i| i.quantity);
    let plain_qty = live.container_inventories[&plain_key].inv.items.first().map_or(0, |i| i.quantity);
    assert_eq!(powered_qty, 9, "powered fridge spoiled exactly one meat in 150 s");
    assert_eq!(plain_qty, 8, "unpowered inventory spoiled two meat in 150 s (100x slower preserved)");
    let powered_left = live.container_inventories[&powered_key].inv.items[0].remaining_spoil_time;
    let plain_left = live.container_inventories[&plain_key].inv.items[0].remaining_spoil_time;
    assert!(powered_left > plain_left, "powered fridge retains far more spoil time: {powered_left} vs {plain_left}");
}

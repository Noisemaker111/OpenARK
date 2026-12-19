//! Stage 149-D: minute-0 fresh-player wire parity proofs.
//!
//! Pins every divergence found by Stock C++ v361.7 `wire-diff` + `server-ledger`:
//! fresh survivors spawn with only the Specimen Implant at 100 HP under the solo
//! `TargetingTeam == LinkedPlayerDataID`, real carried weight replicates, engram
//! unlocks (Level-1 Note, 3 EP) persist, `DayCycleManager::bIsRaining` is dynamic,
//! every replicated dino carries a `MyCharacterStatusComponent` subobject, and
//! non-carnivore species never wake as carnivores.

use ark_ai::dino_ai::{
    DEFAULT_FLYER_MAX_ALT_CM, DEFAULT_FLYER_MIN_ALT_CM, DinoHabitat, DinoTemperament,
    UnstasisCaster,
};
use ark_ai::perception::ActorId as AiActorId;
use ark_gameplay::ServerRules;
use ark_server::gameplay_world::{
    GameplayWorld, classify_wild_dino, engram_entry_to_item_class, engram_points_cost,
    solo_targeting_team, wild_dino_ai_config,
};
use ark_server::net_bridge::NetworkRuntime;
use ark_server::physics_bridge::PhysicsWorld;
use ark_server_net::bitstream::{Rotator, Vec3};
use ark_server_net::netguid::NetworkGuid;
use ark_server_net::replayout::PropValue;
use ark_server_net::server::PostJoinPlayerConfig;
use ark_world::World;
use std::collections::HashMap;

fn temp_dir(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("openark_minute0_{tag}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn fresh_survivor_spawns_with_implant_only_100hp_and_solo_team() {
    let mut world = World::new();
    let mut gp = GameplayWorld::new(ServerRules::default());
    let steam_id = 76561198000014901u64;
    gp.spawn_player_for_connection(
        &mut world,
        1,
        steam_id,
        "FreshSurvivor".into(),
        NetworkGuid(200),
        NetworkGuid(201),
        [0.0, 0.0, 98.0],
    );
    let p = &gp.players[&1];
    assert_eq!(p.inventory.items.len(), 1, "fresh survivor carries only the implant");
    assert_eq!(p.inventory.items[0].class_name, "PrimalItem_StartingNote_C");
    assert_eq!(p.inventory.items[0].quantity, 1);
    assert!(
        (p.inventory.total_weight() - 0.01).abs() < 1e-6,
        "real carried weight is the implant's 0.01, got {}",
        p.inventory.total_weight()
    );
    assert_eq!(p.status.current_values[0], 100.0, "Level-1 health is 100, not 110");
    assert_eq!(p.status.max_values[0], 100.0);
    assert_eq!(
        p.targeting_team,
        solo_targeting_team(steam_id),
        "solo TargetingTeam == LinkedPlayerDataID (steam fallback), never 50000+cid"
    );
    assert_ne!(p.targeting_team, 50_001);
}

#[test]
fn engram_note_unlock_costs_three_persists_and_maps_from_entry_class() {
    assert_eq!(engram_points_cost("EngramEntry_Note_C"), 3);
    assert_eq!(
        engram_entry_to_item_class("/Game/PrimalEarth/CoreBlueprints/Engrams/EngramEntry_Note.EngramEntry_Note_C"),
        "PrimalItem_StartingNote_C"
    );
    assert_eq!(
        engram_entry_to_item_class("EngramEntry_StoneHatchet_C"),
        "PrimalItem_WeaponStoneHatchet_C"
    );

    let dir = temp_dir("engram");
    let steam_id = 76561198000014902u64;
    let save_path = dir.join("TheIsland.ark");
    let mut world = World::new();
    let mut gp = GameplayWorld::new(ServerRules::default());
    gp.spawn_player_for_connection(
        &mut world,
        1,
        steam_id,
        "NoteLearner".into(),
        NetworkGuid(200),
        NetworkGuid(201),
        [0.0, 0.0, 98.0],
    );
    // Fresh Level 1 survivors start with 0 EP; grant EP via level-up for this unlock test.
    gp.players.get_mut(&1).unwrap().engram_points_remaining = 24;
    let before = gp.players[&1].engram_points_remaining;
    assert!(gp.unlock_engram(1, "PrimalItem_StartingNote_C"), "Level-1 Note unlocks");
    assert_eq!(gp.players[&1].engram_points_remaining, before - 3, "Note costs 3 EP");
    assert!(!gp.unlock_engram(1, "PrimalItem_StartingNote_C"), "duplicate rejected");

    gp.despawn_player_for_connection(&mut world, 1);
    gp.write_profiles_to_dir(&dir).expect("write .arkprofile");
    std::fs::write(&save_path, world.export_save_bytes()).unwrap();

    let (world2, _) = World::load_save_bytes(&std::fs::read(&save_path).unwrap()).unwrap();
    let mut gp2 = GameplayWorld::new(ServerRules::default());
    let (profs, _) = gp2.load_profiles_and_tribes(&dir);
    assert_eq!(profs, 1);
    let restored = gp2
        .find_saved_player(&world2, steam_id)
        .expect("saved survivor restores on rejoin");
    assert!(
        restored.unlocked_engrams.iter().any(|e| e == "PrimalItem_StartingNote_C"),
        "Note engram persists in .arkprofile: {:?}",
        restored.unlocked_engrams
    );
    assert_eq!(restored.engram_points_remaining, before - 3);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn wild_dino_classification_never_defaults_to_carnivore() {
    let cases: &[(&str, DinoTemperament, DinoHabitat)] = &[
        ("Coel_Character_BP_C", DinoTemperament::Passive, DinoHabitat::Aquatic),
        ("Salmon_Character_BP_C", DinoTemperament::Passive, DinoHabitat::Aquatic),
        ("Trilobite_Character_C", DinoTemperament::Passive, DinoHabitat::Aquatic),
        ("Dodo_Character_BP_C", DinoTemperament::HerbivoreFlee, DinoHabitat::Land),
        ("Para_Character_BP_C", DinoTemperament::HerbivoreFlee, DinoHabitat::Land),
        ("Carbonemys_Character_BP_C", DinoTemperament::Passive, DinoHabitat::Land),
        ("Trike_Character_BP_C", DinoTemperament::HerbivoreDefensive, DinoHabitat::Land),
        ("Rex_Character_BP_C", DinoTemperament::Carnivore, DinoHabitat::Land),
        ("Megalodon_Character_BP_C", DinoTemperament::Carnivore, DinoHabitat::Aquatic),
        ("Spino_Character_BP_C", DinoTemperament::Carnivore, DinoHabitat::Amphibious),
        (
            "Ptero_Character_BP_C",
            DinoTemperament::Passive,
            DinoHabitat::Flyer {
                min_alt_cm: DEFAULT_FLYER_MIN_ALT_CM,
                max_alt_cm: DEFAULT_FLYER_MAX_ALT_CM,
            },
        ),
        ("SomeModDino_Character_BP_C", DinoTemperament::Passive, DinoHabitat::Land),
    ];
    for (cls, temperament, habitat) in cases {
        let got = classify_wild_dino(cls);
        assert_eq!(got.temperament, *temperament, "{cls} temperament");
        assert_eq!(got.habitat, *habitat, "{cls} habitat");
        let cfg = wild_dino_ai_config(cls, false);
        assert_eq!(cfg.temperament, *temperament, "{cls} wake config temperament");
        assert_eq!(cfg.habitat, *habitat, "{cls} wake config habitat");
    }
}

#[test]
fn stasis_wake_uses_species_temperament_not_carnivore_default() {
    let mut world = World::new();
    let coel = world.spawn_actor("Coel_Character_BP_C", [100.0, 0.0, -500.0, 0.0, 0.0, 0.0]);
    let dodo = world.spawn_actor("Dodo_Character_BP_C", [200.0, 0.0, 98.0, 0.0, 0.0, 0.0]);
    let rex = world.spawn_actor("Rex_Character_BP_C", [300.0, 0.0, 98.0, 0.0, 0.0, 0.0]);
    let mut gp = GameplayWorld::new(ServerRules::default());
    gp.hydrate_from_world(&mut world, 15.0);

    let caster = UnstasisCaster::player_with_pawn(
        AiActorId(1),
        AiActorId(2),
        ark_ai::math::Vec3::new(100.0, 0.0, 0.0),
    );
    gp.update_stasis_bubble(&mut world, &[caster]);

    assert_eq!(
        gp.active_dinos[&coel].config.temperament,
        DinoTemperament::Passive,
        "Coelacanth must not wake as a land carnivore"
    );
    assert_eq!(
        gp.active_dinos[&dodo].config.temperament,
        DinoTemperament::HerbivoreFlee,
        "Dodo flees"
    );
    assert_eq!(
        gp.active_dinos[&rex].config.temperament,
        DinoTemperament::Carnivore,
        "Rex still hunts"
    );
    assert!(!gp.dino_stubs[&coel].is_land_walker, "aquatic dino never ground-snaps onto land");
}

#[test]
fn weather_cycle_rolls_rain_dynamically() {
    let mut world = World::new();
    let physics = PhysicsWorld::empty_with_fallback_floor(0.0);
    let mut gp = GameplayWorld::new(ServerRules::default());
    assert!(!gp.is_raining);
    let mut saw_rain = false;
    for _ in 0..200 {
        gp.next_weather_change_world_time = 0.0;
        gp.tick_world_spawners_and_crates(&mut world, &physics, 1.0);
        if gp.is_raining {
            saw_rain = true;
            break;
        }
    }
    assert!(saw_rain, "seeded weather cycle must roll a rain episode");
    assert!(gp.next_weather_change_world_time > 0.0, "next episode is scheduled dynamically");
}

#[test]
fn wire_replication_fresh_player_state_weight_fists_rain_and_dino_status() {
    let mut srv = NetworkRuntime::bind(
        "127.0.0.1",
        0,
        0,
        0,
        false,
        String::new(),
        "OpenARK Minute0 Test".into(),
        "TheIsland".into(),
        "/Game/Maps/TheIslandSubMaps/TheIsland".into(),
        None,
        10,
        true,
        false,
        &[],
    )
    .expect("bind NetworkRuntime");

    let steam_id = 76561198000014903u64;
    let team = solo_targeting_team(steam_id);
    let guids = srv
        .spawn_stock_post_join_player(&PostJoinPlayerConfig {
            connection_id: 1,
            steam_id,
            player_id: team,
            player_name: "WireSurvivor".into(),
            tribe_name: String::new(),
            targeting_team: team,
            spawn_location: Vec3::new(100.0, 200.0, 98.0),
            spawn_rotation: Rotator::ZERO,
            max_health: 100.0,
            current_health: 100.0,
            max_inventory_weight: 100.0,
            base_character_level: 1,
            include_unique_id: true,
        })
        .expect("spawn_stock_post_join_player");
    srv.player_guids.insert(1, guids);

    // RemoteRole is AutonomousProxy (2) on PC + pawn — never Authority (3).
    let actor_prop = |srv: &NetworkRuntime, guid: NetworkGuid, prop: &str| {
        let actor = srv.udp.net.actors.get(&guid).expect("actor");
        let layout = srv.udp.net.layouts.get(&actor.class_name).expect("layout");
        layout.get_by_name(&actor.properties, prop).cloned()
    };
    assert_eq!(actor_prop(&srv, guids.player_controller, "RemoteRole"), Some(PropValue::Byte(2)));
    assert_eq!(actor_prop(&srv, guids.character, "RemoteRole"), Some(PropValue::Byte(2)));
    assert_eq!(actor_prop(&srv, guids.character, "TargetingTeam"), Some(PropValue::Int32(team)));
    assert_eq!(actor_prop(&srv, guids.player_state, "TargetingTeam"), Some(PropValue::Int32(team)));

    // Fresh gameplay survivor drives status + weight + PlayerState sync.
    let mut world = World::new();
    let dodo_id = world.spawn_actor("Dodo_Character_BP_C", [100.0, 200.0, 98.0, 0.0, 45.0, 0.0]);
    let dodo_status = world
        .spawn_component(dodo_id, "PrimalCharacterStatusComponent", "MyCharacterStatusComponent")
        .expect("dodo status component");
    let _ = dodo_status;
    let dodo2_id = world.spawn_actor("Coel_Character_BP_C", [150.0, 200.0, -400.0, 0.0, 0.0, 0.0]);
    let mut gp = GameplayWorld::new(ServerRules::default());
    gp.hydrate_from_world(&mut world, 15.0);
    gp.spawn_player_for_connection(
        &mut world,
        1,
        steam_id,
        "WireSurvivor".into(),
        guids.player_controller,
        guids.character,
        [100.0, 200.0, 98.0],
    );
    let (status_clone, carried) = {
        let p = &gp.players[&1];
        (p.status.clone(), p.inventory.total_weight())
    };
    srv.sync_player_status(1, &status_clone, carried);
    assert_eq!(actor_prop(&srv, guids.character, "ReplicatedWeight"), Some(PropValue::Float(carried)));
    assert_eq!(actor_prop(&srv, guids.character, "ReplicatedCurrentHealth"), Some(PropValue::Float(100.0)));

    let mut vpaths = HashMap::new();
    vpaths.insert(
        "primalitem_startingnote".to_string(),
        "/Game/PrimalEarth/CoreBlueprints/PrimalItem_StartingNote.uasset".to_string(),
    );
    srv.set_class_vpaths(vpaths);
    gp.players.get_mut(&1).unwrap().engram_points_remaining = 24;
    assert!(gp.unlock_engram(1, "PrimalItem_StartingNote_C"));
    let p = &gp.players[&1];
    srv.sync_player_state(
        1,
        steam_id,
        &p.player_name.clone(),
        steam_id,
        p.status.extra_character_level,
        p.status.experience_points,
        p.engram_points_remaining + 3,
        p.engram_points_remaining,
        &p.unlocked_engrams.clone(),
        Some((1, 25_200.0)),
        team,
        false,
    );
    match actor_prop(&srv, guids.player_state, "EngramItemBlueprints") {
        Some(PropValue::Array(values)) => {
            assert_eq!(values.len(), 1, "one unlocked engram replicates: {values:?}");
            assert!(matches!(values[0], PropValue::Object(g) if g.is_valid()));
        }
        other => panic!("EngramItemBlueprints must replicate as an array, got {other:?}"),
    }
    assert_eq!(actor_prop(&srv, guids.player_state, "FreeEngramPoints"), Some(PropValue::Int32(21)));
    assert_eq!(
        actor_prop(&srv, guids.player_state, "MyPlayerDataStruct.SpawnDayNumber"),
        Some(PropValue::Int32(1))
    );

    // Bare fists equipped as CurrentWeapon.
    let fists = srv.equip_player_fists(1, 10.0).expect("fists equip");
    assert_eq!(actor_prop(&srv, guids.character, "CurrentWeapon"), Some(PropValue::Object(fists)));
    let fists_path = srv.udp.net.guid_cache.full_path(fists).unwrap_or_default();
    assert!(fists_path.contains("WeapFists"), "fists archetype on wire: {fists_path}");

    // Dynamic GameState + rain.
    srv.update_game_state(100.0, 1, 43_200.0, 7, 3, 2, 30.0);
    let gs = srv.game_state_guid;
    assert_eq!(actor_prop(&srv, gs, "ElapsedTime"), Some(PropValue::Int32(100)));
    assert_eq!(actor_prop(&srv, gs, "NumTamedDinos"), Some(PropValue::Int32(2)));
    assert_eq!(actor_prop(&srv, gs, "NumNPC"), Some(PropValue::Int32(7)));
    assert_eq!(actor_prop(&srv, gs, "NumActiveNPC"), Some(PropValue::Int32(3)));
    assert_eq!(actor_prop(&srv, gs, "ServerFramerate"), Some(PropValue::Float(30.0)));
    assert!(matches!(actor_prop(&srv, gs, "TimeUTC"), Some(PropValue::UInt32(t)) if t > 0));
    srv.sync_day_cycle_rain(true);
    assert_eq!(
        actor_prop(&srv, srv.world_singletons.day_cycle_manager, "bIsRaining"),
        Some(PropValue::Bool(true))
    );

    // Every replicated dino carries MyCharacterStatusComponent (saved + fallback).
    let replicated = srv.sync_nearby_world_actors(&world, &gp);
    assert_eq!(replicated, 2, "dodo + coel replicate");
    for dino in [dodo_id, dodo2_id] {
        let status_guid = *srv
            .world_to_status_guid
            .get(&dino)
            .unwrap_or_else(|| panic!("dino {} must attach MyCharacterStatusComponent", dino.index));
        let dino_guid = *srv.world_to_net_guid.get(&dino).expect("dino guid");
        let actor = srv.udp.net.actors.get(&dino_guid).expect("dino actor");
        assert!(
            actor.subobjects.iter().any(|s| s.guid == status_guid && s.class_name == "PrimalCharacterStatusComponent"),
            "status subobject attached on dino {}",
            dino.index
        );
        let layout = srv.udp.net.layouts.get("PrimalCharacterStatusComponent").expect("status layout");
        let sub = actor.subobjects.iter().find(|s| s.guid == status_guid).unwrap();
        assert!(
            matches!(layout.get_by_name(&sub.properties, "BaseCharacterLevel"), Some(PropValue::Int32(l)) if *l >= 1),
            "real BaseCharacterLevel replicates"
        );
        assert!(matches!(
            actor_prop(&srv, dino_guid, "ReplicatedCurrentHealth"),
            Some(PropValue::Float(v)) if v > 0.0
        ));
        assert_eq!(
            layout.get_by_name(&sub.properties, "ReplicatedCurrentStatusValues"),
            Some(&PropValue::Float(0.0)), "player-only array on a wild creature"
        );
    }

    srv.a2s.stop();
}

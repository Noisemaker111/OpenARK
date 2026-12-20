//! Stage 150-A: cooked-CDO / `ShooterWeapon` fire / foliage harvest proofs.
//!
//! Pins the end-to-end wiring: `ShooterWeapon::ServerStartFire` typed-routes to
//! `PendingRpc::WeaponFire` in `net_bridge`, bare-fists melee harvests a real
//! cooked foliage node (Wood + Thatch, stamina drain, harvest XP, carried
//! weight, node depletion, `ClientAddActorItem` payload + `ReplicatedWeight`
//! sync), `E`-gather near a bush yields Fiber + berries, and a Coelacanth wakes
//! with the hard-clamped `DinoHabitat::Water` and stays strictly underwater.

use ark_ai::dino_ai::{DinoHabitat, UnstasisCaster};
use ark_ai::perception::ActorId as AiActorId;
use ark_gameplay::ServerRules;
use ark_gameplay::status::Stat;
use ark_server::gameplay_world::{
    GameplayWorld, MeleeHarvestOutcome, WATER_MIN_DEPTH_CM, WATER_SURFACE_Z_CM,
};
use ark_server::net_bridge::{NetworkRuntime, PendingRpc};
use ark_server::physics_bridge::PhysicsWorld;
use ark_server_net::bitstream::{Rotator, Vec3};
use ark_server_net::netguid::NetworkGuid;
use ark_server_net::replayout::{DecodedRpc, PropValue, RpcContext, RpcDirection};
use ark_server_net::server::PostJoinPlayerConfig;
use ark_world::World;

fn bind_test_runtime() -> NetworkRuntime {
    NetworkRuntime::bind(
        "127.0.0.1",
        0,
        0,
        0,
        false,
        String::new(),
        "OpenARK Stage150A Test".into(),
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

fn actor_prop(srv: &NetworkRuntime, guid: NetworkGuid, prop: &str) -> Option<PropValue> {
    let actor = srv.udp.net.actors.get(&guid)?;
    let layout = srv.udp.net.layouts.get(&actor.class_name)?;
    layout.get_by_name(&actor.properties, prop).cloned()
}

fn spawn_gp_player(
    gp: &mut GameplayWorld,
    world: &mut World,
    connection_id: u32,
    steam_id: u64,
    pos: [f32; 3],
) {
    gp.spawn_player_for_connection(
        world,
        connection_id,
        steam_id,
        "HarvestTester".into(),
        NetworkGuid(200 + connection_id),
        NetworkGuid(300 + connection_id),
        pos,
    );
}

#[test]
fn shooter_weapon_start_fire_dispatches_and_fists_harvest_tree() {
    let mut srv = bind_test_runtime();
    let steam_id = 76561198000015001u64;
    let guids = srv
        .spawn_stock_post_join_player(&PostJoinPlayerConfig {
            connection_id: 1,
            steam_id,
            player_id: 1,
            player_name: "HarvestTester".into(),
            tribe_name: String::new(),
            targeting_team: 1,
            spawn_location: Vec3::new(0.0, 0.0, 98.0),
            spawn_rotation: Rotator::ZERO,
            max_health: 100.0,
            current_health: 100.0,
            max_inventory_weight: 100.0,
            base_character_level: 1,
            include_unique_id: true,
        })
        .expect("spawn_stock_post_join_player");
    srv.player_guids.insert(1, guids);

    // The PDB `ShooterWeapon::ServerStartFire` RPC (no params) typed-routes to
    // `PendingRpc::WeaponFire` carrying the weapon actor guid.
    let handled = srv
        .udp
        .net
        .rpc_router
        .dispatch(
            "ShooterWeapon",
            &RpcContext {
                connection_id: 1,
                actor_guid: NetworkGuid(999),
                target_guid: NetworkGuid::INVALID,
            },
            &DecodedRpc {
                function_name: "ServerStartFire".to_string(),
                field_net_index: srv.udp.net.net_caches["ShooterWeapon"].index_of("ServerStartFire").unwrap(),
                reliable: true,
                direction: RpcDirection::Server,
                args: vec![],
            },
        )
        .expect("router dispatch");
    assert!(handled, "ShooterWeapon::ServerStartFire must be typed-handled");
    let queued: Vec<PendingRpc> = srv.rpc_queue.lock().unwrap().drain(..).collect();
    assert!(
        queued.iter().any(|r| matches!(
            r,
            PendingRpc::WeaponFire { connection_id: 1, weapon_guid, alt_fire: false }
            if *weapon_guid == NetworkGuid(999)
        )),
        "ServerStartFire must queue PendingRpc::WeaponFire, got {queued:?}"
    );

    // Bare fists (`WeapFists_C` on the wire, no equipped item) swing at a real
    // cooked palm-tree foliage node 200 cm ahead.
    let mut world = World::new();
    let mut gp = GameplayWorld::new(ServerRules::default());
    spawn_gp_player(&mut gp, &mut world, 1, steam_id, [0.0, 0.0, 98.0]);
    gp.set_foliage_instances(vec![(
        "/Game/PrimalEarth/Environment/WorldMeshes/Foliage/SM_PalmTree_01".to_string(),
        [200.0, 0.0, 98.0],
    )]);
    let (weight_before, stamina_before, xp_before) = {
        let p = &gp.players[&1];
        (
            p.inventory.total_weight(),
            p.status.current_values[Stat::Stamina.index()],
            p.status.experience_points,
        )
    };
    assert!((weight_before - 0.01).abs() < 1e-6, "fresh survivor: implant only");

    let items_added = match gp.perform_melee_or_harvest(&mut world, 1) {
        MeleeHarvestOutcome::Harvested { items_added } => items_added,
        other => panic!("fists swing at a tree must harvest, got {other:?}"),
    };
    let classes: Vec<&str> = items_added.iter().map(|i| i.class_name.as_str()).collect();
    assert!(
        classes.contains(&"PrimalItemResource_Wood_C"),
        "tree yields Wood: {classes:?}"
    );
    assert!(
        classes.contains(&"PrimalItemResource_Thatch_C"),
        "tree yields Thatch: {classes:?}"
    );

    let p = &gp.players[&1];
    assert!(
        p.status.current_values[Stat::Stamina.index()] < stamina_before,
        "swing drains stamina ({} -> {})",
        stamina_before,
        p.status.current_values[Stat::Stamina.index()]
    );
    assert!(
        p.status.experience_points > xp_before,
        "harvest grants XP ({} -> {})",
        xp_before,
        p.status.experience_points
    );
    let carried = p.inventory.total_weight();
    assert!(
        carried > 0.5,
        "carried weight grows past 0.5 after Wood+Thatch, got {carried}"
    );
    assert!(
        gp.foliage.nodes[0].health < gp.foliage.nodes[0].max_health,
        "tree node health depletes on swing: {}",
        gp.foliage.nodes[0].health
    );

    // Runtime replication contract: `ClientAddActorItem` payloads build for the
    // granted items and `ReplicatedWeight` mirrors the new carried weight.
    for item in &items_added {
        assert!(
            srv.build_item_net_info(item, None, 0.0).is_some(),
            "ClientAddActorItem info must build for {}",
            item.class_name
        );
    }
    srv.sync_player_status(1, &p.status.clone(), carried);
    assert_eq!(
        actor_prop(&srv, guids.character, "ReplicatedWeight"),
        Some(PropValue::Float(carried)),
        "ReplicatedWeight mirrors post-harvest carried weight"
    );
}

#[test]
fn e_gather_near_bush_yields_fiber_and_berries_and_weight() {
    let mut world = World::new();
    let mut gp = GameplayWorld::new(ServerRules::default());
    spawn_gp_player(&mut gp, &mut world, 1, 76561198000015002u64, [0.0, 0.0, 98.0]);
    gp.set_foliage_instances(vec![(
        "/Game/PrimalEarth/Environment/WorldMeshes/Foliage/BerryBush_01".to_string(),
        [150.0, 0.0, 98.0],
    )]);
    let weight_before = gp.players[&1].inventory.total_weight();

    let items_added = match gp.gather_foliage(&world, 1) {
        MeleeHarvestOutcome::Harvested { items_added } => items_added,
        other => panic!("E-gather at a bush must harvest, got {other:?}"),
    };
    let classes: Vec<&str> = items_added.iter().map(|i| i.class_name.as_str()).collect();
    assert!(
        classes.contains(&"PrimalItemResource_Fibers_C"),
        "bush yields Fiber: {classes:?}"
    );
    assert!(
        classes.iter().any(|c| c.contains("Berry")),
        "bush yields a berry: {classes:?}"
    );
    assert!(
        gp.players[&1].inventory.total_weight() > weight_before,
        "E-gather updates carried weight ({} -> {})",
        weight_before,
        gp.players[&1].inventory.total_weight()
    );
}

#[test]
fn coel_wakes_with_water_habitat_and_stays_underwater_100_ticks() {
    let mut world = World::new();
    // Spawned absurdly above the ocean surface: wake must clamp it under.
    let coel = world.spawn_actor("Coel_Character_BP_C", [100.0, 0.0, 500.0, 0.0, 0.0, 0.0]);
    let physics = PhysicsWorld::empty_with_fallback_floor(0.0);
    let mut gp = GameplayWorld::new(ServerRules::default());
    gp.hydrate_from_world(&mut world, 15.0);

    // Player standing on the adjacent beach.
    let caster = UnstasisCaster::player_with_pawn(
        AiActorId(1),
        AiActorId(2),
        ark_ai::math::Vec3::new(100.0, 0.0, 98.0),
    );
    gp.update_stasis_bubble(&mut world, &[caster.clone()]);

    let ceiling = WATER_SURFACE_Z_CM - WATER_MIN_DEPTH_CM;
    let ai = &gp.active_dinos[&coel];
    assert!(
        matches!(
            ai.config.habitat,
            DinoHabitat::Water { surface_z, min_depth_cm }
            if surface_z == WATER_SURFACE_Z_CM && min_depth_cm == WATER_MIN_DEPTH_CM
        ),
        "Coel wakes with hard-clamped Water habitat, got {:?}",
        ai.config.habitat
    );
    assert!(
        gp.dino_stubs[&coel].pos[2] <= ceiling,
        "stub clamped below surface at wake: {} <= {}",
        gp.dino_stubs[&coel].pos[2],
        ceiling
    );

    let mut attacks = Vec::new();
    for tick in 0..100 {
        gp.tick_dino(&mut world, &physics, coel, 1.0 / 30.0, &[caster.clone()], &[], &mut attacks);
        let z = gp.active_dinos[&coel].pos.z;
        assert!(
            z <= ceiling,
            "tick {tick}: Coel must stay strictly underwater, z={z} ceiling={ceiling}"
        );
    }
}

#[test]
fn air_swing_with_loaded_foliage_is_no_effect_and_empty_index_fallback_is_flagged_only() {
    // Loaded index, nothing in reach: an air swing invents nothing.
    let mut world = World::new();
    let mut gp = GameplayWorld::new(ServerRules::default());
    spawn_gp_player(&mut gp, &mut world, 1, 76561198000015003u64, [0.0, 0.0, 98.0]);
    gp.set_foliage_instances(vec![(
        "SM_PalmTree_01".to_string(),
        [100_000.0, 0.0, 98.0],
    )]);
    assert!(
        matches!(
            gp.perform_melee_or_harvest(&mut world, 1),
            MeleeHarvestOutcome::NoEffect
        ),
        "no node in reach = no free resources"
    );
    assert!(
        matches!(gp.gather_foliage(&world, 1), MeleeHarvestOutcome::NoEffect),
        "E-gather with no bush in reach = no effect"
    );

    // Empty index (synthetic, no cooked `.umap` mounted): the documented
    // fallback-only ground-pebble swing still yields exactly one item.
    let mut world2 = World::new();
    let mut gp2 = GameplayWorld::new(ServerRules::default());
    spawn_gp_player(&mut gp2, &mut world2, 1, 76561198000015004u64, [0.0, 0.0, 98.0]);
    assert!(gp2.foliage.is_empty(), "fallback path requires an empty index");
    match gp2.perform_melee_or_harvest(&mut world2, 1) {
        MeleeHarvestOutcome::Harvested { items_added } => {
            assert_eq!(items_added.len(), 1, "fallback yields one pebble item");
            assert_eq!(items_added[0].class_name, "PrimalItemResource_Stone_C");
        }
        other => panic!("empty-index fallback must harvest one item, got {other:?}"),
    }
}

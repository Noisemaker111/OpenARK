//! `LastMovementDesiredRotation` (Character handle 34,
//! `Rotator_NetQuantizeSmartPitch`) must replicate the simulation's actual
//! movement intent for every dino species — never the actor's current yaw.
//!
//! Divergent desired-vs-actual, idle-with-no-intent, multiple actors, the
//! per-tick update path, rider intent while mounted, and the smart-pitch
//! wire round-trip are all pinned here.

use ark_ai::dino_ai::UnstasisCaster;
use ark_ai::math::Vec3 as AiVec3;
use ark_ai::perception::ActorId as AiActorId;
use ark_gameplay::ServerRules;
use ark_server::gameplay_world::GameplayWorld;
use ark_server::mounted_movement::MountedMoveState;
use ark_server::net_bridge::NetworkRuntime;
use ark_server_net::bitstream::{BitReader, BitWriter, Rotator};
use ark_server_net::netguid::{NetGuidCache, NetworkGuid, PackageMapClient};
use ark_server_net::replayout::{PropType, PropValue, read_prop_value, write_prop_value};
use ark_world::World;

fn bind_runtime() -> NetworkRuntime {
    NetworkRuntime::bind(
        "127.0.0.1",
        0,
        0,
        0,
        false,
        String::new(),
        "OpenARK DesiredRotation Test".into(),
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
    let actor = srv.udp.net.actors.get(&guid).expect("actor");
    let layout = srv.udp.net.layouts.get(&actor.class_name).expect("layout");
    layout.get_by_name(&actor.properties, prop).cloned()
}

fn desired_yaw(srv: &NetworkRuntime, guid: NetworkGuid) -> Rotator {
    match actor_prop(srv, guid, "LastMovementDesiredRotation") {
        Some(PropValue::Rotator(r)) => r,
        other => panic!("LastMovementDesiredRotation must replicate as Rotator, got {other:?}"),
    }
}

fn actual_yaw(srv: &NetworkRuntime, guid: NetworkGuid) -> f32 {
    match actor_prop(srv, guid, "ReplicatedMovement") {
        Some(PropValue::RepMovement(rm)) => rm.rotation.yaw,
        other => panic!("ReplicatedMovement must replicate, got {other:?}"),
    }
}

/// World with a player at the origin and three woken dinos of different
/// species/headings: Rex yaw 10, Dodo yaw 45, Coel yaw 30.
fn setup() -> (NetworkRuntime, World, GameplayWorld, [ark_world::store::ObjectId; 3]) {
    let mut world = World::new();
    let rex = world.spawn_actor("Rex_Character_BP_C", [100.0, 0.0, 98.0, 0.0, 10.0, 0.0]);
    let dodo = world.spawn_actor("Dodo_Character_BP_C", [200.0, 0.0, 98.0, 0.0, 45.0, 0.0]);
    let coel = world.spawn_actor("Coel_Character_BP_C", [300.0, 0.0, -400.0, 0.0, 30.0, 0.0]);

    let mut gp = GameplayWorld::new(ServerRules::default());
    gp.hydrate_from_world(&mut world, 15.0);
    gp.spawn_player_for_connection(
        &mut world,
        1,
        76561198000014904,
        "DesiredRotationViewer".into(),
        NetworkGuid(200),
        NetworkGuid(201),
        [0.0, 0.0, 98.0],
    );
    let caster = UnstasisCaster::player_with_pawn(AiActorId(1), AiActorId(2), AiVec3::new(0.0, 0.0, 0.0));
    gp.update_stasis_bubble(&mut world, &[caster]);
    assert!(gp.active_dinos.contains_key(&rex), "rex must wake inside the bubble");
    assert!(gp.active_dinos.contains_key(&dodo), "dodo must wake inside the bubble");
    assert!(gp.active_dinos.contains_key(&coel), "coel must wake inside the bubble");
    (bind_runtime(), world, gp, [rex, dodo, coel])
}

#[test]
fn desired_rotation_replicates_sim_intent_not_actual_yaw() {
    let (mut srv, world, mut gp, [rex, dodo, coel]) = setup();

    // Sim intent diverges from every actor's actual heading.
    gp.active_dinos.get_mut(&rex).unwrap().desired_forward = Some(AiVec3::new(0.0, 1.0, 0.0));
    gp.active_dinos.get_mut(&coel).unwrap().desired_forward = Some(AiVec3::new(-1.0, -1.0, -std::f32::consts::SQRT_2));
    // Dodo stays idle: woken, but its BT has assigned no facing goal.

    let replicated = srv.sync_nearby_world_actors(&world, &gp);
    assert!(replicated >= 3, "all three dinos must replicate, got {replicated}");

    let rex_guid = *srv.world_to_net_guid.get(&rex).expect("rex replicated");
    let dodo_guid = *srv.world_to_net_guid.get(&dodo).expect("dodo replicated");
    let coel_guid = *srv.world_to_net_guid.get(&coel).expect("coel replicated");

    // Rex: intent yaw 90 replicates while actual yaw stays 10.
    let rex_desired = desired_yaw(&srv, rex_guid);
    assert!(
        (rex_desired.yaw - 90.0).abs() < 1e-3,
        "rex desired yaw must be the BT intent (90), got {}",
        rex_desired.yaw
    );
    assert_eq!(rex_desired.pitch, 0.0);
    assert_eq!(rex_desired.roll, 0.0);
    assert!(
        (actual_yaw(&srv, rex_guid) - 10.0).abs() < 1e-3,
        "rex actual ReplicatedMovement yaw must stay 10, got {}",
        actual_yaw(&srv, rex_guid)
    );

    // Coel (different species/layout chain): intent yaw -135, actual 30.
    let coel_desired = desired_yaw(&srv, coel_guid);
    assert!((coel_desired.pitch + 45.0).abs() < 1e-3);
    assert!(
        (coel_desired.yaw + 135.0).abs() < 1e-3,
        "coel desired yaw must be the BT intent (-135), got {}",
        coel_desired.yaw
    );
    assert!(
        (actual_yaw(&srv, coel_guid) - 30.0).abs() < 1e-3,
        "coel actual yaw must stay 30, got {}",
        actual_yaw(&srv, coel_guid)
    );

    // Dodo idle with no intent: the field stays at its untouched default —
    // the current yaw (45) must NOT be substituted as a fake desired value.
    let dodo_desired = desired_yaw(&srv, dodo_guid);
    assert_eq!(
        dodo_desired,
        Rotator::ZERO,
        "idle dodo without BT intent must not fabricate desired rotation from yaw 45"
    );

    // The replicated value survives the smart-pitch wire codec: yaw byte +
    // pitch-present flag cleared = 9 bits, decoding back to ~90 (not 10).
    let value = PropValue::Rotator(rex_desired);
    let mut w = BitWriter::new();
    let mut pm = PackageMapClient::new();
    let cache = NetGuidCache::new();
    write_prop_value(&mut w, &PropType::RotatorSmartPitch, &value, &mut pm, &cache)
        .expect("desired rotation must encode as Rotator_NetQuantizeSmartPitch");
    assert_eq!(w.num_bits(), 9, "zero pitch smart-pitch is yaw byte + flag bit");
    let bits = w.num_bits();
    let bytes = w.into_bytes();
    let mut pm2 = PackageMapClient::new();
    let mut cache2 = NetGuidCache::new();
    let mut r = BitReader::new(&bytes, bits).expect("bit reader");
    let decoded = read_prop_value(&mut r, &PropType::RotatorSmartPitch, &mut pm2, &mut cache2)
        .expect("desired rotation must decode");
    match decoded {
        PropValue::Rotator(d) => {
            assert!(
                (d.yaw - 90.0).abs() <= 360.0 / 256.0,
                "wire-decoded desired yaw must quantize to ~90, got {}",
                d.yaw
            );
            assert_eq!(d.pitch, 0.0);
        }
        other => panic!("smart-pitch must decode to Rotator, got {other:?}"),
    }

    // Per-tick update path: a new BT intent (east, yaw 0) replaces the old
    // one while the actual heading is still 10.
    gp.active_dinos.get_mut(&rex).unwrap().desired_forward = Some(AiVec3::new(1.0, 0.0, 0.0));
    srv.sync_nearby_world_actors(&world, &gp);
    let rex_desired2 = desired_yaw(&srv, rex_guid);
    assert!(
        rex_desired2.yaw.abs() < 1e-3,
        "updated rex desired yaw must follow new BT intent (0), got {}",
        rex_desired2.yaw
    );
    assert!((actual_yaw(&srv, rex_guid) - 10.0).abs() < 1e-3);

    srv.a2s.stop();
}

#[test]
fn mounted_dino_desired_rotation_is_rider_control_rotation() {
    let (mut srv, world, mut gp, [rex, _, _]) = setup();

    // Even with a stale AI intent present, the rider's control rotation
    // owns a mounted dino's desired rotation.
    gp.active_dinos.get_mut(&rex).unwrap().desired_forward = Some(AiVec3::new(0.0, 1.0, 0.0));
    {
        let p = gp.players.get_mut(&1).unwrap();
        p.mounted_dino = Some(rex);
        p.mounted_state = Some(MountedMoveState::new(
            ark_movement::math::Vec3::new(100.0, 0.0, 98.0),
            ark_movement::math::Rotator::new(5.0, 200.0, 0.0),
            ark_movement::CapsuleShape::default(),
            ark_movement::config::MovementConfig::default(),
            ark_movement::MovementMode::Walking,
            false,
        ));
    }

    srv.sync_nearby_world_actors(&world, &gp);
    let rex_guid = *srv.world_to_net_guid.get(&rex).expect("rex replicated");
    let desired = desired_yaw(&srv, rex_guid);
    assert!(
        (desired.pitch - 5.0).abs() < 1e-3 && (desired.yaw - 200.0).abs() < 1e-3,
        "mounted desired rotation must be the rider control rotation (5/200), got pitch {} yaw {}",
        desired.pitch,
        desired.yaw
    );

    srv.a2s.stop();
}

#[test]
fn wake_and_restasis_use_the_same_cooked_species_multiplier_as_ai() {
    let mut world = World::new();
    let rex = world.spawn_actor("Rex_Character_BP_C", [28_000.0,0.0,0.0,0.0,0.0,0.0]);
    let dodo = world.spawn_actor("Dodo_Character_BP_C", [14_000.0,0.0,0.0,0.0,0.0,0.0]);
    let mut gp = GameplayWorld::new(ServerRules::default());
    gp.stasis_range_multipliers.insert("rex_character_bp_c".into(),1.25);
    gp.stasis_range_multipliers.insert("dodo_character_bp_c".into(),0.5);
    gp.hydrate_from_world(&mut world,15.0);
    let caster = |x| UnstasisCaster::player_with_pawn(AiActorId(1), AiActorId(2), AiVec3::new(x,0.0,0.0));
    gp.update_stasis_bubble(&mut world,&[caster(0.0)]);
    assert_eq!(gp.active_dinos[&rex].config.net_stasis_range_multiplier,1.25);
    assert!(!gp.active_dinos.contains_key(&dodo));
    gp.update_stasis_bubble(&mut world,&[caster(-3_000.0)]);
    assert!(gp.active_dinos.contains_key(&rex));
    gp.update_stasis_bubble(&mut world,&[caster(-8_000.0)]);
    assert!(!gp.active_dinos.contains_key(&rex));
    gp.update_stasis_bubble(&mut world,&[caster(8_000.0)]);
    assert!(gp.active_dinos.contains_key(&dodo));
}

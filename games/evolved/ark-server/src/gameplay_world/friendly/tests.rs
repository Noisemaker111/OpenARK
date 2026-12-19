use super::*;
use crate::gameplay_world::{set_world_bool_prop, set_world_i32_prop};
use crate::physics_bridge::PhysicsWorld;
use ark_gameplay::{ServerRules, structures::TribeGovernance};
use ark_server_net::netguid::NetworkGuid;

fn actor(world: &mut World, class: &str, team: i32, pos: [f32; 3]) -> ObjectId {
    let [x, y, z] = pos;
    let id = world.spawn_actor(class, [x, y, z, 0.0, 0.0, 0.0]);
    set_world_i32_prop(world, id, "TargetingTeam", team);
    id
}

fn join(gp: &mut GameplayWorld, world: &mut World, cid: u32, team: i32) {
    gp.spawn_player_for_connection(
        world,
        cid,
        u64::from(cid),
        format!("owner{cid}"),
        NetworkGuid(2 * cid),
        NetworkGuid(2 * cid + 1),
        [0.0; 3],
    );
    gp.players.get_mut(&cid).unwrap().targeting_team = team;
}

#[test]
fn box_intersects_component_bounds_and_requires_either_mask_bit() {
    let p = GpVec3::ZERO;
    let edge = GpVec3::new(-24001.0, 24002.0, -24003.0);
    for (mask, expected) in [
        (0, false),
        (0x4008, false),
        (0x4010, true),
        (0x8008, true),
        (0x8010, true),
    ] {
        let c = FriendlyComponent {
            octree_mask: mask,
            can_be_damaged: true,
            extent: GpVec3::new(1.0, 2.0, 3.0),
        };
        assert_eq!(c.in_range(1, p, 1, edge), expected);
        assert!(!c.in_range(1, p, 1, GpVec3::new(0.0, 0.0, 24003.1)));
        assert!(!c.in_range(1, p, 2, edge));
        assert!(
            !FriendlyComponent {
                can_be_damaged: false,
                ..c
            }
            .in_range(1, p, 1, edge)
        );
    }
}

#[test]
fn tick_tags_only_damageable_same_team_components_and_persists_the_exact_double() {
    let mut world = World::new();
    let mut gp = GameplayWorld::new(ServerRules::default());
    let team = 50_000;
    let mut structure = |owner, pos| actor(&mut world, "Foundation_Wood_C", owner, pos);
    let corner = structure(team, [24000.0, -24000.0, 24000.0]);
    let high = structure(team, [0.0, 0.0, 24001.0]);
    let ally = structure(team + 1, [100.0; 3]);
    let safe = structure(team, [200.0; 3]);
    let missing = structure(team, [300.0; 3]);
    let edge = structure(team, [24025.0, 0.0, 0.0]);
    set_world_bool_prop(&mut world, safe, "bCanBeDamaged", false);
    set_world_bool_prop(&mut world, corner, "bImmuneToAutoDemolish", true);
    let tame = actor(&mut world, "Raptor_Character_BP_C", team, [10.0; 3]);
    let wild = actor(&mut world, "Raptor_Character_BP_C", 49_999, [20.0; 3]);
    gp.hydrate_from_world(&mut world, 15.0);
    for (id, mask) in [(missing, 0), (edge, 0x10)] {
        gp.set_friendly_component(
            id,
            FriendlyComponent {
                octree_mask: mask,
                can_be_damaged: true,
                extent: GpVec3::new(25.0, 0.0, 0.0),
            },
        );
    }
    join(&mut gp, &mut world, 1, team);
    for t in [team, team + 1] {
        gp.tribes.create_tribe(t, "tribe", t as u64, TribeGovernance::default());
    }
    assert!(gp.tribes.form_alliance(team, team + 1));
    assert!(gp.structures[&corner].immune_to_auto_demolish);
    gp.structures.get_mut(&corner).unwrap().last_in_ally_range_time = 1e9;
    gp.rules.server_pve = true;
    gp.rules.disable_structure_decay_pve = true;
    let before = world.clock().world_time_seconds();
    world.clock_mut().advance(0.001);
    world.clock_mut().advance(0.03125);
    let now = world.clock().world_time_seconds();
    assert_ne!(now, f64::from(now as f32));
    let physics = PhysicsWorld::empty_with_fallback_floor(0.0);
    gp.tick_world_spawners_and_crates(&mut world, &physics, 0.03125);
    for id in [corner, edge, tame] {
        assert_eq!(gp.last_in_ally_range_time(id), Some(now));
        assert!(world.objects().find_property(id, world.names(), TIME, 0).is_none());
    }
    for id in [high, ally, safe, missing] {
        assert_eq!(gp.last_in_ally_range_time(id), Some(before));
    }
    assert_eq!(gp.last_in_ally_range_time(wild), None);
    gp.despawn_player_for_connection(&mut world, 1);
    gp.persist_all_players(&mut world, "TheIsland");
    world.clock_mut().advance(0.25);
    for id in [corner, edge, tame] {
        assert_eq!(restored_time(&world, id), now);
    }
    for id in [high, ally, safe, missing, wild] {
        assert!(world.objects().find_property(id, world.names(), TIME, 0).is_none());
    }
    gp.reset_for_world_reload();
    assert_eq!(gp.last_in_ally_range_time(tame), None);
    let bytes = ark_save::write(&ark_world::SaveLoader::export_save(&world));
    let (mut world, _) = ark_world::SaveLoader::load_bytes(&bytes).unwrap();
    gp.hydrate_from_world(&mut world, 15.0);
    assert_eq!(gp.last_in_ally_range_time(tame), Some(now));
    assert_eq!(gp.last_in_ally_range_time(corner), Some(now));
}

#[test]
fn disconnect_swaps_the_last_controller_into_the_vacated_slot() {
    let mut gp = GameplayWorld::new(ServerRules::default());
    let mut world = World::new();
    let b = actor(&mut world, "Foundation_Wood_C", 60002, [0.0; 3]);
    let c = actor(&mut world, "Foundation_Wood_C", 60003, [500.0; 3]);
    gp.hydrate_from_world(&mut world, 15.0);
    for cid in 1..=3 {
        join(&mut gp, &mut world, cid, 60000 + cid as i32);
    }
    gp.despawn_player_for_connection(&mut world, 1);
    world.clock_mut().advance(0.125);
    gp.tick_friendly_range(&world);
    assert_eq!(gp.last_in_ally_range_time(b), Some(0.125));
    assert_eq!(gp.last_in_ally_range_time(c), Some(0.0));
}

#[test]
fn one_controller_slot_per_world_frame_even_on_decay_and_disabled_save_load() {
    let mut gp = GameplayWorld::new(ServerRules::default());
    let mut world = World::new();
    let a = actor(&mut world, "Foundation_Wood_C", 60001, [0.0; 3]);
    let b = actor(&mut world, "Foundation_Wood_C", 60002, [500.0; 3]);
    gp.hydrate_from_world(&mut world, 15.0);
    join(&mut gp, &mut world, 8, 60001);
    join(&mut gp, &mut world, 3, 60002);
    let initial = world.clock().world_time_seconds();
    world.clock_mut().advance(0.125);
    let first = world.clock().world_time_seconds();
    gp.run_structure_decay_pass(&mut world);
    assert_eq!(gp.last_in_ally_range_time(a), Some(initial));
    assert_eq!(gp.last_in_ally_range_time(b), Some(first));
    gp.players.get_mut(&3).unwrap().targeting_team = 60001;
    gp.tick_friendly_range(&world);
    assert_eq!(gp.last_in_ally_range_time(a), Some(initial));
    gp.players.get_mut(&3).unwrap().targeting_team = 60002;
    world.clock_mut().advance(0.125);
    gp.disable_save_load = true;
    gp.tick_friendly_range(&world);
    gp.disable_save_load = false;
    assert_eq!(gp.last_in_ally_range_time(a), Some(initial));
    world.clock_mut().advance(0.125);
    world.destroy(gp.players[&3].world_pawn_id);
    gp.tick_friendly_range(&world);
    assert_eq!(gp.last_in_ally_range_time(b), Some(first));
    assert_eq!(gp.last_in_ally_range_time(a), Some(initial));
    world.clock_mut().advance(0.125);
    gp.tick_friendly_range(&world);
    assert_eq!(gp.last_in_ally_range_time(a), Some(world.clock().world_time_seconds()));
    assert_eq!(gp.last_in_ally_range_time(b), Some(first));
}

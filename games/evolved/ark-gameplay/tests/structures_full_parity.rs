//! 1:1 parity tests for `structures_full` against decompiled stock C++ constants:
//! snap bits, `6000 cm` enemy radius, 2-tile ceiling overhang, 1 gasoline/hr, `2500 cm`
//! outlet radius, turret `2100/4200/6300`, warning `0/2/4 s`, Heavy `4`/shot, `100` turrets
//! within `10000 cm`, bed `300 s` cooldown, sleeping-bag consumption, fast-travel drop,
//! 4-digit PIN, `30 s` pickup, `0.5*hp` demolish, tier decay, greenhouse `300%`.

use ark_gameplay::inventory::CraftingRequirement;
use ark_gameplay::structures::{Structure, StructureMaterial, StructureWorld, TribeGovernance, TribeRegistry};
use ark_gameplay::structures_full::*;
use ark_gameplay::Vec3;

fn tribes() -> TribeRegistry {
    let mut t = TribeRegistry::new();
    t.create_tribe(1, "Alpha", 10, TribeGovernance::default());
    t.create_tribe(2, "Enemy", 20, TribeGovernance::default());
    assert!(t.add_member(1, 11, false, 5));
    assert!(t.add_member(1, 12, false, 0));
    t
}

fn foundation(id: u32, team: i32, x: f32) -> Structure {
    let mut s = Structure::new(id, "Foundation", StructureMaterial::Wood, Vec3::new(x, 0.0, 0.0), team, 10, 1000.0, true, 0.0);
    s.crafting_cost = vec![CraftingRequirement { item_class: "Wood".into(), quantity: 80 }];
    s
}

#[test]
fn snap_type_matching_flags_and_exclusions() {
    assert!(snap_type_matches(snap::FENCE, 0, snap::FENCE));
    assert!(snap_type_matches(snap::FOUNDATION | snap::CEILING, snap::PIPE, snap::CEILING));
    assert!(!snap_type_matches(snap::FOUNDATION, 0, snap::WALL));
    assert!(!snap_type_matches(snap::FOUNDATION | snap::PIPE, snap::PIPE, snap::PIPE));
    assert!(!snap_type_matches(snap::FOUNDATION, 0, 0));
}

#[test]
fn enemy_radius_and_ceiling_overhang() {
    let t = tribes();
    let mut w = StructureWorld::new();
    w.place_structure(foundation(1, 1, 0.0), None, &t).unwrap();
    // Enemy foundation 5999 cm away blocks; 6000 cm is at the boundary (strict <).
    let near_enemy = foundation(2, 2, 5999.0);
    assert_eq!(can_place(&w, &near_enemy, &t, false), Err("too close to enemy foundation"));
    // Friendly wall 601 cm from foundation exceeds 2-tile (600 cm) overhang.
    let mut wall = foundation(3, 1, 601.0);
    wall.is_foundation = false;
    assert!(!within_ceiling_overhang(&w, 1, wall.location, &t));
    let mut ceil = foundation(4, 1, 600.0);
    ceil.is_foundation = false;
    assert!(within_ceiling_overhang(&w, 1, ceil.location, &t));
    assert_eq!(can_place(&w, &ceil, &t, true), Ok(()));
}

#[test]
fn cascading_collapse_on_foundation_removal() {
    let t = tribes();
    let mut w = StructureWorld::new();
    w.place_structure(foundation(1, 1, 0.0), None, &t).unwrap();
    let mut wall = foundation(2, 1, 300.0);
    wall.is_foundation = false;
    wall.requires_foundation_support = true;
    w.place_structure(wall, Some(1), &t).unwrap();
    let destroyed = cascade_destroy(&mut w, 1, &t);
    assert!(destroyed.contains(&1));
    assert!(destroyed.contains(&2), "unsupported wall must collapse: {destroyed:?}");
    assert!(w.structures.is_empty());
}

#[test]
fn power_generator_cable_outlet_consumer_and_fuel() {
    let mut net = PowerNetwork::default();
    let gen_kind = PowerNodeKind::Generator(GeneratorKind::Gasoline);
    let mut g = PowerNode::new(gen_kind, Vec3::new(0.0, 0.0, 0.0));
    g.active = true;
    g.gasoline = 2.0;
    net.nodes.insert(1, g);
    net.nodes.insert(2, PowerNode::new(PowerNodeKind::Cable, Vec3::new(100.0, 0.0, 0.0)));
    net.nodes.insert(3, PowerNode::new(PowerNodeKind::Outlet, Vec3::new(200.0, 0.0, 0.0)));
    // Consumer unlinked but 2000 cm from outlet (< 2500) is powered; 2600 cm is not.
    net.nodes.insert(4, PowerNode::new(PowerNodeKind::Consumer, Vec3::new(2200.0, 0.0, 0.0)));
    net.nodes.insert(5, PowerNode::new(PowerNodeKind::Consumer, Vec3::new(2800.0, 0.0, 0.0)));
    net.link(1, 2);
    net.link(2, 3);
    let powered = net.refresh_power();
    assert!(powered.contains(&1) && powered.contains(&2) && powered.contains(&3) && powered.contains(&4));
    assert!(!powered.contains(&5));
    // 1 gasoline per hour: 3600 s drains exactly 1.
    net.tick_fuel(3600.0);
    assert!((net.nodes[&1].gasoline - 1.0).abs() < 1e-6);
    net.tick_fuel(3600.0);
    assert!(net.nodes[&1].gasoline <= 0.0);
    assert!(net.refresh_power().is_empty(), "dry generator powers nothing");
}

#[test]
fn tek_generator_radius_powers_consumer_directly() {
    let mut net = PowerNetwork::default();
    let mut g = PowerNode::new(PowerNodeKind::Generator(GeneratorKind::Tek), Vec3::ZERO);
    g.active = true;
    g.tek_elements = 1;
    net.nodes.insert(1, g);
    net.nodes.insert(2, PowerNode::new(PowerNodeKind::Consumer, Vec3::new(5000.0, 0.0, 0.0)));
    assert!(net.refresh_power().contains(&2));
}

#[test]
fn water_irrigation_and_greenhouse_300_percent() {
    let mut net = WaterNetwork::default();
    net.nodes.insert(1, WaterNode::new(WaterNodeKind::Intake, Vec3::ZERO));
    net.nodes.insert(2, pipe_node());
    net.nodes.insert(3, crop(true));
    net.nodes.insert(4, crop(false));
    net.link(1, 2);
    net.link(2, 3);
    net.refresh_water();
    assert!(net.nodes[&3].irrigated);
    assert!(!net.nodes[&4].irrigated);
    assert_eq!(growth_speed_multiplier(true, true), 3.0);
    assert_eq!(growth_speed_multiplier(true, false), 1.0);
    assert_eq!(growth_speed_multiplier(false, true), 0.25);
    // Fertilizer drains only while irrigated.
    net.nodes.get_mut(&3).unwrap().fertilizer_secs = 100.0;
    net.nodes.get_mut(&4).unwrap().fertilizer_secs = 100.0;
    net.tick_crops(10.0, 1000.0);
    assert_eq!(net.nodes[&3].fertilizer_secs, 90.0);
    assert_eq!(net.nodes[&4].fertilizer_secs, 100.0);
    assert!((net.nodes[&3].growth - 0.03).abs() < 1e-6, "greenhouse 3x over 10/1000 s");
}

fn pipe_node() -> WaterNode { WaterNode::new(WaterNodeKind::Pipe, Vec3::new(100.0, 0.0, 0.0)) }
fn crop(greenhouse: bool) -> WaterNode {
    let mut n = WaterNode::new(WaterNodeKind::CropPlot, Vec3::new(200.0, 0.0, 0.0));
    n.inside_greenhouse = greenhouse;
    n
}

#[test]
fn turret_ranges_filters_warning_and_heavy_ammo() {
    assert_eq!(TurretRange::Low.radius_cm(), 2100.0);
    assert_eq!(TurretRange::Medium.radius_cm(), 4200.0);
    assert_eq!(TurretRange::High.radius_cm(), 6300.0);
    assert_eq!(TurretRange::Low.warning_secs(), 0.0);
    assert_eq!(TurretRange::Medium.warning_secs(), 2.0);
    assert_eq!(TurretRange::High.warning_secs(), 4.0);

    let enemy_player = TurretTarget::new(1, TargetCategory::PlayerOnFoot, 2, Vec3::new(100.0, 0.0, 0.0), true);
    let wild = TurretTarget::new(2, TargetCategory::WildDino, 0, Vec3::new(100.0, 0.0, 0.0), true);
    let friend = TurretTarget::new(3, TargetCategory::PlayerOnFoot, 1, Vec3::new(50.0, 0.0, 0.0), true);
    assert!(targeting_matches(TurretTargeting::All, &enemy_player, 1));
    assert!(!targeting_matches(TurretTargeting::All, &friend, 1));
    assert!(!targeting_matches(TurretTargeting::PlayersOnly, &wild, 1));
    assert!(targeting_matches(TurretTargeting::WildOnly, &wild, 1));
    assert!(targeting_matches(TurretTargeting::PlayersAndTamed, &TurretTarget::new(4, TargetCategory::TamedDino, 2, Vec3::ZERO, true), 1));

    let mut turret = Turret::new(TurretKind::Heavy, Vec3::ZERO, 1);
    turret.range = TurretRange::Medium; // 2 s warning
    turret.ammo = 10;
    // First tick acquires + starts warning.
    assert!(matches!(turret.tick(0.5, &[enemy_player]), FireDecision::Warning { .. }));
    // After warning elapses it fires, spending 4 ammo.
    let d = turret.tick(2.0, &[enemy_player]);
    assert_eq!(d, FireDecision::Fired { ammo_spent: 4 });
    assert_eq!(turret.ammo, 6);
    // Out-of-range target at High range boundary: 4300 > 4200 medium.
    let far = TurretTarget::new(9, TargetCategory::PlayerOnFoot, 2, Vec3::new(4300.0, 0.0, 0.0), true);
    let mut t2 = Turret::new(TurretKind::Auto, Vec3::ZERO, 1);
    t2.ammo = 10;
    assert_eq!(t2.tick(0.1, &[far]), FireDecision::NoTargetInRange);
}

#[test]
fn turret_limit_100_within_10000cm() {
    let locs: Vec<Vec3> = (0..100).map(|i| Vec3::new(i as f32, 0.0, 0.0)).collect();
    assert!(!turret_limit_allows(&locs, Vec3::ZERO));
    assert!(turret_limit_allows(&locs[..99], Vec3::ZERO));
    assert!(turret_limit_allows(&locs, Vec3::new(1_000_000.0, 0.0, 0.0)));
}

#[test]
fn bed_cooldown_sleeping_bag_and_fast_travel_drop() {
    let mut bag = Bed::new(BedKind::SleepingBag, 1, 10);
    // Stock `bDestroyAfterRespawnUse`: only `LinkedPlayerID` (the placer) may
    // spawn at the bag — a tribemate cannot.
    assert!(bag.can_spawn_for(10, 1, 1000.0));
    assert!(!bag.can_spawn_for(11, 1, 1000.0), "tribemate cannot use a destroy-after-use bag");
    assert!(!bag.can_spawn_for(20, 2, 1000.0), "enemy tribe cannot use bed");
    bag.mark_used(1000.0);
    assert!(bag.consumed, "sleeping bag destroys on spawn");

    let mut bed = Bed::new(BedKind::SimpleBed, 1, 10);
    bed.name = "Home".into();
    let mut dest = Bed::new(BedKind::BunkBed, 1, 10);
    dest.name = "Outpost".into();
    let inv = vec!["Rifle".to_string(), "Meat".to_string()];
    let out = fast_travel(&mut bed, &mut dest, 10, 1, &inv, 5000.0).unwrap();
    assert_eq!(out.dropped_at_origin, inv);
    assert_eq!(out.arrived_bed_name, "Outpost");
    // 300 s cooldown applies to both beds afterwards.
    assert!(!bed.can_spawn_for(10, 1, 5100.0));
    assert!(bed.can_spawn_for(10, 1, 5300.0));
    assert!(!dest.can_spawn_for(10, 1, 5299.0));
}

#[test]
fn pin_and_tribe_rank_activation() {
    let t = tribes();
    let mut s = foundation(1, 1, 0.0);
    assert!(set_pin(&mut s, Some(1234)));
    assert!(!set_pin(&mut s, Some(12345)), "PIN must be 4 digits");
    assert!(can_activate(&t, 20, &s, Some(1234)), "correct PIN grants access");
    assert!(!can_activate(&t, 20, &s, Some(9999)));
    // Rank gate when no PIN correct: member rank 0 below default 0? default is 0, so set group rank.
    let mut s2 = foundation(2, 1, 100.0);
    s2.use_tribe_group_rank = true;
    s2.tribe_group_structure_rank = 3;
    assert!(can_activate(&t, 11, &s2, None), "rank 5 >= 3");
    assert!(!can_activate(&t, 12, &s2, None), "rank 0 < 3");
    assert!(can_activate(&t, 10, &s2, None), "owner/admin bypass");
}

#[test]
fn pickup_window_demolish_scaling_and_decay_tiers() {
    let mut s = foundation(1, 1, 0.0); // placed at t=0, pickup window 30 s
    assert!(can_pickup(&s, 29.0, false));
    assert!(!can_pickup(&s, 30.0, false));
    assert!(can_pickup(&s, 10_000.0, true), "always-allow bypass");
    s.health = 500.0; // half health
    assert!(!can_pickup(&s, 10.0, true), "damaged structure cannot be picked up");
    let rets = demolish_returns(&s);
    assert_eq!(rets[0].quantity, 20, "0.5 * 0.5 * 80 wood");

    assert_eq!(StructureMaterial::Thatch.base_decay_period_secs(), 345_600.0);
    assert_eq!(StructureMaterial::Wood.base_decay_period_secs(), 691_200.0);
    assert_eq!(StructureMaterial::Stone.base_decay_period_secs(), 1_036_800.0);
    assert_eq!(StructureMaterial::Metal.base_decay_period_secs(), 1_382_400.0);
    assert_eq!(StructureMaterial::Tek.base_decay_period_secs(), 1_728_000.0);

    let t = tribes();
    let mut s3 = foundation(3, 1, 0.0);
    let refreshed = refresh_decay_if_member_near(&mut s3, [(1, Vec3::new(100.0, 0.0, 0.0))], &t, 1000.0, 900.0);
    assert!(refreshed);
    assert_eq!(s3.last_in_ally_range_time, 900.0);
    assert!(!s3.is_decayed(900.0 + 691_199.0, false, 0.0, 1.0, 1.0));
    assert!(s3.is_decayed(900.0 + 691_200.0, false, 0.0, 1.0, 1.0));
}

#[test]
fn stock_crop_phases_fruit_and_decay() {
    // Stock RefreshCrop: grows only watered+fertilized, greenhouse lerp to
    // 4x at 20 structures, fruit spawns past the phase-3 threshold, and an
    // unwatered/unfertilized crop decays out.
    let seed = CropSeedParams {
        phase_thresholds: vec![10.0, 20.0, 30.0, 15.0],
        growing_fertilizer_consumption_rate: 1.0,
        max_fruit_fertilizer_consumption_rate: 1.0,
        growing_water_consumption_rate: 0.1,
        max_fruit_water_consumption_rate: 0.1,
        max_fruits: 2,
        no_fertilizer_or_water_cache_reduction_rate: 1.0,
        fruit_items: vec![("Berry_C".to_string(), 1.0)],
    };
    let params = CropPlotTickParams::default();
    let mut net = WaterNetwork::default();
    let mut node = WaterNode::new(WaterNodeKind::CropPlot, Vec3::ZERO);
    node.planted_seed = Some("Seed_C".to_string());
    node.water_amount = 100.0;
    node.fertilizer_amount = 1_000.0;
    node.fertilizer_effectiveness = 1.0;
    node.num_greenhouse = 20;
    assert_eq!(node.greenhouse_multiplier(&params), 4.0, "full greenhouse lerp");
    net.nodes.insert(1, node);
    let mut fruits = 0;
    let mut phases = Vec::new();
    for _ in 0..60 {
        let evs = net.tick_crops_stock(1.0, &params, &|_| Some(seed.clone()), &mut |items| items.first().map(|(c, _)| c.clone()));
        for e in &evs {
            match e {
                CropEvent::PhaseChanged { phase, .. } => phases.push(*phase),
                CropEvent::FruitSpawned { item, .. } => { assert_eq!(item, "Berry_C"); fruits += 1; }
                _ => {}
            }
        }
        if fruits >= 2 && net.nodes[&1].crop_phase == 3 { break; }
    }
    assert_eq!(phases, vec![1, 2, 3], "seed->sapling->growing->fruiting: {phases:?}");
    assert!(fruits >= 1, "fruit spawned past phase-3 threshold");
    assert!(net.nodes[&1].fertilizer_amount < 1_000.0, "fertilizer consumed");
    assert!(net.nodes[&1].water_amount < 100.0, "water consumed");

    // Unwatered + unfertilized: cache decays (slowed by greenhouse) to removal.
    net.nodes.get_mut(&1).unwrap().water_amount = 0.0;
    net.nodes.get_mut(&1).unwrap().fertilizer_amount = 0.0;
    let mut removed = false;
    for _ in 0..400 {
        let evs = net.tick_crops_stock(1.0, &params, &|_| Some(seed.clone()), &mut |_| None);
        if evs.iter().any(|e| matches!(e, CropEvent::Removed { .. })) { removed = true; break; }
    }
    assert!(removed, "neglected crop decays and is removed");
    assert!(net.nodes[&1].planted_seed.is_none());

    // Never-watered seedling with zero cache is removed on the first tick.
    let mut net2 = WaterNetwork::default();
    let mut n2 = WaterNode::new(WaterNodeKind::CropPlot, Vec3::ZERO);
    n2.planted_seed = Some("Seed_C".to_string());
    net2.nodes.insert(7, n2);
    let evs = net2.tick_crops_stock(1.0, &params, &|_| Some(seed.clone()), &mut |_| None);
    assert!(evs.iter().any(|e| matches!(e, CropEvent::Removed { structure_id: 7 })), "{evs:?}");
}

//! Stage 88.44 Track 4 parity tests: full weapons/projectiles/torpor/
//! status/buffs/death lifecycle in `combat_full`, verified against the
//! formulas already audited in `combat`/`status`/`buffs` (Stage 88.22) and
//! the decompiled anchors cited in `combat_full` module docs.

use ark_gameplay::Vec3;
use ark_gameplay::buffs::BuffTargetKind;
use ark_gameplay::combat::ArmorConfig;
use ark_gameplay::combat_full::{
    ArmorPiece, BuffKind, Combatant, CombatTickEnv, Consumable, DEATH_BAG_LIFETIME_SECS,
    DroppedItem, ExplosiveDef, GrappleState, HarvestType, HitBone, ProjectileState,
    StructureTier, TorporDot, WeaponDef, WeaponInstance, WeaponMode, apply_consumable,
    buff_def, cleanse_debuffs, explosive_damage_at, explosive_structure_damage,
    ko_threshold, melee_in_arc, radial_falloff, segment_hits_sphere, should_wake,
    victim_bone_multiplier,
};
use ark_gameplay::status::{
    CharacterStatus, STAT_COUNT, Stat, StatMultipliers, StatusSpeciesDefaults,
};

fn approx(a: f32, b: f32, eps: f32) {
    assert!((a - b).abs() <= eps, "expected {a} ~= {b} (diff {}, eps {eps})", (a - b).abs());
}

fn mults() -> StatMultipliers {
    StatMultipliers::official_defaults()
}

fn human(id: u64, name: &str) -> Combatant {
    Combatant::new(
        id,
        name,
        "Player",
        CharacterStatus::new(StatusSpeciesDefaults::human_player(), [0; STAT_COUNT], false, &mults()),
    )
}

fn rex(id: u64) -> Combatant {
    Combatant::new(
        id,
        "Rex",
        "Rex_Character_BP_C",
        CharacterStatus::new(StatusSpeciesDefaults::rex(), [0; STAT_COUNT], false, &mults()),
    )
}

#[test]
fn hitscan_pellets_ammo_reload_and_durability() {
    // Pump shotgun: 9 pellets, 6-round mag, durability per shot.
    let mut shotgun = WeaponInstance::new(WeaponDef::pump_shotgun(), 100.0);
    let shot = shotgun.try_fire(0.0).expect("first shot");
    assert_eq!(shot.pellets, 9);
    assert_eq!(shot.damage_per_pellet, 15.0);
    assert_eq!(shotgun.loaded_ammo, 5);
    approx(shotgun.durability, 98.0, 1e-6);
    // Cooldown gate.
    assert!(shotgun.try_fire(0.5).is_err());
    // Empty the magazine, then reload from reserve.
    for i in 1..6 {
        shotgun.try_fire(i as f64).expect("shot");
    }
    assert_eq!(shotgun.loaded_ammo, 0);
    assert!(shotgun.try_fire(10.0).is_err()); // empty
    let mut reserve = 4u32;
    assert!(shotgun.start_reload(10.0, reserve).is_ok());
    assert!(!shotgun.tick_reload(12.0, &mut reserve)); // 3.5s reload
    assert!(shotgun.tick_reload(13.5, &mut reserve));
    assert_eq!(shotgun.loaded_ammo, 4);
    assert_eq!(reserve, 0);
}

#[test]
fn armor_before_headshot_mate_and_imprint_boosts() {
    let cfg = ArmorConfig::default();
    // Player headshot 3.0x, turtle shell 0.2x, dino head 2.0x.
    approx(victim_bone_multiplier(true, "Player", HitBone::Head), 3.0, 1e-6);
    approx(victim_bone_multiplier(false, "Carbonemys_Character_BP_C", HitBone::Shell), 0.2, 1e-6);
    approx(victim_bone_multiplier(false, "Rex_Character_BP_C", HitBone::Head), 2.0, 1e-6);

    // Armored player (armor 100): 100 dmg pistol -> 50 after armor -> 150 headshot.
    let mut p = human(1, "Alice");
    p.armor_pieces.push(ArmorPiece { slot: "Shirt", armor: 100.0, durability: 120.0, max_durability: 120.0 });
    let out = p.apply_hit(
        100.0,
        WeaponDef::simple_pistol().damage_type,
        HitBone::Head,
        1.0,
        false,
        0.0,
        &cfg,
        0.0,
    );
    approx(out.damage.final_damage, 150.0, 1e-4);
    // Durability loss is PRE-bone blocked: (100-50) * 1.0 * 0.25 = 12.5.
    approx(out.damage.armor_durability_loss, 12.5, 1e-4);
    approx(p.armor_pieces[0].durability, 107.5, 1e-4);

    // Mate boost outgoing 1.33 / imprint 1.30 on attacker; victim mate 0.67.
    let mut d = rex(2);
    d.mate_boosted = true;
    let out = d.apply_hit(
        100.0,
        WeaponDef::simple_pistol().damage_type,
        HitBone::Body,
        1.0,
        true,  // attacker mate boosted
        1.0,  // attacker full rider imprint
        &cfg,
        1.0,
    );
    // 100 * 1.33 * 1.30 * 0.67 (victim mate receive) = 115.843, no armor.
    approx(out.damage.final_damage, 100.0 * 1.33 * 1.30 * 0.67, 1e-3);
}

#[test]
fn tranq_arrow_dart_torpor_dot_and_ko_wake() {
    // Human KO threshold: 50 + clamp(0.5*fort, 0, 199) (max torpor 200).
    let mut p = human(1, "Alice");
    p.status.current_values[Stat::TemperatureFortitude.index()] = 20.0;
    approx(ko_threshold(&p.status), 60.0, 1e-4);

    // Tranq dart instant torpor includes Fortitude resistance divisor.
    let cfg = ArmorConfig::default();
    let out = p.apply_hit(
        26.0,
        WeaponDef::longneck_rifle().damage_type,
        HitBone::Body,
        1.0,
        false,
        0.0,
        &cfg,
        0.0,
    );
    // fort res default 0.017: divisor 1 + 0.017*1.33*20 = 1.4522; dart x6.0.
    let expected = 26.0 * 6.0 / (1.0 + 0.017 * 1.33 * 20.0);
    approx(out.damage.instant_torpor, expected, 1e-3);
    assert!(p.torpor_dot.is_active(), "dart over-time torpor registered (x2.5/5s)");

    // Narcotic +40 over 8s, narcoberry +7.5 over 3s, stimberry -10 + dehydrate.
    let mut s = CharacterStatus::new(
        StatusSpeciesDefaults::human_player(),
        [0; STAT_COUNT],
        false,
        &mults(),
    );
    s.current_values[Stat::TemperatureFortitude.index()] = 0.0;
    let mut dot = TorporDot::default();
    apply_consumable(&mut s, &mut dot, Consumable::Narcotic, 0.0);
    approx(dot.remaining_torpor, 40.0, 1e-4);
    approx(dot.remaining_secs, 8.0, 1e-4);
    let applied = dot.tick(&mut s, 8.0, 1.0);
    approx(applied, 40.0, 1e-3);
    approx(s.current_values[Stat::Torpidity.index()], 40.0, 1e-3);

    let mut dot2 = TorporDot::default();
    apply_consumable(&mut s, &mut dot2, Consumable::Narcoberry, 2.0);
    approx(dot2.remaining_torpor, 7.5, 1e-4);
    approx(dot2.remaining_secs, 3.0, 1e-4);

    let water_before = s.current_values[Stat::Water.index()];
    apply_consumable(&mut s, &mut dot2, Consumable::Stimberry, 3.0);
    assert!(s.current_values[Stat::Water.index()] < water_before, "stimberry dehydrates");

    // Player wake rule: torpor < 50 wakes; dino wakes at 0.
    let mut p2 = human(3, "Bob");
    p2.status.flags.unconscious = true;
    p2.status.current_values[Stat::Torpidity.index()] = 60.0;
    assert!(!should_wake(&p2.status));
    p2.status.current_values[Stat::Torpidity.index()] = 49.0;
    assert!(should_wake(&p2.status));
    let mut r = rex(4);
    r.status.flags.unconscious = true;
    r.status.current_values[Stat::Torpidity.index()] = 1.0;
    assert!(!should_wake(&r.status));
    r.status.current_values[Stat::Torpidity.index()] = 0.0;
    assert!(should_wake(&r.status));
    // Dino KO at full max torpor.
    approx(ko_threshold(&r.status), r.status.max_values[Stat::Torpidity.index()], 1e-4);
}

#[test]
fn projectile_gravity_segment_hit_and_bow_archetypes() {
    let bow = WeaponDef::bow();
    assert_eq!(bow.mode, WeaponMode::Projectile);
    let cross = WeaponDef::crossbow();
    assert!(cross.projectile_speed_cm_s > bow.projectile_speed_cm_s);
    let compound = WeaponDef::compound_bow();
    assert!(compound.projectile_speed_cm_s > cross.projectile_speed_cm_s);
    let tranq = WeaponDef::tranq_bow();
    approx(tranq.damage_type.damage_torpidity_mult, 2.0, 1e-6);
    approx(tranq.damage_type.torpor_over_time_mult, 2.5, 1e-6);
    approx(tranq.damage_type.torpor_over_time_secs, 4.0, 1e-6);

    // Arrow fired flat from z=1000 at 3000 cm/s: after 1s it has fallen ~490cm.
    let dt = 0.01f32;
    let mut proj = ProjectileState::spawn(
        1,
        Vec3::new(0.0, 0.0, 1000.0),
        Vec3::new(1.0, 0.0, 0.0),
        bow.projectile_speed_cm_s,
        bow.gravity_scale,
        bow.base_damage,
        bow.damage_type,
        None,
    );
    let target = Vec3::new(3000.0, 0.0, 510.0);
    let mut hit = false;
    for _ in 0..100 {
        let prev = proj.step(dt);
        if segment_hits_sphere(prev, proj.pos, target, 100.0).is_some() {
            hit = true;
            break;
        }
    }
    assert!(hit, "gravity-stepped arrow must reach the dropped target sphere");
    // No-gravity variant would have stayed at z=1000 and missed z=510 sphere.
    let mut flat = ProjectileState::spawn(
        2,
        Vec3::new(0.0, 0.0, 1000.0),
        Vec3::new(1.0, 0.0, 0.0),
        bow.projectile_speed_cm_s,
        0.0,
        bow.base_damage,
        bow.damage_type,
        None,
    );
    let mut flat_hit = false;
    for _ in 0..100 {
        let prev = flat.step(dt);
        if segment_hits_sphere(prev, flat.pos, target, 100.0).is_some() {
            flat_hit = true;
            break;
        }
    }
    assert!(!flat_hit);
}

#[test]
fn bola_grapple_melee_arc_and_c4_radial_vs_structure_tiers() {
    // Bola: drag <= 150 snared 30s + 10s immunity; heavy/boss/immune refused.
    let mut small = rex(1);
    small.drag_weight = 120.0;
    assert!(small.try_bola(0.0, 99));
    assert!(small.buffs.prevents_attack());
    assert!(small.bola_immune(35.0)); // inside 30+10 window
    // Second bola while snared refused; after immunity window it can land
    // only once the previous bola buff has expired.
    small.buffs.tick(31.0);
    assert!(!small.buffs.has_buff(&buff_def(BuffKind::Bola).class_name));
    assert!(small.bola_immune(39.0));
    assert!(!small.bola_immune(41.0));

    let mut heavy = rex(2);
    heavy.drag_weight = 151.0;
    assert!(!heavy.try_bola(0.0, 99));
    let mut boss = rex(3);
    boss.is_boss = true;
    boss.drag_weight = 10.0;
    assert!(!boss.try_bola(0.0, 99));

    // Grapple reel: 1000 cm/s toward anchor, stops at anchor.
    let mut g = GrappleState::attach(Vec3::new(1000.0, 0.0, 0.0), Vec3::ZERO);
    let pos = g.reel_in(0.25);
    approx(pos.x, 250.0, 1e-4);
    let pos = g.reel_in(10.0);
    approx(pos.x, 1000.0, 1e-4);

    // Melee arc: pike reaches 400cm in a 60deg cone; pick is shorter/wider.
    let pike = WeaponDef::pike();
    assert_eq!(pike.harvest_type, Some(HarvestType::Pike));
    assert!(melee_in_arc(&pike, Vec3::ZERO, 0.0, Vec3::new(350.0, 0.0, 0.0), 100.0));
    assert!(!melee_in_arc(&pike, Vec3::ZERO, 0.0, Vec3::new(350.0, 350.0, 0.0), 100.0)); // 45deg > 30deg half-arc
    assert!(!melee_in_arc(&pike, Vec3::ZERO, 0.0, Vec3::new(600.0, 0.0, 0.0), 100.0)); // out of range
    assert_eq!(WeaponDef::stone_pick().harvest_type, Some(HarvestType::Pick));
    assert_eq!(WeaponDef::metal_hatchet().harvest_type, Some(HarvestType::Hatchet));
    assert_eq!(WeaponDef::metal_sword().harvest_type, Some(HarvestType::Sword));
    assert_eq!(WeaponDef::club().harvest_type, Some(HarvestType::Club));

    // C4 radial falloff + tier multipliers; unarmed explosive deals nothing.
    let c4 = ExplosiveDef::c4();
    assert!(c4.is_armed());
    approx(radial_falloff(&c4, 0.0), 1.0, 1e-6);
    approx(radial_falloff(&c4, 400.0), 0.0, 1e-6);
    approx(radial_falloff(&c4, 401.0), 0.0, 1e-6);
    let mid = explosive_damage_at(&c4, 275.0); // halfway inner150..outer400
    approx(mid, 750.0, 1e-3);
    // vs metal 1500, vs tek quarter, vs wood triple (at ground zero).
    approx(explosive_structure_damage(&c4, StructureTier::Metal, 0.0), 1500.0, 1e-3);
    approx(explosive_structure_damage(&c4, StructureTier::Tek, 0.0), 375.0, 1e-3);
    approx(explosive_structure_damage(&c4, StructureTier::Wood, 0.0), 4500.0, 1e-3);
    let mut dead = c4;
    dead.explosion_damage = 0.0;
    assert!(!dead.is_armed());
    approx(explosive_damage_at(&dead, 0.0), 0.0, 1e-6);
    // Grenade is far weaker vs metal than C4.
    assert!(
        explosive_structure_damage(&ExplosiveDef::grenade(), StructureTier::Metal, 0.0)
            < explosive_structure_damage(&c4, StructureTier::Metal, 0.0)
    );
}

#[test]
fn status_thermal_drowning_encumbrance_and_exhaustion_tick() {
    // Hypothermia: freezing ambient with no insulation drains HP + food;
    // armor insulation + fortitude insulation keeps the player warm.
    let mut cold = human(1, "Cold");
    let env = CombatTickEnv {
        now: 10.0,
        dt: 1.0,
        ambient_temperature_c: -30.0,
        ..Default::default()
    };
    let hp0 = cold.status.current_values[Stat::Health.index()];
    let out = cold.tick_combat(&env);
    assert!(cold.status.flags.hypothermic, "got temp {}", cold.status.current_values[Stat::Temperature.index()]);
    assert!(cold.status.current_values[Stat::Health.index()] < hp0 || out.status.died);
    assert!(out.status.effective_temperature_c < 0.0);

    let mut warm = human(2, "Warm");
    warm.status.current_values[Stat::TemperatureFortitude.index()] = 20.0;
    warm.armor_hypo_insulation = 200.0;
    let warm_hp = warm.status.current_values[Stat::Health.index()];
    warm.tick_combat(&CombatTickEnv { now: 10.0, dt: 1.0, ambient_temperature_c: -5.0, ..Default::default() });
    assert!(!warm.status.flags.hypothermic);
    assert!(warm.status.current_values[Stat::Health.index()] >= warm_hp - 1e-3);

    // Campfire heat offsets cold ambient the same way insulation does.
    let mut by_fire = human(3, "Fire");
    by_fire.tick_combat(&CombatTickEnv {
        now: 0.0,
        dt: 1.0,
        ambient_temperature_c: -30.0,
        heat_source_c: 60.0,
        ..Default::default()
    });
    assert!(!by_fire.status.flags.hypothermic);

    // Hyperthermia: hot ambient with AC cooling subtracted stays safe.
    let mut hot = human(4, "Hot");
    hot.tick_combat(&CombatTickEnv {
        now: 0.0,
        dt: 1.0,
        ambient_temperature_c: 60.0,
        cooling_c: 40.0,
        ..Default::default()
    });
    assert!(!hot.status.flags.hyperthermic);

    // Drowning: submerged drains oxygen; at 0 oxygen HP drains.
    let mut swimmer = human(5, "Swim");
    swimmer.status.current_values[Stat::Oxygen.index()] = 1.0;
    let hp_before = swimmer.status.current_values[Stat::Health.index()];
    swimmer.tick_combat(&CombatTickEnv {
        now: 0.0,
        dt: 2.0,
        is_submerged: true,
        is_swimming: true,
        ..Default::default()
    });
    approx(swimmer.status.current_values[Stat::Oxygen.index()], 0.0, 1e-6);
    assert!(swimmer.status.flags.suffocating);
    assert!(swimmer.status.current_values[Stat::Health.index()] < hp_before);

    // Encumbrance: >=85% slows (encumbered), >=100% immobile (speed 0).
    let mut mule = human(6, "Mule");
    let max_w = mule.status.max_values[Stat::Weight.index()];
    mule.tick_combat(&CombatTickEnv {
        now: 0.0,
        dt: 0.1,
        inventory_weight: max_w * 0.95,
        ..Default::default()
    });
    assert!(mule.status.flags.encumbered && !mule.status.flags.immobile);
    let out = mule.tick_combat(&CombatTickEnv {
        now: 0.2,
        dt: 0.1,
        inventory_weight: max_w,
        ..Default::default()
    });
    assert!(mule.status.flags.immobile);
    approx(out.status.movement_speed_modifier, 0.0, 1e-6);

    // Exhaustion: 0 stamina while sprinting builds torpor.
    let mut runner = human(7, "Run");
    runner.status.current_values[Stat::Stamina.index()] = 0.0;
    runner.status.modify_stat(Stat::Torpidity, 0.0, 0.0);
    let torp0 = runner.status.current_values[Stat::Torpidity.index()];
    let out = runner.tick_combat(&CombatTickEnv {
        now: 5.0,
        dt: 1.0,
        is_running: true,
        is_moving: true,
        ..Default::default()
    });
    assert!(out.exhausted_torpor_applied > 0.0);
    assert!(runner.status.current_values[Stat::Torpidity.index()] > torp0);
}

#[test]
fn buffs_stacking_immunity_cleansing_and_food_buffs() {
    let mut c = human(1, "Buffed");
    let player = BuffTargetKind { is_player: true, ..Default::default() };

    // Bleeding stacks to 5, rejected at cap; boss-immune kinds refused on boss.
    let bleed = buff_def(BuffKind::Bleeding);
    for _ in 0..5 {
        assert!(c.buffs.add_buff(bleed.clone(), player, 7));
    }
    assert!(!c.buffs.add_buff(bleed.clone(), player, 7));
    assert_eq!(c.buffs.active[0].stacks, 5);
    // 5 stacks * -2 HP/s: tick 1s -> -10 via status deltas.
    let out = c.buffs.tick(1.0);
    approx(out.status_deltas[Stat::Health.index()], -10.0, 1e-4);

    // Bola is RejectIfActive.
    let bola = buff_def(BuffKind::Bola);
    assert!(c.buffs.add_buff(bola.clone(), player, 7));
    assert!(!c.buffs.add_buff(bola, player, 8));

    // Frozen prevents attack/jump and zeroes speed.
    assert!(c.buffs.add_buff(buff_def(BuffKind::Frozen), player, 7));
    assert!(c.buffs.prevents_attack());
    approx(c.buffs.combined_speed_mult(false), 0.0, 1e-6);

    // Food buffs: shadow steak (hypo), clien soup (hyper), lazarus (oxygen).
    assert!(c.buffs.add_buff(buff_def(BuffKind::ShadowSteak), player, 0));
    assert!(c.buffs.add_buff(buff_def(BuffKind::CalienSoup), player, 0));
    assert!(c.buffs.add_buff(buff_def(BuffKind::LazarusChowder), player, 0));
    let (hypo, hyper) = c.buffs.combined_insulation();
    approx(hypo, 80.0, 1e-4);
    approx(hyper, 80.0, 1e-4);
    approx(buff_def(BuffKind::LazarusChowder).oxygen_drain_mult, 0.5, 1e-6);

    // PreventBuff immunity: an active buff that prevents Poison blocks it.
    let mut shield = buff_def(BuffKind::MegaRabies);
    shield.prevents_classes.push(BuffKind::Poison.class_name().to_string());
    assert!(c.buffs.add_buff(shield, player, 0));
    assert!(!c.buffs.add_buff(buff_def(BuffKind::Poison), player, 0));

    // Cleanse removes debuffs only (bleed, bola, frozen, mega rabies), keeps food.
    let removed = cleanse_debuffs(&mut c.buffs);
    assert_eq!(removed, 4);
    assert!(c.buffs.has_buff(BuffKind::ShadowSteak.class_name()));
    assert!(!c.buffs.has_buff(BuffKind::Bola.class_name()));
}

#[test]
fn death_corpse_death_bag_and_respawn_reset() {
    // Player death: corpse + 30-min death bag with full inventory, tribe log.
    let mut p = human(1, "Alice");
    p.position = Vec3::new(500.0, 600.0, 0.0);
    p.dropped_items = vec![
        DroppedItem { class_name: "MetalHatchet".into(), quantity: 1, durability: 40.0 },
        DroppedItem { class_name: "RawMeat".into(), quantity: 12, durability: 0.0 },
    ];
    p.harvest_yields = vec![("RawMeat".into(), 2)];
    p.status.current_values[Stat::Health.index()] = 0.0;
    let outcome = p.die("Bob", 100.0, false).expect("death outcome");
    assert!(p.dead);
    assert_eq!(outcome.tribe_log_entry, "Alice was killed by Bob");
    assert_eq!(outcome.corpse.owner_id, 1);
    assert_eq!(outcome.corpse.harvest_yields, vec![("RawMeat".to_string(), 2)]);
    let bag = outcome.death_bag.expect("player death bag");
    assert_eq!(bag.items.len(), 2);
    approx((bag.expires_at - bag.created_at) as f32, DEATH_BAG_LIFETIME_SECS as f32, 1e-3);
    assert!(!bag.is_expired(100.0 + 1_799.0));
    assert!(bag.is_expired(100.0 + 1_801.0));
    // Second die() is a no-op (CanDie gate).
    assert!(p.die("Bob", 101.0, false).is_none());

    // Respawn resets everything.
    p.buffs.add_buff(buff_def(BuffKind::Poison), BuffTargetKind { is_player: true, ..Default::default() }, 0);
    p.respawn();
    assert!(!p.dead);
    assert!(p.buffs.active.is_empty());
    approx(p.status.current_values[Stat::Health.index()], p.status.max_values[Stat::Health.index()], 1e-4);
    approx(p.status.current_values[Stat::Torpidity.index()], 0.0, 1e-6);
    assert!(!p.status.flags.unconscious);

    // Dino death: harvestable corpse, no death bag.
    let mut r = rex(2);
    r.harvest_yields = vec![("RawPrimeMeat".into(), 3), ("Hide".into(), 60)];
    r.status.current_values[Stat::Health.index()] = 0.0;
    let outcome = r.die("", 0.0, false).expect("dino death");
    assert!(outcome.death_bag.is_none());
    assert_eq!(outcome.corpse.harvest_yields.len(), 2);
    assert_eq!(outcome.tribe_log_entry, "Rex died");

    // Non-lethal die() refused without force; suicide (force) works.
    let mut alive = human(3, "Alive");
    assert!(alive.die("", 0.0, false).is_none());
    assert!(alive.die("", 0.0, true).is_some());
}

#[test]
fn longneck_long_kill_chain_tranq_dart_knockout() {
    // End-to-end: tranq darts (with DoT) knock out a wild rex.
    let cfg = ArmorConfig::default();
    let mut r = rex(1);
    let dart = WeaponDef::longneck_rifle();
    let mut now = 0.0f64;
    let mut shots = 0;
    while !r.status.flags.unconscious && shots < 500 {
        let out = r.apply_hit(
            dart.base_damage,
            dart.damage_type,
            HitBone::Body,
            1.0,
            false,
            0.0,
            &cfg,
            now,
        );
        assert!(!out.died, "tranq darts must KO before killing at this damage");
        // Tick 2s of DoT between shots (torpor decay has a 1s delay window).
        now += 2.0;
        let mut dot = r.torpor_dot;
        dot.tick(&mut r.status, 2.0, now);
        r.torpor_dot = dot;
        if r.status.current_values[Stat::Torpidity.index()] >= ko_threshold(&r.status) {
            r.status.flags.unconscious = true;
        }
        shots += 1;
    }
    assert!(r.status.flags.unconscious, "rex knocked out after {shots} darts");
    assert!(r.status.current_values[Stat::Health.index()] > 0.0);
}

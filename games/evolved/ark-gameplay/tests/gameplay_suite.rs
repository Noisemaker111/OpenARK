//! Integration, formula, property, and `ark-save` cross-check tests for `ark-gameplay`.

use ark_gameplay::buffs::{BuffContainer, BuffDef, BuffStackPolicy, BuffTargetKind};
use ark_gameplay::combat::{
    ArmorConfig, BreedingState, DamageInput, DamageTypeConfig, TamingConfig, TamingFoodPreference,
    TamingState, affinity_increase_for_food, apply_damage_to_status, armor_damage_multiplier,
    resolve_damage,
};
use ark_gameplay::inventory::{
    ContainerSpoilPreset, CraftingRecipe, CraftingRequirement, EngramBook, EngramEntry,
    EngramOverride, EquipmentSlot, ITEM_STAT_COUNT, Inventory, ItemQualityTier, ItemStat,
    ItemStatInfo, PrimalItem, compute_item_rating, quality_def_for_rating,
};
use ark_gameplay::save_bridge::{
    apply_cdo_status_defaults, item_from_save_object, status_from_save_object,
    structure_from_save_object,
};
use ark_package::props::{Prop as PkgProp, Props as PkgProps, Tag as PkgTag, Value as PkgValue};
use ark_gameplay::spawners::{
    DifficultyConfig, HarvestNode, NpcSpawnEntry, NpcSpawnLimit, NpcZoneManager,
    SupplyCrateItemEntry, SupplyCrateItemSet, SupplyCrateSpawner, crate_health_fraction_at,
    scale_crate_quality_mult,
};
use ark_gameplay::status::{
    CharacterStatus, STAT_COUNT, Stat, StatMultipliers, StatusSpeciesDefaults, StatusTickInput,
    XpRamp, XpType, scale_insulation, tribe_shared_xp,
};
use ark_gameplay::structures::{
    SnapPoint, Structure, StructureMaterial, StructureWorld, TribeGovernance, TribeRegistry,
    validate_snap_point,
};
use ark_gameplay::{DeterministicRng, Rotator, ServerRules, Vec3};
use ark_save::{NameRef, Object, Property, Save, Tag, VERSION, read, write};
use ue_archive::ArkStr;

fn approx_eq(a: f32, b: f32, eps: f32) {
    assert!(
        (a - b).abs() <= eps,
        "expected {a} ~= {b} (diff {}, eps {eps})",
        (a - b).abs()
    );
}

// ============================================================================
// 1. Status & Stats (`UPrimalCharacterStatusComponent`)
// ============================================================================

#[test]
fn rex_wild_imprint_tamed_stat_scaling_matches_pdb_formula() {
    // Verified against UPrimalCharacterStatusComponent::RescaleMaxStat (0x0056d010).
    let mults = StatMultipliers::official_defaults();
    let mut wild_pts = [0u8; STAT_COUNT];
    wild_pts[Stat::Health.index()] = 30;
    wild_pts[Stat::Stamina.index()] = 20;
    wild_pts[Stat::Weight.index()] = 15;
    wild_pts[Stat::MeleeDamageMultiplier.index()] = 35;

    // 1. Wild Rex (base level = 1 + 100 = 101)
    let mut rex = CharacterStatus::new(StatusSpeciesDefaults::rex(), wild_pts, false, &mults);
    assert_eq!(rex.base_character_level, 101);
    // Health = 1100 + 30 * (1100 * 0.2) = 1100 + 6600 = 7700
    approx_eq(rex.max_values[Stat::Health.index()], 7700.0, 1e-3);
    // Torpidity = 1550 + 1550 * 0.06 * (101 - 1) = 1550 * 7 = 10850
    approx_eq(rex.max_values[Stat::Torpidity.index()], 10_850.0, 1e-2);
    // Melee display = 1.0 + 35 * 0.05 = 2.75 (275%)
    approx_eq(rex.display_max(Stat::MeleeDamageMultiplier), 2.75, 1e-5);

    // 2. Tamed at 100% effectiveness (ineffectiveness = 0.0) + 100% imprint
    rex.is_tamed = true;
    rex.imprinting_quality = 1.0;
    rex.tamed_ineffectiveness_modifier = 0.0;
    rex.tamed_points[Stat::Health.index()] = 10;
    rex.tamed_points[Stat::MeleeDamageMultiplier.index()] = 10;
    rex.rescale_all_max_stats(&mults);

    // Health step-by-step from RescaleMaxStat:
    // wild = 7700 -> imprint (* 1.2) = 9240 -> tame_add (+ 0.5 * 0.14 = 0.07) = 9240.07
    // tamed levels: 10 * (0.27 * 9240.07) * 0.2 = 4989.6378 -> total = 14229.708
    let hp_after_tame = 9240.0 + 0.5 * 0.14;
    let hp_expected = hp_after_tame + 10.0 * (0.27 * hp_after_tame) * 0.2;
    approx_eq(rex.max_values[Stat::Health.index()], hp_expected, 1e-2);

    // Melee step-by-step (bDisplayAsPercent = true):
    // wild raw = 1.75 (275%) -> imprint: (1.75 + 1.0) * 1.2 - 1.0 = 2.30 (330%)
    // tame_add: + 0.5 * 0.14 = 2.37 (337%)
    // tame_mult (affinity): + (1.0 + 2.37) * 0.44 * 0.4 * 1.0 = 2.37 + 0.59312 = 2.96312 (396.312%)
    // tamed levels (10 pts): + 10 * (0.1 * (2.96312 + 1.0)) * 0.17 = + 0.6737304
    let m_base_tamed = 2.37 + (1.0 + 2.37) * 0.44 * 0.4 * 1.0;
    let m_expected_display = 1.0 + m_base_tamed + 10.0 * (0.1 * (m_base_tamed + 1.0)) * 0.17;
    approx_eq(rex.display_max(Stat::MeleeDamageMultiplier), m_expected_display, 1e-4);
}

#[test]
fn player_xp_levelup_encumbrance_temperature_and_torpor_lifecycle() {
    let mults = StatMultipliers::official_defaults();
    let ramp = XpRamp::stock_player(50);
    let mut p = CharacterStatus::new(StatusSpeciesDefaults::human_player(), [0; STAT_COUNT], false, &mults);

    // XP and tribe share
    let (added, levels) = p.add_experience(120.0, &ramp);
    approx_eq(added, 120.0, 1e-5);
    assert_eq!(levels, 5);
    assert_eq!(p.available_level_ups(&ramp), 5);
    approx_eq(tribe_shared_xp(120.0, 0.5), 60.0, 1e-5);

    // Spend points on Health, Weight, Fortitude, Oxygen
    assert!(p.apply_level_up(Stat::Health, &ramp, &mults));
    assert!(p.apply_level_up(Stat::Weight, &ramp, &mults));
    assert!(p.apply_level_up(Stat::TemperatureFortitude, &ramp, &mults));
    assert!(p.apply_level_up(Stat::Oxygen, &ramp, &mults));
    assert!(!p.apply_level_up(Stat::Torpidity, &ramp, &mults)); // cannot level torpor
    approx_eq(p.max_values[Stat::Health.index()], 110.0, 1e-4);
    approx_eq(p.max_values[Stat::Weight.index()], 110.0, 1e-4);
    approx_eq(p.max_values[Stat::Oxygen.index()], 120.0, 1e-4);

    // Swim speed scales with Oxygen above default 100
    let swim_speed = p.movement_speed_modifier(true);
    approx_eq(swim_speed, 1.0 + 1.2 * 0.2, 1e-4);

    // CharStatusScaleInsulation exact sign branch (0x0056e130)
    approx_eq(scale_insulation(50.0, 1.5, 0.5), 75.0, 1e-5);
    approx_eq(scale_insulation(-50.0, 1.5, 0.5), -25.0, 1e-5);

    // Encumbrance > 85% slows speed, >= 100% immobilizes
    let mut tick_in = StatusTickInput {
        world_time: 10.0,
        ambient_temperature_c: -20.0,
        armor_hypo_insulation: 100.0,
        inventory_weight: 104.5, // 95% of 110
        ..Default::default()
    };
    let r1 = p.tick_status(1.0, &tick_in);
    assert!(p.flags.encumbered && !p.flags.immobile);
    assert!(r1.movement_speed_modifier > 0.0 && r1.movement_speed_modifier < 0.5);
    // RefreshTemperature (0x14056e190): hypo_insul = (100 + 2*2)*1.125 = 117.0,
    // effective_hypo_threshold = 15.0 - 117.0 * 0.1 = 3.3 C; ambient -20.0 < 3.3 -> hypothermic.
    assert!(p.flags.hypothermic);
    approx_eq(p.hypo_insulation, 117.0, 1e-4);
    approx_eq(p.effective_hypo_threshold, 3.3, 1e-4);

    tick_in.inventory_weight = 110.0;
    let r2 = p.tick_status(1.0, &tick_in);
    assert!(p.flags.immobile);
    approx_eq(r2.movement_speed_modifier, 0.0, 1e-6);
    approx_eq(r2.jump_z_modifier, 0.0, 1e-6);

    // Unconsciousness entry & wake-up (0x14056ec70: KO threshold = 50 + fort * 0.5 = 51.0,
    // wakes up at 0 torpor after 1s torpor recovery delay).
    p.modify_stat(Stat::Torpidity, 60.0, 12.0);
    tick_in.world_time = 12.5;
    tick_in.inventory_weight = 0.0;
    tick_in.ambient_temperature_c = 22.0;
    let r_ko = p.tick_status(0.25, &tick_in);
    assert!(r_ko.fell_unconscious && p.flags.unconscious);
    tick_in.world_time = 14.0;
    let r_wake = p.tick_status(70.0, &tick_in);
    assert!(r_wake.woke_up && !p.flags.unconscious);
}

// ============================================================================
// 2. Combat, Armor, Torpor, Taming & Breeding
// ============================================================================

#[test]
fn armor_mitigation_headshot_imprint_torpor_and_taming_formulas() {
    let armor_cfg = ArmorConfig::default();

    // Player armor 100 -> 100 / (100 + 100 * 1) = 0.5
    approx_eq(armor_damage_multiplier(100.0, 1.0, 1.0), 0.5, 1e-6);
    // Dino saddle armor 25 -> 100 / (100 + 25 * 4) = 0.5
    approx_eq(armor_damage_multiplier(25.0, 4.0, 1.0), 0.5, 1e-6);
    // Mastercraft saddle 100 -> 100 / (100 + 400) = 0.2
    approx_eq(armor_damage_multiplier(100.0, 4.0, 1.0), 0.2, 1e-6);

    // Tranq arrow headshot on unarmored wild dino vs saddled imprinted dino
    let hit = DamageInput {
        base_damage: 35.0,
        victim_is_dino: true,
        victim_armor: 25.0,
        victim_rider_imprint_quality: 1.0,
        bone_multiplier: 3.0,
        damage_type: DamageTypeConfig::tranq_arrow(),
        ..Default::default()
    };
    let res = resolve_damage(&hit, 0.0, 0.0, &armor_cfg);
    // pre_armor = 35 * (1 - 0.3) * 3.0 = 73.5
    approx_eq(res.pre_armor_damage, 73.5, 1e-4);
    // final = 35 * 0.7 * 0.5 * 3.0 = 36.75
    approx_eq(res.final_damage, 36.75, 1e-4);
    // Exact APrimalCharacter::AdjustDamage (0x1404b9f40): armor durability loss runs BEFORE BoneDamageAdjusters!
    // pre_bone = 35 * 0.7 = 24.5 -> post_armor_pre_bone = 12.25 -> blocked = 12.25 -> loss = 12.25 * 0.5 * 0.25 = 1.53125
    approx_eq(res.armor_durability_loss, 1.53125, 1e-4);
    // instant torpor = 36.75 * 2.0 = 73.5; over-time = 36.75 * 2.5 = 91.875
    approx_eq(res.instant_torpor, 73.5, 1e-4);
    approx_eq(res.over_time_torpor, 91.875, 1e-4);

    // Full knockout + taming + effectiveness drop on damage + bonus levels
    let mults = StatMultipliers::official_defaults();
    let mut wild_pts = [0u8; STAT_COUNT];
    wild_pts[Stat::Health.index()] = 20;
    wild_pts[Stat::MeleeDamageMultiplier.index()] = 20;
    let mut rex = CharacterStatus::new(StatusSpeciesDefaults::rex(), wild_pts, false, &mults);
    // Knock out with tranq darts
    let dart_hit = DamageInput {
        base_damage: 26.0,
        victim_is_dino: true,
        damage_type: DamageTypeConfig::tranq_dart(),
        ..Default::default()
    };
    let mut shots = 0;
    while !rex.flags.unconscious {
        apply_damage_to_status(&mut rex, &dart_hit, &armor_cfg, shots as f64 * 5.0);
        shots += 1;
        assert!(shots < 500);
    }
    assert!(rex.flags.unconscious);

    let mut taming = TamingState::new(TamingConfig::rex(), rex.base_character_level, 1.0);
    let kibble = TamingFoodPreference::standard(80.0, 5.0, 400.0);
    approx_eq(affinity_increase_for_food(&kibble, 1.0, 1.0), 400.0, 1e-5);

    // Simulate damage taken while knocked out -> lowers effectiveness & bonus levels
    let perfect_bonus = taming.bonus_levels();
    taming.on_damage_received(rex.max_values[Stat::Health.index()] * 0.1, rex.max_values[Stat::Health.index()]);
    assert!(taming.effectiveness() < 1.0);
    assert!(taming.bonus_levels() < perfect_bonus);

    // Drain food and feed kibble until tamed
    let mut bites = 0;
    while !taming.tamed {
        rex.modify_stat(Stat::Food, -80.0, bites as f64);
        taming.feed(&mut rex, &kibble, 2.0, 1.0, bites as f64);
        bites += 1;
        assert!(bites < 100);
    }
    let old_level = rex.base_character_level;
    let expected_bonus = taming.bonus_levels();
    taming.finalize_tame(&mut rex, &[Stat::Health, Stat::MeleeDamageMultiplier], &mults);
    assert!(rex.is_tamed && !rex.flags.unconscious);
    assert_eq!(rex.base_character_level, old_level + expected_bonus as i32);

    // Breeding + maturation + imprinting
    let mut breed = BreedingState::new(3600.0, 36_000.0, 9000.0);
    assert!(!breed.tick_gestation(1800.0, 1.0));
    assert!(breed.tick_gestation(1800.0, 1.0));
    let newborn_food_mult = breed.baby_food_consumption_multiplier();
    assert!(!breed.tick_maturation(9000.0, 1.0));
    let gain = breed.perform_cuddle(1.0, 1.0, 1.0);
    approx_eq(gain, 0.25, 1e-4);
    assert!(breed.baby_food_consumption_multiplier() < newborn_food_mult);
}

// ============================================================================
// 3. Inventory, Items, Spoilage, Crafting & Engrams
// ============================================================================

#[test]
fn item_stat_modifier_spoilage_stacking_two_way_crafting_and_engrams() {
    // Exact FItemStatInfo::GetItemStatModifier (0x00837db0)
    let armor_info = ItemStatInfo {
        used: true,
        calculate_as_percent: false,
        display_as_percent: false,
        initial_value_constant: 100.0,
        randomizer_range_multiplier: 1.0,
        state_modifier_scale: 0.001,
        absolute_max_value: 496.0,
        ..Default::default()
    };
    // raw = 0 -> 100.0; raw = 2500 -> 100 + 100*2.5 = 350.0; raw = 10000 -> clamped to 496.0
    approx_eq(armor_info.get_modifier(0), 100.0, 1e-5);
    approx_eq(armor_info.get_modifier(2500), 350.0, 1e-5);
    approx_eq(armor_info.get_modifier(10_000), 496.0, 1e-5);

    // Percent stat (e.g., WeaponDamagePercent): base = 1.0 + 0.0
    let dmg_info = ItemStatInfo {
        used: true,
        display_as_percent: true,
        initial_value_constant: 0.0,
        randomizer_range_multiplier: 1.0,
        state_modifier_scale: 0.001,
        absolute_max_value: 2.98,
        ..Default::default()
    };
    approx_eq(dmg_info.get_modifier(0), 1.0, 1e-5);
    approx_eq(dmg_info.get_modifier(1000), 2.0, 1e-5);
    approx_eq(dmg_info.get_modifier(5000), 2.98, 1e-5);

    // Quality tier lookup
    assert_eq!(quality_def_for_rating(0.0).tier, ItemQualityTier::Primitive);
    assert_eq!(quality_def_for_rating(5.0).tier, ItemQualityTier::Journeyman);
    assert_eq!(quality_def_for_rating(12.0).tier, ItemQualityTier::Ascendant);

    // Crafting skill bonus boosts blueprint roll monotonically (CraftingSkillQualityMultiplierMax = 0.05)
    // extra_skill = 3.0 - 1.0 = 2.0; bonus = (0.05 * 1.0 * 0.5) * 2.0 = 0.05 -> floor(1000 * 1.05) = 1050
    let boosted = ItemStatInfo::apply_crafting_skill_bonus(1000, 3.0, 1.0, 0.5);
    assert_eq!(boosted, 1050);

    // Inventory weight reduction, stack split/merge, spoilage across player -> fridge
    let mut player_inv = Inventory::new(100, 500.0, ContainerSpoilPreset::PlayerOrGround);
    let mut fridge = Inventory::new(48, 1000.0, ContainerSpoilPreset::Refrigerator);
    player_inv.item_class_weight_multipliers.insert("Metal".into(), 0.5);

    let metal = PrimalItem::resource(0, "Metal", 100, 200, 1.0);
    assert_eq!(player_inv.add_item(metal, 1.0), 0);
    approx_eq(player_inv.total_weight(), 50.0, 1e-5);

    let metal_id = player_inv.items[0].id;
    let split_id = player_inv.split_stack(metal_id, 40).expect("split ok");
    assert_eq!(player_inv.items.len(), 2);
    assert_eq!(player_inv.merge_stacks(split_id, metal_id), 40);
    assert_eq!(player_inv.items.len(), 1);
    assert_eq!(player_inv.count_item("Metal"), 100);

    // Spoilage preservation proportional transfer (RecalcSpoilingTime)
    let mut meat = PrimalItem::resource(0, "RawMeat", 5, 20, 0.1);
    meat.base_spoiling_time = 600.0;
    meat.spoils_into = Some("SpoiledMeat".into());
    assert_eq!(player_inv.add_item(meat, 1.0), 0);
    let meat_id = player_inv.items.iter().find(|i| i.class_name == "RawMeat").unwrap().id;
    assert_eq!(player_inv.tick_spoilage(300.0, 1.0), 0); // 50% remaining (300s of 600s)
    assert!(player_inv.transfer_item_to(meat_id, &mut fridge, 1.0));
    // In fridge (100x), 50% remaining = 30,000 s!
    approx_eq(fridge.items[0].remaining_spoil_time, 30_000.0, 1e-2);
    assert_eq!(fridge.tick_spoilage(30_000.0, 1.0), 1);
    assert_eq!(fridge.count_item("RawMeat"), 4);
    assert_eq!(fridge.count_item("SpoiledMeat"), 1);

    // Equip armor & verify durability consumption
    let mut chest = PrimalItem::resource(0, "FlakShirt", 1, 1, 2.0);
    chest.uses_durability = true;
    chest.durability = 120.0;
    chest.max_durability = 120.0;
    chest.equip_slot = Some(EquipmentSlot::Shirt);
    chest.stat_infos[ItemStat::Armor.index()] = armor_info;
    chest.stat_values[ItemStat::Armor.index()] = 1000; // 200 armor
    assert_eq!(player_inv.add_item(chest, 1.0), 0);
    let chest_id = player_inv.items.iter().find(|i| i.class_name == "FlakShirt").unwrap().id;
    assert!(player_inv.equip_item(chest_id));
    approx_eq(player_inv.total_equipped_stat(ItemStat::Armor), 200.0, 1e-4);
    player_inv.consume_armor_durability(20.0);
    approx_eq(player_inv.equipped[0].durability, 100.0, 1e-4);

    // Two-way inventory crafting + atomic refusal + stacked forge fuel/speed
    let mut forge = Inventory::new(24, 1000.0, ContainerSpoilPreset::PlayerOrGround);
    forge.structure_stack_count = 5; // 5x forge stack (crafts 5x faster, burns 5x fuel)
    let mut wood = PrimalItem::resource(0, "Wood", 10, 100, 0.5);
    wood.fuel_burn_secs = 30.0;
    forge.add_item(wood, 1.0);

    let ingot_recipe = CraftingRecipe {
        output_class: "MetalIngot".into(),
        output_quantity: 1,
        output_max_stack: 200,
        output_weight: 1.0,
        craft_time_secs: 20.0,
        crafting_xp: 2.0,
        requires_active_fuel: true,
        requirements: vec![CraftingRequirement { item_class: "Metal".into(), quantity: 2 }],
    };

    // Atomic refusal if total across both inventories is short
    assert!(!forge.queue_craft_two_way(Some(&mut player_inv), ingot_recipe.clone(), 60));
    assert_eq!(player_inv.count_item("Metal"), 100); // untouched

    // Succeeds pulling Metal from player_inv into forge craft queue!
    assert!(forge.can_craft_two_way(&player_inv, &ingot_recipe, 10));
    assert!(forge.queue_craft_two_way(Some(&mut player_inv), ingot_recipe, 10));
    assert_eq!(player_inv.count_item("Metal"), 80);

    // 40 seconds * 5x stack = 200 effective craft seconds = 10 ingots completed;
    // fuel burned = 40s * 5x = 200s -> 7 wood consumed (210s burned, 10s left)
    let (done, xp) = forge.tick_crafting_and_fuel(40.0, 1.0, 1.0);
    assert_eq!(done, 10);
    approx_eq(xp, 20.0, 1e-4);
    assert_eq!(forge.count_item("MetalIngot"), 10);
    assert_eq!(forge.count_item("Wood"), 3);
    approx_eq(forge.current_fuel_remaining_secs, 10.0, 1e-4);

    // Engrams with OverrideEngramEntries
    let mut book = EngramBook::new();
    book.register(EngramEntry {
        engram_index: 1,
        item_class: "ThatchFoundation".into(),
        required_level: 4,
        required_points: 3,
        requirement_sets: vec![],
        can_be_manually_unlocked: true,
        is_tek_engram: false,
    });
    book.register(EngramEntry {
        engram_index: 2,
        item_class: "WoodFoundation".into(),
        required_level: 11,
        required_points: 6,
        requirement_sets: vec![vec![1]],
        can_be_manually_unlocked: true,
        is_tek_engram: false,
    });
    book.register(EngramEntry {
        engram_index: 3,
        item_class: "HiddenVanillaItem".into(),
        required_level: 1,
        required_points: 1,
        requirement_sets: vec![],
        can_be_manually_unlocked: true,
        is_tek_engram: false,
    });
    book.add_override(EngramOverride {
        engram_index: 3,
        hidden: true,
        points_cost: None,
        level_requirement: None,
        remove_prereq: false,
    });
    assert!(book.is_class_hidden("HiddenVanillaItem"));
    assert!(!book.can_unlock(2, 15, 20)); // missing prereq 1
    assert_eq!(book.unlock(1, 15, 20), Some(17));
    assert_eq!(book.unlock(2, 15, 17), Some(11));
    assert_eq!(book.reset_mindwipe(), 9);
    assert!(book.learned.is_empty());
}

// ============================================================================
// 4. Structures, Tribes, Snapping, Foundation Support & Decay
// ============================================================================

#[test]
fn structures_tribes_snapping_support_cascade_and_decay() {
    let mut tribes = TribeRegistry::new();
    tribes.create_tribe(100, "Alpha", 1, TribeGovernance::default());
    tribes.add_member(100, 2, false, 3);
    tribes.create_tribe(200, "Allies", 3, TribeGovernance::default());
    tribes.create_tribe(300, "Enemies", 4, TribeGovernance::default());
    assert!(tribes.form_alliance(100, 200));

    let mut world = StructureWorld::new();
    let mut found = Structure::new(
        1,
        "StoneFoundation",
        StructureMaterial::Stone,
        Vec3::new(0.0, 0.0, 0.0),
        100,
        1,
        15_000.0,
        true,
        1000.0,
    );
    found.crafting_cost = vec![
        CraftingRequirement { item_class: "Stone".into(), quantity: 80 },
        CraftingRequirement { item_class: "Wood".into(), quantity: 40 },
    ];
    found.snap_points.push(SnapPoint {
        id: 0,
        point_loc_offset: Vec3::new(300.0, 0.0, 0.0),
        point_rot_offset: Rotator::ZERO,
        attach_to: true,
        attach_from: true,
        to_point_snap_type_flags: 0x2,
        to_point_snap_type_exclude_flags: 0,
        snap_point_match_group: 1,
        only_allow_single_attachment: true,
        force_no_ground_requirement: false,
        occupied: false,
    });
    assert!(world.place_structure(found, None, &tribes).is_ok());

    // Snap validation on parent foundation
    assert!(validate_snap_point(
        &world.structures[&1],
        0,
        0x2,
        1,
        Vec3::new(300.0, 0.0, 0.0),
        Rotator::new(0.0, 5.0, 0.0),
        15.0,
    ));
    assert!(!validate_snap_point(
        &world.structures[&1],
        0,
        0x4, // wrong flag
        1,
        Vec3::new(300.0, 0.0, 0.0),
        Rotator::ZERO,
        15.0,
    ));

    // Place ceiling supported by foundation (300 cm <= 600 cm)
    let ceil = Structure::new(
        2,
        "StoneCeiling",
        StructureMaterial::Stone,
        Vec3::new(300.0, 0.0, 0.0),
        100,
        2,
        10_000.0,
        false,
        1000.0,
    );
    assert!(world.place_structure(ceil, Some(1), &tribes).is_ok());

    // Enemy cannot build within 7500 cm of tribe 100's foundation
    let enemy_found = Structure::new(
        3,
        "StoneFoundation",
        StructureMaterial::Stone,
        Vec3::new(1000.0, 0.0, 0.0),
        300,
        4,
        15_000.0,
        true,
        1000.0,
    );
    assert!(world.place_structure(enemy_found, None, &tribes).is_err());

    // Repair cooldown, repair cost, demolish returns, pickup window, decay
    let f = world.structures.get_mut(&1).unwrap();
    assert!(f.can_pickup(1020.0, false));
    assert!(!f.can_pickup(1050.0, false));
    assert!(!f.take_damage(7500.0, 2000.0)); // 50% HP left
    assert!(!f.can_pickup(1020.0, true)); // damaged structure cannot be picked up (0x14095ec00)
    assert!(f.repair_cost(2050.0).is_none()); // in cooldown
    // RepairResourceRequirementMultiplier = 0.5 (0x1407f96f0): ceil(80 * 0.5 * 0.5) = 20, ceil(40 * 0.5 * 0.5) = 10
    let rep = f.repair_cost(2200.0).expect("repair allowed");
    assert_eq!(rep[0].quantity, 20);
    assert_eq!(rep[1].quantity, 10);
    // Demolish scales by current health fraction (0x140950720): floor(80 * 0.5 * 0.5) = 20
    assert_eq!(f.demolish_returns()[0].quantity, 20);

    // Decay: Stone = 12 days = 1,036,800 s
    approx_eq(f.demolish_time_secs(true, 43_200.0, 1.0, 1.0), 1_036_800.0, 1e-1);
    assert!(!f.is_decayed(500_000.0, true, 43_200.0, 1.0, 1.0));
    assert!(f.is_decayed(1_100_000.0, true, 43_200.0, 1.0, 1.0));
    f.refresh_decay(1_090_000.0);
    assert!(!f.is_decayed(1_100_000.0, true, 43_200.0, 1.0, 1.0));

    // Tribe rank access
    f.use_tribe_group_rank = true;
    f.tribe_group_structure_rank = 5;
    assert!(tribes.can_access_structure(1, f, None)); // owner/admin
    assert!(!tribes.can_access_structure(2, f, None)); // rank 3 < 5

    // Destroying foundation cascades collapse to linked ceiling!
    let destroyed = world.destroy_structure_with_cascade(1, &tribes);
    assert_eq!(destroyed, vec![1, 2]);
    assert!(world.structures.is_empty());
}

// ============================================================================
// 5. Buffs (`APrimalBuff`)
// ============================================================================

#[test]
fn buffs_stacking_prevention_modifiers_xp_and_chained_deactivation() {
    let mut buffs = BuffContainer::new();
    let player = BuffTargetKind { is_player: true, ..Default::default() };
    let boss = BuffTargetKind { is_dino: true, is_boss_dino: true, ..Default::default() };

    let mut bleed = BuffDef::new("Buff_Gnash", 5.0);
    bleed.stack_policy = BuffStackPolicy::StackUpTo(3);
    bleed.prevent_on_boss_dino = true;
    bleed.unsubmerged_speed_mult = 0.85;
    bleed.values_to_add_per_sec[Stat::Health.index()] = -10.0;
    bleed.buff_to_give_on_deactivation = Some("Buff_BleedImmunity".into());

    assert!(!buffs.add_buff(bleed.clone(), boss, 1));
    assert!(buffs.add_buff(bleed.clone(), player, 1));
    assert!(buffs.add_buff(bleed.clone(), player, 1));
    assert_eq!(buffs.active[0].stacks, 2);
    approx_eq(buffs.combined_speed_mult(false), 0.85 * 0.85, 1e-5);

    let mut note = BuffDef::new("Buff_ExplorerNote", 600.0);
    note.stack_policy = BuffStackPolicy::ExtendDuration;
    note.xp_earning_mult = 2.0;
    note.xp_to_add = 100.0;
    note.xp_to_add_rate = 10.0;
    note.prevents_classes.push("Buff_Blocked".into());
    assert!(buffs.add_buff(note.clone(), player, 0));
    assert!(buffs.add_buff(note, player, 0)); // extends to 1200s
    approx_eq(buffs.active[1].remaining_secs, 1200.0, 1e-4);

    // Blocked buff is prevented
    assert!(!buffs.add_buff(BuffDef::new("Buff_Blocked", 10.0), player, 0));

    // Tick 5 seconds: bleed deals 2 * -10 * 5 = -100 HP and expires, emitting follow-up buff;
    // explorer note grants 50 XP and keeps ticking.
    let out = buffs.tick(5.0);
    approx_eq(out.status_deltas[Stat::Health.index()], -100.0, 1e-4);
    approx_eq(out.xp_granted, 50.0, 1e-4);
    assert_eq!(out.expired_classes, vec!["Buff_Gnash"]);
    assert_eq!(out.follow_up_classes, vec!["Buff_BleedImmunity"]);
    assert!(!buffs.has_buff("Buff_Gnash"));
    assert!(buffs.has_buff("Buff_ExplorerNote"));
}

// ============================================================================
// 6. World Rules, Spawners, Harvest Nodes & Supply Crates (`ANPCZoneManager`)
// ============================================================================

#[test]
fn spawner_difficulty_caps_harvest_respawn_and_supply_crates() {
    let mut rng = DeterministicRng::new(0x1234_5678_9ABC_DEF0);
    let diff = DifficultyConfig {
        difficulty_offset: 1.0,
        override_official_difficulty: 5.0,
        lerp_to_max_random_level: 0.0,
    };
    assert_eq!(diff.max_wild_level(), 150);

    let mut zone = NpcZoneManager::new(20, 25);
    zone.entries.push(NpcSpawnEntry::simple("Dodo_Character_BP_C", 0.8));
    zone.entries.push(NpcSpawnEntry::simple("Rex_Character_BP_C", 0.2));
    zone.limits.push(NpcSpawnLimit {
        dino_class: "Rex_Character_BP_C".into(),
        max_percentage_of_desired_num: 0.1, // max 2 Rexes in a 20-cap zone
    });

    let points = [
        Vec3::new(0.0, 0.0, 0.0),
        Vec3::new(20_000.0, 0.0, 0.0),
        Vec3::new(40_000.0, 0.0, 0.0),
    ];
    // Player standing at origin blocks point 0, spawns must use points 1 or 2
    let players = [Vec3::new(100.0, 0.0, 0.0)];
    let events = zone.tick_spawn(100.0, &diff, &points, &players, &[], &[], &mut rng);
    assert_eq!(events.len(), 20);
    let rex_count = events.iter().filter(|e| e.dino_class == "Rex_Character_BP_C").count();
    assert!(rex_count <= 2, "per-class limit violated: {rex_count}");
    for e in &events {
        assert!(e.base_level >= 5 && e.base_level <= 150 && e.base_level % 5 == 0);
        assert!(e.location.dist_2d(players[0]) >= zone.min_player_distance);
    }

    // Harvest node depletion and repopulation blocked by structure
    let mut node = HarvestNode::new(1, "MetalRock", Vec3::new(500.0, 500.0, 0.0), 100.0, 20.0, 1800.0);
    let (y1, d1) = node.harvest(60.0, 2.0, 1.0, true, 10.0);
    assert!(y1 > 0 && !d1);
    let (y2, d2) = node.harvest(60.0, 2.0, 1.0, true, 12.0);
    assert!(y2 > 0 && d2);
    // Blocked by structure nearby
    assert!(!node.try_repopulate(5000.0, 1.0, 1.0, &[], &[Vec3::new(600.0, 500.0, 0.0)]));
    // Repopulates once structure removed
    assert!(node.try_repopulate(5000.0, 1.0, 1.0, &[], &[]));
    approx_eq(node.current_health, 100.0, 1e-4);

    // Supply crate drop table & lifetime timer
    let mut crate_spawner = SupplyCrateSpawner::new(
        vec![SupplyCrateItemSet {
            set_name: "RedDropSaddles".into(),
            set_weight: 1.0,
            min_num_items: 2.0,
            max_num_items: 2.0,
            num_items_power: 1.0,
            random_without_replacement: true,
            entries: vec![
                SupplyCrateItemEntry {
                    item_class: "RexSaddle".into(),
                    entry_weight: 1.0,
                    min_quantity: 1.0,
                    max_quantity: 1.0,
                    quantity_power: 1.0,
                    min_quality: 2.0,
                    max_quality: 5.0,
                    quality_power: 1.0,
                    force_blueprint: true,
                    chance_to_be_blueprint: 1.0,
                },
                SupplyCrateItemEntry {
                    item_class: "LongneckRifle".into(),
                    entry_weight: 1.0,
                    min_quantity: 1.0,
                    max_quantity: 1.0,
                    quantity_power: 1.0,
                    min_quality: 2.0,
                    max_quality: 5.0,
                    quality_power: 1.0,
                    force_blueprint: false,
                    chance_to_be_blueprint: 0.0,
                },
            ],
        }],
        600.0,
        300.0,
    );
    let loot = crate_spawner.tick(1000.0, 2.0, &mut rng).expect("crate spawned");
    assert_eq!(loot.len(), 2);
    // Without replacement guarantees distinct items
    assert_ne!(loot[0].item_class, loot[1].item_class);
    for d in &loot {
        assert!(d.quality_rating >= 4.0 && d.quality_rating <= 10.0);
    }
    // No second crate while active
    assert!(crate_spawner.tick(1100.0, 2.0, &mut rng).is_none());
    // Despawns at 1300, next spawns at 1600
    assert!(crate_spawner.tick(1600.0, 2.0, &mut rng).is_some());
}

// ============================================================================
// 7. `ark-save` Round-Trip Cross-Check & Property Tests
// ============================================================================

#[test]
fn hydrate_gameplay_objects_from_real_ark_save_v9_bytes() {
    let names = [
        "None",
        "DinoCharacterStatusComponent_BP_Rex_C",
        "PrimalItemArmor_RexSaddle_C",
        "StoneFoundation_C",
        "NumberOfLevelUpPointsApplied",
        "ByteProperty",
        "NumberOfLevelUpPointsAppliedTamed",
        "BaseCharacterLevel",
        "IntProperty",
        "ExtraCharacterLevel",
        "UInt16Property",
        "ExperiencePoints",
        "FloatProperty",
        "DinoImprintingQuality",
        "ItemQuantity",
        "ItemDurability",
        "ItemRating",
        "ItemStatValues",
        "bIsBlueprint",
        "BoolProperty",
        "Health",
        "MaxHealth",
        "TargetingTeam",
        "OwnerName",
        "StrProperty",
        "LastInAllyRangeTime",
        "DoubleProperty",
    ];
    let n = |s: &str| {
        let pos = names.iter().position(|&x| x == s).unwrap() as i32;
        NameRef { index: pos + 1, instance: 0 }
    };
    let str_bytes = |s: &str| {
        let mut v = (s.len() as i32 + 1).to_le_bytes().to_vec();
        v.extend_from_slice(s.as_bytes());
        v.push(0);
        v
    };

    let status_obj = Object {
        guid: [1; 16],
        class: n("DinoCharacterStatusComponent_BP_Rex_C"),
        is_item: 0,
        names: vec![n("DinoCharacterStatusComponent_BP_Rex_C")],
        from_data_file: 0,
        data_file_index: 0,
        location: None,
        properties_offset: 0,
        trailing: 0,
        properties: vec![
            Property { name: n("NumberOfLevelUpPointsApplied"), ty: n("ByteProperty"), size: 1, index: 0, tag: Tag::Byte(n("None")), value: vec![40] },
            Property { name: n("NumberOfLevelUpPointsAppliedTamed"), ty: n("ByteProperty"), size: 1, index: 0, tag: Tag::Byte(n("None")), value: vec![15] },
            Property { name: n("BaseCharacterLevel"), ty: n("IntProperty"), size: 4, index: 0, tag: Tag::None, value: 150i32.to_le_bytes().to_vec() },
            Property { name: n("ExtraCharacterLevel"), ty: n("UInt16Property"), size: 2, index: 0, tag: Tag::None, value: 15u16.to_le_bytes().to_vec() },
            Property { name: n("ExperiencePoints"), ty: n("FloatProperty"), size: 4, index: 0, tag: Tag::None, value: 5000.0f32.to_le_bytes().to_vec() },
            Property { name: n("DinoImprintingQuality"), ty: n("FloatProperty"), size: 4, index: 0, tag: Tag::None, value: 1.0f32.to_le_bytes().to_vec() },
        ],
        extra: vec![0; 4],
    };

    let item_obj = Object {
        guid: [2; 16],
        class: n("PrimalItemArmor_RexSaddle_C"),
        is_item: 1,
        names: vec![n("PrimalItemArmor_RexSaddle_C")],
        from_data_file: 0,
        data_file_index: 0,
        location: None,
        properties_offset: 0,
        trailing: 0,
        properties: vec![
            Property { name: n("ItemQuantity"), ty: n("IntProperty"), size: 4, index: 0, tag: Tag::None, value: 1i32.to_le_bytes().to_vec() },
            Property { name: n("ItemRating"), ty: n("FloatProperty"), size: 4, index: 0, tag: Tag::None, value: 8.5f32.to_le_bytes().to_vec() },
            Property { name: n("ItemStatValues"), ty: n("UInt16Property"), size: 2, index: 1, tag: Tag::None, value: 3000u16.to_le_bytes().to_vec() },
            Property { name: n("bIsBlueprint"), ty: n("BoolProperty"), size: 0, index: 0, tag: Tag::Bool(1), value: vec![] },
        ],
        extra: vec![],
    };

    let struct_obj = Object {
        guid: [3; 16],
        class: n("StoneFoundation_C"),
        is_item: 0,
        names: vec![n("StoneFoundation_C")],
        from_data_file: 0,
        data_file_index: 0,
        location: Some([100.0, 200.0, 300.0, 0.0, 90.0, 0.0]),
        properties_offset: 0,
        trailing: 0,
        properties: vec![
            Property { name: n("Health"), ty: n("FloatProperty"), size: 4, index: 0, tag: Tag::None, value: 12_000.0f32.to_le_bytes().to_vec() },
            Property { name: n("MaxHealth"), ty: n("FloatProperty"), size: 4, index: 0, tag: Tag::None, value: 15_000.0f32.to_le_bytes().to_vec() },
            Property { name: n("TargetingTeam"), ty: n("IntProperty"), size: 4, index: 0, tag: Tag::None, value: 1_103_873_111i32.to_le_bytes().to_vec() },
            Property { name: n("OwnerName"), ty: n("StrProperty"), size: 10, index: 0, tag: Tag::None, value: str_bytes("Alpha") },
            Property { name: n("LastInAllyRangeTime"), ty: n("DoubleProperty"), size: 8, index: 0, tag: Tag::None, value: 900.0f64.to_le_bytes().to_vec() },
        ],
        extra: vec![],
    };

    let save = Save {
        version: VERSION,
        header_zero: 0,
        game_time: 1000.0,
        save_count: 1,
        data_files: vec![ArkStr::new("TheIsland")],
        embedded: vec![],
        object_map: vec![],
        objects: vec![status_obj, item_obj, struct_obj],
        hibernation: vec![0, 0, 0, 0],
        names: names.iter().map(|s| ArkStr::new(s)).collect(),
    };

    // Round-trip through real `.ark` v9 binary bytes via `ark_save::write` + `ark_save::read`!
    let bytes = write(&save);
    let parsed = read(&bytes).expect("valid v9 save");

    let rules = ServerRules::default();
    let rex_status = status_from_save_object(
        &parsed,
        &parsed.objects[0],
        StatusSpeciesDefaults::rex(),
        true,
        &rules.stat_multipliers,
    );
    assert_eq!(rex_status.character_level(), 165);
    assert_eq!(rex_status.wild_points[Stat::Health.index()], 40);
    assert_eq!(rex_status.tamed_points[Stat::Health.index()], 15);
    approx_eq(rex_status.imprinting_quality, 1.0, 1e-6);
    assert!(rex_status.max_values[Stat::Health.index()] > 18_000.0);

    let saddle = item_from_save_object(&parsed, &parsed.objects[1], 42);
    assert!(saddle.is_blueprint);
    assert_eq!(saddle.quality().tier, ItemQualityTier::Mastercraft);
    assert_eq!(saddle.stat_values[ItemStat::Armor.index()], 3000);

    let found = structure_from_save_object(&parsed, &parsed.objects[2], 7, StructureMaterial::Stone, true);
    assert_eq!(found.targeting_team, 1_103_873_111);
    assert_eq!(found.owner_name, "Alpha");
    approx_eq(found.health, 12_000.0, 1e-3);
    assert_eq!(found.location, Vec3::new(100.0, 200.0, 300.0));

    // Also cross-check cooked CDO overrides via `ark_package::props::Props`
    let pkg_names = vec![
        ArkStr::new("None"),
        ArkStr::new("MaxStatusValues"),
        ArkStr::new("FloatProperty"),
        ArkStr::new("TamedBaseHealthMultiplier"),
    ];
    let cdo = PkgProps {
        props: vec![
            PkgProp {
                name: NameRef { index: 1, instance: 0 },
                ty: NameRef { index: 2, instance: 0 },
                index: Stat::Health.index() as i32,
                tag: PkgTag::None,
                value: PkgValue::F32(2000.0f32.to_bits()),
            },
            PkgProp {
                name: NameRef { index: 3, instance: 0 },
                ty: NameRef { index: 2, instance: 0 },
                index: 0,
                tag: PkgTag::None,
                value: PkgValue::F32(0.85f32.to_bits()),
            },
        ],
        end: NameRef { index: 0, instance: 0 },
    };
    let mut custom_defaults = StatusSpeciesDefaults::rex();
    apply_cdo_status_defaults(&mut custom_defaults, &pkg_names, &cdo);
    approx_eq(custom_defaults.base_max_values[Stat::Health.index()], 2000.0, 1e-4);
    approx_eq(custom_defaults.tamed_base_health_multiplier, 0.85, 1e-5);
}

#[test]
fn property_monotonicity_and_invariants_across_200_seeded_cases() {
    let mut rng = DeterministicRng::new(0xDEAD_BEEF_CAFE_BABE);
    let mults = StatMultipliers::official_defaults();
    let armor_cfg = ArmorConfig::default();

    for _ in 0..200 {
        // 1. Armor mitigation strictly in (0, 1] and monotonically decreasing in armor
        let a1 = rng.next_f32() * 500.0;
        let a2 = a1 + 1.0 + rng.next_f32() * 500.0;
        let m1 = armor_damage_multiplier(a1, 4.0, 1.0);
        let m2 = armor_damage_multiplier(a2, 4.0, 1.0);
        assert!(m1 > 0.0 && m1 <= 1.0);
        assert!(m2 < m1, "higher armor must mitigate more: {a1}->{m1}, {a2}->{m2}");

        // 2. Wild & tamed Rex stat scaling is monotonic in wild_points, tamed_points, and imprint
        let wp = (rng.next_u32() % 50) as u8;
        let tp = (rng.next_u32() % 50) as u8;
        let mut pts1 = [0u8; STAT_COUNT];
        pts1[Stat::Health.index()] = wp;
        let mut pts2 = pts1;
        pts2[Stat::Health.index()] = wp + 1;
        let mut r1 = CharacterStatus::new(StatusSpeciesDefaults::rex(), pts1, true, &mults);
        let mut r2 = CharacterStatus::new(StatusSpeciesDefaults::rex(), pts2, true, &mults);
        r1.tamed_points[Stat::Health.index()] = tp;
        r2.tamed_points[Stat::Health.index()] = tp;
        r1.rescale_all_max_stats(&mults);
        r2.rescale_all_max_stats(&mults);
        assert!(r2.max_values[Stat::Health.index()] > r1.max_values[Stat::Health.index()]);

        // 3. Damage blocked + final_damage == pre_armor_damage, durability loss >= 0
        let hit = DamageInput {
            base_damage: 1.0 + rng.next_f32() * 500.0,
            victim_is_dino: rng.next_u32().is_multiple_of(2),
            victim_armor: a1,
            bone_multiplier: 0.5 + rng.next_f32() * 3.0,
            damage_type: DamageTypeConfig::tranq_arrow(),
            ..Default::default()
        };
        let res = resolve_damage(&hit, rng.next_f32() * 100.0, 0.015, &armor_cfg);
        assert!(res.final_damage >= 0.0 && res.final_damage <= res.pre_armor_damage + 1e-4);
        assert!(res.armor_durability_loss >= 0.0);
        assert!(res.instant_torpor >= 0.0 && res.over_time_torpor >= 0.0);

        // 4. Difficulty wild levels always in [1, max_wild_level]
        let diff = DifficultyConfig {
            difficulty_offset: rng.next_f32(),
            override_official_difficulty: (1 + (rng.next_u32() % 10)) as f32,
            lerp_to_max_random_level: rng.next_f32(),
        };
        let lvl = diff.roll_wild_level(&mut rng, 0.0, 0.0, 1.0, 1.0);
        assert!(lvl >= 1 && lvl <= diff.max_wild_level());
    }
}

#[test]
fn pdb_edge_cases_giga_negative_tame_add_fast_decay_engram_overrides_and_buff_policies() {
    // 1. Giga-like negative TamingMaxStatAdditions is NOT scaled by PerLevelStatsMultiplier_DinoTamed_Add
    //    (verified at UPrimalCharacterStatusComponent::RescaleMaxStat 0x0056d834..0x0056d857).
    let mults = StatMultipliers::official_defaults(); // Health _Add = 0.14
    let mut giga_def = StatusSpeciesDefaults::rex();
    giga_def.base_max_values[Stat::Health.index()] = 80_000.0;
    giga_def.taming_max_stat_additions[Stat::Health.index()] = -63_000.0;
    let giga = CharacterStatus::new(giga_def, [0; STAT_COUNT], true, &mults);
    // Must be 80,000 - 63,000 = 17,000 (NOT 80,000 - 63,000 * 0.14 = 71,180!)
    approx_eq(giga.max_values[Stat::Health.index()], 17_000.0, 1e-2);

    // 2. Unsnapped non-grounded core structure (e.g., lone pillar) gets FastDecayInterval
    //    (APrimalStructure::GetStructureDemolishTime 0x140969100).
    let mut lone_pillar = Structure::new(
        99,
        "WoodPillar",
        StructureMaterial::Wood,
        Vec3::ZERO,
        100,
        1,
        1500.0,
        false,
        0.0,
    );
    lone_pillar.is_core_structure = true;
    approx_eq(lone_pillar.demolish_time_secs(true, 43_200.0, 1.0, 1.0), 43_200.0, 1e-2);
    approx_eq(lone_pillar.demolish_time_secs(false, 43_200.0, 1.0, 1.0), 8.0 * 86_400.0, 1e-1);

    // 3. EngramOverride remove_prereq + level/cost override (first override wins)
    let mut book = EngramBook::new();
    book.register(EngramEntry {
        engram_index: 10,
        item_class: "MetalWall".into(),
        required_level: 45,
        required_points: 15,
        requirement_sets: vec![vec![999]],
        can_be_manually_unlocked: true,
        is_tek_engram: false,
    });
    book.add_override(EngramOverride {
        engram_index: 10,
        hidden: false,
        points_cost: Some(2),
        level_requirement: Some(5),
        remove_prereq: true,
    });
    assert!(!book.use_requirement_sets(10));
    assert_eq!(book.required_level(10), Some(5));
    assert_eq!(book.required_points(10), Some(2));
    assert_eq!(book.unlock(10, 5, 10), Some(8));

    // 4. Buff RejectIfActive and Replace policies
    let mut buffs = BuffContainer::new();
    let target = BuffTargetKind { is_player: true, ..Default::default() };
    let mut b_reject = BuffDef::new("Buff_Shield", 10.0);
    b_reject.stack_policy = BuffStackPolicy::RejectIfActive;
    assert!(buffs.add_buff(b_reject.clone(), target, 1));
    assert!(!buffs.add_buff(b_reject, target, 2));
    assert_eq!(buffs.active[0].causer_id, 1);

    let mut b_replace = BuffDef::new("Buff_Poison", 8.0);
    b_replace.stack_policy = BuffStackPolicy::Replace;
    assert!(buffs.add_buff(b_replace.clone(), target, 10));
    buffs.tick(3.0);
    assert!(buffs.add_buff(b_replace, target, 20));
    assert_eq!(buffs.active[1].causer_id, 20);
    approx_eq(buffs.active[1].remaining_secs, 8.0, 1e-4);
}

// ============================================================================
// 8. Stage 88.22 Decompiled C++ 1:1 Parity Tests
// ============================================================================

#[test]
fn stage_88_22_status_decompile_parity_insulation_encumbrance_torpor_and_xp() {
    let mults = StatMultipliers::official_defaults();
    let mut p = CharacterStatus::new(StatusSpeciesDefaults::human_player(), [0; STAT_COUNT], false, &mults);
    p.current_values[Stat::TemperatureFortitude.index()] = 20.0;

    // 1. RefreshTemperature (0x14056e190): fort*2.0 + armor + default, whole sum * 1.125;
    //    shifts thresholds by powf(insul, exp) * scaler.
    let mut tick_in = StatusTickInput {
        world_time: 100.0,
        ambient_temperature_c: -5.0,
        armor_hypo_insulation: 60.0,
        armor_hyper_insulation: 20.0,
        ..Default::default()
    };
    p.tick_status(1.0, &tick_in);
    // hypo = (60 + 20*2) * 1.125 = 112.5 -> eff_hypo_thresh = 15.0 - 11.25 = 3.75 C
    // hyper = (20 + 20*2) * 1.125 = 67.5 -> eff_hyper_thresh = 30.0 + 6.75 = 36.75 C
    approx_eq(p.hypo_insulation, 112.5, 1e-4);
    approx_eq(p.hyper_insulation, 67.5, 1e-4);
    approx_eq(p.effective_hypo_threshold, 3.75, 1e-4);
    approx_eq(p.effective_hyper_threshold, 36.75, 1e-4);
    assert!(p.flags.hypothermic);
    // TickStatus (0x140562300 @ 0x140563074): hp loss = Base*dt + PerDegree*(thresh - temp)
    // = 0.1 * 1.0 + 0.02 * (3.75 - (-5.0)) = 0.1 + 0.175 = 0.275 (no dt on PerDegree!)
    // At dt = 0.5: 0.1 * 0.5 + 0.02 * 8.75 = 0.225
    let hp_before = p.current_values[Stat::Health.index()];
    tick_in.world_time = 101.0;
    p.tick_status(0.5, &tick_in);
    approx_eq(hp_before - p.current_values[Stat::Health.index()], 0.225, 1e-4);

    // 2. GetMovementSpeedModifier (0x14057ac90): speed *= 1 - frac^power, cutoff < 0.1 -> 0.0
    p.flags.hypothermic = false;
    p.flags.injured = false;
    p.flags.winded = false;
    p.current_values[Stat::Weight.index()] = 95.0; // frac = 0.95
    approx_eq(p.movement_speed_modifier(false), 1.0 - 0.95f32.powf(5.0), 1e-5);
    // The class exponent is configurable. Preserve the native power too.
    p.defaults.weight_speed_decrease_power = 12.0;
    approx_eq(p.movement_speed_modifier(false), 1.0 - 0.95f32.powf(12.0), 1e-5);
    p.current_values[Stat::Weight.index()] = 99.5; // 1 - 0.995^12 = 0.058 < 0.1 -> 0.0
    approx_eq(p.movement_speed_modifier(false), 0.0, 1e-6);

    // 3. AdjustStatusValueModification (0x14056a6b0): 1.33 fortitude torpor resistance & decrease
    let adj_inc = p.adjust_torpor_delta(100.0);
    approx_eq(adj_inc, 100.0 / (0.017 * 1.33 * 20.0 + 1.0), 1e-4);
    let adj_dec = p.adjust_torpor_delta(-10.0);
    approx_eq(adj_dec, -10.0 * (0.012 * 1.33 * 20.0 + 1.0), 1e-4);

    // 4. UpdatedCurrentStatusValue (0x14056ec70): KO threshold = 50 + clamp(fort * 0.5, 0, 199) = 60.0
    p.current_values[Stat::Weight.index()] = 0.0;
    p.modify_stat(Stat::Torpidity, 55.0, 200.0);
    tick_in.world_time = 200.2;
    tick_in.ambient_temperature_c = 22.0;
    let r_awake = p.tick_status(0.1, &tick_in);
    assert!(!r_awake.fell_unconscious && !p.flags.unconscious); // 55 < 60 (fortitude raised KO!)
    // Also torpor must NOT decay within 1.0s of last increase (`UpdateStatusValue` 0x1405649d0)
    approx_eq(p.current_values[Stat::Torpidity.index()], 55.0, 1e-5);

    p.modify_stat(Stat::Torpidity, 5.0, 200.3); // now 60.0 == KO threshold
    tick_in.world_time = 200.4;
    let r_ko = p.tick_status(0.1, &tick_in);
    assert!(r_ko.fell_unconscious && p.flags.unconscious);

    // 5. GetStatusValueRecoveryRate (0x1405704b0): wild dino torpor decay scales by (max/orig)^0.525
    let mut wild_pts = [0u8; STAT_COUNT];
    wild_pts[Stat::Health.index()] = 99; // base level 100
    let mut wild_rex = CharacterStatus::new(StatusSpeciesDefaults::rex(), wild_pts, false, &mults);
    let max_t = wild_rex.max_values[Stat::Torpidity.index()];
    let orig_t = wild_rex.original_max_torpor;
    wild_rex.modify_stat(Stat::Torpidity, max_t, 0.0);
    let rex_tick_in = StatusTickInput { world_time: 10.0, ..Default::default() };
    wild_rex.tick_status(1.0, &rex_tick_in);
    let expected_rate = -3.0 * 3.0 * (max_t / orig_t).powf(0.525);
    approx_eq(wild_rex.current_values[Stat::Torpidity.index()], max_t + expected_rate, 1e-2);

    // 6. AddExperience (0x140580d10): hardcoded * 4.0 official XP baseline
    let ramp = XpRamp::stock_player(50);
    let rules = ServerRules::default();
    let (added, _) = p.add_experience_scaled(10.0, XpType::Kill, &rules, 2.0, &ramp);
    // 10 * (1.0 * 4.0) * 1.0 (kill) * 2.0 (buff) = 80.0
    approx_eq(added, 80.0, 1e-4);
}

#[test]
fn stage_88_22_combat_taming_and_breeding_decompile_parity() {
    let armor_cfg = ArmorConfig::default();

    // 1. Mate boost outgoing (*1.33) and incoming (*0.67), plus Fortitude *1.33 torpor resistance
    let hit = DamageInput {
        base_damage: 100.0,
        attacker_mate_boosted: true,
        victim_mate_boosted: true,
        victim_is_dino: false,
        damage_type: DamageTypeConfig::tranq_arrow(),
        ..Default::default()
    };
    let res = resolve_damage(&hit, 20.0, 0.017, &armor_cfg);
    approx_eq(res.final_damage, 100.0 * 1.33 * 0.67, 1e-4);
    let expected_fort_div = 1.0 + 0.017 * 1.33 * 20.0;
    approx_eq(res.instant_torpor, (res.final_damage / expected_fort_div) * 2.0, 1e-4);

    // 2. Taming ineffectiveness per bite divides by ACTUAL affinity gained
    //    (APrimalDinoCharacter::ServerSleepingTick 0x140631e00 / TryMultiUse 0x140672d20)
    let mults = StatMultipliers::official_defaults();
    let mut rex = CharacterStatus::new(StatusSpeciesDefaults::rex(), [0; STAT_COUNT], false, &mults);
    rex.flags.unconscious = true;
    rex.modify_stat(Stat::Food, -500.0, 0.0);
    let mut taming = TamingState::new(TamingConfig::rex(), 1, 1.0);
    let kibble = TamingFoodPreference::standard(80.0, 5.0, 400.0);
    // At stock base_tame_rate = 4.0, taming_speed = 1.0 -> gain = 1600.0;
    // ineffectiveness += 20.0 / 1600.0 = 0.0125
    taming.feed(&mut rex, &kibble, 1.0, 4.0, 1.0);
    approx_eq(taming.current_affinity, 1600.0, 1e-3);
    approx_eq(taming.ineffectiveness_modifier, 20.0 / 1600.0, 1e-6);

    // 3. Waking tame damage resets CurrentTameAffinity (APrimalDinoCharacter::TakeDamage 0x14060b830)
    let mut waking_cfg = TamingConfig::rex();
    waking_cfg.is_waking_tame = true;
    let mut waking = TamingState::new(waking_cfg, 10, 1.0);
    waking.current_affinity = 500.0;
    waking.on_damage_received(10.0, 1000.0);
    approx_eq(waking.current_affinity, 0.0, 1e-6);

    // 4. Baby food consumption lerp (`GetDinoFoodConsumptionRateMultiplier` 0x14056b8b0):
    //    (1 - age) * 25.5 + age * 1.0 (NOT 1.0 + (1 - age) * 25.5!)
    let mut breed = BreedingState::new(3600.0, 36_000.0, 9000.0);
    approx_eq(breed.baby_food_consumption_multiplier(), 25.5, 1e-4);
    approx_eq(breed.baby_stat_cap_fraction(0.1), 0.1, 1e-5);
    breed.baby_age = 0.5;
    approx_eq(breed.baby_food_consumption_multiplier(), 0.5 * 25.5 + 0.5, 1e-4);
    approx_eq(breed.baby_stat_cap_fraction(0.1), 0.55, 1e-5);
    breed.baby_age = 1.0;
    approx_eq(breed.baby_food_consumption_multiplier(), 1.0, 1e-5);
}

#[test]
fn stage_88_22_inventory_structures_buffs_and_spawners_decompile_parity() {
    // 1. UPrimalGameData::GetItemQualityIndex (0x14072b4b0): strict `rating > threshold`
    assert_eq!(quality_def_for_rating(1.25).tier, ItemQualityTier::Primitive);
    assert_eq!(quality_def_for_rating(1.2501).tier, ItemQualityTier::Ramshackle);
    assert_eq!(quality_def_for_rating(10.0).tier, ItemQualityTier::Mastercraft);
    assert_eq!(quality_def_for_rating(10.01).tier, ItemQualityTier::Ascendant);

    // 2. UPrimalItem::InitRandom ItemRating (Weight subtracts 0.3 * contrib, doesn't increment count)
    let mut infos = [ItemStatInfo::default(); ITEM_STAT_COUNT];
    infos[ItemStat::Armor.index()].used = true;
    infos[ItemStat::MaxDurability.index()].used = true;
    infos[ItemStat::Weight.index()].used = true;
    let mut contribs = [0.0f32; ITEM_STAT_COUNT];
    contribs[ItemStat::Armor.index()] = 4.0;
    contribs[ItemStat::MaxDurability.index()] = 2.0;
    contribs[ItemStat::Weight.index()] = 2.0;
    // (4.0 + 2.0 - 2.0 * 0.3) / 2 = 5.4 / 2 = 2.7
    approx_eq(compute_item_rating(&infos, &contribs), 2.7, 1e-5);

    // 3. UPrimalInventoryComponent::ConsumeArmorDurability (0x1407797a0): full loss per piece
    let mut inv = Inventory::new(50, 500.0, ContainerSpoilPreset::PlayerOrGround);
    let armor_info = ItemStatInfo {
        used: true,
        initial_value_constant: 100.0,
        ..Default::default()
    };
    for (name, slot) in [("Hat", EquipmentSlot::Hat), ("Shirt", EquipmentSlot::Shirt)] {
        let mut piece = PrimalItem::resource(0, name, 1, 1, 1.0);
        piece.uses_durability = true;
        piece.durability = 100.0;
        piece.max_durability = 100.0;
        piece.equip_slot = Some(slot);
        piece.stat_infos[ItemStat::Armor.index()] = armor_info;
        inv.add_item(piece, 1.0);
        let id = inv.items.last().unwrap().id;
        assert!(inv.equip_item(id));
    }
    inv.consume_armor_durability(15.0);
    // BOTH pieces lose 15.0 (NOT 7.5 each!)
    approx_eq(inv.equipped[0].durability, 85.0, 1e-4);
    approx_eq(inv.equipped[1].durability, 85.0, 1e-4);

    // 4. Crafting skill bonus clamps to 0xFFFE and floors
    assert_eq!(ItemStatInfo::apply_crafting_skill_bonus(65_000, 100.0, 1.0, 1.0), 0xFFFE);

    // 5. Structure gradual repair (`RepairCheckTimer` 0x1409563e0)
    let mut wall = Structure::new(1, "StoneWall", StructureMaterial::Stone, Vec3::ZERO, 1, 1, 10_000.0, false, 0.0);
    wall.take_damage(5_000.0, 10.0);
    assert!(!wall.tick_repair(1.0));
    approx_eq(wall.health, 5_000.0 + 333.33, 1e-1);
    assert!(wall.tick_repair(20.0));
    approx_eq(wall.health, 10_000.0, 1e-3);

    // 6. APrimalBuff::AddBuff (0x14043a5c0) stack cap rejection & bDeactivateAfterAddingXP (0x140431540)
    let mut buffs = BuffContainer::new();
    let player = BuffTargetKind { is_player: true, ..Default::default() };
    let mut stacker = BuffDef::new("Buff_Stack2", 10.0);
    stacker.stack_policy = BuffStackPolicy::StackUpTo(2);
    assert!(buffs.add_buff(stacker.clone(), player, 1));
    assert!(buffs.add_buff(stacker.clone(), player, 1));
    assert!(!buffs.add_buff(stacker, player, 1)); // rejected at cap 2!

    let mut xp_buff = BuffDef::new("Buff_InstantXP", 0.0);
    xp_buff.xp_to_add = 50.0;
    xp_buff.xp_to_add_rate = 25.0;
    xp_buff.deactivate_after_adding_xp = true;
    assert!(buffs.add_buff(xp_buff, player, 1));
    let out = buffs.tick(2.0);
    approx_eq(out.xp_granted, 50.0, 1e-4);
    assert!(out.expired_classes.contains(&"Buff_InstantXP".to_string()));

    // 7. ANPCZoneManager::IsValidNPCEntry (0x1403b0970): round(cap * pct).max(1)
    let mut zone = NpcZoneManager::new(20, 20);
    zone.limits.push(NpcSpawnLimit {
        dino_class: "Rare_C".into(),
        max_percentage_of_desired_num: 0.11, // 20 * 0.11 = 2.2 -> round = 2 (NOT ceil = 3!)
    });
    zone.active_counts.insert("Rare_C".into(), 2);
    assert!(!zone.is_class_under_limit("Rare_C"));

    // 8. Supply crate AboveOneExtraQualityMultiplier (1.2) & LoseHealth decay curve (120s + 9*20s = 300s)
    approx_eq(scale_crate_quality_mult(2.0, 1.2), 2.2, 1e-5);
    approx_eq(scale_crate_quality_mult(0.8, 1.2), 0.8, 1e-5);
    approx_eq(crate_health_fraction_at(119.0, 120.0, 20.0, 0.1), 1.0, 1e-5);
    approx_eq(crate_health_fraction_at(120.0, 120.0, 20.0, 0.1), 0.9, 1e-5);
    approx_eq(crate_health_fraction_at(300.0, 120.0, 20.0, 0.1), 0.0, 1e-5);
}

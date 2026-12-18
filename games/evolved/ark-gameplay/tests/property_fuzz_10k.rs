//! Stage 88.49: deterministic seeded 10,000-step stateful property fuzzer.
//!
//! Four engines × 2,500 randomized interleaved steps each, driven by
//! `ark_gameplay::DeterministicRng` (SplitMix64, platform-independent):
//! - inventory_ops        seed 0x8849_0001
//! - structures_full      seed 0x8849_0002
//! - combat_full/status   seed 0x8849_0003
//! - dinos_breeding_cluster seed 0x8849_0004
//!
//! Every failure message carries `seed=.. step=.. action=..` so a failing
//! run replays exactly. Invariants are asserted on EVERY step (conservation
//! ledgers for inventory, support/ammo/finiteness for structures, stat
//! bounds + KO-threshold agreement for combat, location exclusivity for
//! dinos/cryo/cloud).

use std::collections::{BTreeMap, HashSet};

use ark_gameplay::DeterministicRng;
use ark_gameplay::Vec3;
use ark_gameplay::buffs::BuffTargetKind;
use ark_gameplay::combat::ArmorConfig;
use ark_gameplay::combat_full::{
    ArmorPiece, BuffKind, Combatant, CombatTickEnv, Consumable, ExplosiveDef, GrappleState,
    HitBone, ProjectileState, StructureTier, WeaponDef, WeaponInstance, WeaponMode,
    apply_consumable, buff_def, cleanse_debuffs, explosive_damage_at,
    explosive_structure_damage, ko_threshold, melee_in_arc, radial_falloff, segment_hits_sphere,
    should_wake, victim_bone_multiplier,
};
use ark_gameplay::dinos_breeding_cluster::{
    BossEntryCandidate, BOSS_MAX_DINOS, BOSS_MAX_PLAYERS, CRYOPOD_MAX_CHARGE_SECS, ClusterConfig,
    ClusterTransferService, Cryopod, DinoRecord, FertilizedEgg, Gestation, ImprintCare,
    BreedingMultipliers, ImprintParams, ItemUpload, Sex, SpeciesBreedingCdo, TamingSession,
    TributeInventory, TributeRequirement, Whistle, apply_imprint_care, apply_whistle_to_group,
    can_mate, capture_dino, consume_tribute, release_cryopod, tick_baby_age, tick_mating_stock,
    upload_dino_via_cryopod, validate_boss_entry, validate_tribute,
};
use ark_gameplay::inventory::{
    ContainerSpoilPreset, CraftingRecipe, CraftingRequirement, EquipmentSlot, ItemStat,
    PrimalItem,
};
use ark_gameplay::inventory_ops::{ArmorSlot, FullInventory, FullRecipe, StationKind};
use ark_gameplay::status::{CharacterStatus, Stat, StatMultipliers, StatusSpeciesDefaults, STAT_COUNT};
use ark_gameplay::structures::{
    Structure, StructureMaterial, StructureWorld, TribeGovernance, TribeRegistry,
};
use ark_gameplay::structures_full::{
    Bed, BedKind, FireDecision, GeneratorKind, MAX_TURRETS_IN_RADIUS, PowerNetwork, PowerNode,
    PowerNodeKind, TURRET_LIMIT_RADIUS_CM, TargetCategory, Turret, TurretKind, TurretRange,
    TurretTarget, TurretTargeting, WaterNetwork, WaterNode, WaterNodeKind, can_activate,
    can_pickup, can_place, cascade_destroy, demolish_returns, fast_travel, refresh_decay_if_member_near,
    set_pin, turret_limit_allows,
};

fn two_mut<T>(v: &mut [T], i: usize, j: usize) -> (&mut T, &mut T) {
    assert_ne!(i, j);
    if i < j {
        let (l, r) = v.split_at_mut(j);
        (&mut l[i], &mut r[0])
    } else {
        let (l, r) = v.split_at_mut(i);
        (&mut r[0], &mut l[j])
    }
}

fn fin(x: f32) -> bool {
    x.is_finite()
}

// ===========================================================================
// 1. Inventory (2,500 steps): strict per-class conservation ledger.
// ===========================================================================

const INV_SEED: u64 = 0x8849_0001;
const INV_STEPS: usize = 2500;

fn inv_totals(invs: &[FullInventory]) -> BTreeMap<String, i64> {
    let mut m: BTreeMap<String, i64> = BTreeMap::new();
    for f in invs {
        for it in f.inv.items.iter().chain(f.inv.equipped.iter()) {
            *m.entry(it.class_name.clone()).or_insert(0) += i64::from(it.quantity);
        }
    }
    m.retain(|_, v| *v != 0);
    m
}

fn check_inventory(f: &FullInventory, ctx: &str) {
    let mut ids: HashSet<u64> = HashSet::new();
    for it in f.inv.items.iter().chain(f.inv.equipped.iter()) {
        assert!(ids.insert(it.id), "{ctx}: duplicate item id {}", it.id);
        assert!(it.quantity > 0, "{ctx}: zero-qty stack {} ({})", it.id, it.class_name);
        assert!(
            it.quantity <= it.max_stack.max(1),
            "{ctx}: stack {} qty {} exceeds max_stack {}",
            it.id, it.quantity, it.max_stack
        );
        assert!(fin(it.base_weight) && it.base_weight >= 0.0, "{ctx}: bad weight {} on {}", it.base_weight, it.id);
        assert!(fin(it.durability) && it.durability >= 0.0, "{ctx}: bad durability {} on {}", it.durability, it.id);
        if it.uses_durability {
            assert!(
                it.durability <= it.max_durability + 1e-3,
                "{ctx}: durability {} > max {} on {}",
                it.durability, it.max_durability, it.id
            );
        }
        assert!(fin(it.remaining_spoil_time), "{ctx}: non-finite spoil timer on {}", it.id);
    }
    let w = f.total_weight();
    assert!(fin(w) && w >= 0.0, "{ctx}: bad total weight {w}");
    assert!(w <= f.inv.max_weight + 1e-3, "{ctx}: weight {w} exceeds capacity {}", f.inv.max_weight);
    let slot_refs: Vec<Option<u64>> = f
        .hotbar
        .iter()
        .chain(f.armor.iter())
        .copied()
        .chain([f.shield, f.weapon])
        .collect();
    for id in slot_refs.into_iter().flatten() {
        assert!(f.find_item(id).is_some(), "{ctx}: dangling slot ref {id}");
    }
    for (id, folder) in &f.item_folder {
        assert!(f.find_item(*id).is_some(), "{ctx}: dangling folder ref {id}");
        assert!(
            f.folders.iter().any(|x| &x.name == folder),
            "{ctx}: item {id} filed under missing folder {folder}"
        );
    }
    for id in f.skins.keys() {
        assert!(f.find_item(*id).is_some(), "{ctx}: dangling skin ref {id}");
    }
    assert!(fin(f.armor_rating()) && f.armor_rating() >= 0.0, "{ctx}: bad armor rating");
    for e in &f.inv.craft_queue {
        assert!(e.remaining_count > 0, "{ctx}: craft entry with zero remaining");
        assert!(fin(e.progress_secs) && e.progress_secs >= 0.0, "{ctx}: bad craft progress");
    }
}

fn seed_res(f: &mut FullInventory, class: &str, qty: u32, wt: f32, spoil_remaining: Option<f32>) -> u64 {
    let mut it = PrimalItem::resource(0, class, qty, 100, wt);
    if let Some(rem) = spoil_remaining {
        it.base_spoiling_time = 1000.0;
        it.remaining_spoil_time = rem;
        it.spoils_into = Some("SpoiledMeat_C".into());
    }
    it.id = f.inv.alloc_id();
    let id = it.id;
    f.inv.items.push(it);
    id
}

fn seed_armor(f: &mut FullInventory, class: &str, slot: EquipmentSlot, armor: f32, dur: f32) -> u64 {
    let mut it = PrimalItem::resource(0, class, 1, 1, 2.0);
    it.equip_slot = Some(slot);
    it.uses_durability = true;
    it.durability = dur;
    it.max_durability = 100.0;
    it.stat_infos[ItemStat::Armor.index()].used = true;
    it.stat_infos[ItemStat::Armor.index()].initial_value_constant = armor;
    it.stat_infos[ItemStat::HypothermalInsulation.index()].used = true;
    it.stat_infos[ItemStat::HypothermalInsulation.index()].initial_value_constant = 3.0;
    it.id = f.inv.alloc_id();
    let id = it.id;
    f.inv.items.push(it);
    id
}

fn fuzz_recipe(output: &str, out_qty: u32, reqs: Vec<(&str, u32)>) -> FullRecipe {
    FullRecipe {
        recipe: CraftingRecipe {
            output_class: output.into(),
            output_quantity: out_qty,
            output_max_stack: 10,
            output_weight: 1.0,
            craft_time_secs: 2.0,
            crafting_xp: 4.0,
            requires_active_fuel: false,
            requirements: reqs
                .into_iter()
                .map(|(c, q)| CraftingRequirement { item_class: c.into(), quantity: q })
                .collect(),
        },
        blueprint_class: None,
        engram_index: None,
        station: StationKind::Inventory,
        requires_power: false,
        auto_craft: false,
    }
}

fn pool_ids(f: &FullInventory) -> Vec<u64> {
    f.inv.items.iter().map(|i| i.id).collect()
}

fn pick_pool(rng: &mut DeterministicRng, invs: &[FullInventory]) -> Option<(usize, u64)> {
    for _ in 0..8 {
        let ii = rng.range_usize(invs.len());
        let ids = pool_ids(&invs[ii]);
        if !ids.is_empty() {
            return Some((ii, ids[rng.range_usize(ids.len())]));
        }
    }
    None
}

#[test]
fn property_fuzz_inventory_2500_steps() {
    let seed = INV_SEED;
    let mut rng = DeterministicRng::new(seed);
    let mut invs: Vec<FullInventory> = (0..4)
        .map(|_| FullInventory::new(60, 1_000_000.0, ContainerSpoilPreset::PlayerOrGround))
        .collect();
    // Players 0,1 and containers 2,3.
    seed_res(&mut invs[0], "Wood_C", 40, 0.5, None);
    seed_res(&mut invs[0], "Stone_C", 20, 0.5, None);
    seed_res(&mut invs[0], "Fiber_C", 30, 0.05, None);
    seed_res(&mut invs[0], "Thatch_C", 50, 0.1, None);
    seed_res(&mut invs[0], "Tintoberry_C", 15, 0.1, None);
    seed_res(&mut invs[0], "RawMeat_C", 20, 0.2, Some(25.0));
    seed_armor(&mut invs[0], "Shirt_Cloth_C", EquipmentSlot::Shirt, 10.0, 80.0);
    seed_armor(&mut invs[0], "Shirt_Hide_C", EquipmentSlot::Shirt, 20.0, 60.0);
    seed_armor(&mut invs[0], "Pants_Hide_C", EquipmentSlot::Pants, 15.0, 90.0);
    seed_armor(&mut invs[0], "Hat_C", EquipmentSlot::Hat, 12.0, 40.0);
    seed_armor(&mut invs[0], "Gloves_Hide_C", EquipmentSlot::Gloves, 8.0, 100.0);
    seed_armor(&mut invs[0], "Shield_C", EquipmentSlot::Shield, 30.0, 70.0);
    seed_res(&mut invs[1], "Wood_C", 25, 0.5, None);
    seed_res(&mut invs[1], "Fiber_C", 15, 0.05, None);
    seed_res(&mut invs[1], "RawMeat_C", 10, 0.2, Some(300.0));
    seed_res(&mut invs[1], "Tintoberry_C", 5, 0.1, None);
    seed_armor(&mut invs[1], "Shirt_Hide_C", EquipmentSlot::Shirt, 20.0, 55.0);
    seed_armor(&mut invs[1], "Pants_Hide_C", EquipmentSlot::Pants, 15.0, 75.0);
    seed_res(&mut invs[2], "Wood_C", 10, 0.5, None);
    seed_res(&mut invs[2], "Stone_C", 10, 0.5, None);
    seed_res(&mut invs[2], "RawMeat_C", 8, 0.2, Some(60.0));
    seed_res(&mut invs[2], "Hide_C", 12, 0.3, None);
    seed_res(&mut invs[3], "Fiber_C", 20, 0.05, None);
    seed_res(&mut invs[3], "Tintoberry_C", 8, 0.1, None);
    seed_res(&mut invs[3], "Stone_C", 5, 0.5, None);

    let recipes = [
        fuzz_recipe("StoneHatchet_C", 1, vec![("Wood_C", 2), ("Fiber_C", 1)]),
        fuzz_recipe("CookedMeat_C", 2, vec![("RawMeat_C", 2)]),
        fuzz_recipe("Narcotic_C", 1, vec![("Fiber_C", 2), ("RawMeat_C", 1)]),
    ];
    let folder_names = ["Resources", "Gear", "Food"];
    let learned: HashSet<i32> = [7, 42].into_iter().collect();
    let replenish_classes: [(&str, f32, Option<f32>); 6] = [
        ("Wood_C", 0.5, None),
        ("Stone_C", 0.5, None),
        ("Fiber_C", 0.05, None),
        ("Thatch_C", 0.1, None),
        ("Tintoberry_C", 0.1, None),
        ("RawMeat_C", 0.2, Some(400.0)),
    ];

    let mut steps = 0usize;
    for step in 0..INV_STEPS {
        let action_no = rng.range_usize(28);
        let action = match action_no {
            0 => "split_one",
            1 => "split_half",
            2 => "split_all",
            3 => "split_exact",
            4 => "merge",
            5 => "auto_merge",
            6 => "equip_armor",
            7 => "unequip_armor",
            8 => "hotbar",
            9 => "craft_queue",
            10 => "tick_crafting",
            11 => "cancel_crafts",
            12 => "repair_or_damage",
            13 => "drop_item",
            14 => "drop_all",
            15 => "transfer_quantity",
            16 => "transfer_to_remote",
            17 => "transfer_from_remote",
            18 => "transfer_all",
            19 => "folder_ops",
            20 => "spoil_tick",
            21 => "use_item",
            22 => "grind_item",
            23 => "sort",
            24 => "skin",
            25 => "replenish",
            26 => "shield_ops",
            _ => "remove_equipped",
        };
        let ctx = format!("seed={seed:#x} step={step} action={action}");
        let before = inv_totals(&invs);
        let mut delta: BTreeMap<String, i64> = BTreeMap::new();
        let bump = |delta: &mut BTreeMap<String, i64>, class: &str, d: i64| {
            *delta.entry(class.to_string()).or_insert(0) += d;
        };

        match action_no {
            0..=3 => {
                if let Some((ii, id)) = pick_pool(&mut rng, &invs) {
                    let qty = invs[ii].find_item(id).map(|i| i.quantity).unwrap_or(0);
                    let _ = match action_no {
                        0 => invs[ii].split_one(id),
                        1 => invs[ii].split_half(id),
                        2 => invs[ii].split_all(id),
                        _ => {
                            let amt = if qty > 2 { 1 + rng.range_usize((qty - 1) as usize) as i32 } else { 1 };
                            invs[ii].split_stack(id, amt)
                        }
                    };
                }
            }
            4 => {
                // merge two same-class stacks in one inventory
                let ii = rng.range_usize(4);
                let ids = pool_ids(&invs[ii]);
                let mut done = false;
                for a in ids.clone() {
                    for b in ids.clone() {
                        if a != b
                            && invs[ii].find_item(a).is_some_and(|x| invs[ii].find_item(b).is_some_and(|y| x.class_name == y.class_name))
                        {
                            let src_qty = invs[ii].find_item(a).map(|i| i.quantity).unwrap_or(0);
                            let src_skin = invs[ii].skin_of(a).map(str::to_string);
                            if let Ok(moved) = invs[ii].merge_stacks(a, b)
                                && moved == src_qty
                                && moved > 0
                                && let Some(skin) = src_skin
                            {
                                // Stock: a fully-consumed skinned stack respawns its skin as an item.
                                bump(&mut delta, &skin, 1);
                            }
                            done = true;
                            break;
                        }
                    }
                    if done {
                        break;
                    }
                }
            }
            5 => {
                if let Some((ii, id)) = pick_pool(&mut rng, &invs) {
                    let src_qty = invs[ii].find_item(id).map(|i| i.quantity).unwrap_or(0);
                    let src_skin = invs[ii].skin_of(id).map(str::to_string);
                    if let Ok(moved) = invs[ii].auto_merge(id)
                        && moved == src_qty
                        && moved > 0
                        && let Some(skin) = src_skin
                    {
                        bump(&mut delta, &skin, 1);
                    }
                }
            }
            6 => {
                if let Some((ii, id)) = pick_pool(&mut rng, &invs) {
                    let slot = invs[ii]
                        .find_item(id)
                        .and_then(|i| i.equip_slot)
                        .and_then(|s| match s {
                            EquipmentSlot::Hat => Some(ArmorSlot::Head),
                            EquipmentSlot::Shirt => Some(ArmorSlot::Chest),
                            EquipmentSlot::Pants => Some(ArmorSlot::Legs),
                            EquipmentSlot::Gloves => Some(ArmorSlot::Hands),
                            EquipmentSlot::Boots => Some(ArmorSlot::Feet),
                            _ => None,
                        });
                    if let Some(slot) = slot {
                        let _ = invs[ii].equip_armor(id, slot);
                    }
                }
            }
            7 => {
                let ii = rng.range_usize(4);
                let slots = ArmorSlot::ALL;
                let _ = invs[ii].unequip_armor(slots[rng.range_usize(slots.len())]);
            }
            8 => {
                let ii = rng.range_usize(4);
                match rng.range_usize(3) {
                    0 => {
                        if let Some(id) = pool_ids(&invs[ii]).first().copied() {
                            let _ = invs[ii].set_hotbar(rng.range_usize(10), id);
                        }
                    }
                    1 => {
                        let _ = invs[ii].clear_hotbar(rng.range_usize(10));
                    }
                    _ => {
                        let _ = invs[ii].swap_hotbar(rng.range_usize(10), rng.range_usize(10));
                    }
                }
            }
            9 => {
                let queued_total: usize = invs.iter().map(|f| f.inv.craft_queue.len()).sum();
                let total_stacks: usize = invs.iter().map(|f| f.inv.items.len() + f.inv.equipped.len()).sum();
                if queued_total > 0 || total_stacks > 200 {
                    // single-entry discipline: tick instead of queueing a second entry
                    if let Some(ii) = invs.iter().position(|f| !f.inv.craft_queue.is_empty()) {
                        let e = invs[ii].inv.craft_queue[0].clone();
                        let dt = 0.5 + rng.next_f32() * 8.0;
                        let (done, _) = invs[ii].tick_crafting(dt, 1.0);
                        if done > 0 {
                            bump(&mut delta, &e.recipe.output_class.clone(), i64::from(done) * i64::from(e.recipe.output_quantity));
                        }
                    }
                } else {
                    let ri = rng.range_usize(recipes.len());
                    let mut fr = recipes[ri].clone();
                    let instant = rng.next_f32() < 0.5;
                    fr.auto_craft = instant;
                    let count = 1 + rng.range_usize(3) as u32;
                    let ii = rng.range_usize(4);
                    let use_partner = rng.next_f32() < 0.5;
                    let recipe = fr.recipe.clone();
                    let outcome = if use_partner {
                        let jj = (ii + 1 + rng.range_usize(3)) % 4;
                        let (a, b) = two_mut(&mut invs, ii, jj);
                        a.queue_craft_full(Some(b), &fr, count, &learned, true, !instant)
                    } else {
                        invs[ii].queue_craft_full(None, &fr, count, &learned, true, !instant)
                    };
                    if outcome.is_ok() {
                        for req in &recipe.requirements {
                            bump(&mut delta, &req.item_class.clone(), -(i64::from(req.quantity) * i64::from(count)));
                        }
                        if instant {
                            bump(
                                &mut delta,
                                &recipe.output_class.clone(),
                                i64::from(recipe.output_quantity) * i64::from(count),
                            );
                        }
                    }
                }
            }
            10 => {
                if let Some(ii) = invs.iter().position(|f| !f.inv.craft_queue.is_empty()) {
                    let e = invs[ii].inv.craft_queue[0].clone();
                    let total_stacks: usize = invs.iter().map(|f| f.inv.items.len()).sum();
                    if total_stacks < 220 {
                        let dt = 0.5 + rng.next_f32() * 8.0;
                        let (done, _) = invs[ii].tick_crafting(dt, 1.0);
                        if done > 0 {
                            bump(&mut delta, &e.recipe.output_class.clone(), i64::from(done) * i64::from(e.recipe.output_quantity));
                        }
                    }
                }
            }
            11 => {
                if let Some(ii) = invs.iter().position(|f| !f.inv.craft_queue.is_empty()) {
                    let total_stacks: usize = invs.iter().map(|f| f.inv.items.len()).sum();
                    if total_stacks < 200 {
                        let e = invs[ii].inv.craft_queue[0].clone();
                        let _ = invs[ii].cancel_all_crafts();
                        for req in &e.recipe.requirements {
                            bump(&mut delta, &req.item_class.clone(), i64::from(req.quantity) * i64::from(e.remaining_count));
                        }
                    }
                }
            }
            12 => {
                let ii = rng.range_usize(4);
                let cand: Vec<u64> = invs[ii]
                    .inv
                    .items
                    .iter()
                    .chain(invs[ii].inv.equipped.iter())
                    .filter(|i| i.uses_durability)
                    .map(|i| i.id)
                    .collect();
                if let Some(id) = cand.first().copied() {
                    if rng.next_f32() < 0.5 {
                        // damage durability directly (no quantity change)
                        let loss = rng.next_f32() * 90.0;
                        let f = &mut invs[ii];
                        if let Some(it) = f.inv.items.iter_mut().chain(f.inv.equipped.iter_mut()).find(|i| i.id == id) {
                            it.apply_durability_loss(loss);
                        }
                    } else if invs[ii].find_item(id).is_some_and(|i| i.durability < i.max_durability) {
                        let reqs = vec![CraftingRequirement { item_class: "Wood_C".into(), quantity: 10 }];
                        if let Ok(costs) = invs[ii].repair_item(id, &reqs) {
                            for (class, q) in costs {
                                bump(&mut delta, &class, -i64::from(q));
                            }
                        }
                    }
                }
            }
            13 => {
                if let Some((ii, id)) = pick_pool(&mut rng, &invs)
                    && let Some(it) = invs[ii].find_item(id)
                {
                    let (class, qty) = (it.class_name.clone(), i64::from(it.quantity));
                    if invs[ii].drop_item(id).is_ok() {
                        bump(&mut delta, &class, -qty);
                    }
                }
            }
            14 => {
                let ii = rng.range_usize(4);
                let filter: Option<&str> = match rng.range_usize(4) {
                    0 => None,
                    1 => Some("wood"),
                    2 => Some("meat"),
                    _ => Some("fiber"),
                };
                let mut pred: Vec<(String, i64)> = Vec::new();
                for it in invs[ii].inv.items.iter().chain(invs[ii].inv.equipped.iter()) {
                    let matches = match filter {
                        None => true,
                        Some(f) => it.class_name.to_lowercase().contains(f),
                    };
                    if matches {
                        pred.push((it.class_name.clone(), i64::from(it.quantity)));
                    }
                }
                let _bag = invs[ii].drop_all(filter);
                for (class, q) in pred {
                    bump(&mut delta, &class, -q);
                }
            }
            15 => {
                if let Some((ii, id)) = pick_pool(&mut rng, &invs) {
                    let jj = (ii + 1 + rng.range_usize(3)) % 4;
                    let qty = invs[ii].find_item(id).map(|i| i.quantity).unwrap_or(1);
                    let take = 1 + rng.range_usize(qty.max(1) as usize) as u32;
                    let (a, b) = two_mut(&mut invs, ii, jj);
                    let _ = a.transfer_quantity_to(b, id, take);
                }
            }
            16 => {
                if let Some((ii, id)) = pick_pool(&mut rng, &invs) {
                    let jj = (ii + 1 + rng.range_usize(3)) % 4;
                    let (a, b) = two_mut(&mut invs, ii, jj);
                    let _ = a.transfer_to_remote(b, id);
                }
            }
            17 => {
                if let Some((ii, id)) = pick_pool(&mut rng, &invs) {
                    let jj = (ii + 1 + rng.range_usize(3)) % 4;
                    let (a, b) = two_mut(&mut invs, ii, jj);
                    let _ = a.transfer_from_remote(b, id);
                }
            }
            18 => {
                let ii = rng.range_usize(4);
                let jj = (ii + 1 + rng.range_usize(3)) % 4;
                let (inc, exc): (&[&str], &[&str]) = match rng.range_usize(3) {
                    0 => (&[], &[]),
                    1 => (&["Wood"], &[]),
                    _ => (&["Stone", "Fiber"], &["Stone"]),
                };
                let (a, b) = two_mut(&mut invs, ii, jj);
                let _ = a.transfer_all_to(b, inc, exc);
            }
            19 => {
                let ii = rng.range_usize(4);
                let name = folder_names[rng.range_usize(folder_names.len())];
                match rng.range_usize(4) {
                    0 => {
                        let _ = invs[ii].create_folder(name);
                    }
                    1 => {
                        let _ = invs[ii].delete_folder(name);
                    }
                    2 => {
                        if let Some(id) = pool_ids(&invs[ii]).first().copied() {
                            let _ = invs[ii].assign_to_folder(id, name);
                        }
                    }
                    _ => {
                        if let Some(id) = pool_ids(&invs[ii]).first().copied() {
                            let _ = invs[ii].remove_from_folder(id);
                        }
                    }
                }
            }
            20 => {
                let ii = rng.range_usize(4);
                if invs[ii].inv.items.len() < 50 {
                    let dt = rng.next_f32() * 50.0;
                    let spoiled = invs[ii].tick_spoilage(dt, 1.0);
                    if spoiled > 0 {
                        bump(&mut delta, "RawMeat_C", -i64::from(spoiled));
                        bump(&mut delta, "SpoiledMeat_C", i64::from(spoiled));
                    }
                }
            }
            21 => {
                if let Some((ii, id)) = pick_pool(&mut rng, &invs)
                    && let Some(it) = invs[ii].find_item(id)
                {
                    let class = it.class_name.clone();
                    if invs[ii].use_item(id).is_ok() {
                        bump(&mut delta, &class, -1);
                    }
                }
            }
            22 => {
                if let Some((ii, id)) = pick_pool(&mut rng, &invs)
                    && let Some(it) = invs[ii].find_item(id)
                {
                    let (class, qty) = (it.class_name.clone(), i64::from(it.quantity));
                    if invs[ii].grind_item(id).is_ok() {
                        bump(&mut delta, &class, -qty);
                    }
                }
            }
            23 => {
                let ii = rng.range_usize(4);
                invs[ii].sort_inventory();
            }
            24 => {
                if let Some((ii, id)) = pick_pool(&mut rng, &invs) {
                    if rng.next_f32() < 0.5 {
                        let _ = invs[ii].apply_skin(id, "Skin_Fuzz_C");
                    } else {
                        let _ = invs[ii].remove_skin(id);
                    }
                }
            }
            25 => {
                let ii = rng.range_usize(4);
                if invs[ii].inv.items.len() < invs[ii].inv.max_slots.saturating_sub(2) {
                    let (class, wt, spoil) = replenish_classes[rng.range_usize(replenish_classes.len())];
                    let qty = 1 + rng.range_usize(20) as u32;
                    let mut it = PrimalItem::resource(0, class, qty, 100, wt);
                    if let Some(rem) = spoil {
                        it.base_spoiling_time = 1000.0;
                        it.remaining_spoil_time = rem;
                        it.spoils_into = Some("SpoiledMeat_C".into());
                    }
                    let leftover = invs[ii].inv.add_item(it, 1.0);
                    let added = i64::from(qty) - i64::from(leftover);
                    if added != 0 {
                        bump(&mut delta, class, added);
                    }
                }
            }
            26 => {
                if let Some((ii, id)) = pick_pool(&mut rng, &invs) {
                    let is_shield = invs[ii].find_item(id).is_some_and(|i| i.class_name == "Shield_C");
                    if is_shield {
                        if rng.next_f32() < 0.5 {
                            let _ = invs[ii].equip_shield(id);
                        } else {
                            let _ = invs[ii].unequip_shield();
                        }
                    }
                }
            }
            _ => {
                if let Some((ii, id)) = pick_pool(&mut rng, &invs) {
                    let _ = invs[ii].remove_equipped(id);
                }
                if let Some((ii, id)) = pick_pool(&mut rng, &invs) {
                    let _ = invs[ii].set_hotbar(rng.range_usize(10), id);
                }
            }
        }

        // Conservation: after == before + predicted delta (exact, per class).
        let after = inv_totals(&invs);
        let mut expected = before.clone();
        for (k, v) in &delta {
            *expected.entry(k.clone()).or_insert(0) += *v;
        }
        expected.retain(|_, v| *v != 0);
        if expected != after {
            let mut diffs = String::new();
            let keys: HashSet<&String> = expected.keys().chain(after.keys()).collect();
            for k in keys {
                let e = expected.get(k).copied().unwrap_or(0);
                let a = after.get(k).copied().unwrap_or(0);
                if e != a {
                    diffs.push_str(&format!(" {k}: expected {e} got {a};"));
                }
            }
            panic!("{ctx}: conservation violated (delta {delta:?}) diffs:{diffs}");
        }
        for f in &invs {
            check_inventory(f, &ctx);
        }
        steps += 1;
    }
    assert_eq!(steps, INV_STEPS, "seed={seed:#x}: inventory step count");
}

// ===========================================================================
// 2. Structures (2,500 steps): support, power, turrets, beds, PIN, decay.
// ===========================================================================

const STR_SEED: u64 = 0x8849_0002;
const STR_STEPS: usize = 2500;

fn check_structures(
    world: &StructureWorld,
    power: &PowerNetwork,
    water: &WaterNetwork,
    turrets: &[Turret],
    tribes: &TribeRegistry,
    now: f64,
    ctx: &str,
) {
    for s in world.structures.values() {
        assert!(fin(s.health) && s.health >= 0.0, "{ctx}: structure {} bad health {}", s.id, s.health);
        assert!(s.health <= s.max_health + 1e-3, "{ctx}: structure {} health {} > max {}", s.id, s.health, s.max_health);
        assert!(fin(s.location.x) && fin(s.location.y) && fin(s.location.z), "{ctx}: structure {} non-finite loc", s.id);
        assert!(s.last_in_ally_range_time.is_finite(), "{ctx}: structure {} non-finite decay clock", s.id);
        for link in &s.linked_structures {
            assert!(world.structures.contains_key(link), "{ctx}: structure {} dangling link {link}", s.id);
        }
        if s.requires_foundation_support {
            assert!(
                world.has_foundation_support(s.targeting_team, s.location, s.max_foundation_support_dist_2d, tribes),
                "{ctx}: unsupported floating structure {} ({}) at {:?}",
                s.id, s.class_name, s.location
            );
        }
        if let Some(pin) = s.pin_code {
            assert!((0..=9999).contains(&pin), "{ctx}: structure {} bad PIN {pin}", s.id);
        }
        let _ = now;
    }
    for (id, n) in &power.nodes {
        assert!(fin(n.gasoline) && n.gasoline >= 0.0, "{ctx}: power node {id} bad gasoline {}", n.gasoline);
        if n.powered && matches!(n.kind, PowerNodeKind::Generator(GeneratorKind::Gasoline)) {
            assert!(n.active && n.gasoline > 0.0, "{ctx}: dry gasoline generator {id} reported powered");
        }
    }
    for (id, n) in &water.nodes {
        assert!(fin(n.fertilizer_secs) && n.fertilizer_secs >= 0.0, "{ctx}: water node {id} bad fertilizer");
        assert!(fin(n.growth) && (0.0..=1.0).contains(&n.growth), "{ctx}: water node {id} growth {} out of range", n.growth);
    }
    for t in turrets {
        assert!(t.ammo >= 0, "{ctx}: turret negative ammo {}", t.ammo);
        assert!(fin(t.cooldown_remaining) && t.cooldown_remaining >= 0.0, "{ctx}: turret bad cooldown");
        assert!(fin(t.warning_remaining) && t.warning_remaining >= 0.0, "{ctx}: turret bad warning");
        let near = turrets
            .iter()
            .filter(|o| o.location.dist_sq(t.location) <= TURRET_LIMIT_RADIUS_CM * TURRET_LIMIT_RADIUS_CM)
            .count();
        assert!(near <= MAX_TURRETS_IN_RADIUS, "{ctx}: {near} turrets within radius exceeds cap");
    }
}

#[test]
fn property_fuzz_structures_2500_steps() {
    let seed = STR_SEED;
    let mut rng = DeterministicRng::new(seed);
    let mut tribes = TribeRegistry::new();
    tribes.create_tribe(1, "Alpha", 10, TribeGovernance::default());
    tribes.create_tribe(2, "Enemy", 20, TribeGovernance::default());
    assert!(tribes.add_member(1, 11, false, 5));
    assert!(tribes.add_member(1, 12, false, 0));

    let mut world = StructureWorld::new();
    let mut next_id: u32 = 1;
    let mut grid_slot: u32 = 0;
    let mut now = 0.0f64;

    // One far enemy foundation (outside every placement cell used below).
    let enemy = Structure::new(
        900_001,
        "Foundation",
        StructureMaterial::Wood,
        Vec3::new(500_000.0, 500_000.0, 0.0),
        2,
        20,
        1000.0,
        true,
        0.0,
    );
    world.structures.insert(enemy.id, enemy);

    // Power network: gasoline gen -> cable -> outlet -> consumer, plus tek gen + far consumer.
    let mut power = PowerNetwork::default();
    let mut g1 = PowerNode::new(PowerNodeKind::Generator(GeneratorKind::Gasoline), Vec3::ZERO);
    g1.active = true;
    g1.gasoline = 5.0;
    let mut g2 = PowerNode::new(PowerNodeKind::Generator(GeneratorKind::Tek), Vec3::new(3000.0, 0.0, 0.0));
    g2.active = true;
    g2.tek_elements = 2;
    power.nodes.insert(1, g1);
    power.nodes.insert(2, PowerNode::new(PowerNodeKind::Cable, Vec3::new(100.0, 0.0, 0.0)));
    power.nodes.insert(3, PowerNode::new(PowerNodeKind::Outlet, Vec3::new(200.0, 0.0, 0.0)));
    power.nodes.insert(4, PowerNode::new(PowerNodeKind::Consumer, Vec3::new(2200.0, 0.0, 0.0)));
    power.nodes.insert(5, PowerNode::new(PowerNodeKind::Consumer, Vec3::new(4000.0, 0.0, 0.0)));
    power.nodes.insert(6, g2);
    power.link(1, 2);
    power.link(2, 3);
    let _ = power.refresh_power();

    // Water network.
    let mut water = WaterNetwork::default();
    water.nodes.insert(1, WaterNode::new(WaterNodeKind::Intake, Vec3::ZERO));
    water.nodes.insert(2, WaterNode::new(WaterNodeKind::Pipe, Vec3::new(100.0, 0.0, 0.0)));
    let mut crop = WaterNode::new(WaterNodeKind::CropPlot, Vec3::new(200.0, 0.0, 0.0));
    crop.inside_greenhouse = true;
    crop.fertilizer_secs = 500.0;
    water.nodes.insert(3, crop);
    let mut crop2 = WaterNode::new(WaterNodeKind::CropPlot, Vec3::new(9000.0, 0.0, 0.0));
    crop2.fertilizer_secs = 500.0;
    water.nodes.insert(4, crop2);
    water.link(1, 2);
    water.link(2, 3);
    let _ = water.refresh_water();

    let mut turrets: Vec<Turret> = Vec::new();
    let mut beds: Vec<Bed> = vec![
        Bed::new(BedKind::SleepingBag, 1, 11),
        Bed::new(BedKind::SimpleBed, 1, 10),
        Bed::new(BedKind::BunkBed, 1, 10),
    ];
    beds[1].name = "Home".into();
    beds[2].name = "Outpost".into();

    let foundation_locs = |world: &StructureWorld| -> Vec<(u32, Vec3)> {
        world
            .structures
            .values()
            .filter(|s| s.is_foundation && s.targeting_team == 1)
            .map(|s| (s.id, s.location))
            .collect()
    };

    let mut steps = 0usize;
    for step in 0..STR_STEPS {
        now += rng.next_f32() as f64 * 5.0;
        let action_no = rng.range_usize(14);
        let action = match action_no {
            0 => "place_foundation",
            1 => "place_wall_or_pillar",
            2 => "place_ceiling",
            3 => "demolish_cascade",
            4 => "damage_structure",
            5 => "power_tick",
            6 => "power_reconfigure",
            7 => "turret_place",
            8 => "turret_tick",
            9 => "turret_config",
            10 => "bed_spawn",
            11 => "fast_travel",
            12 => "pin_ops",
            _ => "decay_and_pickup",
        };
        let ctx = format!("seed={seed:#x} step={step} action={action}");

        match action_no {
            0 => {
                let gx = (grid_slot % 8) as f32 * 2000.0;
                let gy = (grid_slot / 8) as f32 * 2000.0;
                grid_slot += 1;
                let mut s = Structure::new(next_id, "Foundation", StructureMaterial::Wood, Vec3::new(gx, gy, 0.0), 1, 10, 1000.0, true, now);
                s.crafting_cost = vec![CraftingRequirement { item_class: "Wood".into(), quantity: 80 }];
                next_id += 1;
                let _ = world.place_structure(s, None, &tribes);
            }
            1 => {
                let bases = foundation_locs(&world);
                if !bases.is_empty() {
                    let (parent, bloc) = bases[rng.range_usize(bases.len())];
                    let loc = Vec3::new(
                        bloc.x + (rng.range_i32(-600, 600)) as f32,
                        bloc.y + (rng.range_i32(-600, 600)) as f32,
                        0.0,
                    );
                    let is_pillar = rng.range_usize(2) == 0;
                    let mut s = Structure::new(
                        next_id,
                        if is_pillar { "Pillar" } else { "Wall" },
                        StructureMaterial::Wood,
                        loc,
                        1,
                        10,
                        1000.0,
                        false,
                        now,
                    );
                    if is_pillar {
                        s.is_core_structure = true;
                    }
                    s.crafting_cost = vec![CraftingRequirement { item_class: "Wood".into(), quantity: 20 }];
                    next_id += 1;
                    let _ = world.place_structure(s, Some(parent), &tribes);
                }
            }
            2 => {
                let bases = foundation_locs(&world);
                if !bases.is_empty() {
                    let (parent, bloc) = bases[rng.range_usize(bases.len())];
                    let loc = Vec3::new(
                        bloc.x + (rng.range_i32(-600, 600)) as f32,
                        bloc.y + (rng.range_i32(-600, 600)) as f32,
                        300.0,
                    );
                    let mut s = Structure::new(next_id, "Ceiling", StructureMaterial::Wood, loc, 1, 10, 1000.0, false, now);
                    s.crafting_cost = vec![CraftingRequirement { item_class: "Wood".into(), quantity: 20 }];
                    next_id += 1;
                    if can_place(&world, &s, &tribes, true).is_ok() {
                        let _ = world.place_structure(s, Some(parent), &tribes);
                    }
                }
            }
            3 => {
                if !world.structures.is_empty() {
                    let ids: Vec<u32> = world.structures.keys().copied().collect();
                    // Prefer foundations 60% of the time to exercise cascades.
                    let foundations: Vec<u32> = world
                        .structures
                        .values()
                        .filter(|s| s.is_foundation && s.targeting_team == 1)
                        .map(|s| s.id)
                        .collect();
                    let pick = if !foundations.is_empty() && rng.next_f32() < 0.6 {
                        foundations[rng.range_usize(foundations.len())]
                    } else {
                        ids[rng.range_usize(ids.len())]
                    };
                    let _ = cascade_destroy(&mut world, pick, &tribes);
                }
            }
            4 => {
                if !world.structures.is_empty() {
                    let ids: Vec<u32> = world.structures.keys().copied().collect();
                    let id = ids[rng.range_usize(ids.len())];
                    let dmg = rng.next_f32() * 400.0;
                    let dead = match world.structures.get_mut(&id) {
                        Some(s) => {
                            s.health = (s.health - dmg).max(0.0);
                            s.health <= 0.0
                        }
                        None => false,
                    };
                    if dead {
                        let _ = cascade_destroy(&mut world, id, &tribes);
                    }
                }
            }
            5 => {
                let dt = rng.next_f32() * 7200.0;
                let _ = power.tick_fuel(dt);
                let _ = power.refresh_power();
                water.tick_crops(rng.next_f32() * 100.0, 1000.0);
                let _ = water.refresh_water();
            }
            6 => {
                match rng.range_usize(4) {
                    0 => {
                        if let Some(n) = power.nodes.get_mut(&1) {
                            n.gasoline += rng.next_f32() * 5.0;
                        }
                    }
                    1 => {
                        if let Some(n) = power.nodes.get_mut(&1) {
                            n.active = !n.active;
                        }
                        if let Some(n) = power.nodes.get_mut(&6) {
                            n.active = rng.next_f32() < 0.7;
                        }
                    }
                    2 => {
                        let a = 1 + rng.range_usize(6) as u32;
                        let b = 1 + rng.range_usize(6) as u32;
                        if a != b {
                            power.link(a, b);
                        }
                    }
                    _ => {
                        if let Some(n) = power.nodes.get_mut(&6) {
                            n.tek_elements = rng.range_usize(3) as u32;
                        }
                        if let Some(n) = water.nodes.get_mut(&3) {
                            n.fertilizer_secs += 100.0;
                        }
                    }
                }
                let _ = power.refresh_power();
                let _ = water.refresh_water();
            }
            7 => {
                let kinds = [TurretKind::Auto, TurretKind::Heavy, TurretKind::Tek];
                // Clustered within a 4500x4500 box (max pairwise dist < 10000cm) so the
                // placement-time 100-turret rule also bounds every turret's live neighbourhood.
                let loc = Vec3::new(
                    rng.range_i32(0, 4500) as f32,
                    rng.range_i32(0, 4500) as f32,
                    0.0,
                );
                let existing: Vec<Vec3> = turrets.iter().map(|t| t.location).collect();
                if turret_limit_allows(&existing, loc) {
                    let mut t = Turret::new(kinds[rng.range_usize(kinds.len())], loc, 1);
                    t.ammo = rng.range_i32(0, 200);
                    turrets.push(t);
                }
            }
            8 => {
                if !turrets.is_empty() {
                    let ti = rng.range_usize(turrets.len());
                    let tloc = turrets[ti].location;
                    let mk = |id: u64, cat: TargetCategory, team: i32, dx: f32, los: bool| {
                        TurretTarget::new(id, cat, team, Vec3::new(tloc.x + dx, tloc.y, 0.0), los)
                    };
                    let targets = [
                        mk(1, TargetCategory::PlayerOnFoot, 2, rng.range_i32(0, 8000) as f32, rng.next_f32() < 0.8),
                        mk(2, TargetCategory::WildDino, 0, rng.range_i32(0, 8000) as f32, true),
                        mk(3, TargetCategory::PlayerOnFoot, 1, rng.range_i32(0, 3000) as f32, true),
                        mk(4, TargetCategory::TamedDino, 2, rng.range_i32(0, 8000) as f32, rng.next_f32() < 0.5),
                    ];
                    let decision = turrets[ti].tick(rng.next_f32() * 5.0, &targets);
                    if let FireDecision::Fired { ammo_spent } = decision {
                        assert!(ammo_spent > 0, "{ctx}: turret fired with non-positive ammo spend");
                    }
                    turrets[ti].ammo += rng.range_i32(0, 50);
                }
            }
            9 => {
                if !turrets.is_empty() {
                    let ti = rng.range_usize(turrets.len());
                    let ranges = [TurretRange::Low, TurretRange::Medium, TurretRange::High];
                    let modes = [
                        TurretTargeting::All,
                        TurretTargeting::PlayersOnly,
                        TurretTargeting::WildOnly,
                        TurretTargeting::PlayersAndTamed,
                    ];
                    turrets[ti].range = ranges[rng.range_usize(ranges.len())];
                    turrets[ti].targeting = modes[rng.range_usize(modes.len())];
                    turrets[ti].powered = rng.next_f32() < 0.85;
                    turrets[ti].active = rng.next_f32() < 0.9;
                }
            }
            10 => {
                let bi = rng.range_usize(beds.len());
                let (player, team) = [(11u64, 1i32), (10, 1), (12, 1), (20, 2)][rng.range_usize(4)];
                if beds[bi].can_spawn_for(player, team, now) {
                    let was_bag = beds[bi].kind == BedKind::SleepingBag;
                    beds[bi].mark_used(now);
                    if was_bag {
                        assert!(beds[bi].consumed, "{ctx}: sleeping bag not consumed on spawn");
                        assert!(!beds[bi].can_spawn_for(player, team, now + 10_000.0), "{ctx}: consumed bag allows spawn");
                    }
                }
            }
            11 => {
                let (a, b) = two_mut(&mut beds, 1, 2);
                let inv = vec!["Rifle".to_string(), "Meat".to_string()];
                if let Ok(out) = fast_travel(a, b, 10, 1, &inv, now) {
                    assert_eq!(out.dropped_at_origin, inv, "{ctx}: fast travel drop mismatch");
                    assert_eq!(out.arrived_bed_name, "Outpost", "{ctx}: fast travel destination mismatch");
                }
            }
            12 => {
                if !world.structures.is_empty() {
                    let ids: Vec<u32> = world.structures.keys().copied().collect();
                    let id = ids[rng.range_usize(ids.len())];
                    let pin_choices: [Option<i32>; 6] = [
                        Some(0),
                        Some(1234),
                        Some(9999),
                        Some(10000),
                        Some(-1),
                        None,
                    ];
                    let pin = pin_choices[rng.range_usize(pin_choices.len())];
                    if let Some(s) = world.structures.get_mut(&id) {
                        let ok = set_pin(s, pin);
                        if ok {
                            assert_eq!(s.pin_code, pin, "{ctx}: set_pin stored wrong code");
                            if let Some(p) = pin {
                                assert!(can_activate(&tribes, 777, s, Some(p)), "{ctx}: correct PIN rejected");
                            }
                        } else {
                            assert!(pin.is_some_and(|p| !(0..=9999).contains(&p)), "{ctx}: set_pin false for valid pin");
                        }
                    }
                }
            }
            _ => {
                if !world.structures.is_empty() {
                    let ids: Vec<u32> = world.structures.keys().copied().collect();
                    let id = ids[rng.range_usize(ids.len())];
                    let near = rng.next_f32() < 0.5;
                    let pos = if near {
                        world.structures[&id].location
                    } else {
                        Vec3::new(999_999.0, 0.0, 0.0)
                    };
                    if let Some(s) = world.structures.get_mut(&id) {
                        let refreshed = refresh_decay_if_member_near(s, [(1, pos)], &tribes, 1000.0, now);
                        assert_eq!(refreshed, near, "{ctx}: decay refresh mismatch");
                        let _ = can_pickup(s, now, rng.next_f32() < 0.3);
                        let _ = demolish_returns(s);
                    }
                }
            }
        }

        check_structures(&world, &power, &water, &turrets, &tribes, now, &ctx);
        for bed in &beds {
            if bed.consumed {
                assert!(!bed.can_spawn_for(bed.owner, bed.team, now + 100_000.0), "{ctx}: consumed bed allows spawn");
            }
        }
        steps += 1;
    }
    assert_eq!(steps, STR_STEPS, "seed={seed:#x}: structures step count");
}

// ===========================================================================
// 3. Combat & status (2,500 steps): finite stats, KO threshold, death/respawn.
// ===========================================================================

const CBT_SEED: u64 = 0x8849_0003;
const CBT_STEPS: usize = 2500;

fn check_combatant(c: &Combatant, ctx: &str) {
    let st = &c.status;
    for (i, v) in st.current_values.iter().enumerate() {
        assert!(fin(*v), "{ctx}: combatant {} stat {i} non-finite ({v})", c.id);
    }
    for (i, v) in st.max_values.iter().enumerate() {
        assert!(fin(*v) && *v >= 0.0, "{ctx}: combatant {} stat {i} bad max {v}", c.id);
    }
    let bounded = [
        Stat::Health,
        Stat::Stamina,
        Stat::Torpidity,
        Stat::Oxygen,
        Stat::Food,
        Stat::Water,
    ];
    for s in bounded {
        let cur = st.current_values[s.index()];
        let max = st.max_values[s.index()];
        assert!(
            cur >= -1e-3 && cur <= max + 1e-3,
            "{ctx}: combatant {} stat {:?} {cur} outside [0,{max}]",
            c.id, s
        );
    }
    for s in [Stat::MeleeDamageMultiplier, Stat::SpeedMultiplier, Stat::CraftingSpeedMultiplier, Stat::TemperatureFortitude, Stat::Weight] {
        let cur = st.current_values[s.index()];
        assert!(fin(cur) && cur >= 0.0, "{ctx}: combatant {} stat {:?} bad {cur}", c.id, s);
    }
    for p in &c.armor_pieces {
        assert!(fin(p.durability) && p.durability >= 0.0, "{ctx}: armor durability {} bad {}", c.id, p.durability);
        assert!(
            p.durability <= p.max_durability + 1e-3,
            "{ctx}: armor durability {} exceeds max {}",
            p.durability, p.max_durability
        );
    }
    assert!(fin(c.torpor_dot.remaining_torpor) && c.torpor_dot.remaining_torpor >= 0.0, "{ctx}: torpor pool bad");
    assert!(fin(c.torpor_dot.remaining_secs) && c.torpor_dot.remaining_secs >= 0.0, "{ctx}: torpor pool secs bad");
    assert!(fin(c.position.x) && fin(c.position.y) && fin(c.position.z), "{ctx}: combatant {} non-finite pos", c.id);
    if !c.dead {
        let thr = ko_threshold(st);
        let torp = st.current_values[Stat::Torpidity.index()];
        if thr > 0.0 && torp >= thr - 1e-4 {
            assert!(
                st.flags.unconscious,
                "{ctx}: combatant {} torpor {torp} >= KO threshold {thr} but conscious",
                c.id
            );
        }
    }
}

fn maybe_die(c: &mut Combatant, killer: &str, now: f64, ctx: &str) {
    if !c.dead && c.status.current_values[Stat::Health.index()] <= 0.0 {
        let out = c.die(killer, now, false);
        assert!(out.is_some(), "{ctx}: combatant {} at 0 HP did not die", c.id);
        assert!(c.buffs.active.is_empty(), "{ctx}: dead combatant {} kept buffs", c.id);
    }
}

#[test]
fn property_fuzz_combat_2500_steps() {
    let seed = CBT_SEED;
    let mut rng = DeterministicRng::new(seed);
    let mults = StatMultipliers::official_defaults();
    let cfg = ArmorConfig::default();

    let mut alice = Combatant::new(
        1,
        "Alice",
        "Player",
        CharacterStatus::new(StatusSpeciesDefaults::human_player(), [0; STAT_COUNT], false, &mults),
    );
    alice.armor_pieces.push(ArmorPiece { slot: "Shirt", armor: 50.0, durability: 120.0, max_durability: 120.0 });
    alice.armor_pieces.push(ArmorPiece { slot: "Pants", armor: 30.0, durability: 100.0, max_durability: 100.0 });
    alice.armor_hypo_insulation = 10.0;
    alice.position = Vec3::new(0.0, 0.0, 0.0);
    let mut bob = Combatant::new(
        2,
        "Bob",
        "Player",
        CharacterStatus::new(StatusSpeciesDefaults::human_player(), [0; STAT_COUNT], false, &mults),
    );
    bob.position = Vec3::new(500.0, 0.0, 0.0);
    let mut rex = Combatant::new(
        3,
        "Rex",
        "Rex_Character_BP_C",
        CharacterStatus::new(StatusSpeciesDefaults::rex(), [0; STAT_COUNT], false, &mults),
    );
    rex.saddle_armor = 25.0;
    rex.drag_weight = 120.0;
    rex.position = Vec3::new(1000.0, 0.0, 0.0);
    let mut combatants = vec![alice, bob, rex];

    let gun_defs = [
        WeaponDef::simple_pistol(),
        WeaponDef::longneck_rifle(),
        WeaponDef::pump_shotgun(),
        WeaponDef::fabricated_sniper(),
    ];
    let melee_defs = [
        WeaponDef::pike(),
        WeaponDef::metal_sword(),
        WeaponDef::metal_hatchet(),
        WeaponDef::stone_pick(),
        WeaponDef::club(),
    ];
    let bow_defs = [
        WeaponDef::bow(),
        WeaponDef::crossbow(),
        WeaponDef::compound_bow(),
        WeaponDef::tranq_bow(),
    ];
    let mut weapons: Vec<WeaponInstance> = gun_defs
        .iter()
        .chain(melee_defs.iter())
        .chain(bow_defs.iter())
        .map(|d| WeaponInstance::new(*d, 100.0))
        .collect();
    let mut reserve: u32 = 500;
    let bones = [HitBone::Body, HitBone::Head, HitBone::Shell, HitBone::Wing, HitBone::Tail, HitBone::Leg];
    let buff_kinds = [
        BuffKind::Bola,
        BuffKind::MegaRabies,
        BuffKind::Poison,
        BuffKind::Frozen,
        BuffKind::OnFire,
        BuffKind::Bleeding,
        BuffKind::CryoSickness,
        BuffKind::ShadowSteak,
        BuffKind::CalienSoup,
        BuffKind::LazarusChowder,
    ];
    let consumables = [Consumable::Narcotic, Consumable::Narcoberry, Consumable::Stimberry];
    let explosives = [ExplosiveDef::c4(), ExplosiveDef::grenade(), ExplosiveDef::rocket()];
    let tiers = [StructureTier::Thatch, StructureTier::Wood, StructureTier::Stone, StructureTier::Metal, StructureTier::Tek];

    let mut now = 0.0f64;
    let mut steps = 0usize;
    for step in 0..CBT_STEPS {
        let action_no = rng.range_usize(18);
        let action = match action_no {
            0 => "tick_env",
            1 => "melee_hit",
            2 => "hitscan_fire",
            3 => "projectile",
            4 => "explosive_radial",
            5 => "tranq_hit",
            6 => "bola",
            7 => "grapple",
            8 => "consumable",
            9 => "buff_apply",
            10 => "cleanse",
            11 => "weapon_reload",
            12 => "torpor_dot_direct",
            13 => "death",
            14 => "respawn",
            15 => "armor_hit",
            16 => "melee_arc",
            _ => "pure_damage_fns",
        };
        let ctx = format!("seed={seed:#x} step={step} action={action}");
        let mut ticked_idx: Option<usize> = None;

        match action_no {
            0 => {
                let ci = rng.range_usize(combatants.len());
                let max_w = combatants[ci].status.max_values[Stat::Weight.index()];
                let env = CombatTickEnv {
                    now,
                    dt: rng.next_f32() * 2.0,
                    ambient_temperature_c: -40.0 + rng.next_f32() * 100.0,
                    heat_source_c: rng.next_f32() * 60.0,
                    cooling_c: rng.next_f32() * 40.0,
                    is_moving: rng.next_f32() < 0.5,
                    is_running: rng.next_f32() < 0.4,
                    is_swimming: rng.next_f32() < 0.3,
                    is_submerged: rng.next_f32() < 0.3,
                    is_melee_attacking: rng.next_f32() < 0.3,
                    inventory_weight: rng.next_f32() * max_w * 1.5,
                };
                let was_dead = combatants[ci].dead;
                let _out = combatants[ci].tick_combat(&env);
                ticked_idx = Some(ci);
                if !was_dead {
                    maybe_die(&mut combatants[ci], "Fuzzer", now, &ctx);
                }
            }
            1 | 2 | 5 | 15 => {
                let vi = rng.range_usize(combatants.len());
                let ai = (vi + 1 + rng.range_usize(combatants.len() - 1)) % combatants.len();
                let (mate, imprint) = {
                    let a = &combatants[ai];
                    (a.mate_boosted, a.rider_imprint_quality)
                };
                let bone = bones[rng.range_usize(bones.len())];
                let melee_display = 1.0 + rng.next_f32() * 2.0;
                let attacker_mate = rng.next_f32() < 0.3 || mate;
                let imprint_in = if rng.next_f32() < 0.5 { 0.0 } else { rng.next_f32() };
                let imprint_val = if imprint > 0.0 { imprint } else { imprint_in };
                let def = match action_no {
                    1 => &melee_defs[rng.range_usize(melee_defs.len())],
                    5 => &WeaponDef::longneck_rifle(),
                    _ => &gun_defs[rng.range_usize(gun_defs.len())],
                };
                let v = &mut combatants[vi];
                let pellets = if action_no == 2 { def.pellets.min(3) } else { 1 };
                for _ in 0..pellets {
                    let dmg = def.base_damage * rng.next_f32() * 2.0;
                    let out = v.apply_hit(
                        dmg,
                        def.damage_type,
                        bone,
                        melee_display,
                        attacker_mate,
                        imprint_val,
                        &cfg,
                        now,
                    );
                    assert!(fin(out.damage.final_damage), "{ctx}: non-finite final damage");
                    assert!(fin(out.damage.instant_torpor), "{ctx}: non-finite instant torpor");
                }
                maybe_die(v, "Fuzzer", now, &ctx);
            }
            3 => {
                let def = bow_defs[rng.range_usize(bow_defs.len())];
                let vi = rng.range_usize(combatants.len());
                let target = combatants[vi].position;
                let radius = combatants[vi].radius_cm;
                let mut proj = ProjectileState::spawn(
                    777,
                    Vec3::new(target.x - 1000.0, target.y, target.z + 100.0),
                    Vec3::new(1.0, 0.0, 0.0),
                    def.projectile_speed_cm_s,
                    def.gravity_scale,
                    def.base_damage,
                    def.damage_type,
                    None,
                );
                let mut hit = false;
                for _ in 0..200 {
                    let prev = proj.step(0.05);
                    assert!(fin(proj.pos.x) && fin(proj.pos.y) && fin(proj.pos.z), "{ctx}: projectile non-finite");
                    if segment_hits_sphere(prev, proj.pos, target, radius).is_some() {
                        hit = true;
                        break;
                    }
                }
                if hit {
                    let v = &mut combatants[vi];
                    let _ = v.apply_hit(def.base_damage, def.damage_type, HitBone::Body, 1.0, false, 0.0, &cfg, now);
                    maybe_die(v, "Fuzzer", now, &ctx);
                }
            }
            4 => {
                let def = explosives[rng.range_usize(explosives.len())];
                let dist = rng.next_f32() * 1500.0;
                let fall = radial_falloff(&def, dist);
                assert!(fin(fall) && (0.0..=1.0).contains(&fall), "{ctx}: radial falloff {fall} bad");
                let dmg = explosive_damage_at(&def, dist);
                assert!(fin(dmg) && dmg >= 0.0, "{ctx}: explosive damage {dmg} bad");
                let sd = explosive_structure_damage(&def, tiers[rng.range_usize(tiers.len())], dist);
                assert!(fin(sd) && sd >= 0.0, "{ctx}: structure damage {sd} bad");
                if dmg > 0.0 {
                    let vi = rng.range_usize(combatants.len());
                    let dtype = ark_gameplay::combat::DamageTypeConfig::default();
                    let v = &mut combatants[vi];
                    let _ = v.apply_hit(dmg, dtype, HitBone::Body, 1.0, false, 0.0, &cfg, now);
                    maybe_die(v, "Fuzzer", now, &ctx);
                }
            }
            6 => {
                let vi = rng.range_usize(combatants.len());
                let ai = (vi + 1 + rng.range_usize(combatants.len() - 1)) % combatants.len();
                let causer = combatants[ai].id;
                combatants[vi].drag_weight = [0.0, 100.0, 150.0, 151.0, 400.0][rng.range_usize(5)];
                let ok = combatants[vi].try_bola(now, causer);
                if ok {
                    assert!(
                        combatants[vi].buffs.has_buff(BuffKind::Bola.class_name()),
                        "{ctx}: bola succeeded without bola buff"
                    );
                    assert!(combatants[vi].bola_immune(now), "{ctx}: bola success without immunity window");
                }
                let _ = combatants[vi].buffs.tick(rng.next_f32() * 35.0);
            }
            7 => {
                let ci = rng.range_usize(combatants.len());
                let anchor = combatants[ci].position.add(Vec3::new(
                    rng.range_i32(-2000, 2000) as f32,
                    rng.range_i32(-500, 500) as f32,
                    rng.range_i32(0, 500) as f32,
                ));
                let mut g = GrappleState::attach(anchor, combatants[ci].position);
                let mut prev_d = anchor.dist_sq(combatants[ci].position);
                for _ in 0..3 {
                    let pos = g.reel_in(rng.next_f32() * 2.0);
                    assert!(fin(pos.x) && fin(pos.y) && fin(pos.z), "{ctx}: grapple pos non-finite");
                    let d = anchor.dist_sq(pos);
                    assert!(d <= prev_d + 1e-3, "{ctx}: grapple moved away from anchor");
                    prev_d = d;
                }
            }
            8 => {
                let ci = rng.range_usize(combatants.len());
                let kind = consumables[rng.range_usize(consumables.len())];
                let c = &mut combatants[ci];
                apply_consumable(&mut c.status, &mut c.torpor_dot, kind, now);
            }
            9 => {
                let ci = rng.range_usize(combatants.len());
                let kind = buff_kinds[rng.range_usize(buff_kinds.len())];
                let tk: BuffTargetKind = combatants[ci].target_kind();
                let causer = 900 + rng.range_usize(50) as u64;
                let _ = combatants[ci].buffs.add_buff(buff_def(kind), tk, causer);
            }
            10 => {
                let ci = rng.range_usize(combatants.len());
                let _ = cleanse_debuffs(&mut combatants[ci].buffs);
                for k in buff_kinds {
                    if k.is_debuff() {
                        assert!(
                            !combatants[ci].buffs.has_buff(k.class_name()),
                            "{ctx}: debuff {} survived cleanse",
                            k.class_name()
                        );
                    }
                }
            }
            11 => {
                let wi = rng.range_usize(weapons.len());
                let w = &mut weapons[wi];
                match w.def.mode {
                    WeaponMode::Melee => {
                        let _ = w.swing(now);
                    }
                    WeaponMode::Hitscan => {
                        if w.try_fire(now).is_err() && reserve > 0 {
                            let _ = w.start_reload(now, reserve);
                            let _ = w.tick_reload(now + 60.0, &mut reserve);
                        }
                    }
                    _ => {
                        let _ = w.swing(now);
                    }
                }
                assert!(fin(w.durability) && w.durability >= 0.0, "{ctx}: weapon durability bad");
                assert!(w.durability <= w.max_durability + 1e-3, "{ctx}: weapon durability exceeds max");
                assert!(w.loaded_ammo <= w.def.magazine_size, "{ctx}: loaded ammo {} > magazine {}", w.loaded_ammo, w.def.magazine_size);
            }
            12 => {
                let ci = rng.range_usize(combatants.len());
                let c = &mut combatants[ci];
                let mut dot = c.torpor_dot;
                let dt = rng.next_f32() * 4.0;
                let applied = dot.tick(&mut c.status, dt, now);
                c.torpor_dot = dot;
                assert!(fin(applied) && applied >= 0.0, "{ctx}: torpor dot applied bad {applied}");
                if !c.dead
                    && c.status.current_values[Stat::Torpidity.index()] >= ko_threshold(&c.status)
                    && ko_threshold(&c.status) > 0.0
                {
                    c.status.flags.unconscious = true;
                }
            }
            13 => {
                let ci = rng.range_usize(combatants.len());
                let c = &mut combatants[ci];
                if !c.dead {
                    let before_items = c.dropped_items.len();
                    let is_player = !c.status.defaults.is_dino;
                    let force = rng.next_f32() < 0.5;
                    if force {
                        let out = c.die("Fuzzer", now, true);
                        assert!(out.is_some(), "{ctx}: forced death refused");
                        if is_player {
                            assert_eq!(
                                out.expect("forced death outcome").death_bag.map(|b| b.items.len()),
                                Some(before_items),
                                "{ctx}: death bag item count mismatch"
                            );
                        }
                        assert!(c.dead && c.buffs.active.is_empty(), "{ctx}: post-death state bad");
                    } else {
                        let _ = c.apply_hit(1_000_000.0, WeaponDef::simple_pistol().damage_type, HitBone::Body, 1.0, false, 0.0, &cfg, now);
                        maybe_die(c, "Fuzzer", now, &ctx);
                    }
                }
            }
            14 => {
                let ci = rng.range_usize(combatants.len());
                combatants[ci].respawn();
                let c = &combatants[ci];
                assert!(!c.dead, "{ctx}: respawn left combatant dead");
                assert!(!c.status.flags.unconscious, "{ctx}: respawn left combatant unconscious");
                assert!(c.buffs.active.is_empty(), "{ctx}: respawn kept buffs");
                let hp = c.status.current_values[Stat::Health.index()];
                let maxhp = c.status.max_values[Stat::Health.index()];
                assert!((hp - maxhp).abs() < 1e-3, "{ctx}: respawn HP {hp} != max {maxhp}");
                assert!(
                    c.status.current_values[Stat::Torpidity.index()].abs() < 1e-6,
                    "{ctx}: respawn torpor not zero"
                );
            }
            16 => {
                let def = &melee_defs[rng.range_usize(melee_defs.len())];
                let target = Vec3::new(
                    rng.range_i32(-600, 600) as f32,
                    rng.range_i32(-600, 600) as f32,
                    0.0,
                );
                let _ = melee_in_arc(def, Vec3::ZERO, rng.next_f32() * 360.0, target, 100.0);
            }
            _ => {
                let tier = tiers[rng.range_usize(tiers.len())];
                let def = explosives[rng.range_usize(explosives.len())];
                let d = explosive_structure_damage(&def, tier, rng.next_f32() * 1000.0);
                assert!(fin(d) && d >= 0.0, "{ctx}: pure structure damage bad");
                let bone = bones[rng.range_usize(bones.len())];
                let m = victim_bone_multiplier(rng.next_f32() < 0.5, "Rex_Character_BP_C", bone);
                assert!(fin(m) && m > 0.0, "{ctx}: bone multiplier {m} bad");
            }
        }

        now += f64::from(rng.next_f32() * 2.0);
        for c in &combatants {
            check_combatant(c, &ctx);
        }
        if let Some(ci) = ticked_idx {
            let c = &combatants[ci];
            if !c.dead && c.status.flags.unconscious {
                assert!(
                    !should_wake(&c.status),
                    "{ctx}: combatant {} unconscious but should_wake after tick (torpor {})",
                    c.id,
                    c.status.current_values[Stat::Torpidity.index()]
                );
            }
        }
        steps += 1;
    }
    assert_eq!(steps, CBT_STEPS, "seed={seed:#x}: combat step count");
}

// ===========================================================================
// 4. Dinos / breeding / cryo / cluster (2,500 steps, read-only engine).
// ===========================================================================

const DINO_SEED: u64 = 0x8849_0004;
const DINO_STEPS: usize = 2500;

fn check_dino_record(d: &DinoRecord, ctx: &str) {
    assert!(
        fin(d.imprint_quality) && (0.0..=1.0).contains(&d.imprint_quality),
        "{ctx}: dino {} imprint_quality {} out of [0,1]",
        d.id, d.imprint_quality
    );
    assert!(
        fin(d.baby_age) && d.baby_age >= 0.0 && d.baby_age <= 1.0 + 1e-6,
        "{ctx}: dino {} baby_age {} out of [0,1]",
        d.id, d.baby_age
    );
    assert!(
        fin(d.mating_progress) && (0.0..=1.0).contains(&d.mating_progress),
        "{ctx}: dino {} mating_progress {} out of [0,1]",
        d.id, d.mating_progress
    );
    assert!(fin(d.xp) && d.xp >= 0.0, "{ctx}: dino {} bad xp", d.id);
    assert!(fin(d.drag_weight) && d.drag_weight >= 0.0, "{ctx}: dino {} bad drag weight", d.id);
    if d.is_baby {
        assert!(d.baby_age < 1.0, "{ctx}: baby dino {} at adult age but still is_baby", d.id);
    }
}

fn bare_wild_status() -> CharacterStatus {
    let mults = StatMultipliers::official_defaults();
    let mut s = CharacterStatus::new(StatusSpeciesDefaults::rex(), [0; STAT_COUNT], false, &mults);
    s.max_values.fill(1000.0);
    s.current_values[Stat::Food.index()] = 0.0;
    s.flags.unconscious = true;
    s
}

#[test]
fn property_fuzz_dinos_2500_steps() {
    let seed = DINO_SEED;
    let mut rng = DeterministicRng::new(seed);
    let mut now = 0.0f64;
    let mut next_dino_id: u64 = 1000;
    let mut next_key: u64 = 0;

    let mut world: Vec<DinoRecord> = Vec::new();
    for (i, sex) in [Sex::Female, Sex::Female, Sex::Male, Sex::Male, Sex::Female, Sex::Male]
        .into_iter()
        .enumerate()
    {
        let mut d = DinoRecord::new(1 + i as u64, "Rex", sex);
        d.tamed = true;
        d.owner_player_id = 7;
        d.tribe_id = 3;
        d.enable_mating = true;
        d.wild_points = [10; STAT_COUNT];
        d.ordering_group = (i % 2) as u8 + 1;
        world.push(d);
    }
    let mut compy = DinoRecord::new(90, "Compy", Sex::Male);
    compy.tamed = true;
    compy.owner_player_id = 7;
    world.push(compy);
    let mut baby0 = DinoRecord::new(91, "Rex", Sex::Female);
    baby0.tamed = true;
    baby0.is_baby = true;
    baby0.baby_age = 0.05;
    baby0.imprint_player_id = 7;
    baby0.owner_player_id = 7;
    world.push(baby0);

    // Wild taming slots: [0]=KO, [1]=passive (waking).
    let cfg_ko = ark_gameplay::combat::TamingConfig::rex();
    let mut cfg_passive = ark_gameplay::combat::TamingConfig::rex();
    cfg_passive.is_waking_tame = true;
    let pref = ark_gameplay::combat::TamingFoodPreference::standard(50.0, 1.0, 0.0);
    let mut wild: Vec<(DinoRecord, CharacterStatus, TamingSession)> = vec![
        (
            DinoRecord::new(101, "Rex", Sex::Female),
            bare_wild_status(),
            TamingSession::new(cfg_ko, 100, 1.0, 7, 3),
        ),
        (
            DinoRecord::new(102, "Rex", Sex::Male),
            bare_wild_status(),
            TamingSession::new(cfg_passive, 10, 1.0, 7, 0),
        ),
    ];

    let mut pods: Vec<Cryopod> = (0..3).map(|i| Cryopod::new(i, 7)).collect();
    let mut eggs: Vec<FertilizedEgg> = Vec::new();
    let mut gestations: Vec<(Gestation, DinoRecord, DinoRecord)> = Vec::new();
    let mut sickness_until = 0.0f64;

    let mut cfg_a = ClusterConfig::default();
    cfg_a.allowed_download_species.clear();
    let mut svc_a = ClusterTransferService::new(cfg_a);
    let mut cfg_b = ClusterConfig::default();
    cfg_b.allowed_download_species.insert("Rex".to_string());
    let mut svc_b = ClusterTransferService::new(cfg_b);
    let mut expected_items_a: Vec<(String, u32)> = Vec::new();

    let mut tribute_inv = TributeInventory {
        artifacts: vec!["Artifact_Hunter".into()],
        apex_drops: [("Alpha_Raptor_Tooth".to_string(), 3u32)].into_iter().collect(),
    };
    let tribute_req = TributeRequirement {
        artifacts: vec!["Artifact_Hunter".into()],
        apex_drops: vec![("Alpha_Raptor_Tooth".into(), 2)],
    };

    let mut steps = 0usize;
    for step in 0..DINO_STEPS {
        let action_no = rng.range_usize(20);
        let action = match action_no {
            0 => "taming_ko_feed",
            1 => "taming_passive_feed",
            2 => "taming_damage",
            3 => "taming_complete",
            4 => "whistle_group",
            5 => "whistle_single",
            6 => "mating_tick",
            7 => "egg_tick",
            8 => "hatch",
            9 => "gestation_tick",
            10 => "baby_age_tick",
            11 => "imprint_care",
            12 => "cryo_capture",
            13 => "cryo_release",
            14 => "pod_charge",
            15 => "boss_tribute",
            16 => "cluster_upload",
            17 => "cluster_download",
            18 => "cluster_cross_server",
            _ => "dino_admin_ops",
        };
        let ctx = format!("seed={seed:#x} step={step} action={action}");
        now += f64::from(rng.next_f32() * 20.0);

        match action_no {
            0 => {
                let (dino, status, sess) = &mut wild[0];
                let _ = dino;
                status.current_values[Stat::Food.index()] = 0.0;
                let _ = sess.feed_ko(status, &pref, 1.0, 4.0, now);
            }
            1 => {
                let (_dino, status, sess) = &mut wild[1];
                status.current_values[Stat::Food.index()] = 0.0;
                let dist = [10.0, 100.0, 99999.0][rng.range_usize(3)];
                let _ = sess.feed_passive(status, &pref, 1.0, 4.0, now, dist, 100.0);
            }
            2 => {
                let wi = rng.range_usize(2);
                let maxhp = wild[wi].1.max_values[Stat::Health.index()].max(1.0);
                wild[wi].2.on_damage_received(rng.next_f32() * 800.0, maxhp);
            }
            3 => {
                let wi = rng.range_usize(2);
                let (dino, status, sess) = &mut wild[wi];
                if sess.state.tamed {
                    sess.complete(dino, status, &StatMultipliers::official_defaults(), &mut rng);
                    let old_id = dino.id;
                    let finished = std::mem::replace(dino, DinoRecord::new(old_id, "Rex", Sex::Female));
                    world.push(finished);
                    // respawn a fresh wild subject in that slot
                    let fresh = DinoRecord::new(200 + wi as u64 + (step as u64), "Rex", Sex::Male);
                    *dino = fresh;
                    *status = bare_wild_status();
                    let cfg = if wi == 0 { cfg_ko } else { cfg_passive };
                    *sess = TamingSession::new(cfg, 100, 1.0, 7, 3);
                }
            }
            4 => {
                let whistles: Vec<Whistle> = vec![
                    Whistle::FollowAll,
                    Whistle::StopAll,
                    Whistle::Neutral,
                    Whistle::Passive,
                    Whistle::PassiveFlee,
                    Whistle::Aggressive,
                    Whistle::CycleFollowDistance,
                    Whistle::EnableWandering(true),
                    Whistle::EnableTurretMode(false),
                    Whistle::EnableHarvesting(true),
                    Whistle::MoveTo { x: rng.next_f32() * 1000.0, y: 0.0, z: 0.0 },
                ];
                let w = whistles[rng.range_usize(whistles.len())];
                let group = match rng.range_usize(3) {
                    0 => None,
                    1 => Some(1),
                    _ => Some(2),
                };
                let commander = [7u64, 7, 55][rng.range_usize(3)];
                let _ = apply_whistle_to_group(&mut world, commander, 3, group, w, None);
            }
            5 => {
                if !world.is_empty() {
                    let i = rng.range_usize(world.len());
                    let w = match rng.range_usize(5) {
                        0 => Whistle::FollowOne,
                        1 => Whistle::StopOne,
                        2 => Whistle::LandFlyer,
                        3 => Whistle::AttackMyTarget { target_id: 4242 },
                        _ => Whistle::EnableMating(rng.next_f32() < 0.5),
                    };
                    let _ = world[i].apply_whistle(w, 7);
                    let _ = world[i].set_ordering_group(rng.range_usize(12) as u8);
                }
            }
            6 => {
                let females: Vec<usize> = world
                    .iter()
                    .enumerate()
                    .filter(|(_, d)| d.tamed && d.sex == Sex::Female && d.enable_mating)
                    .map(|(i, _)| i)
                    .collect();
                let males: Vec<usize> = world
                    .iter()
                    .enumerate()
                    .filter(|(_, d)| d.tamed && d.sex == Sex::Male && d.enable_mating && d.species == "Rex")
                    .map(|(i, _)| i)
                    .collect();
                if !females.is_empty() && !males.is_empty() {
                    let fi = females[rng.range_usize(females.len())];
                    let male_snap = world[males[rng.range_usize(males.len())]].clone();
                    let mother_snap = world[fi].clone();
                    let mut cdo_fuzz = SpeciesBreedingCdo::default();
                    cdo_fuzz.female_mating_time = 1.0 + rng.next_f32() * 19.0;
                    cdo_fuzz.b_use_baby_gestation = rng.next_f32() >= 0.6;
                    let mults_fuzz = BreedingMultipliers::default();
                    if can_mate(&world[fi], &male_snap, now).is_ok() {
                        match tick_mating_stock(&mut world[fi], &male_snap, rng.next_f32() * 30.0, now, &cdo_fuzz, &cdo_fuzz, &mults_fuzz, &mut rng) {
                            Ok(ark_gameplay::dinos_breeding_cluster::MatingOutcome::EggReady(egg)) => eggs.push(egg),
                            Ok(ark_gameplay::dinos_breeding_cluster::MatingOutcome::GestationStarted { duration_secs }) => {
                                gestations.push((Gestation::new(duration_secs), mother_snap, male_snap));
                            }
                            Ok(_) => {}
                            Err(_) => {}
                        }
                    }
                }
            }
            7 => {
                if !eggs.is_empty() {
                    let i = rng.range_usize(eggs.len());
                    let temp = -10.0 + rng.next_f32() * 60.0;
                    let _ = eggs[i].tick_incubation(rng.next_f32() * 2000.0, temp, 1000.0, 1.0, 0.01);
                }
            }
            8 => {
                if let Some(i) = eggs.iter().position(|e| e.incubation_progress >= 1.0 && !e.spoiled) {
                    let egg = eggs.remove(i);
                    let mut baby = egg.hatch(next_dino_id, &mut rng);
                    next_dino_id += 1;
                    baby.claim(baby.owner_player_id, baby.tribe_id);
                    world.push(baby);
                }
            }
            9 => {
                if !gestations.is_empty() {
                    let i = rng.range_usize(gestations.len());
                    let done = gestations[i].0.tick(rng.next_f32() * 300.0, 1.0);
                    if done {
                        let (_g2, m2, f2) = gestations.remove(i);
                        let mut baby = DinoRecord::baby(next_dino_id, m2.species.clone(), Sex::Female, &m2, &f2, &mut rng);
                        next_dino_id += 1;
                        baby.owner_player_id = m2.owner_player_id;
                        baby.tribe_id = m2.tribe_id;
                        baby.claim(baby.owner_player_id, baby.tribe_id);
                        world.push(baby);
                    }
                }
            }
            10 => {
                let babies: Vec<usize> = world.iter().enumerate().filter(|(_, d)| d.is_baby).map(|(i, _)| i).collect();
                if !babies.is_empty() {
                    let i = babies[rng.range_usize(babies.len())];
                    let _ = tick_baby_age(&mut world[i], rng.next_f32() * 5000.0, 1000.0 + rng.next_f32() * 100_000.0, 1.0);
                }
            }
            11 => {
                let babies: Vec<usize> = world.iter().enumerate().filter(|(_, d)| d.is_baby).map(|(i, _)| i).collect();
                if !babies.is_empty() {
                    let i = babies[rng.range_usize(babies.len())];
                    let player = if world[i].imprint_player_id != 0 { world[i].imprint_player_id } else { 7 };
                    let params = ImprintParams::default();
                    let imp_cdo = SpeciesBreedingCdo { baby_imprinting_quality_total_maturation_time: 1000.0, baby_max_cuddle_interval: 100.0, baby_min_cuddle_interval: 100.0, ..Default::default() };
                    let care = [ImprintCare::Cuddle, ImprintCare::Walk, ImprintCare::Kibble][rng.range_usize(3)];
                    let _ = apply_imprint_care(&mut world[i], player, care, now, &imp_cdo, &params, &mut rng);
                }
            }
            12 => {
                let tamed: Vec<usize> = world
                    .iter()
                    .enumerate()
                    .filter(|(_, d)| d.tamed && !d.has_rider)
                    .map(|(i, _)| i)
                    .collect();
                let empty_pods: Vec<usize> = pods.iter().enumerate().filter(|(_, p)| p.snapshot.is_none()).map(|(i, _)| i).collect();
                if !tamed.is_empty() && !empty_pods.is_empty() {
                    let di = tamed[rng.range_usize(tamed.len())];
                    let pi = empty_pods[rng.range_usize(empty_pods.len())];
                    let id = world[di].id;
                    if capture_dino(&mut world[di], &mut pods[pi], now).is_ok() {
                        world.retain(|d| d.id != id);
                    }
                }
            }
            13 => {
                let full: Vec<usize> = pods.iter().enumerate().filter(|(_, p)| p.snapshot.is_some()).map(|(i, _)| i).collect();
                if !full.is_empty() {
                    let pi = full[rng.range_usize(full.len())];
                    if let Ok(rel) = release_cryopod(&mut pods[pi], sickness_until, now) {
                        sickness_until = rel.player_cryo_sickness_until;
                        world.push(rel.dino);
                    }
                }
            }
            14 => {
                let pi = rng.range_usize(pods.len());
                let dt = rng.next_f32() * (CRYOPOD_MAX_CHARGE_SECS as f32) * 1.5;
                pods[pi].tick_charge(dt as f64, rng.next_f32() < 0.3);
            }
            15 => {
                match rng.range_usize(4) {
                    0 => {
                        tribute_inv.artifacts.push("Artifact_Hunter".into());
                    }
                    1 => {
                        *tribute_inv.apex_drops.entry("Alpha_Raptor_Tooth".to_string()).or_insert(0) += 1;
                    }
                    2 => {
                        let before_art = tribute_inv.artifacts.len();
                        let before_apex = tribute_inv.apex_drops.get("Alpha_Raptor_Tooth").copied().unwrap_or(0);
                        if validate_tribute(&tribute_req, &tribute_inv).is_ok() {
                            assert!(consume_tribute(&tribute_req, &mut tribute_inv).is_ok(), "{ctx}: valid tribute refused");
                            assert_eq!(tribute_inv.artifacts.len(), before_art - 1, "{ctx}: tribute artifact delta");
                            assert_eq!(
                                tribute_inv.apex_drops.get("Alpha_Raptor_Tooth").copied().unwrap_or(0),
                                before_apex - 2,
                                "{ctx}: tribute apex delta"
                            );
                        }
                    }
                    _ => {
                        let np = rng.range_usize(15);
                        let nd = rng.range_usize(25);
                        let cand = BossEntryCandidate {
                            player_ids: (1..=np as u64).collect(),
                            dinos: (1..=nd as u64).map(|i| (i, rng.next_f32() * 700.0)).collect(),
                        };
                        if validate_boss_entry(&cand).is_ok() {
                            assert!(cand.player_ids.len() <= BOSS_MAX_PLAYERS, "{ctx}: boss player cap violated");
                            assert!(cand.dinos.len() <= BOSS_MAX_DINOS, "{ctx}: boss dino cap violated");
                        }
                    }
                }
            }
            16 => {
                let tamed: Vec<usize> = world
                    .iter()
                    .enumerate()
                    .filter(|(_, d)| d.tamed)
                    .map(|(i, _)| i)
                    .collect();
                if !tamed.is_empty() {
                    let di = tamed[rng.range_usize(tamed.len())];
                    let key = format!("k{next_key}");
                    next_key += 1;
                    if rng.next_f32() < 0.5 {
                        let snap = world[di].clone();
                        let id = snap.id;
                        if svc_a.upload_dino(&key, snap, now).is_ok() {
                            world.retain(|d| d.id != id);
                        }
                    } else {
                        let id = world[di].id;
                        if upload_dino_via_cryopod(&mut svc_a, &key, &mut world[di], now).is_ok() {
                            world.retain(|d| d.id != id);
                        }
                    }
                }
            }
            17 => {
                let keys: Vec<String> = svc_a.store.dinos.keys().cloned().collect();
                if !keys.is_empty() {
                    let key = keys[rng.range_usize(keys.len())].clone();
                    if let Ok(d) = svc_a.download_dino(&key, now) {
                        world.push(d);
                    }
                }
                let keys_b: Vec<String> = svc_b.store.dinos.keys().cloned().collect();
                if !keys_b.is_empty() && rng.next_f32() < 0.5 {
                    let key = keys_b[rng.range_usize(keys_b.len())].clone();
                    if let Ok(d) = svc_b.download_dino(&key, now) {
                        world.push(d);
                    }
                }
            }
            18 => {
                // A -> B cross-server transfer, plus survivor/item round-trips on A.
                let keys: Vec<String> = svc_a.store.dinos.keys().cloned().collect();
                if !keys.is_empty() && rng.next_f32() < 0.6 {
                    let key = keys[rng.range_usize(keys.len())].clone();
                    if let Ok(d) = svc_a.download_dino(&key, now) {
                        let key_b = format!("k{next_key}");
                        next_key += 1;
                        let _ = svc_b.upload_dino(&key_b, d, now);
                    }
                } else if rng.next_f32() < 0.5 {
                    svc_a.upload_survivor(7, vec![1, 2, 3, 4], now);
                    if let Ok(s) = svc_a.download_survivor(7, now) {
                        assert_eq!(s.profile_bytes, vec![1, 2, 3, 4], "{ctx}: survivor bytes mismatch");
                    }
                } else {
                    let item = ItemUpload {
                        item_class: ["Element".to_string(), "Wood".to_string()][rng.range_usize(2)].clone(),
                        quantity: 1,
                        is_element_or_tek: rng.next_f32() < 0.3,
                        uploaded_at: now,
                    };
                    let cls = item.item_class.clone();
                    if svc_a.upload_item(7, item).is_ok() {
                        expected_items_a.push((cls, 1));
                    }
                    if rng.next_f32() < 0.4 && let Ok(items) = svc_a.download_items(7, now) {
                        assert!(items.len() <= expected_items_a.len(), "{ctx}: downloaded more items than uploaded");
                        expected_items_a.retain(|_| false);
                    }
                }
            }
            _ => {
                if !world.is_empty() {
                    let i = rng.range_usize(world.len());
                    match rng.range_usize(5) {
                        0 => {
                            world[i].prevent_upload = rng.next_f32() < 0.3;
                        }
                        1 => {
                            world[i].set_neutered(rng.next_f32() < 0.3);
                        }
                        2 => {
                            let _ = world[i].rename("Fuzz");
                        }
                        3 => {
                            if rng.next_f32() < 0.5 {
                                world[i].unclaim();
                            } else {
                                world[i].claim(7, 3);
                            }
                        }
                        _ => {
                            world[i].has_rider = rng.next_f32() < 0.3;
                            world[i].drag_weight = rng.next_f32() * 600.0;
                        }
                    }
                }
            }
        }

        // Invariants: bounds everywhere + location exclusivity.
        let mut world_ids: HashSet<u64> = HashSet::new();
        for d in &world {
            check_dino_record(d, &ctx);
            assert!(world_ids.insert(d.id), "{ctx}: duplicate world dino id {}", d.id);
        }
        let mut pod_ids: HashSet<u64> = HashSet::new();
        for p in &pods {
            assert!(
                fin(p.charge_remaining_secs as f32) && p.charge_remaining_secs >= 0.0 && p.charge_remaining_secs <= CRYOPOD_MAX_CHARGE_SECS + 1e-6,
                "{ctx}: pod {} charge {} out of bounds",
                p.id, p.charge_remaining_secs
            );
            if let Some(snap) = &p.snapshot {
                check_dino_record(&snap.dino, &ctx);
                assert!(pod_ids.insert(snap.dino.id), "{ctx}: dino {} in two pods", snap.dino.id);
                assert!(!world_ids.contains(&snap.dino.id), "{ctx}: dino {} both in world and cryopod", snap.dino.id);
            }
        }
        let mut cloud_ids: HashSet<u64> = HashSet::new();
        for svc in [&svc_a, &svc_b] {
            for up in svc.store.dinos.values() {
                let d = &up.snapshot.dino;
                check_dino_record(d, &ctx);
                assert!(!world_ids.contains(&d.id), "{ctx}: dino {} both in world and cloud", d.id);
                assert!(!pod_ids.contains(&d.id), "{ctx}: dino {} both in cryopod and cloud", d.id);
                assert!(cloud_ids.insert(d.id), "{ctx}: dino {} in two cloud slots", d.id);
            }
            for items in svc.store.items.values() {
                assert!(items.len() <= 50, "{ctx}: cloud item slots exceed 50");
            }
        }
        for e in &eggs {
            assert!(fin(e.incubation_progress) && (0.0..=1.0).contains(&e.incubation_progress), "{ctx}: egg progress bad");
            assert!(fin(e.health) && (0.0..=1.0).contains(&e.health), "{ctx}: egg health bad");
        }
        for (g, _, _) in &gestations {
            assert!(fin(g.progress) && (0.0..=1.0).contains(&g.progress), "{ctx}: gestation progress bad");
        }
        for (_dino, _status, sess) in &wild {
            let eff = sess.effectiveness();
            assert!(fin(eff) && (0.0..=1.0).contains(&eff), "{ctx}: taming effectiveness {eff} out of [0,1]");
            assert!(fin(sess.state.current_affinity) && sess.state.current_affinity >= 0.0, "{ctx}: affinity bad");
        }
        steps += 1;
    }
    assert_eq!(steps, DINO_STEPS, "seed={seed:#x}: dinos step count");
}

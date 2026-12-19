//! Stage 88.42 Track 2: comprehensive 1:1 decompile parity tests for the full stock
//! inventory operations surface (`ark_gameplay::inventory_ops`). Every expected value below
//! is derived from the decompiled `ShooterGameServer` C++ cited in `inventory_ops.rs`.

use std::collections::HashSet;

use ark_gameplay::inventory::{
    ContainerSpoilPreset, CraftingRecipe, CraftingRequirement, EquipmentSlot, ItemStat, PrimalItem,
};
use ark_gameplay::inventory_ops::{
    ArmorSlot, CraftOutcome, FullInventory, FullRecipe, InvOpError, StationKind,
    DROPPED_BAG_LIFE_SECS, DROPPED_ITEM_LIFE_SECS,
};

fn stack(inv: &mut FullInventory, class: &str, qty: u32, max_stack: u32, weight: f32) -> u64 {
    let item = PrimalItem {
        quantity: qty,
        max_stack,
        base_weight: weight,
        ..PrimalItem::resource(0, class, qty, max_stack, weight)
    };
    inv.inv.add_item(item, 1.0);
    inv.inv.items.iter().find(|i| i.class_name == class).map(|i| i.id).unwrap()
}

fn player() -> FullInventory {
    FullInventory::new(30, 1000.0, ContainerSpoilPreset::PlayerOrGround)
}

fn recipe(output: &str, reqs: Vec<(&str, u32)>) -> CraftingRecipe {
    CraftingRecipe {
        output_class: output.into(),
        output_quantity: 1,
        output_max_stack: 10,
        output_weight: 1.0,
        craft_time_secs: 2.0,
        crafting_xp: 4.0,
        requires_active_fuel: false,
        requirements: reqs
            .into_iter()
            .map(|(c, q)| CraftingRequirement { item_class: c.into(), quantity: q })
            .collect(),
    }
}

fn full(recipe: CraftingRecipe) -> FullRecipe {
    FullRecipe {
        recipe,
        blueprint_class: None,
        engram_index: None,
        station: StationKind::Inventory,
        requires_power: false,
        auto_craft: false,
    }
}

// --- split -------------------------------------------------------------------

#[test]
fn split_half_stock_formula() {
    // ServerSplitItemStack param==0: ROUND(q*0.5+q*0.5-0.5)>>1 == floor(q/2)
    for (qty, expected_new) in [(10u32, 5u32), (11, 5), (3, 1), (2, 1), (5, 2)] {
        let mut inv = player();
        let id = stack(&mut inv, "Thatch_C", qty, 100, 0.1);
        let new_id = inv.split_half(id).unwrap();
        let orig = inv.inv.items.iter().find(|i| i.id == id).unwrap();
        let piece = inv.inv.items.iter().find(|i| i.id == new_id).unwrap();
        assert_eq!(piece.quantity, expected_new, "qty {qty}");
        assert_eq!(orig.quantity + piece.quantity, qty, "conserved for qty {qty}");
    }
}

#[test]
fn split_one_and_exact_and_all() {
    let mut inv = player();
    let id = stack(&mut inv, "Wood_C", 20, 100, 0.5);
    let one = inv.split_one(id).unwrap();
    assert_eq!(inv.find_item(one).unwrap().quantity, 1);
    let exact = inv.split_stack(id, 7).unwrap();
    assert_eq!(inv.find_item(exact).unwrap().quantity, 7);
    assert_eq!(inv.find_item(id).unwrap().quantity, 12);
    let rest = inv.split_all(id).unwrap();
    assert_eq!(inv.find_item(rest).unwrap().quantity, 11);
    assert_eq!(inv.find_item(id).unwrap().quantity, 1);
}

#[test]
fn split_rejects_invalid() {
    let mut inv = player();
    let id = stack(&mut inv, "Wood_C", 1, 100, 0.5);
    assert_eq!(inv.split_one(id), Err(InvOpError::InvalidAmount));
    let id2 = stack(&mut inv, "Stone_C", 5, 100, 0.5);
    assert_eq!(inv.split_stack(id2, -1), Err(InvOpError::InvalidAmount));
    assert_eq!(inv.split_stack(id2, 5), Err(InvOpError::InvalidAmount));
    assert_eq!(inv.split_stack(9999, 1), Err(InvOpError::NotFound(9999)));
}

// --- merge -------------------------------------------------------------------

#[test]
fn merge_caps_at_max_stack_and_preserves_lowest_spoil() {
    let mut inv = player();
    let dst = stack(&mut inv, "RawMeat_C", 90, 100, 0.2);
    // Force a second stack by filling: add directly without merging.
    let mut src_item = PrimalItem::resource(0, "RawMeat_C", 30, 100, 0.2);
    src_item.base_spoiling_time = 1000.0;
    src_item.remaining_spoil_time = 40.0; // expires sooner than dst
    inv.inv.items.push(src_item.clone());
    let src = inv.inv.items.last().unwrap().id;
    // Set dst spoil later.
    inv.inv.items.iter_mut().find(|i| i.id == dst).unwrap().remaining_spoil_time = 900.0;
    inv.inv.items.iter_mut().find(|i| i.id == dst).unwrap().base_spoiling_time = 1000.0;
    let moved = inv.merge_stacks(src, dst).unwrap();
    assert_eq!(moved, 10); // dst space = 100 - 90
    let d = inv.find_item(dst).unwrap();
    assert_eq!(d.quantity, 100);
    assert_eq!(d.remaining_spoil_time, 40.0, "lowest NextSpoilingTime preserved");
    assert_eq!(inv.find_item(src).unwrap().quantity, 20);
}

#[test]
fn merge_refuses_blueprint_and_broken() {
    let mut inv = player();
    let a = stack(&mut inv, "Blueprint_C", 1, 1, 0.0);
    inv.inv.items.iter_mut().find(|i| i.id == a).unwrap().is_blueprint = true;
    let mut b_item = PrimalItem::resource(0, "Blueprint_C", 1, 1, 0.0);
    b_item.is_blueprint = true;
    inv.inv.items.push(b_item);
    let b = inv.inv.items.last().unwrap().id;
    assert_eq!(inv.merge_stacks(a, b).unwrap(), 0);

    // Broken durability items never stack (CanStackWithItem IsBroken gate).
    let mut inv2 = player();
    let mut worn = PrimalItem::resource(0, "Pick_C", 1, 1, 1.0);
    worn.uses_durability = true;
    worn.durability = 0.0;
    worn.max_durability = 100.0;
    worn.max_stack = 10;
    inv2.inv.items.push(worn);
    let broken = inv2.inv.items.last().unwrap().id;
    let good = stack(&mut inv2, "Pick_C", 1, 10, 1.0);
    // `good` stack helper merged? No: broken exists but can_stack_with in add_item ignores
    // broken... add_item uses inventory::can_stack_with which checks quantity<max only.
    // Force determinism: merge must refuse because dst or src is broken.
    assert_eq!(inv2.merge_stacks(broken, good).unwrap(), 0);
}

#[test]
fn auto_merge_and_skin_respawn() {
    let mut inv = player();
    let dst = stack(&mut inv, "Fiber_C", 10, 100, 0.05);
    let src_item = PrimalItem::resource(0, "Fiber_C", 5, 100, 0.05);
    inv.inv.items.push(src_item.clone());
    let src = inv.inv.items.last().unwrap().id;
    inv.apply_skin(src, "Skin_Fiber_C").unwrap();
    let moved = inv.auto_merge(src).unwrap();
    assert_eq!(moved, 5);
    assert_eq!(inv.find_item(dst).unwrap().quantity, 15);
    assert!(inv.find_item(src).is_none());
    // Stock: consumed source's skin respawns as its own item.
    assert!(inv.inv.items.iter().any(|i| i.class_name == "Skin_Fiber_C"));
}

// --- equipment / hotbar --------------------------------------------------------

fn armor_piece(inv: &mut FullInventory, class: &str, slot: EquipmentSlot, armor: f32, hypo: f32) -> u64 {
    let mut item = PrimalItem::resource(0, class, 1, 1, 2.0);
    item.equip_slot = Some(slot);
    item.uses_durability = true;
    item.durability = 100.0;
    item.max_durability = 100.0;
    item.stat_infos[ItemStat::Armor.index()].used = true;
    item.stat_infos[ItemStat::Armor.index()].initial_value_constant = armor;
    item.stat_infos[ItemStat::HypothermalInsulation.index()].used = true;
    item.stat_infos[ItemStat::HypothermalInsulation.index()].initial_value_constant = hypo;
    item.id = inv.inv.alloc_id();
    inv.inv.items.push(item);
    inv.inv.items.last().unwrap().id
}

#[test]
fn equip_armor_slots_auto_swap_and_ratings() {
    let mut inv = player();
    let cloth = armor_piece(&mut inv, "Shirt_Cloth_C", EquipmentSlot::Shirt, 10.0, 3.0);
    let hide = armor_piece(&mut inv, "Shirt_Hide_C", EquipmentSlot::Shirt, 20.0, 6.0);
    let pants = armor_piece(&mut inv, "Pants_Hide_C", EquipmentSlot::Pants, 15.0, 5.0);

    inv.equip_armor(cloth, ArmorSlot::Chest).unwrap();
    assert_eq!(inv.armor_rating(), 10.0);
    inv.equip_armor(pants, ArmorSlot::Legs).unwrap();
    assert_eq!(inv.armor_rating(), 25.0);
    // Auto-swap: equipping hide shirt returns cloth to the pool.
    inv.equip_armor(hide, ArmorSlot::Chest).unwrap();
    assert_eq!(inv.armor_rating(), 35.0);
    assert!(inv.inv.items.iter().any(|i| i.id == cloth));
    assert!(inv.inv.equipped.iter().any(|i| i.id == hide));
    // Wrong slot refused.
    assert_eq!(
        inv.equip_armor(cloth, ArmorSlot::Head),
        Err(InvOpError::ItemNotEquippable(cloth))
    );
    // Unequip restores pool and rating.
    inv.unequip_armor(ArmorSlot::Chest);
    assert_eq!(inv.armor_rating(), 15.0);
    assert!(inv.inv.items.iter().any(|i| i.id == hide));
}

#[test]
fn equip_disabled_when_can_equip_false() {
    let mut inv = player();
    inv.can_equip = false;
    let hat = armor_piece(&mut inv, "Hat_C", EquipmentSlot::Hat, 10.0, 1.0);
    assert_eq!(inv.equip_armor(hat, ArmorSlot::Head), Err(InvOpError::EquipDisabled));
}

#[test]
fn hotbar_slots_set_clear_swap() {
    let mut inv = player();
    let a = stack(&mut inv, "Pick_C", 1, 1, 1.0);
    let b = stack(&mut inv, "Torch_C", 1, 1, 0.5);
    inv.set_hotbar(0, a).unwrap();
    inv.set_hotbar(9, b).unwrap();
    assert_eq!(inv.set_hotbar(10, a), Err(InvOpError::InvalidSlot));
    inv.swap_hotbar(0, 9).unwrap();
    assert_eq!(inv.hotbar[0], Some(b));
    assert_eq!(inv.hotbar[9], Some(a));
    inv.clear_hotbar(0).unwrap();
    assert_eq!(inv.hotbar[0], None);
    // Removing the item prunes stale hotbar refs.
    inv.grind_item(a).unwrap();
    assert_eq!(inv.hotbar[9], None);
}

#[test]
fn skin_apply_and_remove() {
    let mut inv = player();
    let id = armor_piece(&mut inv, "Shirt_C", EquipmentSlot::Shirt, 10.0, 1.0);
    inv.apply_skin(id, "Skin_Bunny_C").unwrap();
    assert_eq!(inv.skin_of(id), Some("Skin_Bunny_C"));
    assert_eq!(inv.remove_skin(id), Some("Skin_Bunny_C".to_string()));
    assert_eq!(inv.skin_of(id), None);
}

// --- crafting --------------------------------------------------------------------

#[test]
fn craft_queue_consumes_and_completes_with_station_partner() {
    let mut inv = player();
    stack(&mut inv, "Thatch_C", 10, 100, 0.1);
    let mut smithy = FullInventory::new(10, 500.0, ContainerSpoilPreset::PlayerOrGround);
    stack(&mut smithy, "Wood_C", 10, 100, 0.5);

    let mut fr = full(recipe("StoneHatchet_C", vec![("Thatch_C", 3), ("Wood_C", 2)]));
    fr.station = StationKind::Smithy;
    fr.engram_index = Some(7);
    let learned: HashSet<i32> = [7].into_iter().collect();

    let outcome = inv
        .queue_craft_full(Some(&mut smithy), &fr, 2, &learned, true, true)
        .unwrap();
    assert_eq!(outcome, CraftOutcome::Queued);
    assert_eq!(inv.inv.count_item("Thatch_C"), 4);
    assert_eq!(smithy.inv.count_item("Wood_C"), 6, "two-way: station paid the wood");
    assert_eq!(inv.inv.craft_queue.len(), 1);
    assert_eq!(inv.inv.craft_queue[0].remaining_count, 2);

    let (done, xp) = inv.tick_crafting(4.0, 1.0);
    assert_eq!(done, 2);
    assert_eq!(xp, 8.0);
    assert_eq!(inv.inv.count_item("StoneHatchet_C"), 2);
}

#[test]
fn craft_engram_and_blueprint_gates() {
    let mut inv = player();
    stack(&mut inv, "Thatch_C", 10, 100, 0.1);
    let mut fr = full(recipe("StoneHatchet_C", vec![("Thatch_C", 1)]));
    fr.engram_index = Some(42);
    assert_eq!(
        inv.queue_craft_full(None, &fr, 1, &HashSet::new(), true, true),
        Err(InvOpError::EngramRequired(42))
    );

    fr.engram_index = None;
    fr.blueprint_class = Some("StoneHatchet_Blueprint_C".into());
    assert_eq!(
        inv.queue_craft_full(None, &fr, 1, &HashSet::new(), true, true),
        Err(InvOpError::BlueprintRequired("StoneHatchet_Blueprint_C".into()))
    );
    // Holding the blueprint unlocks it (blueprint itself is not consumed).
    let mut bp = PrimalItem::resource(0, "StoneHatchet_Blueprint_C", 1, 1, 0.0);
    bp.is_blueprint = true;
    inv.inv.items.push(bp);
    let bp_id = inv.inv.items.last().unwrap().id;
    inv.queue_craft_full(None, &fr, 1, &HashSet::new(), true, true).unwrap();
    assert!(inv.find_item(bp_id).is_some());
}

#[test]
fn craft_insufficient_is_atomic() {
    let mut inv = player();
    stack(&mut inv, "Thatch_C", 2, 100, 0.1);
    let fr = full(recipe("StoneHatchet_C", vec![("Thatch_C", 5)]));
    assert!(inv.queue_craft_full(None, &fr, 1, &HashSet::new(), true, true).is_err());
    assert_eq!(inv.inv.count_item("Thatch_C"), 2, "nothing consumed on refusal");
    assert!(inv.inv.craft_queue.is_empty());
}

#[test]
fn craft_cancel_refunds_remaining() {
    let mut inv = player();
    stack(&mut inv, "Thatch_C", 30, 100, 0.1);
    let mut fr = full(recipe("Narcotic_C", vec![("Thatch_C", 5)]));
    fr.auto_craft = false;
    inv.queue_craft_full(None, &fr, 3, &HashSet::new(), true, true).unwrap();
    assert_eq!(inv.inv.count_item("Thatch_C"), 15);
    let refunded = inv.cancel_all_crafts();
    assert_eq!(refunded, 15);
    assert_eq!(inv.inv.count_item("Thatch_C"), 30);
    assert!(inv.inv.craft_queue.is_empty());
}

#[test]
fn craft_auto_blueprint_instant_and_skill_bonus_cap() {
    let mut inv = player();
    stack(&mut inv, "Thatch_C", 10, 100, 0.1);
    let mut fr = full(recipe("Dye_C", vec![("Thatch_C", 2)]));
    fr.auto_craft = true; // kibble/dye-style auto-craft recipe
    let outcome = inv.queue_craft_full(None, &fr, 2, &HashSet::new(), true, true).unwrap();
    assert_eq!(outcome, CraftOutcome::Instant);
    assert_eq!(inv.inv.count_item("Dye_C"), 2);
    assert!(inv.inv.craft_queue.is_empty());

    // Crafting skill bonus: multiplier capped at 0.05 extra skill fraction.
    // raw 1000, skill display 2.0 (extra 1.0), mult 1.0, roll 1.0 -> 1000 * 1.05 = 1050.
    let boosted = ark_gameplay::inventory::ItemStatInfo::apply_crafting_skill_bonus(1000, 2.0, 1.0, 1.0);
    assert_eq!(boosted, 1050);
    // Clamped to 0xFFFE.
    let huge = ark_gameplay::inventory::ItemStatInfo::apply_crafting_skill_bonus(0xFFFD, 100.0, 10.0, 1.0);
    assert_eq!(huge, 0xFFFE);
    // No bonus at base skill.
    assert_eq!(
        ark_gameplay::inventory::ItemStatInfo::apply_crafting_skill_bonus(500, 1.0, 1.0, 1.0),
        500
    );
}

#[test]
fn tek_replicator_power_gate() {
    let mut inv = player();
    stack(&mut inv, "MetalIngot_C", 10, 100, 1.0);
    let mut fr = full(recipe("TekRifle_C", vec![("MetalIngot_C", 2)]));
    fr.station = StationKind::TekReplicator;
    fr.requires_power = true;
    assert_eq!(
        inv.queue_craft_full(None, &fr, 1, &HashSet::new(), false, true),
        Err(InvOpError::StationNotPowered)
    );
    inv.queue_craft_full(None, &fr, 1, &HashSet::new(), true, true).unwrap();
}

// --- repair ------------------------------------------------------------------------

fn repairable(inv: &mut FullInventory, durability: f32) -> u64 {
    let mut item = PrimalItem::resource(0, "Pick_C", 1, 1, 2.0);
    item.uses_durability = true;
    item.durability = durability;
    item.max_durability = 100.0;
    item.equip_slot = Some(EquipmentSlot::Gloves);
    item.id = inv.inv.alloc_id();
    inv.inv.items.push(item);
    inv.inv.items.last().unwrap().id
}

#[test]
fn repair_cost_half_multiplier_ceil() {
    // ceil(base * 0.5 * missing)
    assert_eq!(FullInventory::repair_cost(10, 1.0), 0);
    assert_eq!(FullInventory::repair_cost(10, 0.5), 3, "ceil(10*0.5*0.5)=ceil(2.5)=3");
    assert_eq!(FullInventory::repair_cost(10, 0.0), 5, "broken: ceil(10*0.5*1.0)=5");
    assert_eq!(FullInventory::repair_cost(3, 0.9), 1, "minimum 1 when anything missing");
}

#[test]
fn repair_item_consumes_scales_and_restores() {
    let mut inv = player();
    stack(&mut inv, "Wood_C", 50, 100, 0.5);
    let id = repairable(&mut inv, 50.0); // 50% missing -> cost ceil(10*0.5*0.5)=3
    let reqs = vec![CraftingRequirement { item_class: "Wood_C".into(), quantity: 10 }];
    let consumed = inv.repair_item(id, &reqs).unwrap();
    assert_eq!(consumed, vec![("Wood_C".to_string(), 3)]);
    assert_eq!(inv.inv.count_item("Wood_C"), 47);
    assert_eq!(inv.find_item(id).unwrap().durability, 100.0);
    // Full item refuses a second repair.
    assert_eq!(
        inv.repair_item(id, &reqs),
        Err(InvOpError::AlreadyFullDurability(id))
    );
}

#[test]
fn repair_broken_item_allowed_at_full_missing_cost() {
    // Stock MeetRepairingRequirements has NO broken refusal (unlike the brief's shorthand):
    // a 0-durability item repairs at missing fraction 1.0.
    let mut inv = player();
    stack(&mut inv, "Wood_C", 50, 100, 0.5);
    let id = repairable(&mut inv, 0.0);
    let reqs = vec![CraftingRequirement { item_class: "Wood_C".into(), quantity: 10 }];
    let consumed = inv.repair_item(id, &reqs).unwrap();
    assert_eq!(consumed, vec![("Wood_C".to_string(), 5)]);
    assert_eq!(inv.find_item(id).unwrap().durability, 100.0);
}

#[test]
fn repair_insufficient_refused_atomically() {
    let mut inv = player();
    stack(&mut inv, "Wood_C", 1, 100, 0.5);
    let id = repairable(&mut inv, 0.0);
    let reqs = vec![CraftingRequirement { item_class: "Wood_C".into(), quantity: 10 }];
    assert!(inv.repair_item(id, &reqs).is_err());
    assert_eq!(inv.find_item(id).unwrap().durability, 0.0);
    assert_eq!(inv.inv.count_item("Wood_C"), 1);
}

// --- drop / spoil --------------------------------------------------------------------

#[test]
fn drop_item_bag_120s_and_drop_all_bag_1800s_filtered() {
    let mut inv = player();
    let wood = stack(&mut inv, "Wood_C", 10, 100, 0.5);
    let stone = stack(&mut inv, "Stone_C", 5, 100, 0.5);
    let bag = inv.drop_item(wood).unwrap();
    assert_eq!(bag.life_secs, DROPPED_ITEM_LIFE_SECS);
    assert_eq!(bag.life_secs, 120.0);
    assert_eq!(bag.item_count, 10);
    assert!(inv.find_item(wood).is_none());

    let bag2 = inv.drop_all(Some("stone")); // case-insensitive substring filter
    assert_eq!(bag2.life_secs, DROPPED_BAG_LIFE_SECS);
    assert_eq!(bag2.item_count, 5);
    assert!(inv.inv.items.is_empty());
    let _ = stone;
}

#[test]
fn spoil_multipliers_presets_and_salt_override() {
    assert_eq!(ContainerSpoilPreset::PlayerOrGround.multiplier(), 1.0);
    assert_eq!(ContainerSpoilPreset::TamedDino.multiplier(), 4.0);
    assert_eq!(ContainerSpoilPreset::FeedingTrough.multiplier(), 4.0);
    assert_eq!(ContainerSpoilPreset::PreservingBin.multiplier(), 10.0);
    assert_eq!(ContainerSpoilPreset::Refrigerator.multiplier(), 100.0);
    assert_eq!(ContainerSpoilPreset::Custom(2.0).multiplier(), 2.0);

    // Raw meat spoil base 1000s, remaining 10s in a refrigerator (100x): after 0.2s tick the
    // fridge still holds the spoil timer in wall seconds of container-time... the stock
    // effective spoil period scales, so remaining counts down in real seconds while expiry
    // is 100x further out. Practical parity check: a player-held stack spoils after its
    // remaining seconds; the same stack in a fridge survives 100x longer elapsed ticks
    // before the *first* expiry when seeded with the scaled total.
    let mut fridge = FullInventory::new(10, 500.0, ContainerSpoilPreset::Refrigerator);
    let mut meat = PrimalItem::resource(0, "RawMeat_C", 3, 100, 0.2);
    meat.base_spoiling_time = 1000.0;
    meat.spoils_into = Some("SpoiledMeat_C".into());
    meat.remaining_spoil_time = fridge.inv.item_spoiling_time(&meat, 1.0);
    assert_eq!(meat.remaining_spoil_time, 100_000.0);
    fridge.inv.items.push(meat);
    let spoiled = fridge.tick_spoilage(50.0, 1.0);
    assert_eq!(spoiled, 0);
    assert_eq!(fridge.inv.count_item("RawMeat_C"), 3);

    // Player inventory with the same remaining 1000s spoils one item after 1000s.
    let mut holding = player();
    let mut meat2 = PrimalItem::resource(0, "RawMeat_C", 2, 100, 0.2);
    meat2.base_spoiling_time = 1000.0;
    meat2.spoils_into = Some("SpoiledMeat_C".into());
    meat2.remaining_spoil_time = 1000.0;
    holding.inv.items.push(meat2);
    assert_eq!(holding.tick_spoilage(1000.0, 1.0), 1);
    assert_eq!(holding.inv.count_item("RawMeat_C"), 1);
    assert_eq!(holding.inv.count_item("SpoiledMeat_C"), 1);

    // Salt 2x per-class override via item_class_spoil_multipliers.
    let mut bin = FullInventory::new(10, 500.0, ContainerSpoilPreset::Custom(2.0));
    let probe = PrimalItem::resource(0, "Salt_C", 1, 100, 0.1);
    bin.inv.item_class_spoil_multipliers.insert("Salt_C".into(), 2.0);
    let mut salted = PrimalItem::resource(0, "Salt_C", 1, 100, 0.1);
    salted.base_spoiling_time = 100.0;
    assert_eq!(bin.inv.item_spoiling_time(&salted, 1.0), 400.0);
    let _ = probe;
}

// --- remote transfer -----------------------------------------------------------------

#[test]
fn transfer_to_from_remote_partial_and_filtered() {
    let mut a = player();
    let mut b = player();
    let wood = stack(&mut a, "Wood_C", 50, 100, 0.5);
    stack(&mut a, "Stone_C", 10, 100, 0.5);

    let moved = a.transfer_quantity_to(&mut b, wood, 20).unwrap();
    assert_eq!(moved, 20);
    assert_eq!(a.inv.count_item("Wood_C"), 30);
    assert_eq!(b.inv.count_item("Wood_C"), 20);

    // Filtered transfer-all: include Wood only.
    let moved_all = a.transfer_all_to(&mut b, &["Wood"], &[]).unwrap();
    assert_eq!(moved_all, 30);
    assert_eq!(a.inv.count_item("Wood_C"), 0);
    assert_eq!(a.inv.count_item("Stone_C"), 10);

    // Exclude wins over include.
    let moved_none = a.transfer_all_to(&mut b, &["Stone"], &["Stone"]).unwrap();
    assert_eq!(moved_none, 0);

    // Pull back.
    let back_id = b.inv.items.iter().find(|i| i.class_name == "Wood_C").unwrap().id;
    let pulled = a.transfer_from_remote(&mut b, back_id).unwrap();
    assert_eq!(pulled, 50);
    assert_eq!(a.inv.count_item("Wood_C"), 50);
}

#[test]
fn transfer_permission_and_slot_limits() {
    let mut a = player();
    let mut locked = player();
    locked.can_remote_transfer = false;
    let wood = stack(&mut a, "Wood_C", 10, 100, 0.5);
    assert_eq!(
        a.transfer_to_remote(&mut locked, wood),
        Err(InvOpError::PermissionDenied)
    );

    // Slot limit: destination with max_slots=1 (already holding 1 stack) refuses more.
    let mut full_box = FullInventory::new(1, 500.0, ContainerSpoilPreset::PlayerOrGround);
    stack(&mut full_box, "Fiber_C", 1, 100, 0.05);
    let moved = a.transfer_to_remote(&mut full_box, wood).unwrap_or(0);
    assert_eq!(moved, 0);
    assert_eq!(a.inv.count_item("Wood_C"), 10, "remainder stays home");
}

#[test]
fn transfer_weight_limit_partial_merge() {
    let mut a = player();
    let mut heavy_box = FullInventory::new(10, 11.0, ContainerSpoilPreset::PlayerOrGround);
    // Destination already holds 10 wood (5.0 weight); room for 12 more units at 0.5.
    stack(&mut heavy_box, "Wood_C", 10, 100, 0.5);
    let wood = stack(&mut a, "Wood_C", 50, 100, 0.5);
    let moved = a.transfer_to_remote(&mut heavy_box, wood).unwrap();
    assert_eq!(moved, 12);
    assert_eq!(a.inv.count_item("Wood_C"), 38);
    assert_eq!(heavy_box.inv.total_weight(), 11.0);
}

#[test]
fn transfer_conserves_stacks_and_reports_only_written_slots() {
    // Vary capacity independently of the request. Reconstruct the receiver
    // from reported mutations alone and compare it to the stored inventory.
    for slots in 2..=5 {
        for room in 0..=15 {
            for request in [1, 5, 12, u32::MAX] {
                let mut src = player().inv;
                let mut dst = player().inv;
                src.items.push(PrimalItem::resource(40, "Wood_C", 12, 12, 1.0));
                dst.items.push(PrimalItem::resource(41, "Wood_C", 3, 5, 1.0));
                dst.items.push(PrimalItem::resource(42, "Wood_C", 4, 5, 1.0));
                dst.max_slots = slots;
                dst.max_weight = (7 + room) as f32;
                let mut next = 40;
                let before = vec![(41, 3), (42, 4)];
                let mut replay = before.clone();
                let change = src.transfer_stack_to(&mut dst, 40, request, 1.0, Some(&mut next));
                let moved = change.as_ref().map_or(0, |c| c.quantity);
                assert_eq!(moved, request.min(12).min(room).min(if slots == 2 { 3 } else { 12 }));
                if let Some(change) = change {
                    assert_eq!(change.remaining, 12 - moved);
                    for (id, qty) in change.merged {
                        let entry = replay.iter_mut().find(|(key, _)| *key == id).unwrap();
                        assert!(qty > entry.1);
                        entry.1 = qty;
                    }
                    replay.extend(change.added.iter().map(|it| (it.id, it.quantity)));
                } else {
                    assert_eq!(next, 40);
                    assert_eq!(replay, before);
                }
                assert_eq!(replay, dst.items.iter().map(|it| (it.id, it.quantity)).collect::<Vec<_>>());
                assert_eq!(src.count_item("Wood_C") + dst.count_item("Wood_C"), 19);
                let mut ids = HashSet::new();
                assert!(src.items.iter().chain(&dst.items).all(|it|
                    it.quantity > 0 && it.quantity <= it.max_stack && ids.insert(it.id)));
                assert!(dst.total_weight() <= dst.max_weight);
            }
        }
    }
}

#[test]
fn incompatible_stack_cannot_absorb_a_transfer_or_change_a_rejected_source() {
    let mut src = player().inv;
    let mut dst = player().inv;
    let mut berry = PrimalItem::resource(77, "Berry_C", 12, 20, 1.0);
    berry.base_spoiling_time = 100.0;
    berry.remaining_spoil_time = 50.0;
    src.items.push(berry.clone());
    let mut blueprint = berry;
    blueprint.id = 12;
    blueprint.is_blueprint = true;
    dst.items.push(blueprint);
    dst.max_slots = 1;
    dst.spoil_multiplier = 4.0;
    assert!(src.transfer_stack_to(&mut dst, 77, 5, 1.0, None).is_none());
    assert_eq!(src.items.len(), 1);
    assert_eq!(src.items[0].remaining_spoil_time, 50.0);
    dst.max_slots = 2;
    let change = src.transfer_stack_to(&mut dst, 77, 5, 1.0, None).unwrap();
    assert_eq!(change.added[0].remaining_spoil_time, 200.0);
    assert_eq!((src.items[0].id, src.items[0].quantity), (77, 7));
    assert_eq!(dst.items[0].quantity, 12);
}

// --- folders / use / sort ------------------------------------------------------------

#[test]
fn folder_crud() {
    let mut inv = player();
    let wood = stack(&mut inv, "Wood_C", 10, 100, 0.5);
    let stone = stack(&mut inv, "Stone_C", 5, 100, 0.5);
    inv.create_folder("Resources").unwrap();
    assert_eq!(
        inv.create_folder("Resources"),
        Err(InvOpError::FolderExists("Resources".into()))
    );
    inv.assign_to_folder(wood, "Resources").unwrap();
    inv.assign_to_folder(stone, "Resources").unwrap();
    assert_eq!(inv.folder_of(wood), Some("Resources"));
    assert_eq!(inv.folder_items("Resources").len(), 2);
    assert!(inv.remove_from_folder(stone));
    assert_eq!(inv.folder_items("Resources"), vec![wood]);
    inv.delete_folder("Resources").unwrap();
    assert_eq!(inv.folder_of(wood), None);
    assert_eq!(
        inv.assign_to_folder(wood, "Nope"),
        Err(InvOpError::FolderNotFound("Nope".into()))
    );
}

#[test]
fn use_and_grind_and_sort() {
    let mut inv = player();
    let berry = stack(&mut inv, "Tintoberry_C", 3, 100, 0.1);
    inv.use_item(berry).unwrap();
    assert_eq!(inv.find_item(berry).unwrap().quantity, 2);
    inv.use_item(berry).unwrap();
    inv.use_item(berry).unwrap();
    assert!(inv.find_item(berry).is_none());

    let wood = stack(&mut inv, "Wood_C", 7, 100, 0.5);
    assert_eq!(inv.grind_item(wood).unwrap(), 7);
    assert!(inv.find_item(wood).is_none());

    stack(&mut inv, "Stone_C", 1, 100, 0.5);
    let mut extra = PrimalItem::resource(0, "Wood_C", 9, 100, 0.5);
    inv.inv.items.push(extra.clone());
    let _ = &mut extra;
    inv.sort_inventory();
    let classes: Vec<&str> = inv.inv.items.iter().map(|i| i.class_name.as_str()).collect();
    assert_eq!(classes, vec!["Stone_C", "Wood_C"]);
}

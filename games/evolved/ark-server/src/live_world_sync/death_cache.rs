//! A death may be followed by a save, disconnect or respawn before the next
//! tick. Transfer the authoritative stacks once, retaining their world objects.
use super::*;
use crate::gameplay_world::{FRESH_SURVIVOR_ITEM_CLASS, LivePlayer};
use ark_gameplay::inventory::ContainerSpoilPreset;

pub(crate) fn deposit_death_cache(world: &mut World, live: &mut LiveDispatchers, cid: u32, player: &mut LivePlayer) {
    let owner = u64::from(cid.max(1));
    let Some(state) = live.combat.players.get_mut(&owner) else {
        return;
    };
    if !state.combatant.dead || !live.spawned_death_bags.insert(owner) {
        return;
    }
    let pos = player.movement.location;
    let bag = world.spawn_actor("DroppedItem_C", [pos.x, pos.y, pos.z, 0., 0., 0.]);
    set_str(world, bag, "OpenArkDeathBagOwner", &owner.to_string());
    set_f32(
        world,
        bag,
        "DroppedItemLifeSpan",
        ark_gameplay::combat_full::DEATH_BAG_LIFETIME_SECS as f32,
    );
    let inventory = world
        .spawn_component(bag, "PrimalInventoryBP_Container_C", "DeathBagInventory_C")
        .expect("fresh death cache is active");
    let mut loot = FullInventory::new(
        player.inventory.max_slots,
        player.inventory.max_weight,
        ContainerSpoilPreset::PlayerOrGround,
    );
    let held = &mut player.inventory;
    for stacks in [&mut held.items, &mut held.equipped] {
        for item in std::mem::take(stacks) {
            if item.class_name == FRESH_SURVIVOR_ITEM_CLASS {
                stacks.push(item);
                continue;
            }
            if let Some(oid) = player.item_world_ids.remove(&item.id) {
                live.item_world_ids.entry(item.id).or_insert(oid);
            }
            player.hotbar_slots.remove(&item.id);
            loot.inv.items.push(item);
        }
    }
    player.equipped_item_id = None;
    // Standalone combat ticks also create a reduced drop list. That list
    // must never create additional stacks for a connected survivor.
    state.combatant.dropped_items.clear();
    if let Some(full) = live.inventories.get_mut(&cid) {
        full.inv.items.clone_from(&held.items);
        full.inv.equipped.clone_from(&held.equipped);
        full.hotbar.fill(None);
        full.armor.fill(None);
        full.weapon = None;
        full.shield = None;
    }
    flush_inventory(
        world,
        live,
        Some(inventory),
        &InventoryBaseline::default(),
        &loot,
        &HashSet::new(),
        &mut FlushReport::default(),
    );
    for item in &loot.inv.items {
        let oid = live.item_world_ids[&item.id];
        if world
            .objects()
            .get_str(oid, world.names(), "OpenArkOwnerSteamId")
            .is_some()
        {
            world.set_prop_str(oid, "OpenArkOwnerSteamId", "");
        }
    }
    live.baseline_containers
        .insert(inventory, InventoryBaseline::capture(&loot));
    live.container_inventories.insert(inventory, loot);
}

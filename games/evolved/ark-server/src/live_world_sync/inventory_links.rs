//! A saved transfer has two sides. OwnerInventory points at the destination,
//! and the inventory component lists its items in slot order. Patch only the
//! changed links so interleaved recipes and unhydrated mod entries survive.
use super::{FullInventory, InventoryBaseline, LiveDispatchers, ObjectId, SavedObjRef, World};
use std::collections::HashSet;
use ue_archive::tagged::{Property, Tag};

/// A structure can lack StructureID in a saved world. Trace the saved
/// actor GUID and exact object path, both persistent across reconnects.
pub fn saved_inventory_actor_key(world: &World, actor: ObjectId) -> Option<String> {
    let store = world.objects();
    let guid = store.guid_of(actor).filter(|g| *g != [0; 16])?;
    let name = store.full_name(actor, world.names()).filter(|s| !s.is_empty())?;
    let class = world.names().resolve(store.class_of(actor)?);
    let mut key = format!("{:032x}-", u128::from_le_bytes(guid));
    use std::fmt::Write;
    for byte in class.bytes().chain([0]).chain(name.bytes()) {
        write!(&mut key, "{byte:02x}").ok()?;
    }
    Some(key)
}

#[derive(Default)]
pub(super) struct Changes {
    removed: [HashSet<i32>; 2],
}

impl Changes {
    // Capture before flush destroys consumed objects and removes their IDs.
    pub(super) fn departures(live: &LiveDispatchers, before: &InventoryBaseline, after: &InventoryBaseline) -> Self {
        let mut changes = Self::default();
        for key in before.items.keys() {
            let equipped = before.equipped.contains(key);
            if (!after.items.contains_key(key) || equipped != after.equipped.contains(key))
                && let Some(obj) = live.item_world_ids.get(key)
            {
                changes.removed[equipped as usize].insert(obj.index as i32);
            }
        }
        changes
    }

    pub(super) fn apply(
        self,
        world: &mut World,
        live: &LiveDispatchers,
        owner: ObjectId,
        inv: &FullInventory,
        before: &InventoryBaseline,
    ) {
        for (equipped, prop, items) in [
            (false, "InventoryItems", &inv.inv.items),
            (true, "EquippedItems", &inv.inv.equipped),
        ] {
            let removed = &self.removed[equipped as usize];
            let added: Vec<_> = items
                .iter()
                .filter(|it| !before.items.contains_key(&it.id) || before.equipped.contains(&it.id) != equipped)
                .filter_map(|it| live.item_world_ids.get(&it.id))
                .filter(|&&id| world.objects().is_active(id))
                .map(|id| id.index as i32)
                .collect();
            if !removed.is_empty() || !added.is_empty() {
                patch(world, owner, prop, removed, &added);
            }
        }
    }
}

fn patch(world: &mut World, owner: ObjectId, prop: &str, removed: &HashSet<i32>, added: &[i32]) {
    let store = world.objects();
    let mut value = vec![0; 4];
    let mut count = 0i32;
    let mut present = HashSet::new();
    if let Some(p) = store.find_property(owner, world.names(), prop, 0) {
        // Validate the whole array before touching it. Copy retained records
        // verbatim, including numbered FNames that a string round trip loses.
        let Some(refs) = store.get_obj_ref_array(owner, world.names(), prop) else {
            return;
        };
        let bytes = store.property_bytes(&p);
        let mut pos = 4;
        for r in refs {
            let start = pos;
            pos += match r {
                SavedObjRef::Path(_) => 12,
                SavedObjRef::Index(_) if bytes[pos..pos + 4] == (-1i32).to_le_bytes() => 4,
                SavedObjRef::Index(_) => 8,
            };
            if let SavedObjRef::Index(i) = r {
                if removed.contains(&i) {
                    continue;
                }
                present.insert(i);
            }
            value.extend_from_slice(&bytes[start..pos]);
            count += 1;
        }
    }
    for &id in added {
        if present.insert(id) {
            value.extend_from_slice(&0i32.to_le_bytes());
            value.extend_from_slice(&id.to_le_bytes());
            count += 1;
        }
    }
    value[..4].copy_from_slice(&count.to_le_bytes());
    let name = world.names_mut().intern(prop);
    let ty = world.names_mut().intern("ArrayProperty");
    let tag = Tag::Array(world.names_mut().intern("ObjectProperty"));
    world.objects_mut().set_property(
        owner,
        Property {
            name,
            ty,
            index: 0,
            size: value.len() as i32,
            tag,
            value,
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::live_world_sync::flush_live_mutations_to_world;
    use ark_gameplay::inventory::{ContainerSpoilPreset, PrimalItem};

    #[test]
    fn transfer_both_ways_then_equip_and_consume_keeps_one_ordered_link() {
        let mut w = World::new();
        let mut live = LiveDispatchers::new();
        let bag = w.spawn_actor("PrimalInventoryBP_Player_C", [0.; 6]);
        let bin = w.spawn_actor("PrimalInventoryBP_Container_C", [0.; 6]);
        let inventory = || FullInventory::new(20, 1000., ContainerSpoilPreset::PlayerOrGround);
        live.inventory_world_ids.insert(1, bag);
        live.inventories.insert(1, inventory());
        live.container_inventories.insert(bin, inventory());
        let recipe = w.spawn_actor("EngramEntry_C", [0.; 6]).index as i32;
        patch(&mut w, bag, "InventoryItems", &HashSet::new(), &[recipe]);
        for id in [7, 3] {
            live.inventories
                .get_mut(&1)
                .unwrap()
                .inv
                .items
                .push(PrimalItem::resource(id, "PrimalItemResource_Stone_C", 1, 100, 0.5));
        }
        flush_live_mutations_to_world(&mut w, &mut live);
        let moved = live.item_world_ids[&7].index as i32;
        let kept = live.item_world_ids[&3].index as i32;
        let check = |w: &World, owner, prop, expected: &[i32]| {
            let refs = w
                .objects()
                .get_obj_ref_array(owner, w.names(), prop)
                .unwrap_or_default();
            assert_eq!(
                refs,
                expected.iter().copied().map(SavedObjRef::Index).collect::<Vec<_>>()
            );
        };
        check(&w, bag, "InventoryItems", &[recipe, moved, kept]);
        let stack = live.inventories.get_mut(&1).unwrap().inv.items.remove(0);
        live.container_inventories.get_mut(&bin).unwrap().inv.items.push(stack);
        for _ in 0..2 {
            flush_live_mutations_to_world(&mut w, &mut live);
            check(&w, bag, "InventoryItems", &[recipe, kept]);
            check(&w, bin, "InventoryItems", &[moved]);
        }
        let stack = live.container_inventories.get_mut(&bin).unwrap().inv.items.remove(0);
        live.inventories.get_mut(&1).unwrap().inv.items.push(stack);
        flush_live_mutations_to_world(&mut w, &mut live);
        check(&w, bag, "InventoryItems", &[recipe, kept, moved]);
        check(&w, bin, "InventoryItems", &[]);
        let inv = &mut live.inventories.get_mut(&1).unwrap().inv;
        inv.equipped.push(inv.items.pop().unwrap());
        flush_live_mutations_to_world(&mut w, &mut live);
        check(&w, bag, "InventoryItems", &[recipe, kept]);
        check(&w, bag, "EquippedItems", &[moved]);
        live.inventories.get_mut(&1).unwrap().inv.equipped.clear();
        flush_live_mutations_to_world(&mut w, &mut live);
        check(&w, bag, "EquippedItems", &[]);
        check(&w, bag, "InventoryItems", &[recipe, kept]);
    }
}

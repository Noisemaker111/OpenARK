//! A controller has one reliable stream. Keep each inventory response together,
//! including learned recipes, even when it spans many replication ticks.
use super::{ItemNetInfo, NetworkGuid, NetworkRuntime, PropValue};
use ark_world::{ObjectId, SavedObjRef, World};
use std::collections::{HashMap, VecDeque};

// UPrimalInventoryComponent::ServerRequestItems (Windows 0x75ea9c,
// 0x75ebee) walks EquippedItems or InventoryItems, including engrams
// interleaved with bag items. Save object indices are not inventory slots.
pub(crate) fn order_snapshot(world: &World, owner: ObjectId, equipped: bool, items: &mut [ItemNetInfo]) {
    if items.len() < 2 {
        return;
    }
    let property = if equipped { "EquippedItems" } else { "InventoryItems" };
    let store = world.objects();
    let Some(refs) = store.get_obj_ref_array(owner, world.names(), property) else { return };
    let ids = refs.into_iter().filter_map(|r| {
        let SavedObjRef::Index(idx) = r else { return None };
        let id = store.resolve_save_index(idx)?;
        store.get_item_net_id(id, world.names())
    });
    order_current_items(items, ids);
}

fn order_current_items(items: &mut [ItemNetInfo], saved: impl Iterator<Item = (u32, u32)>) {
    // The live inventory decides membership. Deleted entries stay absent and
    // newly acquired items keep their insertion order after surviving entries.
    let mut rank = HashMap::new();
    for (i, id) in saved.enumerate() {
        rank.entry(id).or_insert(i);
    }
    items.sort_by_key(|it| rank.get(&(it.item_id1, it.item_id2)).copied().unwrap_or(usize::MAX));
}

#[test]
fn snapshot_preserves_interleaved_recipes_without_restoring_removed_items() {
    let mut items = [5, 7, 6, 3, 2].map(|id| ItemNetInfo {
        item_id1: 42, item_id2: id, is_engram: id <= 3, ..Default::default()
    });
    order_current_items(&mut items, [3, 4, 5, 2, 3].into_iter().map(|id| (42, id)));
    assert_eq!(items.map(|it| it.item_id2), [3, 5, 2, 7, 6]);
}

pub(crate) struct Snapshot {
    inventory: NetworkGuid,
    equipped: bool,
    first_spawn: bool,
    started: bool,
    items: VecDeque<ItemNetInfo>,
    finished: bool,
    bindings: VecDeque<(u32, u32, i32)>,
}

impl NetworkRuntime {
    pub fn inventory_snapshot_pending(&self, cid: u32) -> bool {
        self.inventory_snapshots.contains_key(&cid)
    }

    pub(crate) fn queue_inventory_snapshot(
        &mut self,
        cid: u32,
        inventory: NetworkGuid,
        items: Vec<ItemNetInfo>,
        equipped: bool,
        first_spawn: bool,
    ) {
        let queue = self.inventory_snapshots.entry(cid).or_default();
        queue.push_back(Snapshot {
            inventory,
            equipped,
            first_spawn,
            started: false,
            items: items.into(),
            finished: false,
            bindings: VecDeque::new(),
        });
        // Small responses still go out immediately. A new request behind a
        // paced response cannot consume another tick's budget or replace it.
        if queue.len() == 1 {
            self.advance_inventory(cid);
        }
    }

    pub fn pump_inventory_snapshots(&mut self) {
        for cid in self.inventory_snapshots.keys().copied().collect::<Vec<_>>() {
            self.advance_inventory(cid);
        }
    }

    fn advance_inventory(&mut self, cid: u32) {
        let Some(g) = self.player_guids.get(&cid).copied() else {
            self.inventory_snapshots.remove(&cid);
            return;
        };
        let net = &mut self.udp.net;
        let queue = self.inventory_snapshots.get_mut(&cid).unwrap();
        // Leave space for gameplay traffic in UE 4.5's 256-bunch window.
        for _ in 0..24 {
            let Some(s) = queue.front_mut() else { break };
            let actor = if s.finished { g.character } else { g.player_controller };
            if net.reliable_in_flight_for_actor(cid, actor) >= 120 {
                break;
            }
            // Commit each step only after the channel accepted the message.
            let inv = s.inventory;
            if !s.started || (s.items.is_empty() && !s.finished) {
                let name = if s.started {
                    "ClientFinishedReceivingActorItems"
                } else {
                    "ClientStartReceivingActorItems"
                };
                if net
                    .send_client_rpc(cid, actor, name, &[PropValue::Object(inv), PropValue::Bool(s.equipped)])
                    .is_err()
                {
                    break;
                }
                s.finished = s.started;
                s.started = true;
            } else if let Some(item) = s.items.front() {
                if net
                    .send_client_add_actor_item(cid, actor, inv, item.clone(), s.equipped, s.first_spawn)
                    .is_err()
                {
                    break;
                }
                // Initial replication already carries the 1-based slot on each
                // item. Later refreshes rebind after finish using 0-based slots.
                if !s.first_spawn && !s.equipped && (1..=10).contains(&item.slot_index) {
                    s.bindings
                        .push_back((item.item_id1, item.item_id2, item.slot_index - 1));
                }
                s.items.pop_front();
            } else if let Some(&(lo, hi, slot)) = s.bindings.front() {
                if net
                    .send_net_add_item_to_slot(cid, actor, inv, lo, hi, slot, true)
                    .is_err()
                {
                    break;
                }
                s.bindings.pop_front();
            }
            if s.finished && s.bindings.is_empty() {
                queue.pop_front();
            }
        }
        if queue.is_empty() {
            self.inventory_snapshots.remove(&cid);
        }
    }
}

#[test]
fn incomplete_item_frame_yields_only_a_validated_prefix() {
    use ark_server_net::netguid::{NetGuidCache, PackageMapClient};
    let (_, cache) = super::build_player_controller_net_class();
    let item = ItemNetInfo {
        item_archetype: NetworkGuid(91),
        item_id1: 50,
        item_id2: 999,
        item_quantity: 4,
        slot_index: 2,
        custom_item_id: 3,
        creation_time: 123.5,
        custom_item_name: "a very long custom name that runs past the trace snippet".into(),
        ..Default::default()
    };
    let (_, encoded) = cache
        .encode_rpc(
            "ClientAddActorItem",
            &[
                PropValue::Object(NetworkGuid(84)),
                PropValue::ItemNetInfo(Box::new(item)),
                PropValue::Bool(false),
                PropValue::Bool(true),
            ],
            &mut PackageMapClient::new(),
            &NetGuidCache::new(),
        )
        .unwrap();
    let n = encoded.as_bytes().len();
    let snippet = &encoded.as_bytes()[..48];
    let (owner, prefix) = cache.inspect_item_prefix(snippet, n).unwrap();
    assert_eq!(owner, NetworkGuid(84));
    assert_eq!((prefix.item_id1, prefix.item_id2, prefix.item_quantity), (50, 999, 4));
    assert_eq!(
        (prefix.slot_index, prefix.custom_item_id, prefix.creation_time),
        (2, 3, 123.5)
    );
    assert!(cache.inspect_item_prefix(snippet, n + 1).is_none());
    assert!(cache.inspect_item_prefix(&snippet[..12], n).is_none());
    let mut wrong = snippet.to_vec();
    wrong[0] ^= 1;
    assert!(cache.inspect_item_prefix(&wrong, n).is_none());
}

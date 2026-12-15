//! Typed server inventory RPC dispatcher (Stage 88.42 Track 2).
//!
//! Maps every stock inventory/craft/equip/drop/repair/folder/remote-transfer `Server*` RPC
//! (`AShooterPlayerController` + `UPrimalInventoryComponent`, verified in
//! `openark-engine/decompile/server/index.tsv`) onto [`ark_gameplay::inventory_ops`]
//! operations and returns typed [`InventoryClientEvent`] deltas (`ClientAddActorItem` /
//! `ClientRemoveActorItem`-style updates) for the net layer to replicate:
//!
//! | Stock RPC | Dispatcher op |
//! |---|
//! | `ServerTransferToRemoteInventory` / `...From...` | `TransferToRemote` / `TransferFromRemote` |
//! | `ServerTransferAll{To,From}RemoteInventory` | `TransferAllToRemote` / `TransferAllFromRemote` |
//! | `ServerDropFromRemoteInventory`, `ServerRequestDropAllItems`, `ServerRequestRemoteDropAllItems` | `DropItem` / `DropAll` (+ remote flag) |
//! | `ServerSplitItemStack` | `SplitItemStack` |
//! | `ServerMergeItemStack` / `ServerForceMergeItemStack` | `MergeItemStack` / `ForceMergeItemStack` |
//! | `ServerEquipPawnItem` / `ServerEquipToRemoteInventory` / `ServerRemovePawnItem` | `EquipItem` / `UnequipItem` |
//! | `ServerAddItemToSlot` / `ServerRemoveItemFromSlot` | `SetHotbarSlot` / `ClearHotbarSlot` |
//! | `ServerCraftItem` / `ServerInventoryClearCraftQueue` | `CraftItem` / `ClearCraftQueue` |
//! | `ServerRepairItem` | `RepairItem` |
//! | `ServerUseInventoryItem` / `ServerRequestInventoryUseItem`, `ServerGrindItemInRemoteInventory` | `UseItem` / `GrindItem` |
//! | `ServerAddItemToCustomFolder` / `ServerDeleteCustomFolder` / `ServerDeleteItemFromCustomFolder` | `CreateFolder` / `DeleteFolder` / `AssignFolder` / `RemoveFromFolder` |
//! | `ServerViewRemoteInventory` / `ServerCloseRemoteInventory` (`ServerActorView/CloseRemoteInventory`) | `ViewRemoteInventory` / `CloseRemoteInventory` |
//! | `ServerRequestRemoveItemSkin` | `ApplySkin` / `RemoveSkin` |

use std::collections::HashSet;

use ark_gameplay::inventory::{CraftingRequirement, ItemId};
use ark_gameplay::inventory_ops::{
    ArmorSlot, CraftOutcome, DroppedBag, FullInventory, FullRecipe, InvOpError,
};

/// Every stock inventory `Server*` RPC this dispatcher handles, as a typed payload.
#[derive(Clone, Debug, PartialEq)]
pub enum InventoryServerRpc {
    TransferToRemote { item_id: ItemId, quantity: u32 },
    TransferFromRemote { item_id: ItemId, quantity: u32 },
    TransferAllToRemote { include: Vec<String>, exclude: Vec<String> },
    TransferAllFromRemote { include: Vec<String>, exclude: Vec<String> },
    DropItem { item_id: ItemId },
    /// `remote = true` drops another inventory's items (`ServerRequestRemoteDropAllItems`);
    /// the dispatcher swaps player/remote roles for this op.
    DropAll { filter: Option<String>, remote: bool },
    SplitItemStack { item_id: ItemId, amount: i32 },
    MergeItemStack { item_id: ItemId },
    ForceMergeItemStack { src: ItemId, dst: ItemId },
    EquipItem { item_id: ItemId },
    EquipArmor { item_id: ItemId, slot: ArmorSlot },
    UnequipItem { item_id: ItemId },
    SetHotbarSlot { slot: usize, item_id: ItemId },
    ClearHotbarSlot { slot: usize },
    CraftItem { recipe_index: usize, count: u32 },
    ClearCraftQueue,
    RepairItem { item_id: ItemId, requirements: Vec<CraftingRequirement> },
    UseItem { item_id: ItemId },
    GrindItem { item_id: ItemId },
    CreateFolder { name: String },
    DeleteFolder { name: String },
    AssignFolder { item_id: ItemId, folder: String },
    RemoveFromFolder { item_id: ItemId },
    ApplySkin { item_id: ItemId, skin_class: String },
    RemoveSkin { item_id: ItemId },
    ViewRemoteInventory,
    CloseRemoteInventory,
}

/// Typed client deltas returned by [`InventoryRpcDispatcher::dispatch`].
#[derive(Clone, Debug, PartialEq)]
pub enum InventoryClientEvent {
    ItemAdded { id: ItemId, class: String, quantity: u32 },
    ItemRemoved { id: ItemId },
    ItemQuantityUpdated { id: ItemId, quantity: u32 },
    CraftQueueUpdated { entries: usize },
    CraftCompleted { instant: bool },
    EquipmentChanged { item_id: ItemId },
    HotbarChanged { slot: usize, item_id: Option<ItemId> },
    DroppedBagSpawned { life_secs: f32, item_count: u32 },
    ItemRepaired { id: ItemId },
    ItemUsed { id: ItemId },
    ItemGround { id: ItemId, quantity: u32 },
    FolderChanged { name: String },
    SkinChanged { id: ItemId, skin: Option<String> },
    RemoteInventoryOpened,
    RemoteInventoryClosed,
    Transferred { item_id: ItemId, quantity: u32, to_remote: bool },
}

/// Dispatcher state: the recipe registry plus the crafter's learned engrams / skill.
#[derive(Clone, Debug, Default)]
pub struct InventoryRpcDispatcher {
    pub recipes: Vec<FullRecipe>,
    pub learned_engrams: HashSet<i32>,
    pub crafting_skill_display: f32,
    pub crafting_speed_display: f32,
    pub use_craft_queue: bool,
    pub power_active: bool,
}

impl InventoryRpcDispatcher {
    pub fn new() -> Self {
        Self {
            crafting_skill_display: 1.0,
            crafting_speed_display: 1.0,
            use_craft_queue: true,
            power_active: true,
            ..Self::default()
        }
    }

    fn qty(inv: &FullInventory, id: ItemId) -> u32 {
        inv.find_item(id).map_or(0, |i| i.quantity)
    }

    fn bag_event(bag: &DroppedBag) -> InventoryClientEvent {
        InventoryClientEvent::DroppedBagSpawned {
            life_secs: bag.life_secs,
            item_count: bag.item_count,
        }
    }

    /// Dispatches one stock `Server*` RPC against `player` (plus `remote` where the op is a
    /// remote-container op). Ops that need a remote inventory return
    /// [`InvOpError::PermissionDenied`] when `remote` is `None`.
    pub fn dispatch(
        &mut self,
        player: &mut FullInventory,
        remote: Option<&mut FullInventory>,
        rpc: &InventoryServerRpc,
    ) -> Result<Vec<InventoryClientEvent>, InvOpError> {
        match rpc {
            InventoryServerRpc::TransferToRemote { item_id, quantity } => {
                let remote = remote.ok_or(InvOpError::PermissionDenied)?;
                let moved = player.transfer_quantity_to(remote, *item_id, *quantity)?;
                Ok(vec![
                    InventoryClientEvent::Transferred {
                        item_id: *item_id,
                        quantity: moved,
                        to_remote: true,
                    },
                    InventoryClientEvent::ItemQuantityUpdated {
                        id: *item_id,
                        quantity: Self::qty(player, *item_id),
                    },
                ])
            }
            InventoryServerRpc::TransferFromRemote { item_id, quantity } => {
                let remote = remote.ok_or(InvOpError::PermissionDenied)?;
                let moved = remote.transfer_quantity_to(player, *item_id, *quantity)?;
                Ok(vec![
                    InventoryClientEvent::Transferred {
                        item_id: *item_id,
                        quantity: moved,
                        to_remote: false,
                    },
                    InventoryClientEvent::ItemQuantityUpdated {
                        id: *item_id,
                        quantity: Self::qty(player, *item_id),
                    },
                ])
            }
            InventoryServerRpc::TransferAllToRemote { include, exclude } => {
                let remote = remote.ok_or(InvOpError::PermissionDenied)?;
                let inc: Vec<&str> = include.iter().map(String::as_str).collect();
                let exc: Vec<&str> = exclude.iter().map(String::as_str).collect();
                let moved = player.transfer_all_to(remote, &inc, &exc)?;
                Ok(vec![InventoryClientEvent::Transferred {
                    item_id: 0,
                    quantity: moved,
                    to_remote: true,
                }])
            }
            InventoryServerRpc::TransferAllFromRemote { include, exclude } => {
                let remote = remote.ok_or(InvOpError::PermissionDenied)?;
                let inc: Vec<&str> = include.iter().map(String::as_str).collect();
                let exc: Vec<&str> = exclude.iter().map(String::as_str).collect();
                let moved = remote.transfer_all_to(player, &inc, &exc)?;
                Ok(vec![InventoryClientEvent::Transferred {
                    item_id: 0,
                    quantity: moved,
                    to_remote: false,
                }])
            }
            InventoryServerRpc::DropItem { item_id } => {
                let bag = player.drop_item(*item_id)?;
                Ok(vec![
                    InventoryClientEvent::ItemRemoved { id: *item_id },
                    Self::bag_event(&bag),
                ])
            }
            InventoryServerRpc::DropAll { filter, remote: drop_remote } => {
                let filter_ref = filter.as_deref();
                let bag = if *drop_remote {
                    let remote = remote.ok_or(InvOpError::PermissionDenied)?;
                    remote.drop_all(filter_ref)
                } else {
                    player.drop_all(filter_ref)
                };
                Ok(vec![Self::bag_event(&bag)])
            }
            InventoryServerRpc::SplitItemStack { item_id, amount } => {
                let new_id = player.split_stack(*item_id, *amount)?;
                Ok(vec![
                    InventoryClientEvent::ItemQuantityUpdated {
                        id: *item_id,
                        quantity: Self::qty(player, *item_id),
                    },
                    InventoryClientEvent::ItemAdded {
                        id: new_id,
                        class: player
                            .find_item(new_id)
                            .map_or_else(String::new, |i| i.class_name.clone()),
                        quantity: Self::qty(player, new_id),
                    },
                ])
            }
            InventoryServerRpc::MergeItemStack { item_id } => {
                let moved = player.auto_merge(*item_id)?;
                Ok(vec![
                    InventoryClientEvent::ItemQuantityUpdated {
                        id: *item_id,
                        quantity: Self::qty(player, *item_id),
                    },
                    InventoryClientEvent::Transferred {
                        item_id: *item_id,
                        quantity: moved,
                        to_remote: false,
                    },
                ])
            }
            InventoryServerRpc::ForceMergeItemStack { src, dst } => {
                let moved = player.merge_stacks(*src, *dst)?;
                Ok(vec![
                    InventoryClientEvent::ItemQuantityUpdated {
                        id: *dst,
                        quantity: Self::qty(player, *dst),
                    },
                    InventoryClientEvent::ItemQuantityUpdated {
                        id: *src,
                        quantity: Self::qty(player, *src),
                    },
                    InventoryClientEvent::Transferred {
                        item_id: *src,
                        quantity: moved,
                        to_remote: false,
                    },
                ])
            }
            InventoryServerRpc::EquipItem { item_id } => {
                // Stock ServerEquipPawnItem resolves the item's own slot; route by equip_slot.
                let slot = player
                    .find_item(*item_id)
                    .and_then(|i| i.equip_slot)
                    .ok_or(InvOpError::ItemNotEquippable(*item_id))?;
                let armor_slot = ArmorSlot::ALL
                    .into_iter()
                    .find(|s| s.equipment_slot() == slot)
                    .ok_or(InvOpError::ItemNotEquippable(*item_id))?;
                player.equip_armor(*item_id, armor_slot)?;
                Ok(vec![InventoryClientEvent::EquipmentChanged { item_id: *item_id }])
            }
            InventoryServerRpc::EquipArmor { item_id, slot } => {
                player.equip_armor(*item_id, *slot)?;
                Ok(vec![InventoryClientEvent::EquipmentChanged { item_id: *item_id }])
            }
            InventoryServerRpc::UnequipItem { item_id } => {
                if !player.remove_equipped(*item_id) {
                    return Err(InvOpError::ItemNotEquippable(*item_id));
                }
                Ok(vec![InventoryClientEvent::EquipmentChanged { item_id: *item_id }])
            }
            InventoryServerRpc::SetHotbarSlot { slot, item_id } => {
                player.set_hotbar(*slot, *item_id)?;
                Ok(vec![InventoryClientEvent::HotbarChanged {
                    slot: *slot,
                    item_id: Some(*item_id),
                }])
            }
            InventoryServerRpc::ClearHotbarSlot { slot } => {
                player.clear_hotbar(*slot)?;
                Ok(vec![InventoryClientEvent::HotbarChanged {
                    slot: *slot,
                    item_id: None,
                }])
            }
            InventoryServerRpc::CraftItem { recipe_index, count } => {
                let full = self
                    .recipes
                    .get(*recipe_index)
                    .cloned()
                    .ok_or(InvOpError::InvalidAmount)?;
                let outcome = match remote {
                    Some(r) => player.queue_craft_full(
                        Some(r),
                        &full,
                        *count,
                        &self.learned_engrams,
                        self.power_active,
                        self.use_craft_queue,
                    )?,
                    None => player.queue_craft_full(
                        None,
                        &full,
                        *count,
                        &self.learned_engrams,
                        self.power_active,
                        self.use_craft_queue,
                    )?,
                };
                Ok(vec![
                    InventoryClientEvent::CraftQueueUpdated {
                        entries: player.inv.craft_queue.len(),
                    },
                    InventoryClientEvent::CraftCompleted {
                        instant: outcome == CraftOutcome::Instant,
                    },
                ])
            }
            InventoryServerRpc::ClearCraftQueue => {
                player.cancel_all_crafts();
                Ok(vec![InventoryClientEvent::CraftQueueUpdated { entries: 0 }])
            }
            InventoryServerRpc::RepairItem { item_id, requirements } => {
                player.repair_item(*item_id, requirements)?;
                Ok(vec![InventoryClientEvent::ItemRepaired { id: *item_id }])
            }
            InventoryServerRpc::UseItem { item_id } => {
                player.use_item(*item_id)?;
                Ok(vec![
                    InventoryClientEvent::ItemUsed { id: *item_id },
                    InventoryClientEvent::ItemQuantityUpdated {
                        id: *item_id,
                        quantity: Self::qty(player, *item_id),
                    },
                ])
            }
            InventoryServerRpc::GrindItem { item_id } => {
                let qty = player.grind_item(*item_id)?;
                Ok(vec![InventoryClientEvent::ItemGround {
                    id: *item_id,
                    quantity: qty,
                }])
            }
            InventoryServerRpc::CreateFolder { name } => {
                player.create_folder(name.clone())?;
                Ok(vec![InventoryClientEvent::FolderChanged { name: name.clone() }])
            }
            InventoryServerRpc::DeleteFolder { name } => {
                player.delete_folder(name)?;
                Ok(vec![InventoryClientEvent::FolderChanged { name: name.clone() }])
            }
            InventoryServerRpc::AssignFolder { item_id, folder } => {
                player.assign_to_folder(*item_id, folder)?;
                Ok(vec![InventoryClientEvent::FolderChanged { name: folder.clone() }])
            }
            InventoryServerRpc::RemoveFromFolder { item_id } => {
                let folder = player.folder_of(*item_id).unwrap_or("").to_string();
                player.remove_from_folder(*item_id);
                Ok(vec![InventoryClientEvent::FolderChanged { name: folder }])
            }
            InventoryServerRpc::ApplySkin { item_id, skin_class } => {
                player.apply_skin(*item_id, skin_class.clone())?;
                Ok(vec![InventoryClientEvent::SkinChanged {
                    id: *item_id,
                    skin: Some(skin_class.clone()),
                }])
            }
            InventoryServerRpc::RemoveSkin { item_id } => {
                let skin = player.remove_skin(*item_id);
                Ok(vec![InventoryClientEvent::SkinChanged { id: *item_id, skin }])
            }
            InventoryServerRpc::ViewRemoteInventory => {
                if remote.is_none() {
                    return Err(InvOpError::PermissionDenied);
                }
                Ok(vec![InventoryClientEvent::RemoteInventoryOpened])
            }
            InventoryServerRpc::CloseRemoteInventory => Ok(vec![InventoryClientEvent::RemoteInventoryClosed]),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ark_gameplay::inventory::{ContainerSpoilPreset, CraftingRecipe, CraftingRequirement, PrimalItem};

    fn player_with() -> FullInventory {
        let mut inv = FullInventory::new(20, 500.0, ContainerSpoilPreset::PlayerOrGround);
        inv.inv.add_item(PrimalItem::resource(0, "Thatch_C", 50, 100, 0.1), 1.0);
        inv
    }

    fn hatchet_recipe() -> FullRecipe {
        FullRecipe {
            recipe: CraftingRecipe {
                output_class: "StoneHatchet_C".into(),
                output_quantity: 1,
                output_max_stack: 1,
                output_weight: 1.0,
                craft_time_secs: 2.0,
                crafting_xp: 4.0,
                requires_active_fuel: false,
                requirements: vec![CraftingRequirement {
                    item_class: "Thatch_C".into(),
                    quantity: 3,
                }],
            },
            blueprint_class: None,
            engram_index: Some(7),
            station: ark_gameplay::inventory_ops::StationKind::Inventory,
            requires_power: false,
            auto_craft: false,
        }
    }

    #[test]
    fn rpc_split_dispatch_returns_added_delta() {
        let mut player = player_with();
        let id = player.inv.items[0].id;
        let mut d = InventoryRpcDispatcher::new();
        let events = d
            .dispatch(
                &mut player,
                None,
                &InventoryServerRpc::SplitItemStack { item_id: id, amount: 0 },
            )
            .unwrap();
        assert!(events.iter().any(|e| matches!(e, InventoryClientEvent::ItemAdded { .. })));
        assert_eq!(player.inv.items.len(), 2);
    }

    #[test]
    fn rpc_remote_transfer_requires_remote() {
        let mut player = player_with();
        let id = player.inv.items[0].id;
        let mut d = InventoryRpcDispatcher::new();
        let err = d.dispatch(
            &mut player,
            None,
            &InventoryServerRpc::TransferToRemote { item_id: id, quantity: 10 },
        );
        assert_eq!(err, Err(InvOpError::PermissionDenied));
    }

    #[test]
    fn rpc_craft_round_trip() {
        let mut player = player_with();
        let mut d = InventoryRpcDispatcher::new();
        d.learned_engrams.insert(7);
        d.recipes.push(hatchet_recipe());
        let events = d
            .dispatch(&mut player, None, &InventoryServerRpc::CraftItem { recipe_index: 0, count: 1 })
            .unwrap();
        assert!(events.iter().any(|e| matches!(e, InventoryClientEvent::CraftQueueUpdated { entries: 1 })));
        let (done, _xp) = player.tick_crafting(2.0, 1.0);
        assert_eq!(done, 1);
        assert!(player.inv.items.iter().any(|i| i.class_name == "StoneHatchet_C"));
    }

    #[test]
    fn rpc_unlearned_engram_refused() {
        let mut player = player_with();
        let mut d = InventoryRpcDispatcher::new();
        d.recipes.push(hatchet_recipe());
        let err = d.dispatch(&mut player, None, &InventoryServerRpc::CraftItem { recipe_index: 0, count: 1 });
        assert_eq!(err, Err(InvOpError::EngramRequired(7)));
    }

    #[test]
    fn rpc_drop_all_bag_event() {
        let mut player = player_with();
        let mut d = InventoryRpcDispatcher::new();
        let events = d
            .dispatch(
                &mut player,
                None,
                &InventoryServerRpc::DropAll { filter: None, remote: false },
            )
            .unwrap();
        assert_eq!(
            events,
            vec![InventoryClientEvent::DroppedBagSpawned { life_secs: 1800.0, item_count: 50 }]
        );
        assert!(player.inv.items.is_empty());
    }

    #[test]
    fn rpc_folder_round_trip() {
        let mut player = player_with();
        let id = player.inv.items[0].id;
        let mut d = InventoryRpcDispatcher::new();
        d.dispatch(&mut player, None, &InventoryServerRpc::CreateFolder { name: "Base".into() })
            .unwrap();
        d.dispatch(
            &mut player,
            None,
            &InventoryServerRpc::AssignFolder { item_id: id, folder: "Base".into() },
        )
        .unwrap();
        assert_eq!(player.folder_items("Base"), vec![id]);
    }
}

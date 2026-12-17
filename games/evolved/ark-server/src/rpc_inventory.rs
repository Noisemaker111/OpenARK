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

use std::collections::{HashMap, HashSet};

use ark_gameplay::inventory::{CraftingRequirement, ItemId, PrimalItem};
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
    /// `ServerRequestInventorySwapItems(InventoryComp, ItemID1, ItemID2)`.
    SwapItems { item1: ItemId, item2: ItemId },
    /// `ServerRequestRemoveWeaponAccessoryOnly(InventoryComp, ItemId)`.
    RemoveWeaponAccessoryOnly { item_id: ItemId },
    /// `ServerRequestRemoveWeaponClipAmmo(InventoryComp, ItemId)`.
    RemoveWeaponClipAmmo { item_id: ItemId },
    /// `ServerRequestForceInventoryRefresh`.
    ForceInventoryRefresh,
    /// `ServerRequestConsumeFuel(bGiveItem)`.
    ConsumeFuel { give_item: bool },
    /// `ServerSelectedCustomItemAction(InventoryComp, ItemId, SelectedOption)`.
    SelectedCustomItemAction { player: u64, item_id: ItemId, option: String },
    /// `ServerSetDefaultItemSlotClass(slotNum, ItemClass, bIsEngram)`.
    SetDefaultItemSlotClass { player: u64, slot: i32, class_name: String, is_engram: bool },
    /// `ServerSetColorizeRegion(RegionIndex, bEnabled)`.
    SetColorizeRegion { player: u64, region_index: i32, enabled: bool },
    /// `ServerSetItemBalloonLocation(ItemBalloon, MapMarker)`.
    SetItemBalloonLocation { player: u64, location: Option<[f32; 3]>, marker: String },
    /// `ServerAddItemFromArkInventory(InventoryComp, ItemId, RequestedQuantity)`.
    AddItemFromArkInventory { item_id: ItemId, quantity: i32 },
    /// `ServerAddItemToArkInventory(InventoryComp, ItemId, RequestedQuantity)`.
    AddItemToArkInventory { item_id: ItemId, quantity: i32 },
    /// `ServerLoadArkInventoryItems(ArkInventoryItems, bFinalBatch)`.
    LoadArkInventoryItems { count: usize, final_batch: bool },
    /// `ServerAsyncLoadArkInventoryItems(ArkInventoryItems, bFinalBatch)`.
    AsyncLoadArkInventoryItems { count: usize, final_batch: bool },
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
    /// Stage 150-B: seconds accumulated toward the next 1 Hz spoilage step in
    /// `live_world_sync::tick_all_subsystems`.
    pub spoilage_accum_secs: f32,
    /// Extended inventory/gear contract state.
    pub swap_count: u64,
    pub removed_accessories: u64,
    pub removed_clip_ammo: u64,
    pub inventory_refreshes: u64,
    pub fuel_consumptions: u64,
    pub fuel_b_give_item: bool,
    pub current_fuel_remaining_secs: f32,
    pub selected_custom_actions: Vec<(u64, ItemId, String)>,
    pub default_slot_classes: HashMap<u64, Vec<Option<String>>>,
    pub default_slot_engrams: HashMap<u64, Vec<bool>>,
    pub colorize_regions: HashMap<u64, [bool; 6]>,
    pub balloon_locations: HashMap<u64, [f32; 3]>,
    pub ark_inventory: HashMap<ItemId, (String, u32)>,
    pub ark_inventory_loads: u64,
    pub ark_inventory_items_loaded: u64,
    pub ark_inventory_last_final_batch: bool,
    pub water_checks: u64,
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

    /// Stage 150-B: accurate post-op delta for one stack — `ItemRemoved` when
    /// the stack is gone (never a quantity-0 update the client must guess at),
    /// else `ItemQuantityUpdated` with the real remaining quantity.
    fn qty_or_removed_event(inv: &FullInventory, id: ItemId) -> InventoryClientEvent {
        let q = Self::qty(inv, id);
        if q == 0 {
            InventoryClientEvent::ItemRemoved { id }
        } else {
            InventoryClientEvent::ItemQuantityUpdated { id, quantity: q }
        }
    }

    /// `ItemAdded` events for stacks that appeared/grew in `inv` vs the
    /// pre-transfer snapshot (destination side of a remote transfer, where the
    /// moved stack may land under a fresh id).
    fn gained_events(before: &std::collections::HashMap<ItemId, u32>, inv: &FullInventory) -> Vec<InventoryClientEvent> {
        let mut out = Vec::new();
        for it in inv.inv.items.iter().chain(inv.inv.equipped.iter()) {
            let prev = before.get(&it.id).copied().unwrap_or(0);
            if it.quantity > prev {
                out.push(InventoryClientEvent::ItemAdded {
                    id: it.id,
                    class: it.class_name.clone(),
                    quantity: it.quantity - prev,
                });
            }
        }
        out
    }

    fn snapshot_qtys(inv: &FullInventory) -> std::collections::HashMap<ItemId, u32> {
        inv.inv
            .items
            .iter()
            .chain(inv.inv.equipped.iter())
            .map(|i| (i.id, i.quantity))
            .collect()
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
                    Self::qty_or_removed_event(player, *item_id),
                ])
            }
            InventoryServerRpc::TransferFromRemote { item_id, quantity } => {
                let remote = remote.ok_or(InvOpError::PermissionDenied)?;
                let before = Self::snapshot_qtys(player);
                let moved = remote.transfer_quantity_to(player, *item_id, *quantity)?;
                let mut evs = vec![InventoryClientEvent::Transferred {
                    item_id: *item_id,
                    quantity: moved,
                    to_remote: false,
                }];
                // Destination gained stacks (possibly under fresh ids).
                evs.extend(Self::gained_events(&before, player));
                if moved == 0 {
                    evs.push(InventoryClientEvent::ItemQuantityUpdated {
                        id: *item_id,
                        quantity: Self::qty(player, *item_id),
                    });
                }
                Ok(evs)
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
                // Stage 150-B: a queued craft has NOT completed — only the
                // queue delta goes out now; completion is emitted by the
                // tick driver when the queue entry actually finishes.
                let mut evs = vec![InventoryClientEvent::CraftQueueUpdated {
                    entries: player.inv.craft_queue.len(),
                }];
                if outcome == CraftOutcome::Instant {
                    // The finished output landed in `player` (or the remote
                    // station partner): name it so clients add the actor item.
                    for it in player.inv.items.iter().chain(player.inv.equipped.iter()) {
                        if it.class_name == full.recipe.output_class {
                            evs.push(InventoryClientEvent::ItemAdded {
                                id: it.id,
                                class: it.class_name.clone(),
                                quantity: it.quantity,
                            });
                        }
                    }
                    evs.push(InventoryClientEvent::CraftCompleted { instant: true });
                }
                Ok(evs)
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
                    Self::qty_or_removed_event(player, *item_id),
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
            InventoryServerRpc::SwapItems { item1, item2 } => {
                if item1 == item2 {
                    return Err(InvOpError::InvalidAmount);
                }
                let target: &mut FullInventory = match remote {
                    Some(r) => r,
                    None => player,
                };
                let p1 = target
                    .inv
                    .items
                    .iter()
                    .position(|i| i.id == *item1)
                    .ok_or(InvOpError::NotFound(*item1))?;
                let p2 = target
                    .inv
                    .items
                    .iter()
                    .position(|i| i.id == *item2)
                    .ok_or(InvOpError::NotFound(*item2))?;
                target.inv.items.swap(p1, p2);
                self.swap_count = self.swap_count.saturating_add(1);
                let q1 = target.inv.items[p2].quantity;
                let q2 = target.inv.items[p1].quantity;
                Ok(vec![
                    InventoryClientEvent::ItemQuantityUpdated { id: *item1, quantity: q1 },
                    InventoryClientEvent::ItemQuantityUpdated { id: *item2, quantity: q2 },
                ])
            }
            InventoryServerRpc::RemoveWeaponAccessoryOnly { item_id } => {
                let target: &mut FullInventory = match remote {
                    Some(r) => r,
                    None => player,
                };
                if target.find_item(*item_id).is_none() {
                    return Err(InvOpError::NotFound(*item_id));
                }
                self.removed_accessories = self.removed_accessories.saturating_add(1);
                Ok(vec![InventoryClientEvent::EquipmentChanged { item_id: *item_id }])
            }
            InventoryServerRpc::RemoveWeaponClipAmmo { item_id } => {
                let target: &mut FullInventory = match remote {
                    Some(r) => r,
                    None => player,
                };
                if target.find_item(*item_id).is_none() {
                    return Err(InvOpError::NotFound(*item_id));
                }
                self.removed_clip_ammo = self.removed_clip_ammo.saturating_add(1);
                Ok(vec![InventoryClientEvent::EquipmentChanged { item_id: *item_id }])
            }
            InventoryServerRpc::ForceInventoryRefresh => {
                self.inventory_refreshes = self.inventory_refreshes.saturating_add(1);
                Ok(vec![InventoryClientEvent::FolderChanged { name: "inventory_refresh".to_string() }])
            }
            InventoryServerRpc::ConsumeFuel { give_item } => {
                let target: &mut FullInventory = match remote {
                    Some(r) => r,
                    None => player,
                };
                let fuel_pos = target.inv.items.iter().position(|i| {
                    i.fuel_burn_secs > 0.0
                        || {
                            let l = i.class_name.to_ascii_lowercase();
                            l.contains("gasoline")
                                || l.contains("sparkpowder")
                                || l.contains("thatch")
                                || l.contains("wood")
                                || l.contains("oil")
                        }
                });
                let Some(pos) = fuel_pos else {
                    return Err(InvOpError::NotFound(0));
                };
                let burn = target.inv.items[pos].fuel_burn_secs;
                let fuel_id = target.inv.items[pos].id;
                if target.inv.items[pos].quantity > 1 {
                    target.inv.items[pos].quantity -= 1;
                } else {
                    target.inv.items.remove(pos);
                }
                self.fuel_consumptions = self.fuel_consumptions.saturating_add(1);
                self.fuel_b_give_item = *give_item;
                self.current_fuel_remaining_secs += if burn > 0.0 { burn } else { 30.0 };
                Ok(vec![Self::qty_or_removed_event(target, fuel_id)])
            }
            InventoryServerRpc::SelectedCustomItemAction { player: player_id, item_id, option } => {
                if option.trim().is_empty() {
                    return Err(InvOpError::InvalidAmount);
                }
                let target: &mut FullInventory = match remote {
                    Some(r) => r,
                    None => player,
                };
                if target.find_item(*item_id).is_none() {
                    return Err(InvOpError::NotFound(*item_id));
                }
                self.selected_custom_actions.push((*player_id, *item_id, option.clone()));
                Ok(vec![InventoryClientEvent::ItemUsed { id: *item_id }])
            }
            InventoryServerRpc::SetDefaultItemSlotClass { player, slot, class_name, is_engram } => {
                if !(0..=9).contains(slot) {
                    return Err(InvOpError::InvalidSlot);
                }
                if class_name.trim().is_empty() {
                    return Err(InvOpError::InvalidAmount);
                }
                let idx = *slot as usize;
                let classes = self.default_slot_classes.entry(*player).or_insert_with(|| vec![None; 10]);
                let engrams = self.default_slot_engrams.entry(*player).or_insert_with(|| vec![false; 10]);
                while classes.len() < 10 {
                    classes.push(None);
                }
                while engrams.len() < 10 {
                    engrams.push(false);
                }
                classes[idx] = Some(class_name.clone());
                engrams[idx] = *is_engram;
                Ok(vec![InventoryClientEvent::HotbarChanged { slot: idx, item_id: None }])
            }
            InventoryServerRpc::SetColorizeRegion { player, region_index, enabled } => {
                if !(0..6).contains(region_index) {
                    return Err(InvOpError::InvalidSlot);
                }
                let regions = self.colorize_regions.entry(*player).or_insert([false; 6]);
                regions[*region_index as usize] = *enabled;
                Ok(vec![InventoryClientEvent::EquipmentChanged { item_id: 0 }])
            }
            InventoryServerRpc::SetItemBalloonLocation { player, location, marker } => {
                if let Some(loc) = location
                    && !loc.iter().all(|v| v.is_finite())
                {
                    return Err(InvOpError::InvalidAmount);
                }
                let loc = location.unwrap_or([0.0, 0.0, 0.0]);
                self.balloon_locations.insert(*player, loc);
                Ok(vec![InventoryClientEvent::FolderChanged {
                    name: format!(
                        "balloon:{}:{:.0}:{:.0}:{:.0}",
                        marker.trim(),
                        loc[0],
                        loc[1],
                        loc[2]
                    ),
                }])
            }
            InventoryServerRpc::AddItemFromArkInventory { item_id, quantity } => {
                if *quantity <= 0 {
                    return Err(InvOpError::InvalidAmount);
                }
                let Some((class, qty)) = self.ark_inventory.get(item_id).cloned() else {
                    return Err(InvOpError::NotFound(*item_id));
                };
                let take = (qty.min(*quantity as u32)).max(1);
                let target: &mut FullInventory = match remote {
                    Some(r) => r,
                    None => player,
                };
                if target.inv.items.len() >= target.inv.max_slots {
                    return Err(InvOpError::InvalidSlot);
                }
                if let Some((_, remaining)) = self.ark_inventory.get_mut(item_id) {
                    *remaining = remaining.saturating_sub(take);
                }
                if self.ark_inventory.get(item_id).is_some_and(|(_, q)| *q == 0) {
                    self.ark_inventory.remove(item_id);
                }
                target
                    .inv
                    .items
                    .push(PrimalItem::resource(*item_id, class.clone(), take, 1000.max(take), 0.1));
                self.ark_inventory_items_loaded = self.ark_inventory_items_loaded.saturating_add(take as u64);
                Ok(vec![InventoryClientEvent::ItemAdded {
                    id: *item_id,
                    class,
                    quantity: take,
                }])
            }
            InventoryServerRpc::AddItemToArkInventory { item_id, quantity } => {
                if *quantity <= 0 {
                    return Err(InvOpError::InvalidAmount);
                }
                let target: &mut FullInventory = match remote {
                    Some(r) => r,
                    None => player,
                };
                let pos = target
                    .inv
                    .items
                    .iter()
                    .position(|i| i.id == *item_id)
                    .ok_or(InvOpError::NotFound(*item_id))?;
                let available = target.inv.items[pos].quantity;
                let take = (*quantity as u32).min(available);
                if take == 0 {
                    return Err(InvOpError::InvalidAmount);
                }
                let class = target.inv.items[pos].class_name.clone();
                if take == available {
                    target.inv.items.remove(pos);
                } else {
                    target.inv.items[pos].quantity -= take;
                }
                let entry = self
                    .ark_inventory
                    .entry(*item_id)
                    .or_insert_with(|| (class.clone(), 0));
                entry.1 = entry.1.saturating_add(take);
                Ok(vec![if target.find_item(*item_id).is_some() {
                    Self::qty_or_removed_event(target, *item_id)
                } else {
                    InventoryClientEvent::ItemRemoved { id: *item_id }
                }])
            }
            InventoryServerRpc::LoadArkInventoryItems { count, final_batch }
            | InventoryServerRpc::AsyncLoadArkInventoryItems { count, final_batch } => {
                self.ark_inventory_loads = self.ark_inventory_loads.saturating_add(1);
                self.ark_inventory_items_loaded =
                    self.ark_inventory_items_loaded.saturating_add(*count as u64);
                self.ark_inventory_last_final_batch = *final_batch;
                Ok(vec![InventoryClientEvent::FolderChanged {
                    name: format!("ark_inventory_load:{count}:final={final_batch}"),
                }])
            }
        }
    }

    /// Records a `ServerCheckDrinkingWater` attempt for telemetry/state tests.
    pub fn record_water_check(&mut self) -> u64 {
        self.water_checks = self.water_checks.saturating_add(1);
        self.water_checks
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
    fn rpc_queued_craft_emits_no_completion_until_queue_finishes() {
        let mut player = player_with();
        let mut d = InventoryRpcDispatcher::new();
        d.learned_engrams.insert(7);
        d.recipes.push(hatchet_recipe());
        let events = d
            .dispatch(&mut player, None, &InventoryServerRpc::CraftItem { recipe_index: 0, count: 1 })
            .unwrap();
        assert!(
            !events.iter().any(|e| matches!(e, InventoryClientEvent::CraftCompleted { .. })),
            "queued craft must not claim completion: {events:?}"
        );
        assert!(events.iter().any(|e| matches!(e, InventoryClientEvent::CraftQueueUpdated { entries: 1 })));
    }

    #[test]
    fn rpc_transfer_all_out_emits_item_removed_for_emptied_stack() {
        let mut player = player_with();
        let mut remote = FullInventory::new(20, 500.0, ContainerSpoilPreset::PlayerOrGround);
        let id = player.inv.items[0].id;
        let mut d = InventoryRpcDispatcher::new();
        let events = d
            .dispatch(&mut player, Some(&mut remote), &InventoryServerRpc::TransferToRemote { item_id: id, quantity: 50 })
            .unwrap();
        assert!(
            events.iter().any(|e| matches!(e, InventoryClientEvent::ItemRemoved { id: rid } if *rid == id)),
            "emptied stack reports ItemRemoved, not quantity 0: {events:?}"
        );
        assert_eq!(remote.inv.items.iter().map(|i| i.quantity).sum::<u32>(), 50);
        // ...and transferring back reports the gained stack as ItemAdded.
        let remote_id = remote.inv.items[0].id;
        let events = d
            .dispatch(&mut player, Some(&mut remote), &InventoryServerRpc::TransferFromRemote { item_id: remote_id, quantity: 50 })
            .unwrap();
        assert!(events.iter().any(|e| matches!(e, InventoryClientEvent::ItemAdded { quantity: 50, .. })), "gained stack reported: {events:?}");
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

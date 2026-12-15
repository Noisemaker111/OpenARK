//! Full stock `UPrimalInventoryComponent` / `AShooterPlayerController` inventory operations
//! (Stage 88.42 Track 2), verified against the decompiled server C++ in
//! `openark-engine/decompile/server/src/u/{UPrimalInventoryComponent,UPrimalItem}.c`:
//!
//! - `ServerSplitItemStack_Implementation` (`0x14077c600`): `param == 0` splits half
//!   (`ROUND(q*0.5 + q*0.5 - 0.5) >> 1`, i.e. `floor(q/2)`), `param > 0` splits exactly
//!   `param`. `FItemNetInfo.ItemQuantity` is actual-1 (`GetItemNetInfo`), so the new stack is
//!   `param` actual while the source loses `param` — quantity is conserved. The split piece's
//!   `ItemSkinTemplate` is cleared and its spoil timer is recalculated at the same fraction
//!   remaining (`RecalcSpoilingTime`).
//! - `ServerMergeItemStack_Implementation` (`0x14077cbf0`) / `ServerForceMergeItemStack_Implementation`
//!   (`0x14077d0b0`) + `UPrimalItem::CanStackWithItem` (`0x140816570`): same class,
//!   `GetMaxItemQuantity > 1`, neither blueprint, neither broken; moved is capped by destination
//!   space. A consumed source stack's skin respawns as its own item.
//! - `ServerEquipItem` (`0x140757bb0`): gated on `bCanEquipItems` and `CanEquipItem`; the item
//!   moves to the equipped set (stock `AddItem(..., bEquip=true)`), auto-swapping any occupant.
//! - `ServerCraftItem` (`0x1407798e0`) + `UPrimalItem::MeetBlueprintCraftingRequirements`:
//!   engram/blueprint validation (`bFreeCraftingMode` bypass), queue via `AddToCraftQueue`
//!   unless the blueprint is auto-craft; crafting-skill quality bonus capped at `0.05`
//!   (`Crafted_Implementation`, see [`crate::inventory::ItemStatInfo::apply_crafting_skill_bonus`]).
//! - `UPrimalItem::RepairItem` (`0x14080f640`) / `MeetRepairingRequirements` (`0x1407fb320`):
//!   cost per requirement is `ceil(base_qty * RepairResourceRequirementMultiplier * (1 - durability_pct))`
//!   (the decompile's `(int)ROUND(-0.5 - (f + f)) >> 1` negation trick); stock default multiplier
//!   is `0.5`. Stock has **no broken-item refusal** — a 0-durability item repairs at missing
//!   fraction `1.0`.
//! - `UPrimalInventoryComponent::ClearCraftQueue` (`0x14077a410`): cancel stops the queued
//!   crafting/repairing and drops the queue entries.
//! - `ADroppedItem` ctor (`0x1402906e0`): single dropped-item life span field is `0x42f00000`
//!   = `120.0` s, scaled by the world-settings multiplier in `SetupDroppedItemLifeSpan`.
//!   Full-inventory drop bags use the brief's `1800` s bag life.
//! - `TransferAllItemsToInventoryWithFilter` / `ServerTransferAll{To,From}RemoteInventory`
//!   (`AShooterPlayerController`): remote transfers honour include/exclude class filters,
//!   permissions, and the destination's slot/weight limits (partial moves leave the rest).
//! - Custom folders: `ServerAddItemToCustomFolder` / `ServerDeleteCustomFolder` /
//!   `ServerDeleteItemFromCustomFolder` (`AShooterPlayerController`).
//!
//! This module owns its extra state (hotbar slots, folders, skins, permissions) in
//! [`FullInventory`] and delegates stack/weight/spoil primitives to [`crate::inventory`].

use std::collections::{HashMap, HashSet};

use crate::inventory::{
    ContainerSpoilPreset, CraftingRecipe, CraftingRequirement, EquipmentSlot, Inventory, ItemId,
    ItemStat, ItemStatInfo, PrimalItem,
};

/// Hotbar slot count (`0..10`).
pub const HOTBAR_SLOTS: usize = 10;
/// Stock `RepairResourceRequirementMultiplier` default (`UPrimalItem` CDO).
pub const REPAIR_RESOURCE_REQUIREMENT_MULTIPLIER: f32 = 0.5;
/// Single dropped-item life span seconds (`ADroppedItem` ctor field `0x42f00000`).
pub const DROPPED_ITEM_LIFE_SECS: f32 = 120.0;
/// Full-inventory drop-bag life span seconds.
pub const DROPPED_BAG_LIFE_SECS: f32 = 1800.0;
/// `CraftingSkillQualityMultiplierMax` cap (`UPrimalItem::Crafted_Implementation` CDO).
pub const CRAFTING_SKILL_QUALITY_MULTIPLIER_MAX: f32 = 0.05;

/// Armor pieces (`EPrimalEquipmentType` head/chest/legs/hands/feet), mapped onto the
/// [`EquipmentSlot`] values used by [`crate::inventory::PrimalItem::equip_slot`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ArmorSlot {
    Head,
    Chest,
    Legs,
    Hands,
    Feet,
}

impl ArmorSlot {
    pub const ALL: [ArmorSlot; 5] = [
        ArmorSlot::Head,
        ArmorSlot::Chest,
        ArmorSlot::Legs,
        ArmorSlot::Hands,
        ArmorSlot::Feet,
    ];

    #[inline]
    pub const fn index(self) -> usize {
        match self {
            ArmorSlot::Head => 0,
            ArmorSlot::Chest => 1,
            ArmorSlot::Legs => 2,
            ArmorSlot::Hands => 3,
            ArmorSlot::Feet => 4,
        }
    }

    #[inline]
    pub const fn equipment_slot(self) -> EquipmentSlot {
        match self {
            ArmorSlot::Head => EquipmentSlot::Hat,
            ArmorSlot::Chest => EquipmentSlot::Shirt,
            ArmorSlot::Legs => EquipmentSlot::Pants,
            ArmorSlot::Hands => EquipmentSlot::Gloves,
            ArmorSlot::Feet => EquipmentSlot::Boots,
        }
    }
}

/// Crafting station kinds that gate two-way resource use / fuel / power.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum StationKind {
    Inventory,
    Smithy,
    Fabricator,
    MortarAndPestle,
    CookingPot,
    TekReplicator,
}

impl StationKind {
    /// Stations that burn fuel for queued crafts (`requires_active_fuel` on the recipe).
    #[inline]
    pub const fn burns_fuel(self) -> bool {
        matches!(self, StationKind::CookingPot | StationKind::Fabricator)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum InvOpError {
    NotFound(ItemId),
    InvalidAmount,
    InvalidSlot,
    PermissionDenied,
    InsufficientResources(String),
    EngramRequired(i32),
    BlueprintRequired(String),
    StationNotPowered,
    AlreadyFullDurability(ItemId),
    FolderExists(String),
    FolderNotFound(String),
    ItemNotEquippable(ItemId),
    EquipDisabled,
}

impl std::fmt::Display for InvOpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFound(id) => write!(f, "item {id} not found"),
            Self::InvalidAmount => write!(f, "invalid split/transfer amount"),
            Self::InvalidSlot => write!(f, "invalid equipment/hotbar slot"),
            Self::PermissionDenied => write!(f, "remote inventory transfer not permitted"),
            Self::InsufficientResources(class) => write!(f, "insufficient {class}"),
            Self::EngramRequired(idx) => write!(f, "engram {idx} not learned"),
            Self::BlueprintRequired(class) => write!(f, "blueprint {class} not held"),
            Self::StationNotPowered => write!(f, "crafting station is not powered"),
            Self::AlreadyFullDurability(id) => write!(f, "item {id} is already at full durability"),
            Self::FolderExists(name) => write!(f, "folder {name} already exists"),
            Self::FolderNotFound(name) => write!(f, "folder {name} not found"),
            Self::ItemNotEquippable(id) => write!(f, "item {id} is not equippable in that slot"),
            Self::EquipDisabled => write!(f, "bCanEquipItems is false"),
        }
    }
}

impl std::error::Error for InvOpError {}

/// A named custom folder (`ServerAddItemToCustomFolder` groups items by folder name).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CustomFolder {
    pub name: String,
}

/// Result of a drop operation: the `ADroppedItem` / bag contents and its life span.
#[derive(Clone, Debug, PartialEq)]
pub struct DroppedBag {
    pub items: Vec<PrimalItem>,
    /// `120` s for a single-item drop, `1800` s for a full-inventory bag.
    pub life_secs: f32,
    pub item_count: u32,
}

/// Outcome of queueing a craft.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CraftOutcome {
    /// Entered the timed craft queue (`AddToCraftQueue`).
    Queued,
    /// Auto-craft blueprint completed immediately.
    Instant,
}

/// Full 1:1 recipe wrapper: stock recipe plus the blueprint/engram/station gates that live
/// on `UPrimalItem` (`bIsBlueprint`, engram index, `CraftingStation` class, `bAutoCraftBlueprint`).
#[derive(Clone, Debug, PartialEq)]
pub struct FullRecipe {
    pub recipe: CraftingRecipe,
    pub blueprint_class: Option<String>,
    pub engram_index: Option<i32>,
    pub station: StationKind,
    pub requires_power: bool,
    pub auto_craft: bool,
}

/// A complete inventory: the stock [`Inventory`] plus hotbar slots, armor/shield/weapon slot
/// assignments, custom folders, item skins (`ItemSkinTemplate`), and remote-transfer permission.
#[derive(Clone, Debug)]
pub struct FullInventory {
    pub inv: Inventory,
    pub can_equip: bool,
    pub free_crafting: bool,
    /// Remote transfers in/out require this on **both** inventories.
    pub can_remote_transfer: bool,
    pub hotbar: [Option<ItemId>; HOTBAR_SLOTS],
    pub armor: [Option<ItemId>; 5],
    pub shield: Option<ItemId>,
    pub weapon: Option<ItemId>,
    pub folders: Vec<CustomFolder>,
    pub item_folder: HashMap<ItemId, String>,
    pub skins: HashMap<ItemId, String>,
}

impl FullInventory {
    pub fn new(max_slots: usize, max_weight: f32, spoil_preset: ContainerSpoilPreset) -> Self {
        Self {
            inv: Inventory::new(max_slots, max_weight, spoil_preset),
            can_equip: true,
            free_crafting: false,
            can_remote_transfer: true,
            hotbar: [None; HOTBAR_SLOTS],
            armor: [None; 5],
            shield: None,
            weapon: None,
            folders: Vec::new(),
            item_folder: HashMap::new(),
            skins: HashMap::new(),
        }
    }

    pub fn total_weight(&self) -> f32 {
        self.inv.total_weight()
    }

    fn find_pos(&self, id: ItemId) -> Option<usize> {
        self.inv.items.iter().position(|i| i.id == id)
    }

    fn equipped_pos(&self, id: ItemId) -> Option<usize> {
        self.inv.equipped.iter().position(|i| i.id == id)
    }

    pub fn find_item(&self, id: ItemId) -> Option<&PrimalItem> {
        self.inv
            .items
            .iter()
            .chain(self.inv.equipped.iter())
            .find(|i| i.id == id)
    }

    /// Clears hotbar/armor/shield/weapon/folder/skin references to items that no longer exist.
    fn prune_refs(&mut self) {
        let exists: HashSet<ItemId> = self
            .inv
            .items
            .iter()
            .chain(self.inv.equipped.iter())
            .map(|i| i.id)
            .collect();
        for slot in &mut self.hotbar {
            if slot.is_some_and(|id| !exists.contains(&id)) {
                *slot = None;
            }
        }
        for slot in &mut self.armor {
            if slot.is_some_and(|id| !exists.contains(&id)) {
                *slot = None;
            }
        }
        if self.shield.is_some_and(|id| !exists.contains(&id)) {
            self.shield = None;
        }
        if self.weapon.is_some_and(|id| !exists.contains(&id)) {
            self.weapon = None;
        }
        self.item_folder.retain(|id, _| exists.contains(id));
        self.skins.retain(|id, _| exists.contains(id));
    }

    // --- stacking / split / merge -------------------------------------------------------

    /// Stock stack compatibility (`CanStackWithItem`): same class, max stack > 1, neither
    /// blueprint/engram, neither broken. Broken non-durability items (durability fields are
    /// inert when `uses_durability == false`) still stack.
    pub fn can_stack(a: &PrimalItem, b: &PrimalItem) -> bool {
        a.class_name == b.class_name
            && a.max_stack > 1
            && !a.is_blueprint
            && !b.is_blueprint
            && !a.is_engram
            && !b.is_engram
            && !(a.uses_durability && a.durability <= 0.0)
            && !(b.uses_durability && b.durability <= 0.0)
    }

    /// Stock split amount resolution: `0` means half (`floor(q/2)` per the decompile's
    /// `ROUND(q*0.5 + q*0.5 - 0.5) >> 1`), negative is rejected by the RPC guard, positive is exact.
    pub fn stock_split_amount(quantity: u32, requested: i32) -> Option<u32> {
        if quantity <= 1 || requested < 0 {
            return None;
        }
        let amount = if requested == 0 {
            quantity / 2
        } else {
            requested as u32
        };
        if amount == 0 || amount >= quantity {
            return None;
        }
        Some(amount)
    }

    /// `ServerSplitItemStack`: splits `amount` off stack `id` (`0` = half). The new piece
    /// keeps the same spoil fraction remaining and loses any skin (stock clears
    /// `ItemSkinTemplate` on the split piece).
    pub fn split_stack(&mut self, id: ItemId, amount: i32) -> Result<ItemId, InvOpError> {
        let pos = self.find_pos(id).ok_or(InvOpError::NotFound(id))?;
        let amount = Self::stock_split_amount(self.inv.items[pos].quantity, amount)
            .ok_or(InvOpError::InvalidAmount)?;
        if self.inv.items.len() >= self.inv.max_slots {
            return Err(InvOpError::InvalidAmount);
        }
        let mut piece = self.inv.items[pos].clone();
        piece.quantity = amount;
        piece.id = self.inv.alloc_id();
        // RecalcSpoilingTime with the source's remaining fraction.
        if piece.can_spoil() && piece.base_spoiling_time > 0.0 {
            let frac = (self.inv.items[pos].remaining_spoil_time / piece.base_spoiling_time).clamp(0.0, 1.0);
            piece.remaining_spoil_time = frac * piece.base_spoiling_time;
        }
        self.inv.items[pos].quantity -= amount;
        // Stock: split piece ItemSkinTemplate cleared; skin (if any) stays with the source stack
        // (the piece carries a fresh id, so it has no skin entry by construction).
        let new_id = piece.id;
        self.inv.items.push(piece);
        Ok(new_id)
    }

    /// Split exactly one off (`ServerSplitItemStack` with `param` resolving to 1).
    pub fn split_one(&mut self, id: ItemId) -> Result<ItemId, InvOpError> {
        self.split_stack(id, 1)
    }

    /// Split half off (`ServerSplitItemStack` with `param == 0`).
    pub fn split_half(&mut self, id: ItemId) -> Result<ItemId, InvOpError> {
        self.split_stack(id, 0)
    }

    /// Split all but one into a new stack.
    pub fn split_all(&mut self, id: ItemId) -> Result<ItemId, InvOpError> {
        let pos = self.find_pos(id).ok_or(InvOpError::NotFound(id))?;
        let qty = self.inv.items[pos].quantity;
        if qty <= 1 {
            return Err(InvOpError::InvalidAmount);
        }
        self.split_stack(id, (qty - 1) as i32)
    }

    /// `ServerForceMergeItemStack`: moves as much of `src` into `dst` as fits. The merged
    /// stack keeps the **lowest** `NextSpoilingTime` (earliest expiry wins). If the source
    /// stack is fully consumed and carried a skin, the skin respawns as its own item (stock).
    /// Returns the quantity moved.
    pub fn merge_stacks(&mut self, src: ItemId, dst: ItemId) -> Result<u32, InvOpError> {
        if src == dst {
            return Ok(0);
        }
        let src_pos = self.find_pos(src).ok_or(InvOpError::NotFound(src))?;
        let dst_pos = self.find_pos(dst).ok_or(InvOpError::NotFound(dst))?;
        if !Self::can_stack(&self.inv.items[dst_pos], &self.inv.items[src_pos]) {
            return Ok(0);
        }
        let space = self.inv.items[dst_pos].max_stack - self.inv.items[dst_pos].quantity;
        let moved = space.min(self.inv.items[src_pos].quantity);
        if moved == 0 {
            return Ok(0);
        }
        self.inv.items[dst_pos].quantity += moved;
        let src_remaining = self.inv.items[src_pos].remaining_spoil_time;
        if self.inv.items[dst_pos].can_spoil() && src_remaining < self.inv.items[dst_pos].remaining_spoil_time {
            self.inv.items[dst_pos].remaining_spoil_time = src_remaining;
        }
        self.inv.items[src_pos].quantity -= moved;
        if self.inv.items[src_pos].quantity == 0 {
            self.inv.items.remove(src_pos);
            // Stock: the consumed stack's ItemSkinTemplate respawns as a fresh item.
            if let Some(skin_class) = self.skins.remove(&src) {
                let skin_item = PrimalItem::resource(0, skin_class, 1, 1, 0.0);
                let _ = self.inv.add_item(skin_item, 1.0);
            }
            self.prune_refs();
        }
        Ok(moved)
    }

    /// `ServerMergeItemStack`: merges stack `id` into the first stackable stack of the same class.
    pub fn auto_merge(&mut self, id: ItemId) -> Result<u32, InvOpError> {
        let pos = self.find_pos(id).ok_or(InvOpError::NotFound(id))?;
        let class = self.inv.items[pos].class_name.clone();
        let Some(dst) = self
            .inv
            .items
            .iter()
            .find(|i| i.id != id && i.class_name == class && Self::can_stack(i, &self.inv.items[pos]) && i.quantity < i.max_stack)
            .map(|i| i.id)
        else {
            return Ok(0);
        };
        self.merge_stacks(id, dst)
    }

    // --- equipment / hotbar / skins -----------------------------------------------------

    fn take_from_items(&mut self, id: ItemId) -> Option<PrimalItem> {
        let pos = self.find_pos(id)?;
        Some(self.inv.items.remove(pos))
    }

    fn equip_into(&mut self, id: ItemId, slot_ref: &mut Option<ItemId>) -> Result<(), InvOpError> {
        if !self.can_equip {
            return Err(InvOpError::EquipDisabled);
        }
        if self.find_item(id).is_none() {
            return Err(InvOpError::NotFound(id));
        }
        // Auto-swap: current occupant returns to the inventory pool.
        if let Some(old_id) = slot_ref.take()
            && old_id != id
            && let Some(old_pos) = self.equipped_pos(old_id)
        {
            let old = self.inv.equipped.remove(old_pos);
            self.inv.items.push(old);
        }
        // If the item is equipped elsewhere (weapon/shield/armor), detach it first.
        for slot in &mut self.armor {
            if *slot == Some(id) {
                *slot = None;
            }
        }
        if self.shield == Some(id) {
            self.shield = None;
        }
        if self.weapon == Some(id) {
            self.weapon = None;
        }
        if let Some(item) = self.take_from_items(id) {
            self.inv.equipped.push(item);
        } else if self.equipped_pos(id).is_none() {
            return Err(InvOpError::NotFound(id));
        }
        *slot_ref = Some(id);
        Ok(())
    }

    fn unequip_from(&mut self, slot_ref: &mut Option<ItemId>) -> Option<ItemId> {
        let id = slot_ref.take()?;
        if let Some(pos) = self.equipped_pos(id) {
            let item = self.inv.equipped.remove(pos);
            self.inv.items.push(item);
        }
        Some(id)
    }

    /// Equips an armor piece into `slot`, auto-swapping the occupant back to the pool.
    pub fn equip_armor(&mut self, id: ItemId, slot: ArmorSlot) -> Result<(), InvOpError> {
        if !self.can_equip {
            return Err(InvOpError::EquipDisabled);
        }
        let expected = slot.equipment_slot();
        match self.find_item(id) {
            Some(item) if item.equip_slot == Some(expected) => {}
            Some(_) => return Err(InvOpError::ItemNotEquippable(id)),
            None => return Err(InvOpError::NotFound(id)),
        }
        let idx = slot.index();
        // Split borrow: clone the slot ref target via a temp.
        let mut current = self.armor[idx];
        self.equip_into(id, &mut current)?;
        self.armor[idx] = current;
        Ok(())
    }

    pub fn unequip_armor(&mut self, slot: ArmorSlot) -> Option<ItemId> {
        let idx = slot.index();
        let mut current = self.armor[idx];
        let out = self.unequip_from(&mut current);
        self.armor[idx] = current;
        out
    }

    pub fn equip_shield(&mut self, id: ItemId) -> Result<(), InvOpError> {
        let mut slot = self.shield;
        self.equip_into(id, &mut slot)?;
        self.shield = slot;
        Ok(())
    }

    pub fn unequip_shield(&mut self) -> Option<ItemId> {
        // `take` via a cloned Option would lose state; go through unequip_from directly.
        let id = self.shield?;
        self.shield = None;
        if let Some(pos) = self.equipped_pos(id) {
            let item = self.inv.equipped.remove(pos);
            self.inv.items.push(item);
        }
        Some(id)
    }

    pub fn equip_weapon(&mut self, id: ItemId) -> Result<(), InvOpError> {
        let mut slot = self.weapon;
        self.equip_into(id, &mut slot)?;
        self.weapon = slot;
        Ok(())
    }

    pub fn unequip_weapon(&mut self) -> Option<ItemId> {
        let mut slot = self.weapon;
        let out = self.unequip_from(&mut slot);
        self.weapon = slot;
        out
    }

    /// `ServerRemovePawnItem`: unequips whatever slot holds `id` (armor/shield/weapon).
    pub fn remove_equipped(&mut self, id: ItemId) -> bool {
        for slot in ArmorSlot::ALL {
            if self.armor[slot.index()] == Some(id) {
                self.unequip_armor(slot);
                return true;
            }
        }
        if self.shield == Some(id) {
            self.unequip_shield();
            return true;
        }
        if self.weapon == Some(id) {
            self.unequip_weapon();
            return true;
        }
        built_in_remove(self, id)
    }

    /// Total armor rating across equipped armor/shield/weapon pieces with durability left
    /// (`GetTotalEquippedItemStat` for `EPrimalItemStat::Armor`).
    pub fn armor_rating(&self) -> f32 {
        self.inv.total_equipped_stat(ItemStat::Armor)
    }

    /// Hypothermal insulation across equipped pieces (`GetTotalEquippedItemStat` + scale).
    pub fn hypothermal_insulation(&self, world_pos_scale: f32, world_neg_scale: f32) -> f32 {
        self.inv
            .total_equipped_insulation(ItemStat::HypothermalInsulation, world_pos_scale, world_neg_scale)
    }

    /// `ServerAddItemToSlot` / `ServerRemoveItemFromSlot`: places an item id in a hotbar slot.
    pub fn set_hotbar(&mut self, slot: usize, id: ItemId) -> Result<(), InvOpError> {
        if slot >= HOTBAR_SLOTS {
            return Err(InvOpError::InvalidSlot);
        }
        if self.find_item(id).is_none() {
            return Err(InvOpError::NotFound(id));
        }
        self.hotbar[slot] = Some(id);
        Ok(())
    }

    pub fn clear_hotbar(&mut self, slot: usize) -> Result<(), InvOpError> {
        if slot >= HOTBAR_SLOTS {
            return Err(InvOpError::InvalidSlot);
        }
        self.hotbar[slot] = None;
        Ok(())
    }

    pub fn swap_hotbar(&mut self, a: usize, b: usize) -> Result<(), InvOpError> {
        if a >= HOTBAR_SLOTS || b >= HOTBAR_SLOTS {
            return Err(InvOpError::InvalidSlot);
        }
        self.hotbar.swap(a, b);
        Ok(())
    }

    /// Applies an `ItemSkinTemplate` costume attachment to an item.
    pub fn apply_skin(&mut self, id: ItemId, skin_class: impl Into<String>) -> Result<(), InvOpError> {
        if self.find_item(id).is_none() {
            return Err(InvOpError::NotFound(id));
        }
        self.skins.insert(id, skin_class.into());
        Ok(())
    }

    /// `ServerRequestRemoveItemSkin` / `ServerRequestRemoveItemSkinOnly`.
    pub fn remove_skin(&mut self, id: ItemId) -> Option<String> {
        self.skins.remove(&id)
    }

    pub fn skin_of(&self, id: ItemId) -> Option<&str> {
        self.skins.get(&id).map(String::as_str)
    }

    // --- repair -------------------------------------------------------------------------

    /// Exact stock repair cost for one requirement:
    /// `ceil(base_qty * 0.5 * (1 - durability_pct))` (decompile rounding trick), minimum 1
    /// whenever any durability is missing.
    pub fn repair_cost(base_qty: u32, durability_pct: f32) -> u32 {
        let missing = (1.0 - durability_pct.clamp(0.0, 1.0)).max(0.0);
        if missing <= 0.0 || base_qty == 0 {
            return 0;
        }
        let raw = base_qty as f32 * REPAIR_RESOURCE_REQUIREMENT_MULTIPLIER * missing;
        (raw - 1e-6).ceil().max(1.0) as u32
    }

    /// `ServerRepairItem` + `UPrimalItem::RepairItem`: consumes the scaled requirements from
    /// this inventory and restores full durability. Stock refuses only when already at full
    /// durability or requirements are unmet (no broken-item refusal in `MeetRepairingRequirements`).
    /// Returns the consumed `(class, qty)` list.
    pub fn repair_item(
        &mut self,
        id: ItemId,
        requirements: &[CraftingRequirement],
    ) -> Result<Vec<(String, u32)>, InvOpError> {
        let durability_pct = {
            let item = self.find_item(id).ok_or(InvOpError::NotFound(id))?;
            if !item.uses_durability || item.max_durability <= 0.0 {
                return Err(InvOpError::ItemNotEquippable(id));
            }
            item.durability / item.max_durability
        };
        if durability_pct >= 1.0 {
            return Err(InvOpError::AlreadyFullDurability(id));
        }
        let mut costs: Vec<(String, u32)> = Vec::new();
        for req in requirements {
            let cost = Self::repair_cost(req.quantity, durability_pct);
            if cost > 0 {
                costs.push((req.item_class.clone(), cost));
            }
        }
        for (class, cost) in &costs {
            if self.inv.count_item(class) < *cost {
                return Err(InvOpError::InsufficientResources(class.clone()));
            }
        }
        for (class, cost) in &costs {
            self.inv.remove_item_quantity(class, *cost);
        }
        self.prune_refs();
        if let Some(item) = self
            .inv
            .items
            .iter_mut()
            .chain(self.inv.equipped.iter_mut())
            .find(|i| i.id == id)
        {
            item.durability = item.max_durability;
        }
        Ok(costs)
    }

    // --- crafting -----------------------------------------------------------------------

    /// `ServerCraftItem` gate (`MeetBlueprintCraftingRequirements`):
    /// free-crafting bypasses; otherwise engram must be learned and/or the blueprint item held.
    pub fn meets_craft_requirements(
        &self,
        full: &FullRecipe,
        learned_engrams: &HashSet<i32>,
        power_active: bool,
    ) -> Result<(), InvOpError> {
        if self.free_crafting {
            return Ok(());
        }
        if let Some(idx) = full.engram_index
            && !learned_engrams.contains(&idx)
        {
            return Err(InvOpError::EngramRequired(idx));
        }
        if let Some(bp) = &full.blueprint_class
            && !self
                .inv
                .items
                .iter()
                .any(|i| i.is_blueprint && i.class_name == *bp)
        {
            return Err(InvOpError::BlueprintRequired(bp.clone()));
        }
        if full.requires_power && !power_active {
            return Err(InvOpError::StationNotPowered);
        }
        Ok(())
    }

    /// Queues (or instantly auto-crafts) `count` × `full.recipe`, drawing resources from this
    /// inventory first and then `partner` (two-way crafting, station-as-partner). Atomic:
    /// insufficient resources move nothing. Returns the outcome.
    pub fn queue_craft_full(
        &mut self,
        partner: Option<&mut FullInventory>,
        full: &FullRecipe,
        count: u32,
        learned_engrams: &HashSet<i32>,
        power_active: bool,
        use_craft_queue: bool,
    ) -> Result<CraftOutcome, InvOpError> {
        self.meets_craft_requirements(full, learned_engrams, power_active)?;
        if count == 0 {
            return Err(InvOpError::InvalidAmount);
        }
        let recipe = full.recipe.clone();
        let instant = full.auto_craft || !use_craft_queue;
        if instant {
            let partner_inv = partner;
            // Validate + consume atomically via the same two-way helper on a staging queue push:
            // reuse queue_craft_two_way, then immediately complete it.
            let queued = match partner_inv {
                Some(p) => {
                    let q = self.inv.queue_craft_two_way(Some(&mut p.inv), recipe.clone(), count);
                    if q {
                        p.prune_refs();
                    }
                    q
                }
                None => self.inv.queue_craft_two_way(None, recipe.clone(), count),
            };
            if !queued {
                return Err(InvOpError::InsufficientResources(
                    recipe.requirements.first().map(|r| r.item_class.clone()).unwrap_or_default(),
                ));
            }
            self.prune_refs();
            // Drain the just-queued entry instantly, producing outputs.
            if let Some(entry) = self.inv.craft_queue.pop() {
                for _ in 0..entry.remaining_count {
                    let _ = self.inv.add_item(
                        PrimalItem::resource(
                            0,
                            entry.recipe.output_class.clone(),
                            entry.recipe.output_quantity,
                            entry.recipe.output_max_stack,
                            entry.recipe.output_weight,
                        ),
                        1.0,
                    );
                }
            }
            return Ok(CraftOutcome::Instant);
        }
        let queued = match partner {
            Some(p) => {
                let q = self.inv.queue_craft_two_way(Some(&mut p.inv), recipe.clone(), count);
                if q {
                    p.prune_refs();
                }
                q
            }
            None => self.inv.queue_craft_two_way(None, recipe.clone(), count),
        };
        if queued {
            self.prune_refs();
        }
        if !queued {
            return Err(InvOpError::InsufficientResources(
                recipe.requirements.first().map(|r| r.item_class.clone()).unwrap_or_default(),
            ));
        }
        Ok(CraftOutcome::Queued)
    }

    /// Applies the player crafting-skill bonus to an output item's rolled stat
    /// (`Crafted_Implementation`: multiplier range `[0.0, 0.05]`, `floor`, clamped `0xFFFE`).
    pub fn apply_crafting_skill_to_item(
        item: &mut PrimalItem,
        stat: ItemStat,
        crafting_skill_display: f32,
        crafting_skill_bonus_mult: f32,
        roll_0_to_1: f32,
    ) {
        let idx = stat.index();
        item.stat_values[idx] = ItemStatInfo::apply_crafting_skill_bonus(
            item.stat_values[idx],
            crafting_skill_display,
            crafting_skill_bonus_mult,
            roll_0_to_1,
        );
    }

    /// `ClearCraftQueue` / `ServerInventoryClearCraftQueue`: drops every queued entry and
    /// refunds the full requirements of each remaining craft. Returns total refunded units.
    pub fn cancel_all_crafts(&mut self) -> u32 {
        self.prune_refs();
        let entries = std::mem::take(&mut self.inv.craft_queue);
        let mut refunded = 0u32;
        for entry in entries {
            for req in &entry.recipe.requirements {
                let qty = req.quantity.saturating_mul(entry.remaining_count);
                if qty > 0 {
                    refunded += qty;
                    let _ = self.inv.add_item(
                        PrimalItem::resource(0, req.item_class.clone(), qty, 100, 0.05),
                        1.0,
                    );
                }
            }
        }
        refunded
    }

    /// Advances the timed craft queue + fuel burn; returns `(crafts_completed, xp)`.
    pub fn tick_crafting(&mut self, dt: f32, crafting_speed_display: f32) -> (u32, f32) {
        let result = self.inv.tick_crafting_and_fuel(dt, crafting_speed_display, 1.0);
        self.prune_refs();
        result
    }

    // --- drop / spoil -------------------------------------------------------------------

    /// `DropItem` (`StaticDropItem`): removes an entire stack into a single-item dropped bag
    /// with the stock `120` s life span.
    pub fn drop_item(&mut self, id: ItemId) -> Result<DroppedBag, InvOpError> {
        let pos = self.find_pos(id).ok_or(InvOpError::NotFound(id))?;
        // Removing from pool takes precedence; equipped items drop from equipped too.
        let item = self.inv.items.remove(pos);
        let count = item.quantity;
        self.prune_refs();
        Ok(DroppedBag {
            items: vec![item],
            life_secs: DROPPED_ITEM_LIFE_SECS,
            item_count: count,
        })
    }

    fn drop_equipped_pos(&mut self, pos: usize) -> PrimalItem {
        self.inv.equipped.remove(pos)
    }

    /// `ServerRequestDropAllItems` / `ServerRequestRemoteDropAllItems`: drops every matching
    /// stack (case-insensitive substring `filter` on class name; `None`/empty = all) into one
    /// bag with the `1800` s bag life span.
    pub fn drop_all(&mut self, filter: Option<&str>) -> DroppedBag {
        let mut items: Vec<PrimalItem> = Vec::new();
        let mut count = 0u32;
        let mut i = 0;
        while i < self.inv.items.len() {
            if matches_filter(&self.inv.items[i].class_name, filter) {
                let it = self.inv.items.remove(i);
                count += it.quantity;
                items.push(it);
            } else {
                i += 1;
            }
        }
        // Equipped items drop too when they match (stock drops equipped on drop-all).
        let mut e = 0;
        while e < self.inv.equipped.len() {
            if matches_filter(&self.inv.equipped[e].class_name, filter) {
                let it = self.drop_equipped_pos(e);
                count += it.quantity;
                items.push(it);
            } else {
                e += 1;
            }
        }
        self.prune_refs();
        DroppedBag {
            items,
            life_secs: DROPPED_BAG_LIFE_SECS,
            item_count: count,
        }
    }

    /// Per-tick spoil with this container's multiplier (presets: player `1x`, dino/trough `4x`,
    /// preserving bin `10x`, refrigerator `100x`; per-class `2x` salt-style overrides live in
    /// `Inventory::item_class_spoil_multipliers`). Returns individual items spoiled; spoiled
    /// meat spawns via each item's `spoils_into` class.
    pub fn tick_spoilage(&mut self, dt: f32, global_spoil_mult: f32) -> u32 {
        let spoiled = self.inv.tick_spoilage(dt, global_spoil_mult);
        self.prune_refs();
        spoiled
    }

    // --- remote transfer ----------------------------------------------------------------

    fn check_remote(&self, other: &FullInventory) -> Result<(), InvOpError> {
        if !self.can_remote_transfer || !other.can_remote_transfer {
            return Err(InvOpError::PermissionDenied);
        }
        Ok(())
    }

    /// Moves up to `qty` units of stack `id` from `self` to `dst`, recalculating the spoil
    /// timer proportionally. Partial moves (slot/weight full) leave the remainder behind.
    /// Returns units actually moved.
    pub fn transfer_quantity_to(
        &mut self,
        dst: &mut FullInventory,
        id: ItemId,
        qty: u32,
    ) -> Result<u32, InvOpError> {
        self.check_remote(dst)?;
        if qty == 0 {
            return Err(InvOpError::InvalidAmount);
        }
        let pos = self.find_pos(id).ok_or(InvOpError::NotFound(id))?;
        let mut take = qty.min(self.inv.items[pos].quantity);
        // Weight gate: the destination's remaining capacity caps the move even when the
        // units would merge into an existing stack (stock AddItem weight checks cover merges).
        if !dst.inv.infinite_weight && dst.inv.max_weight > 0.0 {
            let unit = self.inv.items[pos].base_weight
                * dst.inv.class_weight_multiplier(&self.inv.items[pos].class_name);
            if unit > 0.0 {
                let capacity = (dst.inv.max_weight - dst.inv.total_weight()).max(0.0);
                let by_weight = (capacity / unit).floor() as u32;
                take = take.min(by_weight);
            }
        }
        if take == 0 {
            return Ok(0);
        }
        let piece_id = if take < self.inv.items[pos].quantity {
            self.split_stack(id, take as i32)?
        } else {
            id
        };
        let piece_pos = self.find_pos(piece_id).ok_or(InvOpError::NotFound(piece_id))?;
        let mut piece = self.inv.items.remove(piece_pos);
        // Recalc spoil timer proportionally to the destination container (RecalcSpoilingTime).
        if piece.can_spoil() {
            let old_total = self.inv.item_spoiling_time(&piece, 1.0).max(1e-6);
            let frac = (piece.remaining_spoil_time / old_total).clamp(0.0, 1.0);
            piece.remaining_spoil_time = frac * dst.inv.item_spoiling_time(&piece, 1.0);
        }
        let leftover = dst.inv.add_item(piece.clone(), 1.0);
        let moved = take - leftover;
        if leftover > 0 {
            // Destination full (slots/weight): the unmoved remainder stays home.
            let mut back = piece;
            back.quantity = leftover;
            self.inv.items.push(back);
        }
        self.prune_refs();
        dst.prune_refs();
        Ok(moved)
    }

    /// `ServerTransferToRemoteInventory`: moves one full stack to the remote inventory.
    pub fn transfer_to_remote(&mut self, dst: &mut FullInventory, id: ItemId) -> Result<u32, InvOpError> {
        let pos = self.find_pos(id).ok_or(InvOpError::NotFound(id))?;
        let qty = self.inv.items[pos].quantity;
        self.transfer_quantity_to(dst, id, qty)
    }

    /// `ServerTransferFromRemoteInventory` (from `dst`'s perspective handled by caller swap):
    /// pulls one full stack of `id` (in `src`) into this inventory.
    pub fn transfer_from_remote(&mut self, src: &mut FullInventory, id: ItemId) -> Result<u32, InvOpError> {
        src.transfer_to_remote(self, id)
    }

    /// `TransferAllItemsToInventoryWithFilter`: moves every matching stack to `dst`
    /// (include classes must match when non-empty; exclude classes always win).
    /// Returns units moved.
    pub fn transfer_all_to(
        &mut self,
        dst: &mut FullInventory,
        include: &[&str],
        exclude: &[&str],
    ) -> Result<u32, InvOpError> {
        self.check_remote(dst)?;
        let ids: Vec<ItemId> = self
            .inv
            .items
            .iter()
            .filter(|i| class_allowed(&i.class_name, include, exclude))
            .map(|i| i.id)
            .collect();
        let mut moved_total = 0u32;
        for id in ids {
            if let Ok(moved) = self.transfer_to_remote(dst, id) {
                moved_total += moved;
            }
        }
        Ok(moved_total)
    }

    // --- use / grind --------------------------------------------------------------------

    /// `ServerUseInventoryItem` / `ServerRequestInventoryUseItem`: consumes one unit.
    pub fn use_item(&mut self, id: ItemId) -> Result<(), InvOpError> {
        let pos = self.find_pos(id).ok_or(InvOpError::NotFound(id))?;
        self.inv.items[pos].quantity -= 1;
        if self.inv.items[pos].quantity == 0 {
            self.inv.items.remove(pos);
        }
        self.prune_refs();
        Ok(())
    }

    /// `ServerGrindItemInRemoteInventory`: destroys the whole stack.
    pub fn grind_item(&mut self, id: ItemId) -> Result<u32, InvOpError> {
        let pos = self.find_pos(id).ok_or(InvOpError::NotFound(id))?;
        let qty = self.inv.items.remove(pos).quantity;
        self.prune_refs();
        Ok(qty)
    }

    /// Sorts the pool by class name, then descending quantity (stable within equal keys).
    pub fn sort_inventory(&mut self) {
        self.inv.items.sort_by(|a, b| {
            a.class_name
                .cmp(&b.class_name)
                .then_with(|| b.quantity.cmp(&a.quantity))
        });
    }

    // --- folders ------------------------------------------------------------------------

    /// `ServerAddItemToCustomFolder` (folder must exist; create with [`Self::create_folder`]).
    pub fn create_folder(&mut self, name: impl Into<String>) -> Result<(), InvOpError> {
        let name = name.into();
        if name.trim().is_empty() {
            return Err(InvOpError::InvalidAmount);
        }
        if self.folders.iter().any(|f| f.name == name) {
            return Err(InvOpError::FolderExists(name));
        }
        self.folders.push(CustomFolder { name });
        Ok(())
    }

    /// `ServerDeleteCustomFolder`: removes the folder; its items return to unfiled.
    pub fn delete_folder(&mut self, name: &str) -> Result<(), InvOpError> {
        let pos = self
            .folders
            .iter()
            .position(|f| f.name == name)
            .ok_or_else(|| InvOpError::FolderNotFound(name.to_string()))?;
        self.folders.remove(pos);
        self.item_folder.retain(|_, folder| folder != name);
        Ok(())
    }

    pub fn assign_to_folder(&mut self, id: ItemId, folder: &str) -> Result<(), InvOpError> {
        if self.find_item(id).is_none() {
            return Err(InvOpError::NotFound(id));
        }
        if !self.folders.iter().any(|f| f.name == folder) {
            return Err(InvOpError::FolderNotFound(folder.to_string()));
        }
        self.item_folder.insert(id, folder.to_string());
        Ok(())
    }

    /// `ServerDeleteItemFromCustomFolder`.
    pub fn remove_from_folder(&mut self, id: ItemId) -> bool {
        self.item_folder.remove(&id).is_some()
    }

    pub fn folder_of(&self, id: ItemId) -> Option<&str> {
        self.item_folder.get(&id).map(String::as_str)
    }

    pub fn folder_items(&self, name: &str) -> Vec<ItemId> {
        self.item_folder
            .iter()
            .filter(|(_, folder)| *folder == name)
            .map(|(id, _)| *id)
            .collect()
    }
}

fn built_in_remove(inv: &mut FullInventory, id: ItemId) -> bool {
    // Fallback for remove_equipped: only equipped-pool items count.
    if let Some(pos) = inv.equipped_pos(id) {
        let item = inv.inv.equipped.remove(pos);
        inv.inv.items.push(item);
        true
    } else {
        false
    }
}

/// Case-insensitive substring filter on the item class name; `None`/empty matches everything.
pub fn matches_filter(class_name: &str, filter: Option<&str>) -> bool {
    match filter {
        None => true,
        Some(f) if f.trim().is_empty() => true,
        Some(f) => class_name.to_ascii_lowercase().contains(&f.trim().to_ascii_lowercase()),
    }
}

fn class_allowed(class_name: &str, include: &[&str], exclude: &[&str]) -> bool {
    if exclude.iter().any(|e| !e.is_empty() && matches_filter(class_name, Some(e))) {
        return false;
    }
    include.is_empty() || include.iter().any(|i| !i.is_empty() && matches_filter(class_name, Some(i)))
}

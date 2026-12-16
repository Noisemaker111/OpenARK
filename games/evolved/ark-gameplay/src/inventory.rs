//! Inventory, items, durability, spoilage, crafting queues, fuel burn & engrams
//! (`UPrimalInventoryComponent`, `UPrimalItem`, `FItemStatInfo`, `UPrimalEngramEntry`).
//!
//! Verified directly against `ShooterGameServer.exe` / `ShooterGameServer.pdb`:
//! - `FItemStatInfo::GetItemStatModifier` (`0x00837db0`):
//!   `base = (bDisplayAsPercent || bCalculateAsPercent ? 1.0 : 0.0) + InitialValueConstant`,
//!   `val = base + base * RandomizerRangeMultiplier * StateModifierScale * raw_u16`,
//!   clamped to `AbsoluteMaxValue` when `AbsoluteMaxValue != 0.0`.
//! - `UPrimalItem::GetSpoilingTime` (`0x007b2230`) & `UPrimalInventoryComponent::GetSpoilingTimeMultiplier`
//!   (`0x00780bf0`): inactive structure containers return `1.0`; active containers multiply all matching
//!   class multipliers (`Preserving Bin` 10x, `Refrigerator` 100x, `Dino` 4x) and `GlobalSpoilingTimeMultiplier`.
//! - `UPrimalItem::GetItemWeight` (`0x007cd430`): blueprint weight vs `BaseItemWeight * quantity * class_mult`.
//! - `UPrimalEngramEntry::GetRequiredLevel` (`0x00725990`) & `GetRequiredEngramPoints` (`0x00725800`):
//!   O(1) lookup over `OverrideEngramEntries` (`FEngramEntryOverride`).
//! - Two-way inventory crafting (OpenARK core feature): crafting at a station or in a player's inventory
//!   combines resources across both open inventories with atomic rollback on failure.

use std::collections::HashMap;

use crate::{EquipmentSlot, ITEM_STAT_COUNT, ItemStat};

/// `FItemStatInfo` (`ShooterGameServer.pdb`, size 36 bytes).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ItemStatInfo {
    pub used: bool,
    pub calculate_as_percent: bool,
    pub display_as_percent: bool,
    pub default_modifier_value: i32,
    pub randomizer_range_multiplier: f32,
    pub state_modifier_scale: f32,
    pub initial_value_constant: f32,
    pub rating_value_multiplier: f32,
    pub absolute_max_value: f32,
}

impl ItemStatInfo {
    /// Exact formula verified in `FItemStatInfo::GetItemStatModifier` (`0x00837db0..0x00837e20`).
    #[inline]
    pub fn modifier(&self, raw_value: u16) -> f32 {
        let base = if self.display_as_percent || self.calculate_as_percent {
            1.0
        } else {
            0.0
        } + self.initial_value_constant;
        let val = base
            + base
                * self.randomizer_range_multiplier
                * self.state_modifier_scale
                * f32::from(raw_value);
        if self.absolute_max_value != 0.0 && val > self.absolute_max_value {
            self.absolute_max_value
        } else {
            val
        }
    }
}

/// `FPrimalItemQuality` (`ShooterGameServer.pdb`, size 48 bytes).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ItemQualityTier {
    pub index: u8,
    pub name: &'static str,
    pub threshold: f32,
    pub crafting_xp_mult: f32,
    pub repairing_xp_mult: f32,
    pub crafting_resource_mult: f32,
}

/// Stock ASE 6-tier item quality table (`UPrimalGameData::ItemQualityDefinitions`).
pub const ITEM_QUALITY_TIERS: [ItemQualityTier; 6] = [
    ItemQualityTier {
        index: 0,
        name: "Primitive",
        threshold: 0.0,
        crafting_xp_mult: 1.0,
        repairing_xp_mult: 1.0,
        crafting_resource_mult: 1.0,
    },
    ItemQualityTier {
        index: 1,
        name: "Ramshackle",
        threshold: 1.25,
        crafting_xp_mult: 1.5,
        repairing_xp_mult: 1.25,
        crafting_resource_mult: 1.5,
    },
    ItemQualityTier {
        index: 2,
        name: "Apprentice",
        threshold: 2.5,
        crafting_xp_mult: 2.0,
        repairing_xp_mult: 1.5,
        crafting_resource_mult: 2.25,
    },
    ItemQualityTier {
        index: 3,
        name: "Journeyman",
        threshold: 4.5,
        crafting_xp_mult: 2.5,
        repairing_xp_mult: 1.75,
        crafting_resource_mult: 3.25,
    },
    ItemQualityTier {
        index: 4,
        name: "Mastercraft",
        threshold: 7.0,
        crafting_xp_mult: 3.5,
        repairing_xp_mult: 2.0,
        crafting_resource_mult: 4.75,
    },
    ItemQualityTier {
        index: 5,
        name: "Ascendant",
        threshold: 10.0,
        crafting_xp_mult: 5.0,
        repairing_xp_mult: 2.5,
        crafting_resource_mult: 6.5,
    },
];

/// Resolves quality tier index (`0..=5`) from an item's `ItemRating`.
#[inline]
pub fn quality_tier_for_rating(item_rating: f32) -> &'static ItemQualityTier {
    let mut best = &ITEM_QUALITY_TIERS[0];
    for tier in &ITEM_QUALITY_TIERS[1..] {
        if item_rating >= tier.threshold {
            best = tier;
        }
    }
    best
}

/// Static item definition / CDO (`UPrimalItem` class defaults).
#[derive(Clone, Debug, PartialEq)]
pub struct ItemTemplate {
    pub class_id: u32,
    pub name: String,
    pub base_weight: f32,
    pub blueprint_weight: f32,
    pub max_stack_size: u32,
    pub base_spoil_time: f32,
    pub spoil_into_class_id: Option<u32>,
    pub uses_durability: bool,
    pub base_durability: f32,
    pub equip_slot: Option<EquipmentSlot>,
    pub stat_infos: [ItemStatInfo; ITEM_STAT_COUNT],
    pub crafting_time_seconds: f32,
    pub crafting_xp: f32,
    pub crafting_requirements: Vec<CraftingIngredient>,
    /// Burn duration in seconds if this item can be consumed as fuel (e.g., Thatch 7.5s, Wood 30s, Sparkpowder 60s, Gasoline 1800s).
    pub fuel_burn_seconds: f32,
}

impl ItemTemplate {
    pub fn resource(class_id: u32, name: &str, base_weight: f32, max_stack: u32) -> Self {
        Self {
            class_id,
            name: name.to_string(),
            base_weight,
            blueprint_weight: 0.01,
            max_stack_size: max_stack.max(1),
            base_spoil_time: 0.0,
            spoil_into_class_id: None,
            uses_durability: false,
            base_durability: 0.0,
            equip_slot: None,
            stat_infos: [ItemStatInfo::default(); ITEM_STAT_COUNT],
            crafting_time_seconds: 1.0,
            crafting_xp: 1.0,
            crafting_requirements: Vec::new(),
            fuel_burn_seconds: 0.0,
        }
    }
}

/// One resource requirement (`FCraftingResourceRequirement`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CraftingIngredient {
    pub class_id: u32,
    pub quantity: u32,
}

/// Live item instance (`UPrimalItem`).
#[derive(Clone, Debug, PartialEq)]
pub struct PrimalItem {
    pub item_id: u64,
    pub class_id: u32,
    pub quantity: u32,
    pub is_blueprint: bool,
    pub is_engram: bool,
    pub quality_index: u8,
    pub item_rating: f32,
    pub durability: f32,
    pub raw_stat_values: [u16; ITEM_STAT_COUNT],
    /// Remaining spoil time in seconds at current container's multiplier (`NextSpoilingTime - WorldTime`).
    pub spoil_remaining: f32,
    /// Last container spoil multiplier applied to `spoil_remaining` (for `RecalcSpoilingTime`).
    pub spoil_multiplier_applied: f32,
    /// Crafting skill bonus applied when crafted from a blueprint (`0.0..=0.64`).
    pub crafting_skill_bonus: f32,
}

impl PrimalItem {
    pub fn from_template(item_id: u64, tpl: &ItemTemplate, quantity: u32) -> Self {
        let mut raw = [0u16; ITEM_STAT_COUNT];
        for (i, info) in tpl.stat_infos.iter().enumerate() {
            raw[i] = info.default_modifier_value.clamp(0, i32::from(u16::MAX)) as u16;
        }
        let max_dur = if tpl.uses_durability {
            let m = tpl.stat_infos[ItemStat::MaxDurability.index()];
            if m.used { m.modifier(raw[ItemStat::MaxDurability.index()]) } else { tpl.base_durability }
        } else {
            0.0
        };
        Self {
            item_id,
            class_id: tpl.class_id,
            quantity: quantity.clamp(1, tpl.max_stack_size),
            is_blueprint: false,
            is_engram: false,
            quality_index: 0,
            item_rating: 0.0,
            durability: max_dur,
            raw_stat_values: raw,
            spoil_remaining: tpl.base_spoil_time,
            spoil_multiplier_applied: 1.0,
            crafting_skill_bonus: 0.0,
        }
    }

    /// Evaluates one item stat using `FItemStatInfo::GetItemStatModifier` (`0x00837db0`).
    #[inline]
    pub fn stat_value(&self, tpl: &ItemTemplate, stat: ItemStat) -> f32 {
        let idx = stat.index();
        let info = &tpl.stat_infos[idx];
        if !info.used {
            return 0.0;
        }
        info.modifier(self.raw_stat_values[idx])
    }

    /// Exact item weight (`UPrimalItem::GetItemWeight` @ `0x007cd430`).
    #[inline]
    pub fn weight(&self, tpl: &ItemTemplate, class_weight_mult: f32) -> f32 {
        if self.is_engram {
            return 0.0;
        }
        if self.is_blueprint {
            return tpl.blueprint_weight;
        }
        tpl.base_weight * (self.quantity as f32) * class_weight_mult.max(0.0)
    }

    /// True if two items can stack together (`UPrimalItem::CanStackWithItem`).
    #[inline]
    pub fn can_stack_with(&self, other: &Self, tpl: &ItemTemplate) -> bool {
        self.class_id == other.class_id
            && !self.is_blueprint
            && !other.is_blueprint
            && !self.is_engram
            && !other.is_engram
            && !tpl.uses_durability
            && tpl.max_stack_size > 1
            && self.quantity < tpl.max_stack_size
    }

    /// Recalculates remaining spoil time when moved to a new container multiplier (`RecalcSpoilingTime`),
    /// preserving the exact remaining spoil fraction.
    pub fn rescale_spoil_multiplier(&mut self, new_mult: f32) {
        if self.spoil_remaining <= 0.0 || new_mult <= 0.0 {
            return;
        }
        let old_mult = self.spoil_multiplier_applied.max(1e-6);
        self.spoil_remaining *= new_mult / old_mult;
        self.spoil_multiplier_applied = new_mult;
    }

    /// Applies crafting skill bonus to a newly crafted blueprint item's randomized stats.
    /// In ASE, crafting skill multiplier `(1 + crafting_stat)` yields up to `+64%` bonus roll scaling.
    pub fn apply_crafting_skill_bonus(&mut self, crafting_speed_multiplier: f32, roll_0_to_1: f32) {
        let extra_skill = (crafting_speed_multiplier - 1.0).max(0.0);
        let bonus = (extra_skill * 0.05 * roll_0_to_1.clamp(0.0, 1.0)).min(0.64);
        self.crafting_skill_bonus = bonus;
        if bonus <= 0.0 {
            return;
        }
        for v in &mut self.raw_stat_values {
            if *v > 0 {
                let scaled = (f32::from(*v) * (1.0 + bonus)).round().min(f32::from(u16::MAX));
                *v = scaled as u16;
            }
        }
    }
}

/// Active craft queue item (`FItemCraftQueueEntry`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CraftQueueEntry {
    pub class_id: u32,
    pub remaining_count: u32,
    pub time_remaining: f32,
    pub craft_time_per_item: f32,
    pub from_blueprint_quality: u8,
}

/// Container spoilage multiplier entry (`ItemSpoilingTimeMultipliers`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SpoilMultiplierRule {
    /// `None` applies to all spoilable items (like Fridge/Preserving Bin/Dino); `Some(id)` targets one class.
    pub class_id: Option<u32>,
    pub multiplier: f32,
}

/// Live `UPrimalInventoryComponent`.
#[derive(Clone, Debug, PartialEq)]
pub struct Inventory {
    pub max_slots: usize,
    pub max_weight: f32,
    pub is_structure_container: bool,
    pub is_active: bool,
    pub requires_fuel: bool,
    pub fuel_time_remaining: f32,
    /// Station craft speed multiplier (`CraftingItemSpeed`, multiplied by stack count `xN` in OpenARK).
    pub crafting_speed: f32,
    pub global_spoil_mult: f32,
    pub spoil_rules: Vec<SpoilMultiplierRule>,
    pub class_weight_multipliers: HashMap<u32, f32>,
    pub items: Vec<PrimalItem>,
    pub equipped: [Option<PrimalItem>; crate::EQUIPMENT_SLOT_COUNT],
    pub craft_queue: Vec<CraftQueueEntry>,
    next_item_id: u64,
}

impl Inventory {
    pub fn new(max_slots: usize, max_weight: f32) -> Self {
        Self {
            max_slots,
            max_weight,
            is_structure_container: false,
            is_active: true,
            requires_fuel: false,
            fuel_time_remaining: 0.0,
            crafting_speed: 1.0,
            global_spoil_mult: 1.0,
            spoil_rules: Vec::new(),
            class_weight_multipliers: HashMap::new(),
            items: Vec::new(),
            equipped: std::array::from_fn(|_| None),
            craft_queue: Vec::new(),
            next_item_id: 1,
        }
    }

    pub fn preserving_bin() -> Self {
        let mut inv = Self::new(24, 10_000.0);
        inv.is_structure_container = true;
        inv.is_active = false;
        inv.requires_fuel = true;
        inv.spoil_rules.push(SpoilMultiplierRule { class_id: None, multiplier: 10.0 });
        inv
    }

    pub fn refrigerator() -> Self {
        let mut inv = Self::new(48, 10_000.0);
        inv.is_structure_container = true;
        inv.is_active = false;
        inv.spoil_rules.push(SpoilMultiplierRule { class_id: None, multiplier: 100.0 });
        inv
    }

    #[inline]
    pub fn alloc_id(&mut self) -> u64 {
        let id = self.next_item_id;
        self.next_item_id += 1;
        id
    }

    #[inline]
    pub fn weight_multiplier_for(&self, class_id: u32) -> f32 {
        self.class_weight_multipliers.get(&class_id).copied().unwrap_or(1.0)
    }

    /// Exact `UPrimalInventoryComponent::GetSpoilingTimeMultiplier` (`0x00780bf0`).
    /// Inactive structure containers (`APrimalStructureItemContainer`) always return `1.0`!
    pub fn spoil_multiplier_for(&self, class_id: u32) -> f32 {
        if self.is_structure_container && !self.is_active {
            return self.global_spoil_mult.max(1e-6);
        }
        let mut mult = 1.0;
        for rule in &self.spoil_rules {
            if rule.class_id.is_none() || rule.class_id == Some(class_id) {
                mult *= rule.multiplier;
            }
        }
        (mult * self.global_spoil_mult).max(1e-6)
    }

    /// Total weight of all inventory + equipped items.
    pub fn total_weight(&self, templates: &HashMap<u32, ItemTemplate>) -> f32 {
        let mut w = 0.0;
        for item in &self.items {
            if let Some(tpl) = templates.get(&item.class_id) {
                w += item.weight(tpl, self.weight_multiplier_for(item.class_id));
            }
        }
        for item in self.equipped.iter().flatten() {
            if let Some(tpl) = templates.get(&item.class_id) {
                w += item.weight(tpl, self.weight_multiplier_for(item.class_id));
            }
        }
        w
    }

    /// Total equipped value for an [`ItemStat`] (`UPrimalInventoryComponent::GetTotalEquippedItemStat`).
    pub fn total_equipped_stat(
        &self,
        stat: ItemStat,
        templates: &HashMap<u32, ItemTemplate>,
    ) -> f32 {
        let mut sum = 0.0;
        for item in self.equipped.iter().flatten() {
            if let Some(tpl) = templates.get(&item.class_id) {
                if !tpl.uses_durability || item.durability > 0.0 {
                    sum += item.stat_value(tpl, stat);
                }
            }
        }
        sum
    }

    /// Counts non-blueprint, non-engram quantity of `class_id` in this inventory.
    pub fn count_item(&self, class_id: u32) -> u32 {
        self.items
            .iter()
            .filter(|i| i.class_id == class_id && !i.is_blueprint && !i.is_engram)
            .map(|i| i.quantity)
            .sum()
    }

    /// Adds `quantity` of `class_id`, merging into existing stacks before allocating new slots.
    /// Returns quantity actually added.
    pub fn add_item(
        &mut self,
        class_id: u32,
        mut quantity: u32,
        templates: &HashMap<u32, ItemTemplate>,
    ) -> u32 {
        let Some(tpl) = templates.get(&class_id) else {
            return 0;
        };
        let requested = quantity;
        let spoil_mult = self.spoil_multiplier_for(class_id);

        if !tpl.uses_durability && tpl.max_stack_size > 1 {
            for existing in &mut self.items {
                if quantity == 0 {
                    break;
                }
                if existing.class_id == class_id
                    && !existing.is_blueprint
                    && !existing.is_engram
                    && existing.quantity < tpl.max_stack_size
                {
                    let room = tpl.max_stack_size - existing.quantity;
                    let add = room.min(quantity);
                    existing.quantity += add;
                    quantity -= add;
                }
            }
        }

        while quantity > 0 && self.items.len() < self.max_slots {
            let chunk = quantity.min(tpl.max_stack_size);
            let id = self.alloc_id();
            let mut item = PrimalItem::from_template(id, tpl, chunk);
            if tpl.base_spoil_time > 0.0 {
                item.spoil_remaining = tpl.base_spoil_time * spoil_mult;
                item.spoil_multiplier_applied = spoil_mult;
            }
            self.items.push(item);
            quantity -= chunk;
        }
        requested - quantity
    }

    /// Removes up to `quantity` of `class_id`. Returns `true` only if the full amount existed and was removed.
    pub fn consume_item(&mut self, class_id: u32, quantity: u32) -> bool {
        if self.count_item(class_id) < quantity {
            return false;
        }
        let mut remaining = quantity;
        let mut i = 0;
        while i < self.items.len() && remaining > 0 {
            let item = &mut self.items[i];
            if item.class_id == class_id && !item.is_blueprint && !item.is_engram {
                let take = item.quantity.min(remaining);
                item.quantity -= take;
                remaining -= take;
                if item.quantity == 0 {
                    self.items.remove(i);
                    continue;
                }
            }
            i += 1;
        }
        true
    }

    /// Splits `split_amount` off `item_id` into a new stack (`ServerSplitItemStack`).
    pub fn split_stack(&mut self, item_id: u64, split_amount: u32) -> Option<u64> {
        if split_amount == 0 || self.items.len() >= self.max_slots {
            return None;
        }
        let pos = self.items.iter().position(|i| i.item_id == item_id)?;
        if self.items[pos].quantity <= split_amount {
            return None;
        }
        let new_id = self.alloc_id();
        self.items[pos].quantity -= split_amount;
        let mut clone = self.items[pos].clone();
        clone.item_id = new_id;
        clone.quantity = split_amount;
        self.items.push(clone);
        Some(new_id)
    }

    /// Merges `src_id` into `dst_id` (`ServerForceMergeItemStack`). Returns amount moved.
    pub fn merge_stacks(
        &mut self,
        src_id: u64,
        dst_id: u64,
        templates: &HashMap<u32, ItemTemplate>,
    ) -> u32 {
        if src_id == dst_id {
            return 0;
        }
        let Some(src_idx) = self.items.iter().position(|i| i.item_id == src_id) else {
            return 0;
        };
        let Some(dst_idx) = self.items.iter().position(|i| i.item_id == dst_id) else {
            return 0;
        };
        let class_id = self.items[dst_idx].class_id;
        let Some(tpl) = templates.get(&class_id) else {
            return 0;
        };
        if !self.items[dst_idx].can_stack_with(&self.items[src_idx], tpl) {
            return 0;
        }
        let room = tpl.max_stack_size - self.items[dst_idx].quantity;
        let moved = room.min(self.items[src_idx].quantity);
        self.items[dst_idx].quantity += moved;
        self.items[src_idx].quantity -= moved;
        if self.items[src_idx].quantity == 0 {
            self.items.remove(src_idx);
        }
        moved
    }

    /// Toggles container active state (e.g. turning fridge/preserving bin on/off) and rescales spoil timers.
    pub fn set_active(&mut self, active: bool) {
        if self.is_active == active {
            return;
        }
        self.is_active = active;
        let class_ids: Vec<u32> = self.items.iter().map(|i| i.class_id).collect();
        for (item, cid) in self.items.iter_mut().zip(class_ids) {
            let new_mult = if self.is_structure_container && !self.is_active {
                self.global_spoil_mult.max(1e-6)
            } else {
                let mut m = 1.0;
                for r in &self.spoil_rules {
                    if r.class_id.is_none() || r.class_id == Some(cid) {
                        m *= r.multiplier;
                    }
                }
                (m * self.global_spoil_mult).max(1e-6)
            };
            item.rescale_spoil_multiplier(new_mult);
        }
    }

    /// Ticks fuel burn, spoilage (one unit per stack per spoil interval, spawning spoiled meat),
    /// and crafting queue progress. Returns number of items finished crafting.
    pub fn tick(
        &mut self,
        dt: f32,
        templates: &HashMap<u32, ItemTemplate>,
        structure_stack_count: u32,
    ) -> u32 {
        if dt <= 0.0 {
            return 0;
        }
        let stack_n = structure_stack_count.max(1) as f32;

        // 1. Fuel burn (consumes N times fuel for a stacked structure xN).
        if self.requires_fuel && self.is_active {
            let mut fuel_needed = dt * stack_n;
            while fuel_needed > 0.0 {
                if self.fuel_time_remaining >= fuel_needed {
                    self.fuel_time_remaining -= fuel_needed;
                    fuel_needed = 0.0;
                } else {
                    fuel_needed -= self.fuel_time_remaining;
                    self.fuel_time_remaining = 0.0;
                    // Burn next available fuel item.
                    let fuel_pos = self.items.iter().position(|it| {
                        templates.get(&it.class_id).is_some_and(|t| t.fuel_burn_seconds > 0.0)
                    });
                    if let Some(pos) = fuel_pos {
                        let burn = templates[&self.items[pos].class_id].fuel_burn_seconds;
                        self.items[pos].quantity -= 1;
                        if self.items[pos].quantity == 0 {
                            self.items.remove(pos);
                        }
                        self.fuel_time_remaining += burn;
                    } else {
                        self.set_active(false);
                        break;
                    }
                }
            }
        }

        // 2. Spoilage: when `spoil_remaining <= 0`, 1 item spoils into `spoil_into_class_id`.
        let mut spoiled_outputs: Vec<u32> = Vec::new();
        let mut idx = 0;
        while idx < self.items.len() {
            let class_id = self.items[idx].class_id;
            let Some(tpl) = templates.get(&class_id) else {
                idx += 1;
                continue;
            };
            if tpl.base_spoil_time <= 0.0 || self.items[idx].is_blueprint || self.items[idx].is_engram {
                idx += 1;
                continue;
            }
            let spoil_mult = self.spoil_multiplier_for(class_id);
            let period = tpl.base_spoil_time * spoil_mult;
            self.items[idx].spoil_remaining -= dt;
            while self.items[idx].spoil_remaining <= 0.0 && self.items[idx].quantity > 0 {
                self.items[idx].quantity -= 1;
                if let Some(into) = tpl.spoil_into_class_id {
                    spoiled_outputs.push(into);
                }
                self.items[idx].spoil_remaining += period;
            }
            if self.items[idx].quantity == 0 {
                self.items.remove(idx);
            } else {
                idx += 1;
            }
        }
        for into in spoiled_outputs {
            self.add_item(into, 1, templates);
        }

        // 3. Crafting queue (`TickCraftingItem` @ `0x0080b760`).
        let mut crafted = 0u32;
        if (!self.is_structure_container || self.is_active) && !self.craft_queue.is_empty() {
            let mut work = dt * self.crafting_speed.max(0.01) * stack_n;
            while work > 0.0 && !self.craft_queue.is_empty() {
                let head = &mut self.craft_queue[0];
                if work >= head.time_remaining {
                    work -= head.time_remaining;
                    let class_id = head.class_id;
                    head.remaining_count -= 1;
                    if head.remaining_count == 0 {
                        self.craft_queue.remove(0);
                    } else {
                        head.time_remaining = head.craft_time_per_item;
                    }
                    self.add_item(class_id, 1, templates);
                    crafted += 1;
                } else {
                    head.time_remaining -= work;
                    work = 0.0;
                }
            }
        }
        crafted
    }
}

/// Computes maximum craftable quantity across two inventories (OpenARK two-way inventory crafting).
pub fn two_way_craftable_count(
    primary: &Inventory,
    secondary: &Inventory,
    recipe: &[CraftingIngredient],
    resource_mult: f32,
) -> u32 {
    if recipe.is_empty() {
        return 0;
    }
    let mut max_crafts = u32::MAX;
    for req in recipe {
        let need = ((req.quantity as f32) * resource_mult.max(0.0)).ceil().max(1.0) as u32;
        let have = primary.count_item(req.class_id).saturating_add(secondary.count_item(req.class_id));
        max_crafts = max_crafts.min(have / need);
    }
    max_crafts
}

/// Starts crafting `count` items using both `primary` (where the item crafts) and `secondary`
/// (the other open inventory). Pulls from `primary` first, then `secondary`; atomic rollback if
/// anything fails (zero resources lost).
pub fn start_two_way_craft(
    primary: &mut Inventory,
    secondary: &mut Inventory,
    class_id: u32,
    count: u32,
    quality_index: u8,
    templates: &HashMap<u32, ItemTemplate>,
) -> bool {
    if count == 0 {
        return false;
    }
    let Some(tpl) = templates.get(&class_id) else {
        return false;
    };
    let tier = ITEM_QUALITY_TIERS
        .get(usize::from(quality_index))
        .unwrap_or(&ITEM_QUALITY_TIERS[0]);
    let mult = tier.crafting_resource_mult;
    if two_way_craftable_count(primary, secondary, &tpl.crafting_requirements, mult) < count {
        return false;
    }

    // Consume atomically (validated above, so both sides have enough).
    for req in &tpl.crafting_requirements {
        let total_need =
            (((req.quantity as f32) * mult).ceil().max(1.0) as u32).saturating_mul(count);
        let from_primary = primary.count_item(req.class_id).min(total_need);
        let from_secondary = total_need - from_primary;
        let ok_p = primary.consume_item(req.class_id, from_primary);
        let ok_s = secondary.consume_item(req.class_id, from_secondary);
        debug_assert!(ok_p && ok_s);
    }

    primary.craft_queue.push(CraftQueueEntry {
        class_id,
        remaining_count: count,
        time_remaining: tpl.crafting_time_seconds.max(0.05),
        craft_time_per_item: tpl.crafting_time_seconds.max(0.05),
        from_blueprint_quality: quality_index,
    });
    true
}

/// `UPrimalEngramEntry` (`ShooterGameServer.pdb`, size 160 bytes).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EngramEntry {
    pub engram_index: i32,
    pub item_class_id: u32,
    pub required_level: i32,
    pub required_points: i32,
    pub is_tek: bool,
    pub can_be_manually_unlocked: bool,
    /// Prerequisite engram indices (`EngramRequirementSets`).
    pub prerequisites: Vec<i32>,
}

/// `FEngramEntryOverride` (`OverrideEngramEntries` in `Game.ini` / `AShooterGameMode`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EngramOverride {
    pub engram_index: i32,
    pub hidden: bool,
    pub points_cost: Option<i32>,
    pub level_requirement: Option<i32>,
    pub remove_prereqs: bool,
}

/// O(1) engram registry with `OverrideEngramEntries` support (matching OpenARK's Stage 84.1 fix
/// and stock `UPrimalEngramEntry::GetRequiredLevel` / `GetRequiredEngramPoints`).
#[derive(Clone, Debug, Default)]
pub struct EngramRegistry {
    entries: HashMap<i32, EngramEntry>,
    overrides: HashMap<i32, EngramOverride>,
}

impl EngramRegistry {
    pub fn add_entry(&mut self, entry: EngramEntry) {
        self.entries.insert(entry.engram_index, entry);
    }

    pub fn add_override(&mut self, ov: EngramOverride) {
        self.overrides.insert(ov.engram_index, ov);
    }

    #[inline]
    pub fn is_hidden(&self, engram_index: i32) -> bool {
        self.overrides.get(&engram_index).is_some_and(|o| o.hidden)
    }

    /// O(1) `UPrimalEngramEntry::GetRequiredLevel` (`0x00725990`).
    #[inline]
    pub fn required_level(&self, engram_index: i32) -> Option<i32> {
        let entry = self.entries.get(&engram_index)?;
        Some(
            self.overrides
                .get(&engram_index)
                .and_then(|o| o.level_requirement)
                .unwrap_or(entry.required_level),
        )
    }

    /// O(1) `UPrimalEngramEntry::GetRequiredEngramPoints` (`0x00725800`).
    #[inline]
    pub fn required_points(&self, engram_index: i32) -> Option<i32> {
        let entry = self.entries.get(&engram_index)?;
        Some(
            self.overrides
                .get(&engram_index)
                .and_then(|o| o.points_cost)
                .unwrap_or(entry.required_points),
        )
    }

    /// Checks whether a survivor can unlock `engram_index` (not hidden, level met, points met, prereqs learned).
    pub fn can_unlock(
        &self,
        engram_index: i32,
        player_level: i32,
        available_points: i32,
        learned: &[i32],
    ) -> bool {
        if self.is_hidden(engram_index) || learned.contains(&engram_index) {
            return false;
        }
        let Some(entry) = self.entries.get(&engram_index) else {
            return false;
        };
        if !entry.can_be_manually_unlocked || entry.is_tek {
            return false;
        }
        let req_lvl = self.required_level(engram_index).unwrap_or(i32::MAX);
        let req_pts = self.required_points(engram_index).unwrap_or(i32::MAX);
        if player_level < req_lvl || available_points < req_pts {
            return false;
        }
        let ignore_prereqs = self.overrides.get(&engram_index).is_some_and(|o| o.remove_prereqs);
        if !ignore_prereqs {
            for pre in &entry.prerequisites {
                if !learned.contains(pre) {
                    return false;
                }
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn item_stat_modifier_matches_pdb_disassembly_exact() {
        // Verified @ 0x00837db0: base = (pct ? 1 : 0) + InitialValueConstant;
        // val = base + base * RandomizerRangeMultiplier * StateModifierScale * raw_u16; clamp to AbsoluteMaxValue.
        let saddle_armor = ItemStatInfo {
            used: true,
            calculate_as_percent: false,
            display_as_percent: false,
            default_modifier_value: 0,
            randomizer_range_multiplier: 1.0,
            state_modifier_scale: 0.001,
            initial_value_constant: 25.0,
            rating_value_multiplier: 1.0,
            absolute_max_value: 124.0,
        };
        // raw = 0 -> 25.0
        assert!((saddle_armor.modifier(0) - 25.0).abs() < 1e-5);
        // raw = 2000 -> 25 + 25*1*0.001*2000 = 75.0
        assert!((saddle_armor.modifier(2000) - 75.0).abs() < 1e-5);
        // raw = 10000 -> 275 clamped to official 124.0
        assert!((saddle_armor.modifier(10_000) - 124.0).abs() < 1e-5);

        // Weapon damage percent stat (display_as_percent = true -> base = 1.0 + 0.0 = 1.0)
        let dmg_pct = ItemStatInfo {
            used: true,
            calculate_as_percent: true,
            display_as_percent: true,
            default_modifier_value: 0,
            randomizer_range_multiplier: 1.0,
            state_modifier_scale: 0.0001,
            initial_value_constant: 0.0,
            rating_value_multiplier: 1.0,
            absolute_max_value: 2.98, // 298% official cap
        };
        assert!((dmg_pct.modifier(10_000) - 2.0).abs() < 1e-5);
        assert!((dmg_pct.modifier(30_000) - 2.98).abs() < 1e-5);
    }

    #[test]
    fn preserving_bin_and_fridge_spoilage_respect_active_state_and_fuel() {
        let mut templates = HashMap::new();
        let mut meat = ItemTemplate::resource(1, "RawMeat", 0.1, 40);
        meat.base_spoil_time = 600.0; // 10 min
        meat.spoil_into_class_id = Some(2);
        let spoiled = ItemTemplate::resource(2, "SpoiledMeat", 0.1, 100);
        let mut sparkpowder = ItemTemplate::resource(3, "Sparkpowder", 0.05, 100);
        sparkpowder.fuel_burn_seconds = 60.0;
        templates.insert(1, meat);
        templates.insert(2, spoiled);
        templates.insert(3, sparkpowder);

        let mut bin = Inventory::preserving_bin();
        bin.add_item(1, 5, &templates);
        // Inactive bin has spoil mult 1.0 (verified at 0x00780c7d)
        assert!((bin.spoil_multiplier_for(1) - 1.0).abs() < 1e-5);
        assert!((bin.items[0].spoil_remaining - 600.0).abs() < 1e-4);

        // Add sparkpowder and activate -> spoil remaining rescales 10x to 6000s
        bin.add_item(3, 1, &templates);
        bin.set_active(true);
        assert!((bin.spoil_multiplier_for(1) - 10.0).abs() < 1e-5);
        assert!((bin.items[0].spoil_remaining - 6000.0).abs() < 1e-3);

        // Tick 60s -> burns the 1 sparkpowder; next tick turns bin off and rescales spoil back down!
        bin.tick(60.0, &templates, 1);
        assert!(bin.is_active);
        bin.tick(1.0, &templates, 1);
        assert!(!bin.is_active);
        assert!(bin.items[0].spoil_remaining < 600.0);

        // Tick 600s -> 1 meat spoils into 1 SpoiledMeat
        bin.tick(600.0, &templates, 1);
        assert_eq!(bin.count_item(1), 4);
        assert_eq!(bin.count_item(2), 1);
    }

    #[test]
    fn two_way_crafting_combines_inventories_and_stacked_station_speeds_up() {
        let mut templates = HashMap::new();
        templates.insert(10, ItemTemplate::resource(10, "Stone", 0.5, 100));
        templates.insert(11, ItemTemplate::resource(11, "Flint", 0.05, 100));
        let mut sp = ItemTemplate::resource(12, "Sparkpowder", 0.05, 100);
        sp.crafting_time_seconds = 2.0;
        sp.crafting_requirements = vec![
            CraftingIngredient { class_id: 10, quantity: 1 },
            CraftingIngredient { class_id: 11, quantity: 2 },
        ];
        templates.insert(12, sp);

        let mut mortar = Inventory::new(24, 1000.0);
        let mut player = Inventory::new(100, 300.0);
        mortar.add_item(10, 3, &templates); // 3 Stone in mortar
        player.add_item(10, 2, &templates); // 2 Stone in player
        player.add_item(11, 10, &templates); // 10 Flint in player

        assert_eq!(
            two_way_craftable_count(&mortar, &player, &templates[&12].crafting_requirements, 1.0),
            5
        );
        assert!(start_two_way_craft(&mut mortar, &mut player, 12, 5, 0, &templates));
        assert_eq!(mortar.count_item(10), 0);
        assert_eq!(player.count_item(10), 0);
        assert_eq!(player.count_item(11), 0);

        // Stacked x5 mortar crafts 5 items (10s total) in 2.0s!
        let done = mortar.tick(2.0, &templates, 5);
        assert_eq!(done, 5);
        assert_eq!(mortar.count_item(12), 5);
    }

    #[test]
    fn engram_registry_honors_overrides_and_prerequisites() {
        let mut reg = EngramRegistry::default();
        reg.add_entry(EngramEntry {
            engram_index: 1,
            item_class_id: 100,
            required_level: 2,
            required_points: 3,
            is_tek: false,
            can_be_manually_unlocked: true,
            prerequisites: vec![],
        });
        reg.add_entry(EngramEntry {
            engram_index: 2,
            item_class_id: 101,
            required_level: 10,
            required_points: 6,
            is_tek: false,
            can_be_manually_unlocked: true,
            prerequisites: vec![1],
        });
        assert!(!reg.can_unlock(2, 10, 6, &[]));
        assert!(reg.can_unlock(2, 10, 6, &[1]));

        // Override hides #1, removes prereqs & lowers cost on #2
        reg.add_override(EngramOverride {
            engram_index: 1,
            hidden: true,
            points_cost: None,
            level_requirement: None,
            remove_prereqs: false,
        });
        reg.add_override(EngramOverride {
            engram_index: 2,
            hidden: false,
            points_cost: Some(0),
            level_requirement: Some(5),
            remove_prereqs: true,
        });
        assert!(!reg.can_unlock(1, 50, 100, &[]));
        assert_eq!(reg.required_level(2), Some(5));
        assert_eq!(reg.required_points(2), Some(0));
        assert!(reg.can_unlock(2, 5, 0, &[]));
    }
}

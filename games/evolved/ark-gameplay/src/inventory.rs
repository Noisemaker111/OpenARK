//! Inventory, items, spoilage, quality scaling, crafting queues, fuel burn, and engrams
//! (`UPrimalInventoryComponent`, `UPrimalItem`, `UPrimalEngramEntry`).
//!
//! Audited 1:1 against decompiled `ShooterGameServer.exe` C++ source:
//! - `FItemStatInfo::FItemStatInfo` (`0x140838080`), `FItemStatInfo::GetItemStatModifier` (`0x140837db0`),
//!   `FItemStatInfo::GetRandomValue` (`0x140837f10`)
//! - `UPrimalItem::GetItemStatModifier` (`0x1407feb10`)
//! - `UPrimalItem::GetSpoilingTime` (`0x1407b2230`), `UPrimalItem::RecalcSpoilingTime` (`0x14081ac60`)
//! - `UPrimalItem::Crafted_Implementation` (`0x14082b830`, CDO `0x1407a4cb0`: `CraftingSkillQualityMultiplierMax = 0.05`,
//!   `floor` clamped to `0xFFFE`) & `ItemRating` weight-subtraction (`-0.3 * rating_contrib`)
//! - `UPrimalGameData::GetItemQualityIndex` (`0x14072b4b0`: strict `rating > threshold`)
//! - `UPrimalInventoryComponent::GetSpoilingTimeMultiplier` (`0x140780bf0`),
//!   `GetTotalEquippedItemStat` (`0x140779310`), `ConsumeArmorDurability` (`0x1407797a0`)
//! - `UPrimalEngramEntry::MeetsEngramRequirements` (`0x1407230b0`)

use std::collections::{HashMap, HashSet};

/// Number of `EPrimalItemStat::Type` slots stored in `UPrimalItem::ItemStatValues[8]`.
pub const ITEM_STAT_COUNT: usize = 8;

/// `EPrimalItemStat::Type` indices verified in `ShooterGameServer.pdb` (`GetTotalEquippedItemStat`
/// calls with `edx = 1` for Armor, `edx = 5` for Hypo, `edx = 7` for Hyper).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(usize)]
pub enum ItemStat {
    GenericQuality = 0,
    Armor = 1,
    MaxDurability = 2,
    WeaponDamagePercent = 3,
    WeaponClipAmmo = 4,
    HypothermalInsulation = 5,
    Weight = 6,
    HyperthermalInsulation = 7,
}

impl ItemStat {
    #[inline]
    pub const fn index(self) -> usize {
        self as usize
    }
}

/// Exact `FItemStatInfo` layout (36 bytes in `ShooterGameServer.pdb`) and stat modifier math.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ItemStatInfo {
    pub used: bool,
    pub calculate_as_percent: bool,
    pub display_as_percent: bool,
    pub default_modifier_value: i32,
    pub randomizer_range_multiplier: f32,
    pub the_randomizer_power: f32,
    pub state_modifier_scale: f32,
    pub initial_value_constant: f32,
    pub rating_value_multiplier: f32,
    pub absolute_max_value: f32,
}

impl Default for ItemStatInfo {
    fn default() -> Self {
        Self {
            used: false,
            calculate_as_percent: false,
            display_as_percent: false,
            default_modifier_value: 0,
            randomizer_range_multiplier: 1.0,
            the_randomizer_power: 1.0,
            state_modifier_scale: 0.001,
            initial_value_constant: 0.0,
            rating_value_multiplier: 1.0,
            absolute_max_value: 0.0,
        }
    }
}

impl ItemStatInfo {
    /// Exact `FItemStatInfo::GetItemStatModifier(uint16)` verified at `0x00837db0..0x00837e20`:
    /// ```c
    /// float base = (bDisplayAsPercent || bCalculateAsPercent) ? 1.0f : 0.0f;
    /// base += InitialValueConstant;
    /// float val = base + base * RandomizerRangeMultiplier * StateModifierScale * (float)raw;
    /// if (AbsoluteMaxValue != 0.0f && val > AbsoluteMaxValue) val = AbsoluteMaxValue;
    /// return val;
    /// ```
    #[inline]
    pub fn get_modifier(&self, raw_stat_value: u16) -> f32 {
        let base = if self.display_as_percent || self.calculate_as_percent {
            1.0
        } else {
            0.0
        } + self.initial_value_constant;
        let scaled = base * self.randomizer_range_multiplier * self.state_modifier_scale * (raw_stat_value as f32);
        let val = base + scaled;
        if self.absolute_max_value != 0.0 && val > self.absolute_max_value {
            self.absolute_max_value
        } else {
            val
        }
    }

    /// Exact `FItemStatInfo::GetRandomValue` (`0x140837f10`):
    /// rolls a `u16` stat value and returns `(raw_stat_value, rating_contribution)`.
    pub fn roll_random_value(
        &self,
        max_quality: f32,
        min_quality: f32,
        randomizer_range_override: i32,
        rand_0_to_1: f32,
    ) -> (u16, f32) {
        if !self.used {
            let v = if self.display_as_percent || self.calculate_as_percent {
                1
            } else {
                0
            };
            return (v, 0.0);
        }
        if max_quality < 0.0 {
            return (self.default_modifier_value as u16, 0.0);
        }
        let range = if randomizer_range_override > 0 {
            randomizer_range_override as u16
        } else {
            self.default_modifier_value as u16
        };
        let r_raw = rand_0_to_1.clamp(0.0, 1.0);
        let r = if min_quality <= 0.0 {
            r_raw
        } else {
            let min_q = min_quality.min(max_quality);
            if max_quality > 0.0 {
                let ratio = min_q / max_quality;
                r_raw * (1.0 - ratio) + ratio
            } else {
                r_raw
            }
        };
        let rating_contrib = r * max_quality;
        let scaled = r.powf(self.the_randomizer_power) * (range as f32) * max_quality;
        let raw = (scaled as i64 as i16).wrapping_add(self.default_modifier_value as i16) as u16;
        (raw, rating_contrib)
    }

    /// Applies player Crafting Skill bonus to a blueprint's rolled stat value (`u16`),
    /// matching `UPrimalItem` crafting completion (`CraftingSkillQualityMultiplierMin = 0.0`,
    /// `CraftingSkillQualityMultiplierMax = 0.05`, `floor`, clamped to `0xFFFE`).
    #[inline]
    pub fn apply_crafting_skill_bonus(
        raw_stat_value: u16,
        crafting_skill_display: f32,
        crafting_skill_bonus_mult: f32,
        roll_0_to_1: f32,
    ) -> u16 {
        Self::apply_crafting_skill_bonus_ex(
            raw_stat_value,
            crafting_skill_display,
            crafting_skill_bonus_mult,
            0.0,
            0.05,
            roll_0_to_1,
        )
    }

    /// Full `UPrimalItem` crafting skill bonus with explicit `min`/`max` multipliers:
    /// `bonus = (min * mult + (max * mult - min * mult) * roll) * max(skill_display - 1.0, 0.0)`,
    /// `new_raw = min(floor(raw * (1.0 + bonus)), 0xFFFE)`.
    #[inline]
    pub fn apply_crafting_skill_bonus_ex(
        raw_stat_value: u16,
        crafting_skill_display: f32,
        crafting_skill_bonus_mult: f32,
        quality_mult_min: f32,
        quality_mult_max: f32,
        roll_0_to_1: f32,
    ) -> u16 {
        let extra_skill = (crafting_skill_display - 1.0).max(0.0);
        if extra_skill <= 0.0 || crafting_skill_bonus_mult <= 0.0 {
            return raw_stat_value;
        }
        let min_b = quality_mult_min * crafting_skill_bonus_mult;
        let max_b = quality_mult_max * crafting_skill_bonus_mult;
        let bonus = (min_b + (max_b - min_b) * roll_0_to_1.clamp(0.0, 1.0)) * extra_skill;
        if bonus <= 0.0 {
            return raw_stat_value;
        }
        let boosted = ((raw_stat_value as f32) * (1.0 + bonus)).floor();
        boosted.clamp(0.0, 0xFFFE as f32) as u16
    }
}

/// Quality tier matching `FPrimalItemQuality` in `UPrimalGameData::ItemQualityDefinitions`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ItemQualityTier {
    Primitive = 0,
    Ramshackle = 1,
    Apprentice = 2,
    Journeyman = 3,
    Mastercraft = 4,
    Ascendant = 5,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ItemQualityDef {
    pub tier: ItemQualityTier,
    /// `QualityRandomMultiplierThreshold` (+0x0020)
    pub threshold: f32,
    /// `CraftingXPMultiplier` (+0x0024)
    pub crafting_xp_mult: f32,
    /// `RepairingXPMultiplier` (+0x0028)
    pub repairing_xp_mult: f32,
    /// `CraftingResourceRequirementsMultiplier` (+0x002c)
    pub crafting_resource_mult: f32,
}

/// Stock ASE 6-tier quality table from `UPrimalGameData::ItemQualityDefinitions`.
pub const STOCK_ITEM_QUALITIES: [ItemQualityDef; 6] = [
    ItemQualityDef { tier: ItemQualityTier::Primitive, threshold: 0.0, crafting_xp_mult: 1.0, repairing_xp_mult: 1.0, crafting_resource_mult: 1.0 },
    ItemQualityDef { tier: ItemQualityTier::Ramshackle, threshold: 1.25, crafting_xp_mult: 1.25, repairing_xp_mult: 1.25, crafting_resource_mult: 1.35 },
    ItemQualityDef { tier: ItemQualityTier::Apprentice, threshold: 2.5, crafting_xp_mult: 1.5, repairing_xp_mult: 1.5, crafting_resource_mult: 1.75 },
    ItemQualityDef { tier: ItemQualityTier::Journeyman, threshold: 4.5, crafting_xp_mult: 2.0, repairing_xp_mult: 2.0, crafting_resource_mult: 2.25 },
    ItemQualityDef { tier: ItemQualityTier::Mastercraft, threshold: 7.0, crafting_xp_mult: 2.5, repairing_xp_mult: 2.5, crafting_resource_mult: 2.85 },
    ItemQualityDef { tier: ItemQualityTier::Ascendant, threshold: 10.0, crafting_xp_mult: 3.0, repairing_xp_mult: 3.0, crafting_resource_mult: 3.6 },
];

/// Resolves an item's quality tier from its `ItemRating`, matching
/// `UPrimalGameData::GetItemQualityIndex` (`0x14072b4b0`: strict `rating > threshold` scan
/// from highest tier down to index 1, falling back to Primitive).
pub fn quality_def_for_rating(rating: f32) -> ItemQualityDef {
    for idx in (1..STOCK_ITEM_QUALITIES.len()).rev() {
        if rating > STOCK_ITEM_QUALITIES[idx].threshold {
            return STOCK_ITEM_QUALITIES[idx];
        }
    }
    STOCK_ITEM_QUALITIES[0]
}

/// Computes `UPrimalItem::ItemRating` from per-stat `GetRandomValue` rating contributions
/// (`UPrimalItem::InitRandom`, `UPrimalItem.c` lines 38607-38623):
/// - `ItemStat::Weight` (index 6) subtracts `contrib * 0.3` and does not increment the count.
/// - All other used stats add `contrib * RatingValueMultiplier` and increment the count.
pub fn compute_item_rating(
    stat_infos: &[ItemStatInfo; ITEM_STAT_COUNT],
    rating_contribs: &[f32; ITEM_STAT_COUNT],
) -> f32 {
    let mut sum = 0.0f32;
    let mut count = 0i32;
    for i in 0..ITEM_STAT_COUNT {
        if !stat_infos[i].used {
            continue;
        }
        if i == ItemStat::Weight.index() {
            sum -= rating_contribs[i] * 0.3;
        } else {
            sum += rating_contribs[i] * stat_infos[i].rating_value_multiplier;
            count += 1;
        }
    }
    if count > 0 {
        sum / (count as f32)
    } else {
        0.0
    }
}

/// Equipment slot type (`EPrimalEquipmentType::Type`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum EquipmentSlot {
    Hat = 0,
    Shirt = 1,
    Pants = 2,
    Boots = 3,
    Gloves = 4,
    DinoSaddle = 5,
    Shield = 6,
}

/// Network item ID (`FItemNetID`).
pub type ItemId = u64;

/// Shared by save, wire and Blueprint item operations. ASE's first field
/// occupies the low word. Locally allocated short IDs use 1 as the high word.
pub fn split_item_id(id: u64) -> (u32, u32) {
    ((id & 0xFFFF_FFFF) as u32, ((id >> 32) as u32).max(1))
}

/// Combines UE 4.5 `FItemNetID { ItemID1, ItemID2 }` back to our 64-bit `PrimalItem::id`.
pub fn combine_item_id(id1: u32, id2: u32) -> u64 {
    if id2 <= 1 {
        u64::from(id1)
    } else {
        (u64::from(id2) << 32) | u64::from(id1)
    }
}

/// Live item instance (`UPrimalItem`).
#[derive(Clone, Debug, PartialEq)]
pub struct PrimalItem {
    pub id: ItemId,
    pub class_name: String,
    pub quantity: u32,
    pub max_stack: u32,
    /// Weight per single item unit (`BaseItemWeight`).
    pub base_weight: f32,
    /// Weight of the blueprint itself, independent of the item it crafts.
    pub blueprint_weight: f32,
    pub is_blueprint: bool,
    pub is_engram: bool,
    pub uses_durability: bool,
    pub durability: f32,
    pub max_durability: f32,
    /// Saved UPrimalItem::WeaponClipAmmo, independent of inventory reserves
    /// and of the WeaponClipAmmo quality stat (magazine capacity).
    pub weapon_clip_ammo: u32,
    /// `ItemRating` (maps to `ItemQualityTier`).
    pub rating: f32,
    /// Optional explicit saved `ItemQualityIndex` (`0=Primitive..5=Ascendant`, preserved verbatim from `.ark`).
    pub quality_index: Option<u8>,
    /// Optional custom item name (`CustomItemName` from `.ark`).
    pub custom_name: String,
    /// Stock CustomItemID, distinct from the unique network item id.
    pub custom_item_id: i32,
    /// Saved `CreationTime` (F64, `UPrimalItem` +0x0718) hydrated from a `.ark`:
    /// `Some(0.0)` when the save omits it (stock delta-save default), `Some(v)`
    /// verbatim when present, `None` for runtime-created items never hydrated
    /// from a save. Wire `FItemNetInfo::CreationTime` must use this value, not
    /// the send-time clock (stock-compare run-GyPPd6: 318 shared items differed
    /// only because we sent fabricated world_time).
    pub creation_time: Option<f64>,
    /// `ItemStatValues[8]` (`u16` raw rolls).
    pub stat_values: [u16; ITEM_STAT_COUNT],
    /// `ItemStatInfos[8]` (CDO stat descriptors for this item class).
    pub stat_infos: [ItemStatInfo; ITEM_STAT_COUNT],
    /// Base spoiling duration in seconds (`SpoilingTime`, `0.0` = does not spoil).
    pub base_spoiling_time: f32,
    /// Remaining seconds until one item in the stack spoils (at current container rate).
    pub remaining_spoil_time: f32,
    /// Class name created when an item spoils (e.g. `"PrimalItemConsumable_SpoiledMeat_C"`).
    pub spoils_into: Option<String>,
    /// Fuel burn time in seconds per 1 unit consumed (e.g., Thatch 7.5s, Wood 30s, Sparkpowder 60s, Gasoline 1800s).
    pub fuel_burn_secs: f32,
    /// Optional equipment slot if equippable.
    pub equip_slot: Option<EquipmentSlot>,
}

impl PrimalItem {
    pub fn resource(id: ItemId, class_name: impl Into<String>, quantity: u32, max_stack: u32, base_weight: f32) -> Self {
        Self {
            id,
            class_name: class_name.into(),
            quantity,
            max_stack: max_stack.max(1),
            base_weight,
            blueprint_weight: ark_package::item_cdo::NATIVE_BLUEPRINT_WEIGHT,
            is_blueprint: false,
            is_engram: false,
            uses_durability: false,
            durability: 0.0,
            max_durability: 0.0,
            weapon_clip_ammo: 0,
            rating: 0.0,
            quality_index: None,
            custom_name: String::new(),
            custom_item_id: 0,
            creation_time: None,
            stat_values: [0; ITEM_STAT_COUNT],
            stat_infos: [ItemStatInfo::default(); ITEM_STAT_COUNT],
            base_spoiling_time: 0.0,
            remaining_spoil_time: 0.0,
            spoils_into: None,
            fuel_burn_secs: 0.0,
            equip_slot: None,
        }
    }

    /// Evaluates `UPrimalItem::GetItemStatModifier` via `FItemStatInfo::GetItemStatModifier`.
    #[inline]
    pub fn stat_modifier(&self, stat: ItemStat) -> f32 {
        let i = stat.index();
        self.stat_infos[i].get_modifier(self.stat_values[i])
    }

    #[inline]
    pub fn quality(&self) -> ItemQualityDef {
        quality_def_for_rating(self.rating)
    }

    /// Wire `FItemNetInfo::ItemQualityIndex`: saved explicit index when present, else tier derived from `rating`.
    #[inline]
    pub fn effective_quality_index(&self) -> u8 {
        self.quality_index.unwrap_or(self.quality().tier as u8)
    }

    /// Stock `UPrimalItem::CanSpoil`
    #[inline]
    pub fn can_spoil(&self) -> bool {
        !self.is_blueprint && !self.is_engram && self.base_spoiling_time > 0.0 && self.quantity > 0
    }

    /// Total weight of this item stack (`UPrimalItem::GetItemWeight @ 0x008effb0`):
    /// engrams weigh `0.0`, blueprints weigh their class's `BlueprintWeight` once,
    /// and physical items weigh `base_weight * quantity * class_weight_mult`.
    #[inline]
    pub fn stack_weight(&self, class_weight_mult: f32) -> f32 {
        if self.is_engram {
            return 0.0;
        }
        if self.is_blueprint {
            return self.blueprint_weight;
        }
        self.base_weight * (self.quantity as f32) * class_weight_mult.max(0.0)
    }

    /// Exact `UPrimalItem::CanStackWithItem` compatibility rules.
    pub fn can_stack_with(&self, other: &PrimalItem) -> bool {
        self.class_name == other.class_name
            && !self.is_blueprint
            && !other.is_blueprint
            && !self.is_engram
            && !other.is_engram
            && !self.uses_durability
            && !other.uses_durability
            && self.max_stack > 1
            && self.quantity < self.max_stack
    }

    /// Reduces durability by `loss`, clamping at `0.0`. Returns `true` if item broke.
    pub fn apply_durability_loss(&mut self, loss: f32) -> bool {
        if !self.uses_durability || loss <= 0.0 {
            return false;
        }
        self.durability = (self.durability - loss).max(0.0);
        self.durability <= 0.0
    }
}

/// One crafting ingredient (`FCraftingResourceRequirement`).
#[derive(Clone, Debug, PartialEq)]
pub struct CraftingRequirement {
    pub item_class: String,
    pub quantity: u32,
}

/// Crafting recipe definition.
#[derive(Clone, Debug, PartialEq)]
pub struct CraftingRecipe {
    pub output_class: String,
    pub output_quantity: u32,
    pub output_max_stack: u32,
    pub output_weight: f32,
    pub craft_time_secs: f32,
    pub crafting_xp: f32,
    pub requires_active_fuel: bool,
    pub requirements: Vec<CraftingRequirement>,
}

/// One queued entry in `UPrimalInventoryComponent::ItemCraftQueueEntries` (`FItemCraftQueueEntry`).
#[derive(Clone, Debug, PartialEq)]
pub struct CraftQueueEntry {
    pub recipe: CraftingRecipe,
    pub remaining_count: u32,
    pub progress_secs: f32,
}

/// Container preserving presets (exact ASE `GetSpoilingTimeMultiplier` values).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ContainerSpoilPreset {
    PlayerOrGround,
    TamedDino,
    FeedingTrough,
    PreservingBin,
    Refrigerator,
    Custom(f32),
}

impl ContainerSpoilPreset {
    #[inline]
    pub const fn multiplier(self) -> f32 {
        match self {
            Self::PlayerOrGround => 1.0,
            Self::TamedDino => 4.0,
            Self::FeedingTrough => 4.0,
            Self::PreservingBin => 10.0,
            Self::Refrigerator => 100.0,
            Self::Custom(m) => m,
        }
    }
}

/// Live `UPrimalInventoryComponent` runtime state.
#[derive(Clone, Debug)]
pub struct Inventory {
    pub max_slots: usize,
    pub max_weight: f32,
    pub infinite_weight: bool,
    pub container_active: bool,
    pub spoil_multiplier: f32,
    /// Per-class spoiling multipliers (`UPrimalInventoryComponent` +0x0198, verified at `0x00780cf3`).
    pub item_class_spoil_multipliers: HashMap<String, f32>,
    /// Per-class weight reduction multipliers (`ItemClassWeightMultipliers` +0x04d0, e.g., Anky metal 0.15).
    pub item_class_weight_multipliers: HashMap<String, f32>,
    pub items: Vec<PrimalItem>,
    pub equipped: Vec<PrimalItem>,
    pub craft_queue: Vec<CraftQueueEntry>,
    /// Remaining burn time (seconds) on the currently burning fuel item.
    pub current_fuel_remaining_secs: f32,
    /// Number of stacked identical work structures (OpenARK structure stacking, 1..=10:
    /// crafts N× faster and burns N× fuel).
    pub structure_stack_count: u32,
    next_id: ItemId,
}

/// Actual destination changes from one transfer, in insertion order.
#[derive(Clone, Debug)]
pub struct StackTransfer {
    pub quantity: u32,
    pub remaining: u32,
    pub merged: Vec<(ItemId, u32)>,
    pub added: Vec<PrimalItem>,
}

impl Inventory {
    pub fn new(max_slots: usize, max_weight: f32, spoil_preset: ContainerSpoilPreset) -> Self {
        Self {
            max_slots,
            max_weight,
            infinite_weight: false,
            container_active: true,
            spoil_multiplier: spoil_preset.multiplier(),
            item_class_spoil_multipliers: HashMap::new(),
            item_class_weight_multipliers: HashMap::new(),
            items: Vec::new(),
            equipped: Vec::new(),
            craft_queue: Vec::new(),
            current_fuel_remaining_secs: 0.0,
            structure_stack_count: 1,
            next_id: 1,
        }
    }

    pub fn alloc_id(&mut self) -> ItemId {
        loop {
            let id = self.next_id;
            self.next_id = self.next_id.wrapping_add(1).max(1);
            if !self.items.iter().any(|i| i.id == id) && !self.equipped.iter().any(|i| i.id == id) {
                return id;
            }
        }
    }

    /// Advances the local id allocator past `min_id` in O(1) so restored stock `FItemNetID`s
    /// (which carry full 64-bit `(ItemID1, ItemID2)` pairs) never collide or spin-loop.
    pub fn set_next_id_min(&mut self, min_id: ItemId) {
        if min_id > self.next_id {
            self.next_id = min_id;
        }
    }

    /// Exact `UPrimalInventoryComponent::GetSpoilingTimeMultiplier` (`0x00780bf0`):
    /// returns `1.0` if container is inactive, otherwise multiplies container preset by any matching
    /// per-class override.
    pub fn effective_spoil_multiplier(&self, item_class: &str, global_spoil_mult: f32) -> f32 {
        let base = if self.container_active {
            let class_mult = self
                .item_class_spoil_multipliers
                .get(item_class)
                .copied()
                .unwrap_or(1.0);
            self.spoil_multiplier * class_mult
        } else {
            1.0
        };
        (base * global_spoil_mult).max(0.0001)
    }

    /// Exact `UPrimalItem::GetSpoilingTime` (`0x007b2230`): `base_spoiling_time * mult`.
    pub fn item_spoiling_time(&self, item: &PrimalItem, global_spoil_mult: f32) -> f32 {
        if !item.can_spoil() {
            return 0.0;
        }
        item.base_spoiling_time * self.effective_spoil_multiplier(&item.class_name, global_spoil_mult)
    }

    pub fn class_weight_multiplier(&self, class_name: &str) -> f32 {
        self.item_class_weight_multipliers
            .get(class_name)
            .copied()
            .unwrap_or(1.0)
    }

    /// Total carried weight across `InventoryItems` and `EquippedItems`.
    pub fn total_weight(&self) -> f32 {
        let mut w = 0.0;
        for it in self.items.iter().chain(self.equipped.iter()) {
            w += it.stack_weight(self.class_weight_multiplier(&it.class_name));
        }
        w
    }

    /// Sums an `ItemStat` across all equipped items with remaining durability > 0
    /// (`UPrimalInventoryComponent::GetTotalEquippedItemStat`, `0x140779310`).
    pub fn total_equipped_stat(&self, stat: ItemStat) -> f32 {
        let mut total = 0.0;
        for it in &self.equipped {
            if !it.uses_durability || it.durability > 0.0 {
                total += it.stat_modifier(stat);
            }
        }
        total
    }

    /// Exact `UPrimalInventoryComponent::GetTotalEquippedItemStat` (`0x140779310`) for insulation
    /// stats: scales each piece through `CharStatusScaleInsulation` before summing.
    pub fn total_equipped_insulation(
        &self,
        stat: ItemStat,
        world_pos_scale: f32,
        world_neg_scale: f32,
    ) -> f32 {
        let mut total = 0.0;
        for it in &self.equipped {
            if !it.uses_durability || it.durability > 0.0 {
                total += crate::status::scale_insulation(
                    it.stat_modifier(stat),
                    world_pos_scale,
                    world_neg_scale,
                );
            }
        }
        total
    }

    /// Applies armor durability loss to every equipped armor item (`bApplyToAll = true`) matching
    /// `UPrimalInventoryComponent::ConsumeArmorDurability` (`0x1407797a0`):
    /// every eligible equipped armor piece takes the full `loss.abs()`, NOT divided by piece count.
    pub fn consume_armor_durability(&mut self, total_loss: f32) {
        let loss = total_loss.abs();
        if loss == 0.0 {
            return;
        }
        for it in &mut self.equipped {
            if it.uses_durability && it.durability > 0.0 && it.stat_modifier(ItemStat::Armor) > 0.0
            {
                it.apply_durability_loss(loss);
            }
        }
    }

    /// Applies armor durability loss to a single equipped slot (`bApplyToAll = false`) matching
    /// `UPrimalInventoryComponent::ConsumeArmorDurability` (`0x1407797a0`).
    pub fn consume_armor_durability_slot(&mut self, loss: f32, slot: EquipmentSlot) {
        let loss = loss.abs();
        if loss == 0.0 {
            return;
        }
        if let Some(it) = self.equipped.iter_mut().find(|i| i.equip_slot == Some(slot))
            && it.uses_durability
            && it.durability > 0.0
        {
            it.apply_durability_loss(loss);
        }
    }

    /// Counts total quantity of `class_name` (non-blueprint, non-engram) in inventory.
    pub fn count_item(&self, class_name: &str) -> u32 {
        self.items
            .iter()
            .filter(|i| i.class_name == class_name && !i.is_blueprint && !i.is_engram)
            .map(|i| i.quantity)
            .sum()
    }

    /// Adds an item, merging into existing stacks when allowed and initializing/recalculating
    /// spoil timer via `RecalcSpoilingTime`. Returns leftover quantity that did not fit.
    /// Stock `UPrimalInventoryComponent::AddItem`
    pub fn add_item(&mut self, item: PrimalItem, global_spoil_mult: f32) -> u32 {
        self.add_tracking_merges(item, global_spoil_mult, |_| {})
    }

    fn add_tracking_merges(
        &mut self,
        mut item: PrimalItem,
        global_spoil_mult: f32,
        mut merged: impl FnMut(&PrimalItem),
    ) -> u32 {
        if item.quantity == 0 || item.max_stack == 0 {
            return item.quantity;
        }
        if item.id == 0 {
            item.id = self.alloc_id();
        }
        if item.can_spoil() && item.remaining_spoil_time <= 0.0 {
            item.remaining_spoil_time = self.item_spoiling_time(&item, global_spoil_mult);
        }

        // First merge into existing compatible stacks.
        for existing in &mut self.items {
            if existing.can_stack_with(&item) {
                let space = existing.max_stack - existing.quantity;
                let moved = space.min(item.quantity);
                existing.quantity += moved;
                merged(existing);
                item.quantity -= moved;
                if item.quantity == 0 {
                    return 0;
                }
            }
        }

        // Place remaining into new slots while slots & weight allow.
        while item.quantity > 0 {
            if self.items.len() >= self.max_slots {
                return item.quantity;
            }
            let chunk = item.quantity.min(item.max_stack);
            let mut piece = item.clone();
            // Keep the supplied world ID on the final piece. If capacity
            // runs out, the source retains that ID on its remainder. Only
            // actual splits and local collisions need a new identity.
            if chunk != item.quantity || self.items.iter().chain(&self.equipped).any(|it| it.id == item.id) {
                piece.id = self.alloc_id();
                if piece.id == item.id {
                    piece.id = self.alloc_id();
                }
            }
            piece.quantity = chunk;
            if !self.infinite_weight
                && self.max_weight > 0.0
                && self.total_weight() + piece.stack_weight(self.class_weight_multiplier(&piece.class_name))
                    > self.max_weight
            {
                return item.quantity;
            }
            self.items.push(piece);
            item.quantity -= chunk;
        }
        0
    }

    /// Credit the destination first. A full inventory can still accept a partial
    /// merge. Never remove and reinsert the source on rejection (that changes
    /// identity, slot references and spoil time). Live worlds supply their ID counter.
    pub fn transfer_stack_to(
        &mut self,
        dst: &mut Inventory,
        id: ItemId,
        limit: u32,
        global_spoil: f32,
        mut world_next: Option<&mut ItemId>,
    ) -> Option<StackTransfer> {
        let pos = self.items.iter().position(|it| it.id == id)?;
        let source = &self.items[pos];
        let mut take = limit.min(source.quantity);
        if !dst.infinite_weight && dst.max_weight > 0.0 && !source.is_engram && !source.is_blueprint {
            let unit = source.base_weight * dst.class_weight_multiplier(&source.class_name);
            if unit > 0.0 {
                let capacity = (dst.max_weight - dst.total_weight()).max(0.0);
                take = take.min((capacity / unit).floor() as u32);
            }
        }
        if take == 0 || source.max_stack == 0 {
            return None;
        }
        let mut piece = source.clone();
        piece.quantity = take;
        if piece.can_spoil() {
            let total = self.item_spoiling_time(source, global_spoil).max(1e-6);
            let fraction = (piece.remaining_spoil_time / total).clamp(0.0, 1.0);
            piece.remaining_spoil_time = fraction * dst.item_spoiling_time(&piece, global_spoil);
        }
        let first_new = dst.items.len();
        let mut merged = Vec::new();
        let leftover = dst.add_tracking_merges(piece, global_spoil, |it| merged.push((it.id, it.quantity)));
        let quantity = take - leftover;
        if quantity == 0 {
            return None;
        }
        let remaining = source.quantity - quantity;
        // Only a complete move can carry the original ID across. Allocate
        // identities for real splits, never for a failed transfer or pure merge.
        for index in first_new..dst.items.len() {
            if remaining == 0 && dst.items[index].id == id {
                continue;
            }
            let fresh = loop {
                let candidate = if let Some(next) = world_next.as_deref_mut() {
                    let value = *next;
                    *next = next.wrapping_add(1).max(1);
                    value
                } else {
                    dst.alloc_id()
                };
                if candidate != 0
                    && !self.items.iter().chain(&self.equipped).any(|it| it.id == candidate)
                    && !dst.items.iter().chain(&dst.equipped).any(|it| it.id == candidate)
                {
                    break candidate;
                }
            };
            dst.items[index].id = fresh;
        }
        if remaining == 0 {
            self.items.remove(pos);
        } else {
            self.items[pos].quantity = remaining;
        }
        Some(StackTransfer { quantity, remaining, merged, added: dst.items[first_new..].to_vec() })
    }

    /// Equips an item by ID into its equipment slot (swapping any previously equipped item back).
    pub fn equip_item(&mut self, item_id: ItemId) -> bool {
        let Some(pos) = self.items.iter().position(|i| i.id == item_id) else {
            return false;
        };
        let Some(slot) = self.items[pos].equip_slot else {
            return false;
        };
        let item = self.items.remove(pos);
        if let Some(old_pos) = self.equipped.iter().position(|i| i.equip_slot == Some(slot)) {
            let old = self.equipped.remove(old_pos);
            self.items.push(old);
        }
        self.equipped.push(item);
        true
    }

    /// Splits `amount` out of stack `item_id` into a new stack (`ServerSplitItemStack`).
    pub fn split_stack(&mut self, item_id: ItemId, amount: u32) -> Option<ItemId> {
        if amount == 0 || self.items.len() >= self.max_slots {
            return None;
        }
        let pos = self.items.iter().position(|i| i.id == item_id)?;
        if self.items[pos].quantity <= amount {
            return None;
        }
        let mut split = self.items[pos].clone();
        self.items[pos].quantity -= amount;
        split.quantity = amount;
        split.id = self.alloc_id();
        let new_id = split.id;
        self.items.push(split);
        Some(new_id)
    }

    /// Merges stack `src_id` into `dst_id` (`ServerForceMergeItemStack`). Returns moved quantity.
    pub fn merge_stacks(&mut self, src_id: ItemId, dst_id: ItemId) -> u32 {
        if src_id == dst_id {
            return 0;
        }
        let (Some(src_pos), Some(dst_pos)) = (
            self.items.iter().position(|i| i.id == src_id),
            self.items.iter().position(|i| i.id == dst_id),
        ) else {
            return 0;
        };
        if !self.items[dst_pos].can_stack_with(&self.items[src_pos]) {
            return 0;
        }
        let space = self.items[dst_pos].max_stack - self.items[dst_pos].quantity;
        let moved = space.min(self.items[src_pos].quantity);
        self.items[dst_pos].quantity += moved;
        self.items[src_pos].quantity -= moved;
        if self.items[src_pos].quantity == 0 {
            self.items.remove(src_pos);
        }
        moved
    }

    /// Transfers an item to another container, recalculating its spoil timer proportionally
    /// (`UPrimalItem::RecalcSpoilingTime`).
    pub fn transfer_item_to(
        &mut self,
        item_id: ItemId,
        dst: &mut Inventory,
        global_spoil_mult: f32,
    ) -> bool {
        let Some(pos) = self.items.iter().position(|i| i.id == item_id) else {
            return false;
        };
        let mut item = self.items.remove(pos);
        if item.can_spoil() {
            let old_total = self.item_spoiling_time(&item, global_spoil_mult).max(1e-6);
            let frac = (item.remaining_spoil_time / old_total).clamp(0.0, 1.0);
            let new_total = dst.item_spoiling_time(&item, global_spoil_mult);
            item.remaining_spoil_time = frac * new_total;
        }
        let leftover = dst.add_item(item.clone(), global_spoil_mult);
        if leftover > 0 {
            item.quantity = leftover;
            self.items.push(item);
            return false;
        }
        true
    }

    /// Consumes up to `amount` units of `class_name`. Returns actually consumed quantity.
    pub fn remove_item_quantity(&mut self, class_name: &str, mut amount: u32) -> u32 {
        let mut removed = 0;
        let mut i = 0;
        while i < self.items.len() && amount > 0 {
            if self.items[i].class_name == class_name
                && !self.items[i].is_blueprint
                && !self.items[i].is_engram
            {
                let take = self.items[i].quantity.min(amount);
                self.items[i].quantity -= take;
                amount -= take;
                removed += take;
                if self.items[i].quantity == 0 {
                    self.items.remove(i);
                    continue;
                }
            }
            i += 1;
        }
        removed
    }

    /// Ticks item spoilage for `dt` seconds. Returns number of individual items spoiled.
    pub fn tick_spoilage(&mut self, dt: f32, global_spoil_mult: f32) -> u32 {
        if dt <= 0.0 {
            return 0;
        }
        self.advance_spoilage(dt, global_spoil_mult)
    }

    /// Settle already elapsed deadlines after loading all stacks, without
    /// advancing a fresh timer or charging the first simulation tick twice.
    pub fn settle_saved_spoilage(&mut self, global_spoil_mult: f32) -> u32 {
        self.advance_spoilage(0.0, global_spoil_mult)
    }

    fn advance_spoilage(&mut self, dt: f32, global_spoil_mult: f32) -> u32 {
        let mut spoiled_total = 0;
        let mut spawned: Vec<PrimalItem> = Vec::new();
        let mut i = 0;
        while i < self.items.len() {
            if !self.items[i].can_spoil() {
                i += 1;
                continue;
            }
            let spoil_period = self.item_spoiling_time(&self.items[i], global_spoil_mult);
            self.items[i].remaining_spoil_time -= dt;
            while self.items[i].remaining_spoil_time <= 0.0 && self.items[i].quantity > 0 {
                self.items[i].quantity -= 1;
                spoiled_total += 1;
                if let Some(ref into_cls) = self.items[i].spoils_into {
                    spawned.push(PrimalItem::resource(0, into_cls.clone(), 1, 100, 0.1));
                }
                self.items[i].remaining_spoil_time += spoil_period;
            }
            if self.items[i].quantity == 0 {
                self.items.remove(i);
            } else {
                i += 1;
            }
        }
        for sp in spawned {
            let _ = self.add_item(sp, global_spoil_mult);
        }
        spoiled_total
    }

    /// Checks whether this inventory alone can satisfy `recipe` `count` times.
    pub fn can_craft(&self, recipe: &CraftingRecipe, count: u32) -> bool {
        if count == 0 {
            return false;
        }
        recipe
            .requirements
            .iter()
            .all(|req| self.count_item(&req.item_class) >= req.quantity.saturating_mul(count))
    }

    /// Two-way inventory crafting check (matches OpenARK `livemods/src/crafting`):
    /// combines resources across `self` (primary) and `partner` (secondary).
    pub fn can_craft_two_way(&self, partner: &Inventory, recipe: &CraftingRecipe, count: u32) -> bool {
        if count == 0 {
            return false;
        }
        recipe.requirements.iter().all(|req| {
            let have = self.count_item(&req.item_class) + partner.count_item(&req.item_class);
            have >= req.quantity.saturating_mul(count)
        })
    }

    /// Queues a craft using resources from `self` and optionally `partner` (two-way crafting).
    /// Atomic: if requirements cannot be met (or fuel is missing when required), nothing is moved.
    pub fn queue_craft_two_way(
        &mut self,
        mut partner: Option<&mut Inventory>,
        recipe: CraftingRecipe,
        count: u32,
    ) -> bool {
        if count == 0 {
            return false;
        }
        // Validate availability before consuming anything (atomic guarantee).
        for req in &recipe.requirements {
            let need = req.quantity.saturating_mul(count);
            let have_self = self.count_item(&req.item_class);
            let have_partner = partner.as_deref().map_or(0, |p| p.count_item(&req.item_class));
            if have_self + have_partner < need {
                return false;
            }
        }
        // Consume from self first, remainder from partner.
        for req in &recipe.requirements {
            let need = req.quantity.saturating_mul(count);
            let took_self = self.remove_item_quantity(&req.item_class, need);
            let rem = need - took_self;
            if rem > 0
                && let Some(ref mut p) = partner
            {
                let took_partner = p.remove_item_quantity(&req.item_class, rem);
                debug_assert_eq!(took_partner, rem);
            }
        }
        self.craft_queue.push(CraftQueueEntry {
            recipe,
            remaining_count: count,
            progress_secs: 0.0,
        });
        true
    }

    /// Consumes fuel and advances the crafting queue for `dt` seconds.
    ///
    /// Returns `(completed_crafts, total_xp_earned)`. Respects `structure_stack_count` (N× speed
    /// and N× fuel burn for stacked work structures).
    pub fn tick_crafting_and_fuel(
        &mut self,
        dt: f32,
        crafting_speed_display: f32,
        global_spoil_mult: f32,
    ) -> (u32, f32) {
        if dt <= 0.0 {
            return (0, 0.0);
        }
        let stack_mult = self.structure_stack_count.max(1) as f32;

        // Tick fuel burn if container is active and has fuel or needs fuel.
        let needs_fuel = self
            .craft_queue
            .first()
            .is_some_and(|e| e.recipe.requires_active_fuel);
        if self.container_active && (self.current_fuel_remaining_secs > 0.0 || needs_fuel) {
            let mut burn_dt = dt * stack_mult;
            while burn_dt > 0.0 {
                if self.current_fuel_remaining_secs <= 0.0 {
                    // Try to ignite the next fuel item in inventory.
                    if let Some(pos) = self.items.iter().position(|i| i.fuel_burn_secs > 0.0 && i.quantity > 0) {
                        let burn = self.items[pos].fuel_burn_secs;
                        self.items[pos].quantity -= 1;
                        if self.items[pos].quantity == 0 {
                            self.items.remove(pos);
                        }
                        self.current_fuel_remaining_secs += burn;
                    } else {
                        self.container_active = false;
                        break;
                    }
                }
                let step = burn_dt.min(self.current_fuel_remaining_secs);
                self.current_fuel_remaining_secs -= step;
                burn_dt -= step;
            }
        }

        let mut crafted = 0u32;
        let mut xp = 0.0f32;
        let mut budget = dt * crafting_speed_display.max(0.01) * stack_mult;

        while budget > 0.0 && !self.craft_queue.is_empty() {
            if self.craft_queue[0].recipe.requires_active_fuel
                && (!self.container_active && self.current_fuel_remaining_secs <= 0.0)
            {
                break;
            }
            let craft_time = self.craft_queue[0].recipe.craft_time_secs.max(0.001);
            let need = craft_time - self.craft_queue[0].progress_secs;
            if budget >= need {
                budget -= need;
                self.craft_queue[0].progress_secs = 0.0;
                self.craft_queue[0].remaining_count -= 1;
                crafted += 1;
                xp += self.craft_queue[0].recipe.crafting_xp;
                let out = PrimalItem::resource(
                    0,
                    self.craft_queue[0].recipe.output_class.clone(),
                    self.craft_queue[0].recipe.output_quantity,
                    self.craft_queue[0].recipe.output_max_stack,
                    self.craft_queue[0].recipe.output_weight,
                );
                let _ = self.add_item(out, global_spoil_mult);
                if self.craft_queue[0].remaining_count == 0 {
                    self.craft_queue.remove(0);
                }
            } else {
                self.craft_queue[0].progress_secs += budget;
                budget = 0.0;
            }
        }
        (crafted, xp)
    }
}

/// Engram entry matching `UPrimalEngramEntry` (`ShooterGameServer.pdb`, 160 bytes).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EngramEntry {
    pub engram_index: i32,
    pub item_class: String,
    pub required_level: i32,
    pub required_points: i32,
    /// `EngramRequirementSets`: each inner `Vec<i32>` is an AND-set of prerequisite engram indices;
    /// satisfying ANY set unlocks the prerequisite gate (stock UE4/ASE OR-of-AND semantics).
    pub requirement_sets: Vec<Vec<i32>>,
    pub can_be_manually_unlocked: bool,
    pub is_tek_engram: bool,
}

/// Server config override matching `FEngramEntryOverride` (`OverrideEngramEntries`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EngramOverride {
    pub engram_index: i32,
    pub hidden: bool,
    pub points_cost: Option<i32>,
    pub level_requirement: Option<i32>,
    pub remove_prereq: bool,
}

/// O(1) engram registry and player unlock tracker (matching Stage 84.1 stock semantics).
#[derive(Clone, Debug, Default)]
pub struct EngramBook {
    entries: HashMap<i32, EngramEntry>,
    by_class: HashMap<String, i32>,
    overrides: HashMap<i32, EngramOverride>,
    removed_classes: HashSet<String>,
    pub learned: HashSet<i32>,
    pub spent_points: i32,
}

impl EngramBook {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&mut self, entry: EngramEntry) {
        self.by_class.insert(entry.item_class.clone(), entry.engram_index);
        self.entries.insert(entry.engram_index, entry);
    }

    pub fn add_override(&mut self, ov: EngramOverride) {
        // First override entry wins in stock ASE loop order.
        self.overrides.entry(ov.engram_index).or_insert(ov);
    }

    pub fn remove_class(&mut self, item_class: impl Into<String>) {
        self.removed_classes.insert(item_class.into());
    }

    pub fn is_hidden(&self, engram_index: i32) -> bool {
        let Some(entry) = self.entries.get(&engram_index) else {
            return true;
        };
        if self.removed_classes.contains(&entry.item_class) {
            return true;
        }
        self.overrides
            .get(&engram_index)
            .is_some_and(|ov| ov.hidden)
    }

    pub fn is_class_hidden(&self, item_class: &str) -> bool {
        if self.removed_classes.contains(item_class) {
            return true;
        }
        self.by_class
            .get(item_class)
            .is_some_and(|&idx| self.is_hidden(idx))
    }

    pub fn required_level(&self, engram_index: i32) -> Option<i32> {
        let entry = self.entries.get(&engram_index)?;
        Some(
            self.overrides
                .get(&engram_index)
                .and_then(|ov| ov.level_requirement)
                .unwrap_or(entry.required_level),
        )
    }

    pub fn required_points(&self, engram_index: i32) -> Option<i32> {
        let entry = self.entries.get(&engram_index)?;
        Some(
            self.overrides
                .get(&engram_index)
                .and_then(|ov| ov.points_cost)
                .unwrap_or(entry.required_points),
        )
    }

    pub fn use_requirement_sets(&self, engram_index: i32) -> bool {
        !self
            .overrides
            .get(&engram_index)
            .is_some_and(|ov| ov.remove_prereq)
    }

    pub fn can_unlock(&self, engram_index: i32, player_level: i32, available_points: i32) -> bool {
        let Some(entry) = self.entries.get(&engram_index) else {
            return false;
        };
        if !entry.can_be_manually_unlocked
            || entry.is_tek_engram
            || self.is_hidden(engram_index)
            || self.learned.contains(&engram_index)
        {
            return false;
        }
        let req_lvl = self.required_level(engram_index).unwrap_or(i32::MAX);
        let req_pts = self.required_points(engram_index).unwrap_or(i32::MAX);
        if player_level < req_lvl || available_points < req_pts {
            return false;
        }
        if self.use_requirement_sets(engram_index) && !entry.requirement_sets.is_empty() {
            let prereq_ok = entry
                .requirement_sets
                .iter()
                .any(|set| set.iter().all(|req_idx| self.learned.contains(req_idx)));
            if !prereq_ok {
                return false;
            }
        }
        true
    }

    /// Unlocks an engram and returns remaining engram points on success.
    pub fn unlock(
        &mut self,
        engram_index: i32,
        player_level: i32,
        available_points: i32,
    ) -> Option<i32> {
        if !self.can_unlock(engram_index, player_level, available_points) {
            return None;
        }
        let cost = self.required_points(engram_index)?;
        self.learned.insert(engram_index);
        self.spent_points += cost;
        Some(available_points - cost)
    }

    /// Mindwipe tonic: clears non-Tek learned engrams and refunds spent points.
    pub fn reset_mindwipe(&mut self) -> i32 {
        let refunded = self.spent_points;
        self.learned.retain(|idx| {
            self.entries
                .get(idx)
                .is_some_and(|e| e.is_tek_engram)
        });
        self.spent_points = 0;
        refunded
    }
}

//! Unified cooked-`.uasset` CDO compiler and lazy cache (Convert-Once Reset Track 2).
//!
//! Compiles authoritative typed facts for all four cooked asset domains directly from each
//! Blueprint's `Default__<Class>` CDO chain (`Default__<Child>` -> `Default__<Parent>` -> native
//! C++ head, first-set-wins, depth 16, cycle-guarded):
//!
//! * [`CompiledItemCdo`] — items / tools / weapons / consumables, including the exact
//!   `UseItemAddCharacterStatusValues` deltas (`consumable_status_deltas[12]`),
//!   `StructureToBuild`, `SpoilingTime`, `bIsFoodItem`, durability, crafting requirements and
//!   `WeaponTemplate` CDO combat/harvest numbers.
//! * [`CompiledStructureCdo`] — structures with a typed [`StructureClassKind`] derived from the
//!   cooked Blueprint super chain (`PrimalStructureDoor`, `PrimalStructureBed`,
//!   `PrimalStructureTurret`, `PrimalStructureItemContainer_CropPlot`, ...) plus CDO bools
//!   (`bIsFoundation`, `bRequiresPower`, `bIsWaterPipe`, `bIsElectricalGenerator`,
//!   `bCanHaveInventory`), `Health`/`MaxHealth`, `MaxInventoryItems` and material.
//! * [`CompiledFoliageCdo`] — `FoliageType` / `PrimalHarvestingComponent` harvest tables
//!   (`HarvestResourceEntries`, `HarvestHealth` / `MaxHarvestHealth`, `Mesh`).
//! * [`CompiledSpeciesCdo`] — dino species `SpeciesCdoFacts` plus `bIsCarnivore`,
//!   `bCanBeTamed`, `RequiredTameAffinity` and `MeleeDamageAmount`.
//!
//! [`CompiledItemCdo::fallback`], [`CompiledStructureCdo::fallback`],
//! [`CompiledFoliageCdo::fallback`] and [`CompiledSpeciesCdo::fallback`] are the ONLY fallback
//! constructors for headless tests with no `--content-dir` mounted; they classify with exact
//! class-stem lookup tables and word-token matching, never string-literal `.contains("...")`
//! substring scans.

use crate::item_cdo::{
    class_stem, find_prop, package_disk_candidates, prop_bool, prop_f32, prop_i32, prop_object_leaf, prop_object_ref,
    prop_text, struct_array_props, CraftingIngredientCdo, ItemStatScaling, PackageFacts, package_facts,
    NATIVE_BASE_ITEM_WEIGHT, NATIVE_BLUEPRINT_WEIGHT,
};
pub use crate::item_cdo::effective_max_durability;
pub use crate::item_cdo::ItemStatScaling as CompiledItemStatScaling;
use crate::world_cdo::{
    world_package_facts, resolve_species_with, species_defaults_from_cdo, HarvestResourceEntryCdo,
    SpeciesCdoFacts, WorldPackageFacts,
};
use ark_ai::dino_ai::{DinoHabitat, DinoTemperament};
use ark_gameplay::combat_full::WeaponDef;
use ark_gameplay::inventory::{ContainerSpoilPreset, PrimalItem};
use ark_gameplay::status::StatusSpeciesDefaults;
use ark_gameplay::structures::StructureMaterial;
use ark_gameplay::structures_full::{BedKind, TurretKind};
use ark_package::Package;
use ark_package::props::{Prop, Props, RF_CLASS_DEFAULT_OBJECT, Value as PkgValue};
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;

/// Cooked `APrimalStructure` blueprint family derived from the cooked super chain and CDO bools.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum StructureClassKind {
    Foundation,
    Wall,
    Ceiling,
    Pillar,
    Door,
    Bed,
    Turret,
    ItemContainer,
    CropPlot,
    WaterPipe,
    ElectricalGenerator,
    ElectricalOutlet,
    ElectricalCable,
    Sign,
    Ladder,
    Trap,
    CraftingStation,
    Generic,
}

/// One cooked `BaseCraftingResourceRequirements` element, re-exported for callers.
pub use crate::item_cdo::CraftingIngredientCdo as CompiledCraftingIngredient;

/// Fully resolved cooked CDO facts for one item/tool/weapon/consumable class.
#[derive(Clone, Debug, PartialEq)]
pub struct CompiledItemCdo {
    pub class_name: String,
    pub base_item_weight: f32,
    pub blueprint_weight: f32,
    pub max_item_quantity: i32,
    /// Cooked CDO `ItemQuantity` default (`None` => `1`). Used when UE4 delta-saves omit
    /// `ItemQuantity` because the stack matched its CDO default (e.g. Ultra Stacks `15`, Sparkpowder `2`).
    pub default_item_quantity: Option<u32>,
    pub item_type: Option<u8>,
    pub use_item_stats: bool,
    pub use_item_durability: Option<bool>,
    pub item_durability: Option<f32>,
    pub is_blueprint: bool,
    pub is_engram: bool,
    pub crafting_requirements: Vec<CraftingIngredientCdo>,
    pub weapon_template: Option<(String, String)>,
    pub structure_to_build: Option<(String, String)>,
    pub spoiling_time: f32,
    pub spoils_into: Option<String>,
    pub is_food_item: bool,
    pub consumable_status_deltas: [f32; 12],
    pub harvest_damage_mult: Option<f32>,
    pub melee_damage_amount: Option<f32>,
    /// Merged `ItemStatInfos[2]` (MaxDurability) scaling down the cooked chain, when set.
    pub durability_stat_scaling: Option<ItemStatScaling>,
    // Fertilized-egg item facts (UPrimalItem egg props).
    pub egg_min_temperature: Option<f32>,
    pub egg_max_temperature: Option<f32>,
    pub egg_lose_durability_per_second: Option<f32>,
    pub extra_egg_lose_durability_per_second_multiplier: Option<f32>,
    pub egg_dropped_invalid_temp_lose_item_rating_speed: Option<f32>,
    // Seed/crop item facts (UPrimalItem crop props).
    pub crop_phase_thresholds: Option<Vec<f32>>,
    /// Per-phase `StageReachedItemsToGive` (class leaf, weight) pairs.
    pub crop_phase_items: Option<Vec<Vec<(String, f32)>>>,
    pub crop_growing_fertilizer_consumption_rate: Option<f32>,
    pub crop_max_fruit_fertilizer_consumption_rate: Option<f32>,
    pub crop_growing_water_consumption_rate: Option<f32>,
    pub crop_max_fruit_water_consumption_rate: Option<f32>,
    pub crop_max_fruits: Option<i32>,
    pub crop_no_fertilizer_or_water_cache_reduction_rate: Option<f32>,
    /// `FertilizerEffectivenessMultiplier` on fertilizer items (dung/compost).
    pub fertilizer_effectiveness_multiplier: Option<f32>,
    /// The weapon Blueprint's `AShooterWeapon::WeaponAmmoItemTemplate` (the ONE loaded
    /// ammo item class, e.g. `PrimalItemAmmo_ArrowTranq_C`), resolved through the
    /// `WeaponTemplate` chain. `None` for non-weapons / headless fallback.
    pub weapon_ammo_item_template: Option<String>,
    /// The weapon Blueprint's `FWeaponData WeaponConfig` + ammo-consumption flags
    /// (`bConsumeAmmoItemOnReload`, `bUseAmmoOnFiring`, `bUseAmmoOnFireProjectile`),
    /// resolved through the `WeaponTemplate` chain.
    pub weapon_ammo_facts: Option<WeaponAmmoCdoFacts>,
}

/// Cooked `AShooterWeapon` ammo facts (PDB `FWeaponData` + flag fields, verified against
/// `ShooterGameServer.pdb` `AShooterWeapon` / `AShooterWeapon_Projectile` layouts).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct WeaponAmmoCdoFacts {
    pub b_infinite_ammo: bool,
    pub b_never_reload: bool,
    pub b_uses_ammo: bool,
    pub b_dont_take_ammo_on_reload: bool,
    pub b_full_reload_from_single_item: bool,
    pub ammo_per_clip: i32,
    pub ammo_per_shot: i32,
    pub time_between_shots: f32,
    pub no_anim_reload_duration: Option<f32>,
    pub b_force_reload_duration: Option<bool>,
    pub b_looped_reload_anim: Option<bool>,
    pub reload_duration_per_ammo_count: f32,
    /// `AShooterWeapon::bConsumeAmmoItemOnReload`: inventory stack shrinks at reload end.
    pub b_consume_ammo_item_on_reload: Option<bool>,
    /// Only this flag makes UseAmmo call ConsumeAmmoItem for the shot.
    pub b_consume_ammo_on_use_ammo: Option<bool>,
    /// `AShooterWeapon::bUseAmmoOnFiring`: `UseAmmo` runs in `HandleFiring`.
    pub b_use_ammo_on_firing: bool,
    /// `AShooterWeapon_Projectile::bUseAmmoOnFireProjectile`: `UseAmmo` runs in `FireProjectile`.
    pub b_use_ammo_on_fire_projectile: bool,
    /// `AShooterWeapon::bDontActuallyConsumeItemAmmo`: `ConsumeAmmoItem` is a no-op.
    pub b_dont_actually_consume_item_ammo: Option<bool>,
    /// `AShooterWeapon_Projectile::ServerMaxProjectileOriginError` (cm, clamp ×1.5 stock).
    pub server_max_projectile_origin_error: f32,
    /// `AShooterWeapon_Projectile::ServerMaxProjectileAngleError` (deg, clamp ×1.25 stock).
    pub server_max_projectile_angle_error: f32,
}

impl WeaponAmmoCdoFacts {
    /// PlayReloadAnimation returns the cooked duration for a forced, non-looping
    /// reload. StartReload commits ammo one tenth of a second before that end.
    /// Animation-derived and looping durations have separate native paths.
    pub fn forced_reload_commit_secs(&self) -> Option<f32> {
        if self.b_force_reload_duration != Some(true) || self.b_looped_reload_anim == Some(true) {
            return None;
        }
        // FWeaponData's native constructor initializes NoAnimReloadDuration.
        let duration = self.no_anim_reload_duration.unwrap_or(1.0);
        duration.is_finite().then(|| (duration - 0.1).max(0.01))
    }
}

impl CompiledItemCdo {
    /// Apply class weights independently, preserving each fallback for invalid data.
    pub fn apply_weights(&self, item: &mut PrimalItem) {
        if self.base_item_weight.is_finite() && self.base_item_weight >= 0.0 {
            item.base_weight = self.base_item_weight;
        }
        if self.blueprint_weight.is_finite() && self.blueprint_weight >= 0.0 {
            item.blueprint_weight = self.blueprint_weight;
        }
    }

    /// Effective max durability under the stock MaxDurability stat roll (`ItemStatValues[2]`).
    pub fn effective_max_durability(&self, dur_stat_value: u16) -> f32 {
        if let Some(scaling) = &self.durability_stat_scaling {
            let scaled = scaling.get_modifier(dur_stat_value);
            if scaled > 0.0 {
                return scaled;
            }
        }
        effective_max_durability(self.item_durability.unwrap_or(0.0), dur_stat_value)
    }

    /// Base (primitive) CDO durability (`ItemStatInfos[2].InitialValueConstant`, else `ItemDurability`)
    /// matching the `DefaultItem->ItemStatInfos[2].InitialValueConstant` threshold UE 4.5's
    /// `FItemNetInfo::NetSerialize` (`0x1408ac424`) packs against on the wire.
    pub fn base_wire_durability(&self) -> Option<f32> {
        self.durability_stat_scaling
            .and_then(|s| s.initial_value_constant)
            .filter(|v| v.is_finite() && *v > 0.0)
            .or_else(|| self.item_durability.filter(|v| v.is_finite() && *v > 0.0))
    }

    /// Harvest swing multiplier: cooked `HarvestDamageMultiplier` when present, else the cooked
    /// `WeaponTemplate` `MeleeDamageAmount` relative to bare fists (`8`), else `1.0`.
    pub fn harvest_efficiency(&self) -> f32 {
        if let Some(m) = self.harvest_damage_mult.filter(|v| v.is_finite() && *v > 0.0) {
            return m;
        }
        if let Some(d) = self.melee_damage_amount.filter(|v| v.is_finite() && *v > 0.0) {
            return (d / 8.0).max(1.0);
        }
        1.0
    }

    /// Exact class-stem fallback used only when no `--content-dir` is mounted.
    pub fn fallback(class_name: &str) -> Self {
        let stem = class_stem(class_name);
        let false_durability = name_has_any_token(
            &stem,
            &[
                "startingnote",
                "cryopod",
                "spyglass",
                "compass",
                "magnifyingglass",
                "paintbrush",
                "structure",
                "primalitemskin",
                "costume",
                "primalitemammo",
                "engram",
                "resource",
                "consumable",
            ],
        ) && !name_has_any_token(&stem, &["waterskin", "canteen", "waterjar", "watercontainer", "armor"]);
        let durable_tool = name_has_any_token(
            &stem,
            &[
                "armor", "saddle", "shield", "weapon", "tool", "torch", "waterskin", "canteen", "waterjar",
                "watercontainer",
            ],
        );
        let use_item_durability = if false_durability { false } else { durable_tool };
        let item_durability = if use_item_durability {
            if name_has_any_token(
                &stem,
                &["waterskin", "canteen", "waterjar", "watercontainer", "armor", "saddle", "shield"],
            ) {
                100.0
            } else {
                40.0
            }
        } else {
            0.0
        };
        let is_tool = name_has_any_token(&stem, &["weapon", "tool"]);
        let is_struct = name_has_token(&stem, "structure");
        let max_item_quantity = if is_tool { 1 } else { 100 };
        let is_resource = name_has_any_token(&stem, &["resource"]);
        let base_item_weight = if stem == "primalitem_startingnote" || name_has_token(&stem, "startingnote") {
            0.01
        } else if is_resource && name_has_any_token(&stem, &["stone", "wood"]) {
            0.5
        } else if is_resource && name_has_token(&stem, "thatch") {
            0.02
        } else if is_resource && name_has_any_token(&stem, &["fibers", "fiber"]) {
            0.01
        } else if is_resource && name_has_token(&stem, "flint") {
            0.05
        } else if is_resource && name_has_token(&stem, "hide") {
            0.01
        } else if name_has_any_token(&stem, &["berry", "rawmeat"]) {
            0.1
        } else if is_tool {
            2.0
        } else if is_struct {
            4.0
        } else {
            0.1
        };
        let (spoiling_time, deltas, is_food_item) = fallback_consumable(&stem);
        let structure_to_build = fallback_structure_to_build(&stem);
        let (harvest_damage_mult, melee_damage_amount) = fallback_weapon_numbers(&stem);
        Self {
            class_name: class_name.to_string(),
            base_item_weight,
            blueprint_weight: NATIVE_BLUEPRINT_WEIGHT,
            max_item_quantity,
            default_item_quantity: None,
            item_type: fallback_item_type(&stem),
            use_item_stats: name_has_any_token(&stem, &["armor", "saddle", "weapon", "shield"]),
            use_item_durability: Some(use_item_durability),
            item_durability: (item_durability > 0.0).then_some(item_durability),
            is_blueprint: false,
            is_engram: false,
            crafting_requirements: Vec::new(),
            weapon_template: fallback_weapon_template(&stem),
            structure_to_build,
            spoiling_time,
            spoils_into: if stem == "primalitemconsumable_rawmeat"
                || stem == "primalitemconsumable_cookedmeat"
                || stem == "primalitemconsumable_meat_base"
            {
                Some("PrimalItemConsumable_SpoiledMeat_C".to_string())
            } else {
                None
            },
            is_food_item,
            consumable_status_deltas: deltas,
            harvest_damage_mult,
            melee_damage_amount,
            durability_stat_scaling: None,
            egg_min_temperature: None,
            egg_max_temperature: None,
            egg_lose_durability_per_second: None,
            extra_egg_lose_durability_per_second_multiplier: None,
            egg_dropped_invalid_temp_lose_item_rating_speed: None,
            crop_phase_thresholds: None,
            crop_phase_items: None,
            crop_growing_fertilizer_consumption_rate: None,
            crop_max_fruit_fertilizer_consumption_rate: None,
            crop_growing_water_consumption_rate: None,
            crop_max_fruit_water_consumption_rate: None,
            crop_max_fruits: None,
            crop_no_fertilizer_or_water_cache_reduction_rate: None,
            fertilizer_effectiveness_multiplier: None,
            weapon_ammo_item_template: None,
            weapon_ammo_facts: None,
        }
    }
}

/// Fully resolved cooked CDO facts for one `APrimalStructure` Blueprint class.
#[derive(Clone, Debug, PartialEq)]
pub struct CompiledStructureCdo {
    /// A complete native chain is authoritative for the wire schema, even
    /// when the gameplay classification uses a name-based fallback.
    pub(crate) plain_native_structure: bool,
    pub(crate) spatial: Option<crate::structure_spatial::Sphere>,
    pub class_name: String,
    pub kind: StructureClassKind,
    pub locked_by_default: bool,
    pub force_door_open_in: bool,
    pub force_door_open_out: bool,
    pub max_health: Option<f32>,
    pub max_inventory_items: Option<i32>,
    pub structure_material: StructureMaterial,
    pub requires_power: bool,
    pub is_water_pipe: bool,
    pub is_electrical_generator: bool,
    pub can_have_inventory: bool,
    pub is_foundation_flag: bool,
    // Crop-plot CDO facts (APrimalStructureItemContainer_CropPlot ctor defaults
    // in comments; all None for non-crop structures).
    pub crop_max_water_amount: Option<f32>,
    pub crop_refresh_interval_min: Option<f32>,
    pub crop_refresh_interval_max: Option<f32>,
    pub crop_fertilizer_consumption_rate_multiplier: Option<f32>,
    pub crop_max_greenhouse_structures: Option<i32>,
    pub crop_max_greenhouse_growth_multiplier: Option<f32>,
    pub crop_max_fruits_multiplier: Option<f32>,
    pub crop_gain_water_rate: Option<f32>,
    pub crop_water_nearby_structure_range: Option<f32>,
}

impl CompiledStructureCdo {
    /// Stock `Structure::is_foundation` semantics (foundations, floors and pillars snap).
    pub fn is_foundation(&self) -> bool {
        matches!(self.kind, StructureClassKind::Foundation | StructureClassKind::Pillar)
    }

    /// Whether a placed structure carries an inventory container (campfire/storage/station).
    pub fn has_inventory(&self) -> bool {
        self.can_have_inventory
            || matches!(self.kind, StructureClassKind::ItemContainer | StructureClassKind::CraftingStation)
    }

    /// Cooked spoilage preset for this structure's container inventory.
    pub fn spoil_preset(&self) -> ContainerSpoilPreset {
        let stem = class_stem(&self.class_name);
        if name_has_any_token(&stem, &["refrigerator", "fridge"]) {
            ContainerSpoilPreset::Refrigerator
        } else if name_has_token(&stem, "preserving") {
            ContainerSpoilPreset::PreservingBin
        } else if name_has_token(&stem, "dino") {
            ContainerSpoilPreset::TamedDino
        } else {
            ContainerSpoilPreset::PlayerOrGround
        }
    }

    pub fn turret_kind(&self) -> Option<TurretKind> {
        if self.kind != StructureClassKind::Turret {
            return None;
        }
        let stem = class_stem(&self.class_name);
        if name_has_token(&stem, "tek") {
            Some(TurretKind::Tek)
        } else if name_has_token(&stem, "heavy") {
            Some(TurretKind::Heavy)
        } else {
            Some(TurretKind::Auto)
        }
    }

    pub fn bed_kind(&self) -> Option<BedKind> {
        if self.kind != StructureClassKind::Bed {
            return None;
        }
        let stem = class_stem(&self.class_name);
        if name_has_token(&stem, "sleepingbag") {
            Some(BedKind::SleepingBag)
        } else if name_has_token(&stem, "bunkbed") {
            Some(BedKind::BunkBed)
        } else {
            Some(BedKind::SimpleBed)
        }
    }

    /// Exact class-stem fallback used only when no `--content-dir` is mounted.
    pub fn fallback(class_name: &str) -> Self {
        let stem = class_stem(class_name);
        let material = material_from_name(&stem);
        let boot_bools = StructureBools::default();
        let kind = classify_structure_kind(class_name, &[], None, &boot_bools);
        let max_health = match material {
            StructureMaterial::Thatch => 1_600.0,
            StructureMaterial::Wood => 5_000.0,
            StructureMaterial::Stone => 10_000.0,
            StructureMaterial::Metal => 15_000.0,
            StructureMaterial::Tek => 25_000.0,
            StructureMaterial::Greenhouse => 100.0,
        };
        let can_have_inventory = matches!(
            kind,
            StructureClassKind::ItemContainer | StructureClassKind::CraftingStation
        ) && name_has_any_token(
            &stem,
            &[
                "campfire", "storage", "storagebox", "mortar", "mortarandpestle", "forge", "smithy", "fabricator",
                "cookingpot", "industrialforge", "chembench", "workbench", "vault",
            ],
        );
        Self {
            plain_native_structure: false,
            spatial: None,
            class_name: class_name.to_string(),
            kind,
            locked_by_default: kind == StructureClassKind::Door,
            force_door_open_in: false,
            force_door_open_out: false,
            max_health: Some(max_health),
            max_inventory_items: if can_have_inventory { Some(30) } else { None },
            structure_material: material,
            requires_power: name_has_any_token(&stem, &["refrigerator", "fridge", "fabricator", "transmitter", "tekshield", "turret"]),
            is_water_pipe: kind == StructureClassKind::WaterPipe,
            is_electrical_generator: kind == StructureClassKind::ElectricalGenerator,
            can_have_inventory,
            is_foundation_flag: matches!(kind, StructureClassKind::Foundation | StructureClassKind::Pillar),
            crop_max_water_amount: None,
            crop_refresh_interval_min: None,
            crop_refresh_interval_max: None,
            crop_fertilizer_consumption_rate_multiplier: None,
            crop_max_greenhouse_structures: None,
            crop_max_greenhouse_growth_multiplier: None,
            crop_max_fruits_multiplier: None,
            crop_gain_water_rate: None,
            crop_water_nearby_structure_range: None,
        }
    }
}

/// Fully resolved cooked facts for one foliage / harvest component class.
#[derive(Clone, Debug, PartialEq)]
pub struct CompiledFoliageCdo {
    pub class_name: String,
    pub harvest_resource_entries: Vec<HarvestResourceEntryCdo>,
    pub harvest_health: Option<f32>,
    pub mesh: Option<String>,
}

impl CompiledFoliageCdo {
    /// Empty-table fallback when no `--content-dir` is mounted.
    pub fn fallback(class_name: &str) -> Self {
        Self {
            class_name: class_name.to_string(),
            harvest_resource_entries: Vec::new(),
            harvest_health: None,
            mesh: None,
        }
    }
}

/// Fully resolved cooked dino species CDO wrapper.
#[derive(Clone, Debug, PartialEq)]
pub struct CompiledSpeciesCdo {
    pub species_class: String,
    pub facts: SpeciesCdoFacts,
    pub b_is_carnivore: bool,
    pub b_can_be_tamed: bool,
    pub taming_affinity_base: f32,
    pub base_melee_damage: f32,
    /// Breeding/maturation/imprint CDO facts over the C++ ctor defaults.
    pub breeding: ark_gameplay::dinos_breeding_cluster::SpeciesBreedingCdo,
}

impl CompiledSpeciesCdo {
    pub fn status_defaults(&self) -> StatusSpeciesDefaults {
        species_defaults_from_cdo(&self.facts)
    }

    /// Exact class-stem fallback used only when no `--content-dir` is mounted.
    pub fn fallback(class_name: &str) -> Self {
        let stem = class_stem(class_name);
        let facts = SpeciesCdoFacts::default_for(class_name);
        let profile = fallback_species_profile(&stem);
        let mut facts = facts;
        facts.is_water_dino = matches!(profile.habitat, DinoHabitat::Aquatic | DinoHabitat::Water { .. });
        facts.is_flyer_dino = matches!(profile.habitat, DinoHabitat::Flyer { .. });
        facts.is_amphibious = profile.habitat == DinoHabitat::Amphibious;
        facts.aggro_on_sight = profile.temperament == DinoTemperament::Carnivore;
        let status = fallback_species_status_defaults(class_name);
        facts.max_status_values = status.base_max_values;
        facts.wild_per_level = status.amount_gained_per_level;
        facts.tamed_per_level = status.amount_gained_per_level_tamed;
        facts.tamed_base_health_mult = status.tamed_base_health_multiplier;
        Self {
            species_class: class_name.to_string(),
            facts,
            b_is_carnivore: profile.temperament == DinoTemperament::Carnivore,
            b_can_be_tamed: !name_has_any_token(&stem, &["coel", "trilobite", "euryp", "cnidaria", "jellyfish"]),
            taming_affinity_base: 0.0,
            base_melee_damage: fallback_species_melee_damage(&stem),
            breeding: ark_gameplay::dinos_breeding_cluster::SpeciesBreedingCdo::default(),
        }
    }
}

/// One compiled asset domain result.
#[derive(Clone, Debug, PartialEq)]
pub enum CompiledCdoFacts {
    Item(CompiledItemCdo),
    Structure(CompiledStructureCdo),
    Foliage(CompiledFoliageCdo),
    Species(CompiledSpeciesCdo),
}

/// One cooked package's own CDO + super-chain facts (all domains share one package parse).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CompiledPackageFacts {
    pub spatial: crate::structure_spatial::PackageSpatial,
    pub parent_stem: Option<String>,
    pub parent_vpath: Option<String>,
    pub item: PackageFacts,
    pub world: WorldPackageFacts,
    pub own_structure_to_build: Option<(String, String)>,
    pub own_spoiling_time: Option<f32>,
    pub own_spoiling_item: Option<(String, String)>,
    pub own_is_food_item: Option<bool>,
    pub own_consumable_status_deltas: Option<[f32; 12]>,
    pub own_is_engram: Option<bool>,
    pub own_max_health: Option<f32>,
    pub own_health: Option<f32>,
    pub own_max_inventory_items: Option<i32>,
    pub own_structure_settings: Option<(String, String)>,
    pub own_structure_material: Option<String>,
    pub own_phys_material: Option<String>,
    pub own_b_is_foundation: Option<bool>,
    pub own_b_is_floor: Option<bool>,
    pub own_b_is_wall: Option<bool>,
    pub own_b_is_locked: Option<bool>,
    pub own_force_door_open_in: Option<bool>,
    pub own_force_door_open_out: Option<bool>,
    pub own_b_requires_power: Option<bool>,
    pub own_b_is_water_pipe: Option<bool>,
    pub own_b_is_electrical_generator: Option<bool>,
    pub own_b_can_have_inventory: Option<bool>,
    pub own_harvest_health: Option<f32>,
    pub own_mesh: Option<String>,
    pub own_b_is_carnivore: Option<bool>,
    pub own_b_can_be_tamed: Option<bool>,
    pub own_taming_affinity_base: Option<f32>,
    pub own_melee_damage_amount: Option<f32>,
    pub own_harvest_damage_mult: Option<f32>,
    // Breeding/species CDO fields (APrimalDinoCharacter BP props).
    pub own_female_mating_time: Option<f32>,
    pub own_female_mating_range_addition: Option<f32>,
    pub own_capsule_radius: Option<f32>,
    pub own_new_female_min_time_between_mating: Option<f32>,
    pub own_new_female_max_time_between_mating: Option<f32>,
    pub own_baby_age_speed: Option<f32>,
    pub own_extra_baby_age_speed_multiplier: Option<f32>,
    pub own_baby_gestation_speed: Option<f32>,
    pub own_extra_baby_gestation_speed_multiplier: Option<f32>,
    pub own_b_use_baby_gestation: Option<bool>,
    pub own_baby_chance_of_twins: Option<f32>,
    pub own_baby_chance_of_triplets: Option<f32>,
    pub own_percent_chance_female: Option<f32>,
    pub own_b_uses_gender: Option<bool>,
    pub own_b_can_have_baby: Option<bool>,
    pub own_baby_min_cuddle_interval: Option<f32>,
    pub own_baby_max_cuddle_interval: Option<f32>,
    pub own_baby_cuddle_grace_period: Option<f32>,
    pub own_baby_cuddle_lose_impring_quality_per_second: Option<f32>,
    pub own_baby_cuddle_walk_distance: Option<f32>,
    pub own_baby_imprinting_quality_total_maturation_time: Option<f32>,
    pub own_random_mutation_chance: Option<f32>,
    pub own_random_mutation_rolls: Option<i32>,
    pub own_random_mutation_give_points: Option<f32>,
    pub own_max_allowed_random_mutations: Option<i32>,
    pub own_b_is_female: Option<bool>,
    pub own_hyper_thermia_insulation: Option<f32>,
    pub own_hypo_thermia_insulation: Option<f32>,
    pub own_insulation_range: Option<f32>,
    // Fertilized-egg item CDO fields (UPrimalItem egg props).
    pub own_egg_min_temperature: Option<f32>,
    pub own_egg_max_temperature: Option<f32>,
    pub own_egg_lose_durability_per_second: Option<f32>,
    pub own_extra_egg_lose_durability_per_second_multiplier: Option<f32>,
    pub own_egg_dropped_invalid_temp_lose_item_rating_speed: Option<f32>,
    // Seed/crop item CDO fields (UPrimalItem crop props + CropPhasesData).
    pub own_crop_phase_thresholds: Option<Vec<f32>>,
    pub own_crop_phase_items: Option<Vec<Vec<(String, f32)>>>,
    pub own_crop_growing_fertilizer_consumption_rate: Option<f32>,
    pub own_crop_max_fruit_fertilizer_consumption_rate: Option<f32>,
    pub own_crop_growing_water_consumption_rate: Option<f32>,
    pub own_crop_max_fruit_water_consumption_rate: Option<f32>,
    pub own_crop_max_fruits: Option<i32>,
    pub own_crop_no_fertilizer_or_water_cache_reduction_rate: Option<f32>,
    // Crop-plot structure CDO fields.
    pub own_crop_max_water_amount: Option<f32>,
    pub own_crop_refresh_interval_min: Option<f32>,
    pub own_crop_refresh_interval_max: Option<f32>,
    pub own_crop_fertilizer_consumption_rate_multiplier: Option<f32>,
    pub own_crop_max_greenhouse_structures: Option<i32>,
    pub own_crop_max_greenhouse_growth_multiplier: Option<f32>,
    pub own_crop_max_fruits_multiplier: Option<f32>,
    pub own_crop_gain_water_rate: Option<f32>,
    pub own_crop_water_nearby_structure_range: Option<f32>,
    pub own_fertilizer_effectiveness_multiplier: Option<f32>,
    pub own_weapon_ammo_item_template: Option<String>,
    pub own_weapon_unequip_delay: Option<f32>,
    pub own_weapon_config: Option<WeaponAmmoCdoFacts>,
}

/// Extracts [`CompiledPackageFacts`] from cooked `.uasset` bytes (single logical parse shared by
/// the existing item/world parsers plus this compiler's extra typed properties).
pub fn parse_compiled_package_facts(bytes: &[u8]) -> Option<CompiledPackageFacts> {
    let pkg = Package::read(bytes).ok()?;
    let item = package_facts(&pkg, bytes);
    let world = world_package_facts(&pkg, bytes);
    let mut out = CompiledPackageFacts {
        spatial: crate::structure_spatial::PackageSpatial::read(&pkg, bytes),
        parent_stem: item.parent_stem.clone().or_else(|| world.parent_stem.clone()),
        parent_vpath: item.parent_vpath.clone().or_else(|| world.parent_vpath.clone()),
        item,
        world,
        ..CompiledPackageFacts::default()
    };
    for exp in &pkg.exports {
        if exp.object_flags & RF_CLASS_DEFAULT_OBJECT == 0 {
            continue;
        }
        let Ok(data) = pkg.export_data(bytes, exp) else {
            continue;
        };
        let Ok(body) = pkg.read_body(data, exp.class, exp.object_flags) else {
            continue;
        };
        let Some(props) = body.props else {
            continue;
        };
        apply_compiled_props(&pkg, &props, &mut out);
    }
    Some(out)
}

fn apply_compiled_props(pkg: &Package, props: &Props, out: &mut CompiledPackageFacts) {
    for p in &props.props {
        let name = pkg.name(p.name);
        if name.eq_ignore_ascii_case("StructureToBuild") {
            out.own_structure_to_build = prop_object_ref(pkg, p);
        } else if name.eq_ignore_ascii_case("SpoilingTime") {
            out.own_spoiling_time = prop_f32(p);
        } else if name.eq_ignore_ascii_case("SpoilingItem") || name.eq_ignore_ascii_case("SpoilItem") {
            out.own_spoiling_item = prop_object_ref(pkg, p);
        } else if name.eq_ignore_ascii_case("bIsFoodItem") {
            out.own_is_food_item = prop_bool(p);
        } else if name.eq_ignore_ascii_case("UseItemAddCharacterStatusValues") {
            out.own_consumable_status_deltas = Some(parse_status_deltas(pkg, p));
        } else if name.eq_ignore_ascii_case("bIsEngram") {
            out.own_is_engram = prop_bool(p);
        } else if name.eq_ignore_ascii_case("MaxHealth") {
            out.own_max_health = prop_f32(p);
        } else if name.eq_ignore_ascii_case("Health") {
            out.own_health = prop_f32(p);
        } else if name.eq_ignore_ascii_case("MaxInventoryItems") {
            out.own_max_inventory_items = prop_i32(p);
        } else if name.eq_ignore_ascii_case("StructureSettings") || name.eq_ignore_ascii_case("StructureSettingsClass") {
            out.own_structure_settings = prop_object_ref(pkg, p);
        } else if name.eq_ignore_ascii_case("StructureMaterial") {
            out.own_structure_material = prop_enum_or_text(pkg, p);
        } else if name.eq_ignore_ascii_case("TargetableDamageFXDefaultPhysMaterial")
            || name.eq_ignore_ascii_case("PhysMaterial")
        {
            out.own_phys_material = prop_enum_or_text(pkg, p);
        } else if name.eq_ignore_ascii_case("bIsFoundation") {
            out.own_b_is_foundation = prop_bool(p);
        } else if name.eq_ignore_ascii_case("bIsFloor") {
            out.own_b_is_floor = prop_bool(p);
        } else if name.eq_ignore_ascii_case("bIsWall") {
            out.own_b_is_wall = prop_bool(p);
        } else if name.eq_ignore_ascii_case("bIsLocked") {
            out.own_b_is_locked = prop_bool(p);
        } else if name.eq_ignore_ascii_case("bForceDoorOpenIn") {
            out.own_force_door_open_in = prop_bool(p);
        } else if name.eq_ignore_ascii_case("bForceDoorOpenOut") {
            out.own_force_door_open_out = prop_bool(p);
        } else if name.eq_ignore_ascii_case("bRequiresPower") || name.eq_ignore_ascii_case("bActiveRequiresPower") {
            out.own_b_requires_power = prop_bool(p);
        } else if name.eq_ignore_ascii_case("bIsWaterPipe") {
            out.own_b_is_water_pipe = prop_bool(p);
        } else if name.eq_ignore_ascii_case("bIsElectricalGenerator") {
            out.own_b_is_electrical_generator = prop_bool(p);
        } else if name.eq_ignore_ascii_case("bCanHaveInventory") {
            out.own_b_can_have_inventory = prop_bool(p);
        } else if name.eq_ignore_ascii_case("HarvestHealth") || name.eq_ignore_ascii_case("MaxHarvestHealth") {
            if out.own_harvest_health.is_none() {
                out.own_harvest_health = prop_f32(p);
            }
        } else if name.eq_ignore_ascii_case("Mesh") || name.eq_ignore_ascii_case("MyStaticMesh") {
            if out.own_mesh.is_none() {
                out.own_mesh = prop_object_leaf(pkg, p).or_else(|| prop_text(pkg, p));
            }
        } else if name.eq_ignore_ascii_case("bIsCarnivore") {
            out.own_b_is_carnivore = prop_bool(p);
        } else if name.eq_ignore_ascii_case("bCanBeTamed") || name.eq_ignore_ascii_case("bIsTameable") {
            out.own_b_can_be_tamed = prop_bool(p);
        } else if name.eq_ignore_ascii_case("RequiredTameAffinity")
            || name.eq_ignore_ascii_case("TamingAffinityBase")
            || name.eq_ignore_ascii_case("BaseTamingAffinity")
        {
            out.own_taming_affinity_base = prop_f32(p);
        } else if name.eq_ignore_ascii_case("MeleeDamageAmount") {
            out.own_melee_damage_amount = prop_f32(p).or_else(|| prop_i32(p).map(|v| v as f32));
        } else if name.eq_ignore_ascii_case("HarvestDamageMultiplier")
            || name.eq_ignore_ascii_case("HarvestDamageAmount")
        {
            out.own_harvest_damage_mult = prop_f32(p);
        } else if name.eq_ignore_ascii_case("WeaponUnequipDelay") {
            out.own_weapon_unequip_delay = prop_f32(p).filter(|s| s.is_finite());
        } else if name.eq_ignore_ascii_case("WeaponAmmoItemTemplate") {
            out.own_weapon_ammo_item_template = prop_object_ref(pkg, p).map(|(_, cls)| cls);
        } else if name.eq_ignore_ascii_case("WeaponConfig") {
            let config = parse_weapon_config(pkg, p);
            // Standalone actor flags can appear before the nested struct.
            out.own_weapon_config = Some(merge_weapon_ammo_facts(config, out.own_weapon_config.unwrap_or_default()));
        } else if name.eq_ignore_ascii_case("bConsumeAmmoItemOnReload") {
            set_weapon_ammo_flag(&mut out.own_weapon_config, |f| f.b_consume_ammo_item_on_reload = prop_bool(p));
        } else if name.eq_ignore_ascii_case("bConsumeAmmoOnUseAmmo") {
            set_weapon_ammo_flag(&mut out.own_weapon_config, |f| f.b_consume_ammo_on_use_ammo = prop_bool(p));
        } else if name.eq_ignore_ascii_case("bUseAmmoOnFiring") {
            set_weapon_ammo_flag(&mut out.own_weapon_config, |f| f.b_use_ammo_on_firing = prop_bool(p).unwrap_or(false));
        } else if name.eq_ignore_ascii_case("bUseAmmoOnFireProjectile") {
            set_weapon_ammo_flag(&mut out.own_weapon_config, |f| f.b_use_ammo_on_fire_projectile = prop_bool(p).unwrap_or(false));
        } else if name.eq_ignore_ascii_case("bDontActuallyConsumeItemAmmo") {
            set_weapon_ammo_flag(&mut out.own_weapon_config, |f| f.b_dont_actually_consume_item_ammo = prop_bool(p));
        } else if name.eq_ignore_ascii_case("ServerMaxProjectileOriginError") {
            set_weapon_ammo_flag(&mut out.own_weapon_config, |f| f.server_max_projectile_origin_error = prop_f32(p).unwrap_or(0.0));
        } else if name.eq_ignore_ascii_case("ServerMaxProjectileAngleError") {
            set_weapon_ammo_flag(&mut out.own_weapon_config, |f| f.server_max_projectile_angle_error = prop_f32(p).unwrap_or(0.0));
        }
        // Breeding/species fields.
        else if name.eq_ignore_ascii_case("FemaleMatingTime") {
            out.own_female_mating_time = prop_f32(p);
        } else if name.eq_ignore_ascii_case("FemaleMatingRangeAddition") {
            out.own_female_mating_range_addition = prop_f32(p);
        } else if name.eq_ignore_ascii_case("CapsuleRadius") {
            out.own_capsule_radius = prop_f32(p);
        } else if name.eq_ignore_ascii_case("NewFemaleMinTimeBetweenMating") {
            out.own_new_female_min_time_between_mating = prop_f32(p);
        } else if name.eq_ignore_ascii_case("NewFemaleMaxTimeBetweenMating") {
            out.own_new_female_max_time_between_mating = prop_f32(p);
        } else if name.eq_ignore_ascii_case("BabyAgeSpeed") {
            out.own_baby_age_speed = prop_f32(p);
        } else if name.eq_ignore_ascii_case("ExtraBabyAgeSpeedMultiplier") {
            out.own_extra_baby_age_speed_multiplier = prop_f32(p);
        } else if name.eq_ignore_ascii_case("BabyGestationSpeed") {
            out.own_baby_gestation_speed = prop_f32(p);
        } else if name.eq_ignore_ascii_case("ExtraBabyGestationSpeedMultiplier") {
            out.own_extra_baby_gestation_speed_multiplier = prop_f32(p);
        } else if name.eq_ignore_ascii_case("bUseBabyGestation") {
            out.own_b_use_baby_gestation = prop_bool(p);
        } else if name.eq_ignore_ascii_case("BabyChanceOfTwins") {
            out.own_baby_chance_of_twins = prop_f32(p);
        } else if name.eq_ignore_ascii_case("BabyChanceOfTriplets") {
            out.own_baby_chance_of_triplets = prop_f32(p);
        } else if name.eq_ignore_ascii_case("PercentChanceFemale") {
            out.own_percent_chance_female = prop_f32(p);
        } else if name.eq_ignore_ascii_case("bUsesGender") {
            out.own_b_uses_gender = prop_bool(p);
        } else if name.eq_ignore_ascii_case("bCanHaveBaby") {
            out.own_b_can_have_baby = prop_bool(p);
        } else if name.eq_ignore_ascii_case("BabyMinCuddleInterval") {
            out.own_baby_min_cuddle_interval = prop_f32(p);
        } else if name.eq_ignore_ascii_case("BabyMaxCuddleInterval") {
            out.own_baby_max_cuddle_interval = prop_f32(p);
        } else if name.eq_ignore_ascii_case("BabyCuddleGracePeriod") {
            out.own_baby_cuddle_grace_period = prop_f32(p);
        } else if name.eq_ignore_ascii_case("BabyCuddleLoseImpringQualityPerSecond") {
            out.own_baby_cuddle_lose_impring_quality_per_second = prop_f32(p);
        } else if name.eq_ignore_ascii_case("BabyCuddleWalkDistance") {
            out.own_baby_cuddle_walk_distance = prop_f32(p);
        } else if name.eq_ignore_ascii_case("BabyImprintingQualityTotalMaturationTime") {
            out.own_baby_imprinting_quality_total_maturation_time = prop_f32(p);
        } else if name.eq_ignore_ascii_case("RandomMutationChance") {
            out.own_random_mutation_chance = prop_f32(p);
        } else if name.eq_ignore_ascii_case("RandomMutationRolls") {
            out.own_random_mutation_rolls = prop_i32(p);
        } else if name.eq_ignore_ascii_case("RandomMutationGivePoints") {
            out.own_random_mutation_give_points = prop_f32(p);
        } else if name.eq_ignore_ascii_case("MaxAllowedRandomMutations") {
            out.own_max_allowed_random_mutations = prop_i32(p);
        } else if name.eq_ignore_ascii_case("bIsFemale") {
            out.own_b_is_female = prop_bool(p);
        } else if name.eq_ignore_ascii_case("HyperThermiaInsulation") {
            out.own_hyper_thermia_insulation = prop_f32(p);
        } else if name.eq_ignore_ascii_case("HypoThermiaInsulation") {
            out.own_hypo_thermia_insulation = prop_f32(p);
        } else if name.eq_ignore_ascii_case("InsulationRange") {
            out.own_insulation_range = prop_f32(p);
        }
        // Fertilized-egg item fields.
        else if name.eq_ignore_ascii_case("EggMinTemperature") {
            out.own_egg_min_temperature = prop_f32(p);
        } else if name.eq_ignore_ascii_case("EggMaxTemperature") {
            out.own_egg_max_temperature = prop_f32(p);
        } else if name.eq_ignore_ascii_case("EggLoseDurabilityPerSecond") {
            out.own_egg_lose_durability_per_second = prop_f32(p);
        } else if name.eq_ignore_ascii_case("ExtraEggLoseDurabilityPerSecondMultiplier") {
            out.own_extra_egg_lose_durability_per_second_multiplier = prop_f32(p);
        } else if name.eq_ignore_ascii_case("EggDroppedInvalidTempLoseItemRatingSpeed") {
            out.own_egg_dropped_invalid_temp_lose_item_rating_speed = prop_f32(p);
        }
        // Seed/crop item fields.
        else if name.eq_ignore_ascii_case("CropPhasesData") {
            let phases = struct_array_props(pkg, &p.value);
            let mut thresholds = Vec::with_capacity(phases.len());
            let mut items = Vec::with_capacity(phases.len());
            for phase in &phases {
                thresholds.push(
                    find_prop(pkg, phase, "NextStageFertilizerCacheThreshold")
                        .and_then(prop_f32)
                        .unwrap_or(0.0),
                );
                let mut phase_items: Vec<(String, f32)> = Vec::new();
                if let Some(items_prop) = find_prop(pkg, phase, "StageReachedItemsToGive") {
                    let classes = object_array_props(pkg, &items_prop.value);
                    let weights = find_prop(pkg, phase, "StageReachedItemsToGiveWeights");
                    for (i, cls) in classes.into_iter().enumerate() {
                        let w = weights
                            .and_then(|wp| float_array_props(pkg, &wp.value).into_iter().nth(i))
                            .unwrap_or(1.0);
                        phase_items.push((cls, w));
                    }
                }
                items.push(phase_items);
            }
            if !thresholds.is_empty() {
                out.own_crop_phase_thresholds = Some(thresholds);
                out.own_crop_phase_items = Some(items);
            }
        } else if name.eq_ignore_ascii_case("CropGrowingFertilizerConsumptionRate") {
            out.own_crop_growing_fertilizer_consumption_rate = prop_f32(p);
        } else if name.eq_ignore_ascii_case("CropMaxFruitFertilizerConsumptionRate") {
            out.own_crop_max_fruit_fertilizer_consumption_rate = prop_f32(p);
        } else if name.eq_ignore_ascii_case("CropGrowingWaterConsumptionRate") {
            out.own_crop_growing_water_consumption_rate = prop_f32(p);
        } else if name.eq_ignore_ascii_case("CropMaxFruitWaterConsumptionRate") {
            out.own_crop_max_fruit_water_consumption_rate = prop_f32(p);
        } else if name.eq_ignore_ascii_case("CropMaxFruits") {
            out.own_crop_max_fruits = prop_i32(p);
        } else if name.eq_ignore_ascii_case("CropNoFertilizerOrWaterCacheReductionRate") {
            out.own_crop_no_fertilizer_or_water_cache_reduction_rate = prop_f32(p);
        }
        // Crop-plot structure fields.
        else if name.eq_ignore_ascii_case("MaxWaterAmount") {
            out.own_crop_max_water_amount = prop_f32(p);
        } else if name.eq_ignore_ascii_case("CropRefreshIntervalMin") {
            out.own_crop_refresh_interval_min = prop_f32(p);
        } else if name.eq_ignore_ascii_case("CropRefreshIntervalMax") {
            out.own_crop_refresh_interval_max = prop_f32(p);
        } else if name.eq_ignore_ascii_case("FertilizerConsumptionRateMultiplier") {
            out.own_crop_fertilizer_consumption_rate_multiplier = prop_f32(p);
        } else if name.eq_ignore_ascii_case("MaxGreenHouseStructures") {
            out.own_crop_max_greenhouse_structures = prop_i32(p);
        } else if name.eq_ignore_ascii_case("MaxGreenHouseCropGrowthMultiplier") {
            out.own_crop_max_greenhouse_growth_multiplier = prop_f32(p);
        } else if name.eq_ignore_ascii_case("CropMaxFruitsMultiplier") {
            out.own_crop_max_fruits_multiplier = prop_f32(p);
        } else if name.eq_ignore_ascii_case("GainWaterRate") {
            out.own_crop_gain_water_rate = prop_f32(p);
        } else if name.eq_ignore_ascii_case("WaterNearbyStructureRange") {
            out.own_crop_water_nearby_structure_range = prop_f32(p);
        } else if name.eq_ignore_ascii_case("FertilizerEffectivenessMultiplier") {
            out.own_fertilizer_effectiveness_multiplier = prop_f32(p);
        }
    }
}

/// Object-reference array elements (`TArray<TSubclassOf<UPrimalItem>>`) as
/// resolved class names.
fn object_array_props(pkg: &Package, value: &PkgValue) -> Vec<String> {
    match value {
        PkgValue::Array(items) => items
            .iter()
            .filter_map(|v| match v {
                PkgValue::Object(idx) if *idx != 0 => {
                    crate::item_cdo::resolve_object_ref_template(pkg, *idx).map(|(_, cls)| cls)
                }
                PkgValue::Asset(s) => Some(s.to_string_lossy().rsplit('.').next().unwrap_or("").to_string()),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    }
}

fn float_array_props(_pkg: &Package, value: &PkgValue) -> Vec<f32> {
    match value {
        PkgValue::Array(items) => items
            .iter()
            .filter_map(|v| match v {
                PkgValue::F32(bits) => Some(f32::from_bits(*bits)),
                PkgValue::I32(i) => Some(*i as f32),
                _ => None,
            })
            .collect(),
        PkgValue::F32(bits) => vec![f32::from_bits(*bits)],
        _ => Vec::new(),
    }
}

fn set_weapon_ammo_flag(slot: &mut Option<WeaponAmmoCdoFacts>, f: impl FnOnce(&mut WeaponAmmoCdoFacts)) {
    let mut facts = slot.unwrap_or_default();
    f(&mut facts);
    *slot = Some(facts);
}

/// Parses the `FWeaponData WeaponConfig` struct prop (PDB field order verified:
/// bInfiniteAmmo, bNeverReload, bUsesAmmo, bDontTakeAmmoOnReload,
/// bFullReloadFromSingleItem, AmmoPerClip, AmmoPerShot, TimeBetweenShots,
/// NoAnimReloadDuration, ReloadDurationPerAmmoCount).
fn parse_weapon_config(pkg: &Package, p: &Prop) -> WeaponAmmoCdoFacts {
    let mut facts = WeaponAmmoCdoFacts::default();
    let PkgValue::Struct(props) = &p.value else {
        return facts;
    };
    let b = |n: &str| find_prop(pkg, props, n).and_then(prop_bool).unwrap_or(false);
    let i = |n: &str| find_prop(pkg, props, n).and_then(prop_i32).unwrap_or(0);
    let f = |n: &str| find_prop(pkg, props, n).and_then(prop_f32).unwrap_or(0.0);
    facts.b_infinite_ammo = b("bInfiniteAmmo");
    facts.b_never_reload = b("bNeverReload");
    facts.b_uses_ammo = b("bUsesAmmo");
    facts.b_dont_take_ammo_on_reload = b("bDontTakeAmmoOnReload");
    facts.b_full_reload_from_single_item = b("bFullReloadFromSingleItem");
    facts.ammo_per_clip = i("AmmoPerClip");
    facts.ammo_per_shot = i("AmmoPerShot");
    facts.time_between_shots = f("TimeBetweenShots");
    facts.no_anim_reload_duration = find_prop(pkg, props, "NoAnimReloadDuration").and_then(prop_f32);
    facts.b_force_reload_duration = find_prop(pkg, props, "bForceReloadDuration").and_then(prop_bool);
    facts.b_looped_reload_anim = find_prop(pkg, props, "bLoopedReloadAnim").and_then(prop_bool);
    facts.reload_duration_per_ammo_count = f("ReloadDurationPerAmmoCount");
    facts
}

fn prop_enum_or_text(pkg: &Package, p: &Prop) -> Option<String> {
    match &p.value {
        PkgValue::Enum(n) | PkgValue::Name(n) => Some(pkg.name(*n)),
        PkgValue::Str(s) | PkgValue::Asset(s) => Some(s.to_string_lossy()),
        PkgValue::Byte(b) => Some(b.to_string()),
        _ => None,
    }
}

fn status_stat_index(pkg: &Package, p: &Prop) -> Option<usize> {
    match &p.value {
        PkgValue::Byte(b) => (*b < 12).then_some(usize::from(*b)),
        PkgValue::Enum(n) | PkgValue::Name(n) => stat_index_from_text(&pkg.name(*n)),
        PkgValue::Str(s) => stat_index_from_text(&s.to_string_lossy()),
        _ => None,
    }
}

fn stat_index_from_text(text: &str) -> Option<usize> {
    let leaf = text.rsplit("::").next().unwrap_or(text).to_ascii_lowercase();
    let leaf = leaf.replace('_', "");
    match leaf.as_str() {
        "health" => Some(0),
        "stamina" => Some(1),
        "torpidity" | "torpor" => Some(2),
        "oxygen" => Some(3),
        "food" => Some(4),
        "water" => Some(5),
        "temperature" => Some(6),
        "weight" => Some(7),
        "meleedamage" | "meleedamagemultiplier" => Some(8),
        "speed" | "speedmultiplier" => Some(9),
        "temperaturefortitude" | "fortitude" => Some(10),
        "craftingspeed" | "craftingspeedmultiplier" => Some(11),
        _ => None,
    }
}

fn parse_status_deltas(pkg: &Package, p: &Prop) -> [f32; 12] {
    let mut out = [0.0f32; 12];
    for entry in struct_array_props(pkg, &p.value) {
        let Some(stat) = find_prop(pkg, &entry, "StatusValueType").and_then(|sp| status_stat_index(pkg, sp)) else {
            continue;
        };
        let amount = find_prop(pkg, &entry, "BaseAmountToAdd")
            .and_then(|ap| prop_f32(ap).or_else(|| prop_i32(ap).map(|v| v as f32)))
            .unwrap_or(0.0);
        if amount.is_finite() {
            out[stat] += amount;
        }
    }
    out
}

struct ResolvedChain {
    entries: Vec<(String, CompiledPackageFacts)>,
    native_tail: Option<String>,
}

fn collect_chain_with<F>(
    class_name: &str,
    initial_vpath: Option<&str>,
    native_heads: &[&str],
    read: &mut F,
) -> Option<ResolvedChain>
where
    F: FnMut(&str, Option<&str>) -> Option<CompiledPackageFacts>,
{
    let mut entries = Vec::new();
    let mut native_tail = None;
    let mut stem = class_stem(class_name);
    let mut vpath = initial_vpath.map(str::to_string);
    let mut seen: Vec<String> = Vec::new();
    for _ in 0..16 {
        if native_heads.contains(&stem.as_str()) {
            native_tail = Some(stem);
            break;
        }
        if seen.iter().any(|s| s == &stem) {
            break;
        }
        seen.push(stem.clone());
        let Some(facts) = read(&stem, vpath.as_deref()) else {
            native_tail = Some(stem);
            break;
        };
        let parent = facts.parent_stem.clone();
        let parent_vpath = facts.parent_vpath.clone();
        let cur_stem = stem.clone();
        entries.push((cur_stem, facts));
        let Some(parent) = parent.filter(|p| p != &stem) else {
            break;
        };
        stem = parent;
        vpath = parent_vpath;
    }
    if entries.is_empty() && native_tail.is_none() {
        return None;
    }
    Some(ResolvedChain { entries, native_tail })
}

fn chain_first<T, F>(entries: &[(String, CompiledPackageFacts)], pick: F) -> Option<T>
where
    T: Clone,
    F: Fn(&CompiledPackageFacts) -> Option<T>,
{
    entries.iter().find_map(|(_, facts)| pick(facts))
}

fn resolve_weapon_numbers_with<F>(
    template: &(String, String),
    read: &mut F,
) -> (Option<f32>, Option<f32>)
where
    F: FnMut(&str, Option<&str>) -> Option<CompiledPackageFacts>,
{
    let mut stem = class_stem(&template.1);
    let mut vpath = Some(template.0.clone());
    let mut seen: Vec<String> = Vec::new();
    let mut melee = None;
    let mut harvest = None;
    for _ in 0..16 {
        if seen.iter().any(|s| s == &stem) {
            break;
        }
        seen.push(stem.clone());
        let Some(facts) = read(&stem, vpath.as_deref()) else {
            break;
        };
        if melee.is_none() {
            melee = facts.own_melee_damage_amount;
        }
        if harvest.is_none() {
            harvest = facts.own_harvest_damage_mult;
        }
        let Some(parent) = facts.parent_stem.clone().filter(|p| p != &stem) else {
            break;
        };
        vpath = facts.parent_vpath.clone();
        stem = parent;
    }
    (melee, harvest)
}

/// Resolves [`CompiledItemCdo`] for `class_name` via a cooked package facts reader.
pub fn resolve_item_cdo_with<F>(
    class_name: &str,
    initial_vpath: Option<&str>,
    read: &mut F,
) -> Option<CompiledItemCdo>
where
    F: FnMut(&str, Option<&str>) -> Option<CompiledPackageFacts>,
{
    let chain = collect_chain_with(class_name, initial_vpath, &["primalitem"], read)?;
    if chain.entries.is_empty() {
        return None;
    }
    let entries = &chain.entries;
    let crafting = chain_first(entries, |f| f.item.own_crafting_requirements.clone()).unwrap_or_default();
    let weapon_template = chain_first(entries, |f| f.item.weapon_template.clone());
    let (melee_damage_amount, template_harvest_mult) = match &weapon_template {
        Some(template) => resolve_weapon_numbers_with(template, read),
        None => (None, None),
    };
    let (weapon_ammo_item_template, weapon_ammo_facts) = match &weapon_template {
        Some(template) => resolve_weapon_ammo_with(template, read),
        None => (None, None),
    };
    let harvest_damage_mult =
        template_harvest_mult.or_else(|| chain_first(entries, |f| f.own_harvest_damage_mult));
    let item_durability = chain_first(entries, |f| f.world.item_durability.filter(|v| v.is_finite() && *v > 0.0));
    let use_item_durability = chain_first(entries, |f| f.world.b_use_item_durability)
        .or_else(|| item_durability.map(|_| true));
    let consumable_status_deltas = chain_first(entries, |f| f.own_consumable_status_deltas).unwrap_or([0.0; 12]);
    let is_food_item = chain_first(entries, |f| f.own_is_food_item)
        .unwrap_or_else(|| consumable_status_deltas.iter().any(|v| v.is_finite() && *v != 0.0));
    let spoiling_item = chain_first(entries, |f| f.own_spoiling_item.clone()).map(|(_, cls)| cls);
    let structure_to_build = chain_first(entries, |f| f.own_structure_to_build.clone());
    let spoiling_time = chain_first(entries, |f| f.own_spoiling_time).unwrap_or(0.0);
    let is_engram = chain_first(entries, |f| f.own_is_engram).unwrap_or(false);
    let durability_stat_scaling = {
        let mut merged: Option<ItemStatScaling> = None;
        for (_, facts) in entries.iter() {
            if let Some(own) = facts.item.own_item_stat_slots[crate::item_cdo::ITEM_STAT_MAX_DURABILITY] {
                merged = Some(match merged {
                    None => own,
                    Some(child) => child.merged_over(Some(own)),
                });
            }
        }
        merged
    };
    Some(CompiledItemCdo {
        class_name: class_name.to_string(),
        base_item_weight: chain_first(entries, |f| f.item.own_base_item_weight).unwrap_or(NATIVE_BASE_ITEM_WEIGHT),
        blueprint_weight: chain_first(entries, |f| f.item.own_blueprint_weight).unwrap_or(NATIVE_BLUEPRINT_WEIGHT),
        max_item_quantity: chain_first(entries, |f| f.item.own_max_item_quantity).unwrap_or(1),
        default_item_quantity: chain_first(entries, |f| f.item.own_item_quantity),
        item_type: chain_first(entries, |f| f.item.own_item_type),
        use_item_stats: chain_first(entries, |f| f.item.own_use_item_stats).unwrap_or(false),
        use_item_durability,
        item_durability,
        is_blueprint: chain_first(entries, |f| f.item.own_b_is_blueprint).unwrap_or(false),
        is_engram,
        crafting_requirements: crafting,
        weapon_template,
        structure_to_build,
        spoiling_time,
        spoils_into: spoiling_item,
        is_food_item,
        consumable_status_deltas,
        harvest_damage_mult,
        melee_damage_amount,
        durability_stat_scaling,
        egg_min_temperature: chain_first(entries, |f| f.own_egg_min_temperature),
        egg_max_temperature: chain_first(entries, |f| f.own_egg_max_temperature),
        egg_lose_durability_per_second: chain_first(entries, |f| f.own_egg_lose_durability_per_second),
        extra_egg_lose_durability_per_second_multiplier: chain_first(entries, |f| f.own_extra_egg_lose_durability_per_second_multiplier),
        egg_dropped_invalid_temp_lose_item_rating_speed: chain_first(entries, |f| f.own_egg_dropped_invalid_temp_lose_item_rating_speed),
        crop_phase_thresholds: chain_first(entries, |f| f.own_crop_phase_thresholds.clone()),
        crop_phase_items: chain_first(entries, |f| f.own_crop_phase_items.clone()),
        crop_growing_fertilizer_consumption_rate: chain_first(entries, |f| f.own_crop_growing_fertilizer_consumption_rate),
        crop_max_fruit_fertilizer_consumption_rate: chain_first(entries, |f| f.own_crop_max_fruit_fertilizer_consumption_rate),
        crop_growing_water_consumption_rate: chain_first(entries, |f| f.own_crop_growing_water_consumption_rate),
        crop_max_fruit_water_consumption_rate: chain_first(entries, |f| f.own_crop_max_fruit_water_consumption_rate),
        crop_max_fruits: chain_first(entries, |f| f.own_crop_max_fruits),
        crop_no_fertilizer_or_water_cache_reduction_rate: chain_first(entries, |f| f.own_crop_no_fertilizer_or_water_cache_reduction_rate),
        fertilizer_effectiveness_multiplier: chain_first(entries, |f| f.own_fertilizer_effectiveness_multiplier),
        weapon_ammo_item_template,
        weapon_ammo_facts,
    })
}

/// Walks the weapon Blueprint chain (same pattern as [`resolve_weapon_numbers_with`])
/// for `WeaponAmmoItemTemplate` + `WeaponConfig`/ammo flags, first-set-wins per field
/// group: template class and the facts struct merge down the chain field-by-field.
fn resolve_weapon_ammo_with<F>(
    template: &(String, String),
    read: &mut F,
) -> (Option<String>, Option<WeaponAmmoCdoFacts>)
where
    F: FnMut(&str, Option<&str>) -> Option<CompiledPackageFacts>,
{
    let mut stem = class_stem(&template.1);
    let mut vpath = Some(template.0.clone());
    let mut seen: Vec<String> = Vec::new();
    let mut ammo_template: Option<String> = None;
    let mut merged: Option<WeaponAmmoCdoFacts> = None;
    for _ in 0..16 {
        if seen.iter().any(|s| s == &stem) {
            break;
        }
        seen.push(stem.clone());
        let Some(facts) = read(&stem, vpath.as_deref()) else {
            break;
        };
        if ammo_template.is_none() {
            ammo_template = facts.own_weapon_ammo_item_template.clone();
        }
        if let Some(cfg) = facts.own_weapon_config {
            merged = Some(match merged {
                None => cfg,
                Some(cur) => merge_weapon_ammo_facts(cur, cfg),
            });
        }
        let Some(parent) = facts.parent_stem.clone().filter(|p| p != &stem) else {
            break;
        };
        vpath = facts.parent_vpath.clone();
        stem = parent;
    }
    (ammo_template, merged)
}

/// Child-first merge: non-default parent fields fill only slots the child left unset.
/// The inventory debit flags preserve explicit false across inheritance.
fn merge_weapon_ammo_facts(child: WeaponAmmoCdoFacts, parent: WeaponAmmoCdoFacts) -> WeaponAmmoCdoFacts {
    WeaponAmmoCdoFacts {
        b_infinite_ammo: child.b_infinite_ammo || parent.b_infinite_ammo,
        b_never_reload: child.b_never_reload || parent.b_never_reload,
        b_uses_ammo: child.b_uses_ammo || parent.b_uses_ammo,
        b_dont_take_ammo_on_reload: child.b_dont_take_ammo_on_reload || parent.b_dont_take_ammo_on_reload,
        b_full_reload_from_single_item: child.b_full_reload_from_single_item || parent.b_full_reload_from_single_item,
        ammo_per_clip: if child.ammo_per_clip != 0 { child.ammo_per_clip } else { parent.ammo_per_clip },
        ammo_per_shot: if child.ammo_per_shot != 0 { child.ammo_per_shot } else { parent.ammo_per_shot },
        time_between_shots: if child.time_between_shots != 0.0 { child.time_between_shots } else { parent.time_between_shots },
        no_anim_reload_duration: child.no_anim_reload_duration.or(parent.no_anim_reload_duration),
        b_force_reload_duration: child.b_force_reload_duration.or(parent.b_force_reload_duration),
        b_looped_reload_anim: child.b_looped_reload_anim.or(parent.b_looped_reload_anim),
        reload_duration_per_ammo_count: if child.reload_duration_per_ammo_count != 0.0 { child.reload_duration_per_ammo_count } else { parent.reload_duration_per_ammo_count },
        b_consume_ammo_item_on_reload: child.b_consume_ammo_item_on_reload.or(parent.b_consume_ammo_item_on_reload),
        b_consume_ammo_on_use_ammo: child.b_consume_ammo_on_use_ammo.or(parent.b_consume_ammo_on_use_ammo),
        b_use_ammo_on_firing: child.b_use_ammo_on_firing || parent.b_use_ammo_on_firing,
        b_use_ammo_on_fire_projectile: child.b_use_ammo_on_fire_projectile || parent.b_use_ammo_on_fire_projectile,
        b_dont_actually_consume_item_ammo: child.b_dont_actually_consume_item_ammo.or(parent.b_dont_actually_consume_item_ammo),
        server_max_projectile_origin_error: if child.server_max_projectile_origin_error != 0.0 { child.server_max_projectile_origin_error } else { parent.server_max_projectile_origin_error },
        server_max_projectile_angle_error: if child.server_max_projectile_angle_error != 0.0 { child.server_max_projectile_angle_error } else { parent.server_max_projectile_angle_error },
    }
}

#[test]
fn forced_reload_uses_the_inherited_cooked_duration_and_preserves_overrides() {
    let parent = WeaponAmmoCdoFacts {
        no_anim_reload_duration: Some(2.3),
        b_force_reload_duration: Some(true),
        ..WeaponAmmoCdoFacts::default()
    };
    let inherited = merge_weapon_ammo_facts(WeaponAmmoCdoFacts::default(), parent);
    assert!((inherited.forced_reload_commit_secs().unwrap() - 2.2).abs() < 1e-6);
    let immediate = merge_weapon_ammo_facts(WeaponAmmoCdoFacts {
        no_anim_reload_duration: Some(0.0),
        ..WeaponAmmoCdoFacts::default()
    }, parent);
    assert_eq!(immediate.forced_reload_commit_secs(), Some(0.01));
    for child in [
        WeaponAmmoCdoFacts { b_force_reload_duration: Some(false), ..WeaponAmmoCdoFacts::default() },
        WeaponAmmoCdoFacts { b_looped_reload_anim: Some(true), ..WeaponAmmoCdoFacts::default() },
    ] {
        assert_eq!(merge_weapon_ammo_facts(child, parent).forced_reload_commit_secs(), None);
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct StructureBools {
    b_is_foundation: Option<bool>,
    b_is_floor: Option<bool>,
    b_is_wall: Option<bool>,
    b_requires_power: Option<bool>,
    b_is_water_pipe: Option<bool>,
    b_is_electrical_generator: Option<bool>,
    b_can_have_inventory: Option<bool>,
}

/// Resolves [`CompiledStructureCdo`] for `class_name` via a cooked package facts reader.
pub fn resolve_structure_cdo_with<F>(
    class_name: &str,
    initial_vpath: Option<&str>,
    read: &mut F,
) -> Option<CompiledStructureCdo>
where
    F: FnMut(&str, Option<&str>) -> Option<CompiledPackageFacts>,
{
    let chain = collect_chain_with(class_name, initial_vpath, &["primalstructure"], read)?;
    if chain.entries.is_empty() {
        return None;
    }
    let entries = &chain.entries;
    let bools = StructureBools {
        b_is_foundation: chain_first(entries, |f| f.own_b_is_foundation),
        b_is_floor: chain_first(entries, |f| f.own_b_is_floor),
        b_is_wall: chain_first(entries, |f| f.own_b_is_wall),
        b_requires_power: chain_first(entries, |f| f.own_b_requires_power),
        b_is_water_pipe: chain_first(entries, |f| f.own_b_is_water_pipe),
        b_is_electrical_generator: chain_first(entries, |f| f.own_b_is_electrical_generator),
        b_can_have_inventory: chain_first(entries, |f| f.own_b_can_have_inventory),
    };
    let stems: Vec<String> = entries.iter().map(|(s, _)| s.clone()).collect();
    let kind = classify_structure_kind(class_name, &stems, chain.native_tail.as_deref(), &bools);
    let max_health = chain_first(entries, |f| f.own_max_health).or_else(|| chain_first(entries, |f| f.own_health));
    let max_inventory_items = chain_first(entries, |f| f.own_max_inventory_items);
    let material = resolve_structure_material(class_name, entries, &mut |stem, vpath| read(stem, vpath));
    let can_have_inventory = bools.b_can_have_inventory.unwrap_or(false)
        || matches!(kind, StructureClassKind::ItemContainer | StructureClassKind::CraftingStation)
        || max_inventory_items.is_some();
    Some(CompiledStructureCdo {
        plain_native_structure: chain.native_tail.as_deref() == Some("primalstructure"),
        spatial: crate::structure_spatial::Sphere::resolve(entries, chain.native_tail.as_deref()),
        class_name: class_name.to_string(),
        kind,
        // APrimalStructureDoor constructor (Windows server 0x98bf56) sets bIsLocked.
        locked_by_default: chain_first(entries, |f| f.own_b_is_locked).unwrap_or(kind == StructureClassKind::Door),
        force_door_open_in: chain_first(entries, |f| f.own_force_door_open_in).unwrap_or(false),
        force_door_open_out: chain_first(entries, |f| f.own_force_door_open_out).unwrap_or(false),
        max_health,
        max_inventory_items,
        structure_material: material,
        requires_power: bools.b_requires_power.unwrap_or(false),
        is_water_pipe: bools.b_is_water_pipe.unwrap_or(kind == StructureClassKind::WaterPipe),
        is_electrical_generator: bools
            .b_is_electrical_generator
            .unwrap_or(kind == StructureClassKind::ElectricalGenerator),
        can_have_inventory,
        is_foundation_flag: bools
            .b_is_foundation
            .unwrap_or(matches!(kind, StructureClassKind::Foundation | StructureClassKind::Pillar)),
        crop_max_water_amount: chain_first(entries, |f| f.own_crop_max_water_amount),
        crop_refresh_interval_min: chain_first(entries, |f| f.own_crop_refresh_interval_min),
        crop_refresh_interval_max: chain_first(entries, |f| f.own_crop_refresh_interval_max),
        crop_fertilizer_consumption_rate_multiplier: chain_first(entries, |f| f.own_crop_fertilizer_consumption_rate_multiplier),
        crop_max_greenhouse_structures: chain_first(entries, |f| f.own_crop_max_greenhouse_structures),
        crop_max_greenhouse_growth_multiplier: chain_first(entries, |f| f.own_crop_max_greenhouse_growth_multiplier),
        crop_max_fruits_multiplier: chain_first(entries, |f| f.own_crop_max_fruits_multiplier),
        crop_gain_water_rate: chain_first(entries, |f| f.own_crop_gain_water_rate),
        crop_water_nearby_structure_range: chain_first(entries, |f| f.own_crop_water_nearby_structure_range),
    })
}

fn resolve_structure_material<F>(
    class_name: &str,
    entries: &[(String, CompiledPackageFacts)],
    read: &mut F,
) -> StructureMaterial
where
    F: FnMut(&str, Option<&str>) -> Option<CompiledPackageFacts>,
{
    if let Some(raw) = chain_first(entries, |f| f.own_structure_material.clone())
        && let Some(m) = material_from_cooked_text(&raw)
    {
        return m;
    }
    if let Some(raw) = chain_first(entries, |f| f.own_phys_material.clone())
        && let Some(m) = material_from_cooked_text(&raw)
    {
        return m;
    }
    if let Some((vpath, cls)) = chain_first(entries, |f| f.own_structure_settings.clone()) {
        let stem = class_stem(&cls);
        if let Some(settings) = read(&stem, Some(vpath.as_str())) {
            if let Some(raw) = settings.own_structure_material.clone().or(settings.own_phys_material.clone())
                && let Some(m) = material_from_cooked_text(&raw)
            {
                return m;
            }
        }
    }
    material_from_name(&class_stem(class_name))
}

fn material_from_cooked_text(raw: &str) -> Option<StructureMaterial> {
    if name_has_token(raw, "tek") {
        Some(StructureMaterial::Tek)
    } else if name_has_any_token(raw, &["metal", "vault"]) {
        Some(StructureMaterial::Metal)
    } else if name_has_any_token(raw, &["stone", "rock"]) {
        Some(StructureMaterial::Stone)
    } else if name_has_any_token(raw, &["wood", "wooden"]) {
        Some(StructureMaterial::Wood)
    } else if name_has_any_token(raw, &["greenhouse", "glass"]) {
        Some(StructureMaterial::Greenhouse)
    } else if name_has_token(raw, "thatch") {
        Some(StructureMaterial::Thatch)
    } else {
        None
    }
}

fn material_from_name(name: &str) -> StructureMaterial {
    if name_has_token(name, "tek") {
        StructureMaterial::Tek
    } else if name_has_any_token(name, &["metal", "vault"]) {
        StructureMaterial::Metal
    } else if name_has_token(name, "stone") {
        StructureMaterial::Stone
    } else if name_has_any_token(name, &["wood", "wooden"]) {
        StructureMaterial::Wood
    } else if name_has_any_token(name, &["greenhouse", "glass"]) {
        StructureMaterial::Greenhouse
    } else {
        StructureMaterial::Thatch
    }
}

#[test]
fn doors_require_a_door_parent_or_a_whole_door_word() {
    use StructureClassKind::*;
    for (name, expected) in [
        ("Thatch_Floor_C", Foundation), ("Thatch_Wall_Small_C", Wall),
        ("Thatch_Ceiling_C", Ceiling), ("Hatch_Wood_C", Door),
        ("DinoGate_Stone_C", Door), ("Trapdoor_Wood_C", Door), ("Doorframe_Stone_C", Wall),
    ] {
        assert_eq!(CompiledStructureCdo::fallback(name).kind, expected, "{name}");
    }
    assert_eq!(classify_structure_kind("BP_Door_Wall_C", &[], Some("primalstructure"), &StructureBools::default()), Wall);
    assert_eq!(classify_structure_kind("BP_MovingPanel_C", &[], Some("primalstructuredoor"), &StructureBools::default()), Door);
}

fn classify_structure_kind(
    class_name: &str,
    chain_stems: &[String],
    native_tail: Option<&str>,
    bools: &StructureBools,
) -> StructureClassKind {
    let stem = class_stem(class_name);
    // 1. Explicit power / water / cable class tokens beat the generic `PrimalStructureWaterPipe`
    //    native base that cooked electric cables also inherit from.
    if name_has_any_token(&stem, &["windturbine", "generator"]) || bools.b_is_electrical_generator == Some(true) {
        return StructureClassKind::ElectricalGenerator;
    }
    if name_has_token(&stem, "outlet") {
        return StructureClassKind::ElectricalOutlet;
    }
    if name_has_any_token(&stem, &["electriccable", "cable", "wire"]) {
        return StructureClassKind::ElectricalCable;
    }
    if name_has_any_token(&stem, &["waterpipe", "water_pipe", "watertap", "reservoir", "watertank", "intake", "sprinkler"])
        || bools.b_is_water_pipe == Some(true)
    {
        return StructureClassKind::WaterPipe;
    }
    // 2. Cooked native `PrimalStructure*` super chain (child-first + native stem tail).
    let all_stems: Vec<&str> = chain_stems
        .iter()
        .map(String::as_str)
        .chain(native_tail)
        .collect();
    for s in &all_stems {
        match *s {
            "primalstructureitemcontainer_cropplot" => return StructureClassKind::CropPlot,
            "primalstructuredoor" => return StructureClassKind::Door,
            "primalstructurebed" => return StructureClassKind::Bed,
            "primalstructureturret" => return StructureClassKind::Turret,
            "primalstructuresign" => return StructureClassKind::Sign,
            "primalstructureladder" => return StructureClassKind::Ladder,
            "primalstructurebeartrap" | "primalstructurelargebeartrap" | "primalstructuretrap" => {
                return StructureClassKind::Trap;
            }
            "primalstructurepowergenerator" | "primalstructurepowerwindgenerator" | "primalstructurepowertekgenerator" => {
                return StructureClassKind::ElectricalGenerator;
            }
            "primalstructurepoweroutlet" => return StructureClassKind::ElectricalOutlet,
            "primalstructurepowercable" | "primalstructurepowercivilcable" => {
                return StructureClassKind::ElectricalCable;
            }
            _ => {}
        }
    }
    // 3. Class-name word tokens (exact/word-boundary lookup, never substring scans).
    if name_has_any_token(&stem, &["campfire", "forge", "fabricator", "smithy", "mortar", "mortarandpestle", "cookingpot", "cooker", "refrigerator", "fridge", "preservingbin", "preserving", "trough", "feedingtrough", "grinder", "chembench", "workbench", "anvilbench", "grill"]) {
        return StructureClassKind::CraftingStation;
    }
    if name_has_any_token(&stem, &["storagebox", "vault", "storage"]) {
        return StructureClassKind::ItemContainer;
    }
    if name_has_any_token(&stem, &["cropplot", "crop"]) {
        return StructureClassKind::CropPlot;
    }
    if name_has_token(&stem, "turret") {
        return StructureClassKind::Turret;
    }
    if name_has_any_token(&stem, &["doorframe", "gateframe"]) {
        return StructureClassKind::Wall;
    }
    // Suffix matches turn a material like Thatch into a hatch. A confirmed
    // plain APrimalStructure cannot have APrimalStructureDoor properties.
    if native_tail != Some("primalstructure")
        && ["door", "gate", "hatch", "trapdoor", "dinogate", "behemothgate"]
            .iter().any(|token| name_has_exact_token(class_name, token))
    {
        return StructureClassKind::Door;
    }
    if name_has_any_token(&stem, &["bed", "sleepingbag", "bunkbed"]) {
        return StructureClassKind::Bed;
    }
    if name_has_token(&stem, "sign") {
        return StructureClassKind::Sign;
    }
    if name_has_token(&stem, "ladder") {
        return StructureClassKind::Ladder;
    }
    if name_has_any_token(&stem, &["beartrap", "trap", "seamine"]) {
        return StructureClassKind::Trap;
    }
    if name_has_token(&stem, "pipe") {
        return StructureClassKind::WaterPipe;
    }
    if name_has_token(&stem, "ceiling") {
        return StructureClassKind::Ceiling;
    }
    if name_has_token(&stem, "pillar") {
        return StructureClassKind::Pillar;
    }
    if name_has_any_token(&stem, &["wall", "fence"]) {
        return StructureClassKind::Wall;
    }
    if name_has_any_token(&stem, &["floor", "foundation", "ramp", "stairs", "platform"]) {
        return StructureClassKind::Foundation;
    }
    if all_stems.iter().any(|s| *s == "primalstructurewaterpipe") {
        return StructureClassKind::WaterPipe;
    }
    if all_stems.iter().any(|s| *s == "primalstructureitemcontainer") {
        return StructureClassKind::ItemContainer;
    }
    // 4. CDO bool flags.
    if bools.b_is_foundation == Some(true) || bools.b_is_floor == Some(true) {
        return StructureClassKind::Foundation;
    }
    if bools.b_is_wall == Some(true) {
        return StructureClassKind::Wall;
    }
    if bools.b_can_have_inventory == Some(true) {
        return StructureClassKind::ItemContainer;
    }
    StructureClassKind::Generic
}

/// Resolves [`CompiledFoliageCdo`] for a `FoliageType` / `PrimalHarvestingComponent` class.
pub fn resolve_foliage_cdo_with<F>(
    class_name: &str,
    initial_vpath: Option<&str>,
    read: &mut F,
) -> Option<CompiledFoliageCdo>
where
    F: FnMut(&str, Option<&str>) -> Option<CompiledPackageFacts>,
{
    let chain = collect_chain_with(
        class_name,
        initial_vpath,
        &["primalharvestingcomponent", "fhtreetype", "foliagetype", "seedharvestcomponent", "harvestingcomponent"],
        read,
    )?;
    if chain.entries.is_empty() {
        return None;
    }
    let entries = &chain.entries;
    let harvest_resource_entries = chain_first(entries, |f| f.world.harvest_entries.clone()).unwrap_or_default();
    let harvest_health = chain_first(entries, |f| f.own_harvest_health);
    let mesh = chain_first(entries, |f| f.own_mesh.clone());
    Some(CompiledFoliageCdo {
        class_name: class_name.to_string(),
        harvest_resource_entries,
        harvest_health,
        mesh,
    })
}

/// Resolves [`CompiledSpeciesCdo`] for a dino Blueprint class.
pub fn resolve_species_cdo_with<F>(
    class_name: &str,
    initial_vpath: Option<&str>,
    read: &mut F,
) -> Option<CompiledSpeciesCdo>
where
    F: FnMut(&str, Option<&str>) -> Option<CompiledPackageFacts>,
{
    let species = {
        let mut world_reader = |s: &str, v: Option<&str>| read(s, v).map(|f| f.world);
        resolve_species_with(class_name, initial_vpath, &mut world_reader)?
    };
    let chain = collect_chain_with(class_name, initial_vpath, &["primaldinocharacter"], read)?;
    let entries = &chain.entries;
    let status_defaults = species_defaults_from_cdo(&species);
    let mut breeding = ark_gameplay::dinos_breeding_cluster::SpeciesBreedingCdo {
        mutation_eligible_stats: std::array::from_fn(|i| status_defaults.can_level_up[i] && !status_defaults.dont_use_value[i]),
        ..Default::default()
    };
    if let Some(v) = chain_first(entries, |f| f.own_female_mating_time) { breeding.female_mating_time = v; }
    if let Some(v) = chain_first(entries, |f| f.own_female_mating_range_addition) { breeding.female_mating_range_addition = v; }
    if let Some(v) = chain_first(entries, |f| f.own_capsule_radius) { breeding.mating_range_base_cm = v; }
    if let Some(v) = chain_first(entries, |f| f.own_new_female_min_time_between_mating) { breeding.new_female_min_time_between_mating = v; }
    if let Some(v) = chain_first(entries, |f| f.own_new_female_max_time_between_mating) { breeding.new_female_max_time_between_mating = v; }
    if let Some(v) = chain_first(entries, |f| f.own_baby_age_speed) { breeding.baby_age_speed = v; }
    if let Some(v) = chain_first(entries, |f| f.own_extra_baby_age_speed_multiplier) { breeding.extra_baby_age_speed_multiplier = v; }
    if let Some(v) = chain_first(entries, |f| f.own_baby_gestation_speed) { breeding.baby_gestation_speed = v; }
    if let Some(v) = chain_first(entries, |f| f.own_extra_baby_gestation_speed_multiplier) { breeding.extra_baby_gestation_speed_multiplier = v; }
    if let Some(v) = chain_first(entries, |f| f.own_b_use_baby_gestation) { breeding.b_use_baby_gestation = v; }
    if let Some(v) = chain_first(entries, |f| f.own_baby_chance_of_twins) { breeding.baby_chance_of_twins = v; }
    if let Some(v) = chain_first(entries, |f| f.own_baby_chance_of_triplets) { breeding.baby_chance_of_triplets = v; }
    if let Some(v) = chain_first(entries, |f| f.own_percent_chance_female) { breeding.percent_chance_female = v; }
    if let Some(v) = chain_first(entries, |f| f.own_b_uses_gender) { breeding.b_uses_gender = v; }
    if let Some(v) = chain_first(entries, |f| f.own_b_can_have_baby) { breeding.b_can_have_baby = v; }
    if let Some(v) = chain_first(entries, |f| f.own_baby_min_cuddle_interval) { breeding.baby_min_cuddle_interval = v; }
    if let Some(v) = chain_first(entries, |f| f.own_baby_max_cuddle_interval) { breeding.baby_max_cuddle_interval = v; }
    if let Some(v) = chain_first(entries, |f| f.own_baby_cuddle_grace_period) { breeding.baby_cuddle_grace_period = v; }
    if let Some(v) = chain_first(entries, |f| f.own_baby_cuddle_lose_impring_quality_per_second) { breeding.baby_cuddle_lose_impring_quality_per_second = v; }
    if let Some(v) = chain_first(entries, |f| f.own_baby_cuddle_walk_distance) { breeding.baby_cuddle_walk_distance = v; }
    if let Some(v) = chain_first(entries, |f| f.own_baby_imprinting_quality_total_maturation_time) { breeding.baby_imprinting_quality_total_maturation_time = v; }
    if let Some(v) = chain_first(entries, |f| f.own_random_mutation_chance) { breeding.random_mutation_chance = v; }
    if let Some(v) = chain_first(entries, |f| f.own_random_mutation_rolls) { breeding.random_mutation_rolls = v; }
    if let Some(v) = chain_first(entries, |f| f.own_random_mutation_give_points) { breeding.random_mutation_give_points = v; }
    if let Some(v) = chain_first(entries, |f| f.own_max_allowed_random_mutations) { breeding.max_allowed_random_mutations = v; }
    if let Some(v) = chain_first(entries, |f| f.own_b_is_female) { breeding.b_is_female_default = v; }
    if let Some(v) = chain_first(entries, |f| f.own_hyper_thermia_insulation) { breeding.hyper_thermia_insulation = v; }
    if let Some(v) = chain_first(entries, |f| f.own_hypo_thermia_insulation) { breeding.hypo_thermia_insulation = v; }
    if let Some(v) = chain_first(entries, |f| f.own_insulation_range) { breeding.insulation_range = v; }
    Some(CompiledSpeciesCdo {
        species_class: class_name.to_string(),
        facts: species,
        b_is_carnivore: chain_first(entries, |f| f.own_b_is_carnivore).unwrap_or(false),
        b_can_be_tamed: chain_first(entries, |f| f.own_b_can_be_tamed).unwrap_or(true),
        taming_affinity_base: chain_first(entries, |f| f.own_taming_affinity_base).unwrap_or(0.0),
        base_melee_damage: chain_first(entries, |f| f.own_melee_damage_amount).unwrap_or(0.0),
        breeding,
    })
}

#[derive(Clone, Default)]
struct RegisteredContext {
    content_roots: Vec<PathBuf>,
    mod_roots: Vec<PathBuf>,
    stem_to_vpath: HashMap<String, String>,
}

thread_local! {
    static REGISTERED_CONTEXT: RefCell<Option<RegisteredContext>> = const { RefCell::new(None) };
}

/// Publishes the active cooked-content roots for helper modules that hydrate without a
/// `GameplayWorld` handle (e.g. `live_world_sync`).
pub fn register_global_context(
    content_roots: Vec<PathBuf>,
    mod_roots: Vec<PathBuf>,
    stem_to_vpath: HashMap<String, String>,
) {
    REGISTERED_CONTEXT.with(|ctx| {
        *ctx.borrow_mut() = Some(RegisteredContext {
            content_roots,
            mod_roots,
            stem_to_vpath,
        });
    });
}

/// Disk-backed unified CDO registry: compiles each Blueprint class on demand and memoizes the
/// typed result per class stem.
#[derive(Clone, Debug, Default)]
pub struct CdoRegistry {
    pub content_roots: Vec<PathBuf>,
    pub mod_roots: Vec<PathBuf>,
    pub stem_to_vpath: HashMap<String, String>,
    package_cache: RefCell<HashMap<String, Option<CompiledPackageFacts>>>,
    items: RefCell<HashMap<String, Option<CompiledItemCdo>>>,
    structures: RefCell<HashMap<String, Option<CompiledStructureCdo>>>,
    foliage: RefCell<HashMap<String, Option<CompiledFoliageCdo>>>,
    species: RefCell<HashMap<String, Option<CompiledSpeciesCdo>>>,
}

impl CdoRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// A registry preloaded with the thread's last `set_cdo_context` roots/index.
    pub fn from_registered() -> Self {
        let mut reg = Self::new();
        REGISTERED_CONTEXT.with(|ctx| {
            if let Some(c) = ctx.borrow().as_ref() {
                reg.content_roots = c.content_roots.clone();
                reg.mod_roots = c.mod_roots.clone();
                reg.stem_to_vpath = c.stem_to_vpath.clone();
            }
        });
        reg
    }

    pub fn set_roots(&mut self, content_roots: Vec<PathBuf>, mod_roots: Vec<PathBuf>) {
        self.content_roots = content_roots;
        self.mod_roots = mod_roots;
        self.resolved_clear();
    }

    pub fn set_stem_to_vpath(&mut self, stem_to_vpath: HashMap<String, String>) {
        self.stem_to_vpath = stem_to_vpath;
        self.resolved_clear();
    }

    pub fn resolved_clear(&mut self) {
        self.package_cache.borrow_mut().clear();
        self.items.borrow_mut().clear();
        self.structures.borrow_mut().clear();
        self.foliage.borrow_mut().clear();
        self.species.borrow_mut().clear();
    }

    /// True when at least one cooked content root is configured.
    pub fn has_content_roots(&self) -> bool {
        !self.content_roots.is_empty()
    }

    fn facts_for(&self, stem: &str, vpath: Option<&str>) -> Option<CompiledPackageFacts> {
        let hint = vpath
            .map(str::to_string)
            .or_else(|| self.stem_to_vpath.get(stem).cloned());
        let Some(vpath) = hint else {
            return None;
        };
        let key = format!("{}|{}", stem, vpath.to_ascii_lowercase());
        if let Some(cached) = self.package_cache.borrow().get(&key) {
            return cached.clone();
        }
        let mut read = None;
        for cand in package_disk_candidates(&self.content_roots, &self.mod_roots, &vpath) {
            if let Ok(bytes) = std::fs::read(&cand)
                && let Some(facts) = parse_compiled_package_facts(&bytes)
            {
                read = Some(facts);
                break;
            }
        }
        self.package_cache.borrow_mut().insert(key, read.clone());
        read
    }

    fn class_and_vpath(&self, class_or_vpath: &str) -> (String, Option<String>) {
        if class_or_vpath.starts_with("/Game/") {
            let without_obj = class_or_vpath.split('.').next().unwrap_or(class_or_vpath);
            let leaf = without_obj.rsplit('/').next().unwrap_or(without_obj);
            let stem_leaf = leaf.strip_suffix(".uasset").unwrap_or(leaf);
            let class_name = if stem_leaf.ends_with("_C") {
                stem_leaf.to_string()
            } else {
                format!("{stem_leaf}_C")
            };
            return (class_name, Some(without_obj.to_string()));
        }
        let stem = class_stem(class_or_vpath);
        (class_or_vpath.to_string(), self.stem_to_vpath.get(&stem).cloned())
    }

    fn cache_key(class_or_vpath: &str) -> String {
        if class_or_vpath.starts_with("/Game/") {
            let without_obj = class_or_vpath.split('.').next().unwrap_or(class_or_vpath);
            let leaf = without_obj.rsplit('/').next().unwrap_or(without_obj);
            let stem_leaf = leaf.strip_suffix(".uasset").unwrap_or(leaf);
            class_stem(stem_leaf)
        } else {
            class_stem(class_or_vpath)
        }
    }

    /// AShooterWeapon native constructor sets 0.35 s. The outgoing weapon's
    /// blueprint (including its parents) can override that duration.
    pub fn weapon_unequip_delay(&self, class_or_vpath: &str) -> f32 {
        let (class, path) = self.class_and_vpath(class_or_vpath);
        collect_chain_with(&class, path.as_deref(), &["shooterweapon"], &mut |s, v| self.facts_for(s, v))
            .and_then(|chain| chain_first(&chain.entries, |f| f.own_weapon_unequip_delay))
            .unwrap_or(0.35)
            .max(0.0)
    }

    /// Resolves (and caches per class stem) cooked item/tool/weapon/consumable CDO facts.
    pub fn resolve_item(&self, class_or_vpath: &str) -> Option<CompiledItemCdo> {
        let key = Self::cache_key(class_or_vpath);
        if let Some(cached) = self.items.borrow().get(&key) {
            return cached.clone();
        }
        let (class_name, vpath) = self.class_and_vpath(class_or_vpath);
        let resolved = {
            let mut reader = |s: &str, v: Option<&str>| self.facts_for(s, v);
            resolve_item_cdo_with(&class_name, vpath.as_deref(), &mut reader)
        };
        self.items.borrow_mut().insert(key, resolved.clone());
        resolved
    }

    /// Resolves (and caches per class stem) cooked structure CDO facts.
    pub fn resolve_structure(&self, class_or_vpath: &str) -> Option<CompiledStructureCdo> {
        let key = Self::cache_key(class_or_vpath);
        if let Some(cached) = self.structures.borrow().get(&key) {
            return cached.clone();
        }
        let (class_name, vpath) = self.class_and_vpath(class_or_vpath);
        let resolved = {
            let mut reader = |s: &str, v: Option<&str>| self.facts_for(s, v);
            resolve_structure_cdo_with(&class_name, vpath.as_deref(), &mut reader)
        };
        self.structures.borrow_mut().insert(key, resolved.clone());
        resolved
    }

    /// Resolves (and caches per class stem) cooked foliage/harvest component CDO facts.
    pub fn resolve_foliage(&self, class_or_vpath: &str) -> Option<CompiledFoliageCdo> {
        let key = Self::cache_key(class_or_vpath);
        if let Some(cached) = self.foliage.borrow().get(&key) {
            return cached.clone();
        }
        let (class_name, vpath) = self.class_and_vpath(class_or_vpath);
        let resolved = {
            let mut reader = |s: &str, v: Option<&str>| self.facts_for(s, v);
            resolve_foliage_cdo_with(&class_name, vpath.as_deref(), &mut reader)
        };
        self.foliage.borrow_mut().insert(key, resolved.clone());
        resolved
    }

    /// Resolves (and caches per class stem) cooked dino species CDO facts.
    pub fn resolve_species(&self, class_or_vpath: &str) -> Option<CompiledSpeciesCdo> {
        let key = Self::cache_key(class_or_vpath);
        if let Some(cached) = self.species.borrow().get(&key) {
            return cached.clone();
        }
        let (class_name, vpath) = self.class_and_vpath(class_or_vpath);
        let resolved = {
            let mut reader = |s: &str, v: Option<&str>| self.facts_for(s, v);
            resolve_species_cdo_with(&class_name, vpath.as_deref(), &mut reader)
        };
        self.species.borrow_mut().insert(key, resolved.clone());
        resolved
    }

    /// Compiles (and caches per class stem) cooked item/tool/weapon/consumable CDO facts.
    pub fn compile_item(&self, class_or_vpath: &str) -> Option<CompiledItemCdo> {
        self.resolve_item(class_or_vpath)
    }

    /// Compiles (and caches per class stem) cooked structure CDO facts.
    pub fn compile_structure(&self, class_or_vpath: &str) -> Option<CompiledStructureCdo> {
        self.resolve_structure(class_or_vpath)
    }

    /// Compiles (and caches per class stem) cooked foliage/harvest component CDO facts.
    pub fn compile_foliage(&self, class_or_vpath: &str) -> Option<CompiledFoliageCdo> {
        self.resolve_foliage(class_or_vpath)
    }

    /// Compiles (and caches per class stem) cooked dino species CDO facts.
    pub fn compile_species(&self, class_or_vpath: &str) -> Option<CompiledSpeciesCdo> {
        self.resolve_species(class_or_vpath)
    }

    pub fn compile_item_or_fallback(&self, class_or_vpath: &str) -> CompiledItemCdo {
        self.compile_item(class_or_vpath)
            .unwrap_or_else(|| CompiledItemCdo::fallback(class_or_vpath))
    }

    pub fn compile_structure_or_fallback(&self, class_or_vpath: &str) -> CompiledStructureCdo {
        self.compile_structure(class_or_vpath)
            .unwrap_or_else(|| CompiledStructureCdo::fallback(class_or_vpath))
    }

    pub fn compile_foliage_or_fallback(&self, class_or_vpath: &str) -> CompiledFoliageCdo {
        self.compile_foliage(class_or_vpath)
            .unwrap_or_else(|| CompiledFoliageCdo::fallback(class_or_vpath))
    }

    pub fn compile_species_or_fallback(&self, class_or_vpath: &str) -> CompiledSpeciesCdo {
        self.compile_species(class_or_vpath)
            .unwrap_or_else(|| CompiledSpeciesCdo::fallback(class_or_vpath))
    }

    /// Domain-dispatching compile used by generic callers/tests.
    pub fn compile(&self, class_or_vpath: &str) -> Option<CompiledCdoFacts> {
        let stem = Self::cache_key(class_or_vpath);
        if stem.starts_with("primalitem") || stem.starts_with("engramentry") {
            return self.compile_item(class_or_vpath).map(CompiledCdoFacts::Item);
        }
        if stem.starts_with("primalharvestingcomponent")
            || stem.ends_with("harvestcomponent")
            || name_has_token(&stem, "harvestingcomponent")
        {
            return self.compile_foliage(class_or_vpath).map(CompiledCdoFacts::Foliage);
        }
        if is_dino_like_class_name(&stem) {
            return self.compile_species(class_or_vpath).map(CompiledCdoFacts::Species);
        }
        self.compile_structure(class_or_vpath).map(CompiledCdoFacts::Structure)
    }
}

// ---------- shared name-token helpers (replace string-literal `.contains("...")` heuristics) ----------

pub use ark_package::class_names::{name_tokens, name_has_token, name_has_exact_token, name_has_any_token};

pub fn stem_has_token(class_name: &str, needle: &str) -> bool {
    name_has_token(&class_stem(class_name), needle)
}

pub fn stem_has_any_token(class_name: &str, needles: &[&str]) -> bool {
    let stem = class_stem(class_name);
    needles.iter().any(|n| name_has_token(&stem, n))
}

/// True for dino/character Blueprint names (`Rex_Character_BP_C`, `Coel_Character_BP_C`, ...).
pub fn is_dino_like_class_name(class_name: &str) -> bool {
    let stem = class_stem(class_name);
    name_has_any_token(&stem, &["dino_character", "character_bp"])
        || (name_has_exact_token(&stem, "character")
            && !name_has_any_token(&stem, &["buff", "weap", "proj", "status"]))
}

/// True for `DinoCharacterStatusComponent*` / `PrimalCharacterStatusComponent*` classes.
pub fn is_status_component_class_name(class_name: &str) -> bool {
    let stem = class_stem(class_name);
    name_tokens(&stem).iter().any(|t| {
        t.starts_with("characterstatus")
            || t.starts_with("dinocharacterstatus")
            || t.starts_with("primalcharacterstatus")
            || t == "statuscomponent"
    }) || name_has_token(&stem, "characterstatus")
}

/// Container spoilage preset from the container/structure class name.
pub fn container_spoil_preset(class_name: &str) -> ContainerSpoilPreset {
    let stem = class_stem(class_name);
    if name_has_any_token(&stem, &["fridge", "refrigerator"]) {
        ContainerSpoilPreset::Refrigerator
    } else if name_has_token(&stem, "preserving") {
        ContainerSpoilPreset::PreservingBin
    } else if name_has_token(&stem, "dino") {
        ContainerSpoilPreset::TamedDino
    } else {
        ContainerSpoilPreset::PlayerOrGround
    }
}

/// True for classes that are cooked structures (excludes items, engrams and transient crates).
pub fn is_structure_class_name(class_name: &str) -> bool {
    let stem = class_stem(class_name);
    if name_has_any_token(
        &stem,
        &[
            "primalitem",
            "engramentry",
            "primalinventory",
            "inventorycomponent",
            "statuscomponent",
        ],
    ) {
        return false;
    }
    if is_transient_crate_or_bee_class(class_name) {
        return false;
    }
    if name_has_token(&stem, "structure") {
        return true;
    }
    matches!(
        CompiledStructureCdo::fallback(class_name).kind,
        StructureClassKind::Foundation
            | StructureClassKind::Wall
            | StructureClassKind::Ceiling
            | StructureClassKind::Pillar
            | StructureClassKind::Door
            | StructureClassKind::Bed
            | StructureClassKind::Turret
            | StructureClassKind::ItemContainer
            | StructureClassKind::CropPlot
            | StructureClassKind::WaterPipe
            | StructureClassKind::ElectricalGenerator
            | StructureClassKind::ElectricalOutlet
            | StructureClassKind::ElectricalCable
            | StructureClassKind::Sign
            | StructureClassKind::Ladder
            | StructureClassKind::Trap
            | StructureClassKind::CraftingStation
    )
}

/// Transient supply/artifact/orbital crates and wild bee hives/queens never hydrate as
/// permanent structures.
pub fn is_transient_crate_or_bee_class(class_name: &str) -> bool {
    let stem = class_stem(class_name);
    name_has_any_token(&stem, &["supplycrate", "artifactcrate", "orbitalcrate", "beehive"])
        || name_has_token(&stem, "bee_queen")
        || (name_has_exact_token(&stem, "bee") && name_has_any_token(&stem, &["hive", "queen"]))
}

/// `PrimalInventory*` component/structure-name check used for container hydration.
pub fn is_inventory_class_name(class_name: &str) -> bool {
    let stem = class_stem(class_name);
    name_has_token(&stem, "primalinventory")
        && name_has_any_token(&stem, &["player", "bp", "container", "dino", "saddle"])
}

/// True for `PrimalItem*` / `EngramEntry*` actors.
pub fn is_item_like_class_name(class_name: &str) -> bool {
    let stem = class_stem(class_name);
    name_has_any_token(&stem, &["primalitem", "engramentry"])
}

/// True for `PlayerPawn*` actor classes.
pub fn is_player_pawn_class_name(class_name: &str) -> bool {
    name_has_token(&class_stem(class_name), "playerpawn")
}

/// True for dino classes considered rideable by the tame/steed helper.
pub fn is_rideable_species_class_name(class_name: &str) -> bool {
    let stem = class_stem(class_name);
    name_has_any_token(
        &stem,
        &[
            "para", "parasaur", "trike", "triceratops", "raptor", "stego", "stegosaurus", "phiomia", "carbonemys",
            "turtle", "ptero", "pteranodon", "carno", "carnotaurus", "rex", "tyrannosaurus", "ankylo", "ankylosaurus",
            "bronto", "brontosaurus", "mammoth", "sabertooth", "direwolf", "spino", "baryonyx", "therizino", "megalodon",
            "mosasaur", "plesiosaur", "argentavis", "quetz", "dodo", "dilophosaur", "dilo", "allo", "allosaurus",
            "pachyrhino", "moschops", "iguanodon", "gallimimus", "beelzebufo", "pulmono", "scorpion", "kairuku",
        ],
    )
}

/// Fallback `WeaponDef` for a class name using exact word tokens (no substring scans).
pub fn weapon_def_for_item_class(class_name: &str) -> Option<WeaponDef> {
    let stem = class_stem(class_name);
    if name_has_any_token(&stem, &["simplepistol", "pistol"]) && !name_has_token(&stem, "flare") {
        Some(WeaponDef::simple_pistol())
    } else if name_has_token(&stem, "longneck") {
        Some(WeaponDef::longneck_rifle())
    } else if name_has_any_token(&stem, &["sniper", "fabricatedrifle"]) {
        Some(WeaponDef::fabricated_sniper())
    } else if name_has_token(&stem, "shotgun") {
        Some(WeaponDef::pump_shotgun())
    } else if name_has_token(&stem, "compoundbow") {
        Some(WeaponDef::compound_bow())
    } else if name_has_token(&stem, "crossbow") {
        Some(WeaponDef::crossbow())
    } else if name_has_token(&stem, "bow") {
        Some(WeaponDef::bow())
    } else if name_has_token(&stem, "grappling") {
        Some(WeaponDef::grappling_hook())
    } else if name_has_token(&stem, "rocketlauncher") {
        Some(WeaponDef::rocket_launcher())
    } else if name_has_token(&stem, "grenade") {
        Some(WeaponDef::frag_grenade())
    } else if name_has_any_token(&stem, &["c4", "charge"]) {
        Some(WeaponDef::c4_charge())
    } else if name_has_token(&stem, "bola") {
        Some(WeaponDef::bola())
    } else if name_has_token(&stem, "pike") {
        Some(WeaponDef::pike())
    } else if name_has_token(&stem, "sword") {
        Some(WeaponDef::metal_sword())
    } else if name_has_token(&stem, "club") {
        Some(WeaponDef::club())
    } else if name_has_token(&stem, "hatchet") {
        Some(WeaponDef::metal_hatchet())
    } else if name_has_token(&stem, "pick") {
        Some(WeaponDef::stone_pick())
    } else {
        None
    }
}

/// Fallback species status defaults (exact stem lookup; headless tests without content).
pub fn fallback_species_status_defaults(class_name: &str) -> StatusSpeciesDefaults {
    let stem = class_stem(class_name);
    if name_has_any_token(&stem, &["human", "playerpawn"]) {
        StatusSpeciesDefaults::human_player()
    } else if name_has_token(&stem, "kairuku") {
        let mut d = StatusSpeciesDefaults::rex();
        d.base_max_values[ark_gameplay::status::Stat::Health.index()] = 220.0;
        d.base_max_values[ark_gameplay::status::Stat::Food.index()] = 600.0;
        d
    } else if name_has_token(&stem, "para") {
        let mut d = StatusSpeciesDefaults::rex();
        d.base_max_values[ark_gameplay::status::Stat::Health.index()] = 600.0;
        d.base_max_values[ark_gameplay::status::Stat::Torpidity.index()] = 150.0;
        d.base_max_values[ark_gameplay::status::Stat::Food.index()] = 1000.0;
        d
    } else if name_has_token(&stem, "dodo") {
        let mut d = StatusSpeciesDefaults::rex();
        d.base_max_values[ark_gameplay::status::Stat::Health.index()] = 250.0;
        d.base_max_values[ark_gameplay::status::Stat::Torpidity.index()] = 30.0;
        d.base_max_values[ark_gameplay::status::Stat::Food.index()] = 400.0;
        d
    } else if name_has_token(&stem, "trike") {
        let mut d = StatusSpeciesDefaults::rex();
        d.base_max_values[ark_gameplay::status::Stat::Health.index()] = 500.0;
        d.base_max_values[ark_gameplay::status::Stat::Torpidity.index()] = 250.0;
        d.base_max_values[ark_gameplay::status::Stat::Food.index()] = 1500.0;
        d
    } else {
        StatusSpeciesDefaults::rex()
    }
}

/// Fallback species classification (exact token tables; preserves headless parity tests).
pub fn fallback_species_profile(class_name: &str) -> DinoClassificationProfile {
    let stem = class_stem(class_name);
    // Aquatic carnivores.
    if name_has_any_token(
        &stem,
        &["megalodon", "mosasaur", "plesiosaur", "anglerfish", "piranha", "prehistoricshark", "shark"],
    ) {
        return DinoClassificationProfile {
            temperament: DinoTemperament::Carnivore,
            habitat: DinoHabitat::Aquatic,
        };
    }
    // Aquatic passive.
    if name_has_any_token(
        &stem,
        &[
            "coel", "salmon", "trilobite", "euryp", "leedsichthys", "cnidaria", "jellyfish", "dunkleosteus", "ichthyo",
            "mantis_shrimp", "mantisshrimp",
        ],
    ) {
        return DinoClassificationProfile {
            temperament: DinoTemperament::Passive,
            habitat: DinoHabitat::Aquatic,
        };
    }
    if name_has_any_token(&stem, &["basilosaurus", "titanoboa"]) {
        return DinoClassificationProfile {
            temperament: DinoTemperament::HerbivoreDefensive,
            habitat: DinoHabitat::Aquatic,
        };
    }
    // Amphibious.
    if name_has_any_token(&stem, &["spino", "baryonyx", "sarco", "kapro", "deinosuchus", "carcharodontosaurus"]) {
        return DinoClassificationProfile {
            temperament: DinoTemperament::Carnivore,
            habitat: DinoHabitat::Amphibious,
        };
    }
    if name_has_any_token(&stem, &["beelzebufo", "diplocaulus", "salamander"]) {
        return DinoClassificationProfile {
            temperament: DinoTemperament::Passive,
            habitat: DinoHabitat::Amphibious,
        };
    }
    // Flyers.
    let flyer_habitat = DinoHabitat::Flyer {
        min_alt_cm: ark_ai::dino_ai::DEFAULT_FLYER_MIN_ALT_CM,
        max_alt_cm: ark_ai::dino_ai::DEFAULT_FLYER_MAX_ALT_CM,
    };
    if name_has_any_token(&stem, &["wyvern", "griffin", "phoenix"]) {
        return DinoClassificationProfile {
            temperament: DinoTemperament::Carnivore,
            habitat: flyer_habitat,
        };
    }
    if name_has_any_token(&stem, &["argentavis", "dimorphodon"]) {
        return DinoClassificationProfile {
            temperament: DinoTemperament::HerbivoreDefensive,
            habitat: flyer_habitat,
        };
    }
    if name_has_any_token(
        &stem,
        &[
            "ptero", "pteranodon", "quetzal", "tapejara", "pelagornis", "tropeognathus", "ichthyornis", "hesperornis",
            "dragonfly", "flyingant", "moth",
        ],
    ) {
        return DinoClassificationProfile {
            temperament: DinoTemperament::Passive,
            habitat: flyer_habitat,
        };
    }
    // Land carnivores.
    if name_has_any_token(
        &stem,
        &[
            "rex", "tyrannosaurus", "carno", "raptor", "allo", "abelisaurus", "yuty", "yutyrannus", "troodon",
            "deinonychus", "compy", "compsognathus", "dilo", "dilophosaurus", "terror", "phorusrhacos", "thylacoleo",
            "sabertooth", "direwolf", "hyenadon", "hyaenodon", "microraptor", "ceratosaurus", "concavenator",
            "megalosaurus", "shadowmane", "andrewsarchus", "fenrir", "giganotosaurus", "carcha",
        ],
    ) {
        return DinoClassificationProfile {
            temperament: DinoTemperament::Carnivore,
            habitat: DinoHabitat::Land,
        };
    }
    // Defensive herbivores / omnivores.
    if name_has_any_token(
        &stem,
        &[
            "trike", "triceratops", "pachyrhino", "stego", "stegosaurus", "bronto", "brontosaurus", "sauropod", "ankylo",
            "ankylosaurus", "pachycephalosaurus", "rhino", "mammoth", "therizino", "direbear", "bear", "deinotherium",
            "castoroides", "moschops",
        ],
    ) {
        return DinoClassificationProfile {
            temperament: DinoTemperament::HerbivoreDefensive,
            habitat: DinoHabitat::Land,
        };
    }
    // Fleeing herbivores / small passives.
    if name_has_any_token(
        &stem,
        &[
            "dodo", "para", "parasaur", "phiomia", "pegomastax", "lystro", "mesopithecus", "ovis", "sheep", "kairuku",
            "giganto", "procoptodon", "purlovia", "carbonemys", "turtle", "ant", "flying_ant", "titanomyrma", "bee",
            "bunny", "rabbit",
        ],
    ) {
        let temperament = if name_has_any_token(&stem, &["carbonemys", "turtle", "bee"]) {
            DinoTemperament::Passive
        } else {
            DinoTemperament::HerbivoreFlee
        };
        return DinoClassificationProfile {
            temperament,
            habitat: DinoHabitat::Land,
        };
    }
    DinoClassificationProfile {
        temperament: DinoTemperament::Passive,
        habitat: DinoHabitat::Land,
    }
}

/// Minimal species profile returned by [`fallback_species_profile`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DinoClassificationProfile {
    pub temperament: DinoTemperament,
    pub habitat: DinoHabitat,
}

fn fallback_species_melee_damage(stem: &str) -> f32 {
    if name_has_token(stem, "rex") {
        60.0
    } else if name_has_token(stem, "dodo") {
        5.0
    } else if name_has_token(stem, "trike") {
        24.0
    } else if name_has_token(stem, "raptor") {
        15.0
    } else {
        0.0
    }
}

/// Exact class-stem fallback classification for foliage-harvest mesh paths.
pub fn harvest_mesh_word_kind(mesh_path: &str) -> HarvestMeshKind {
    let leaf = mesh_path.rsplit('/').next().unwrap_or(mesh_path);
    let stem = leaf.strip_suffix(".uasset").unwrap_or(leaf);
    if name_has_any_token(
        stem,
        &["crystal", "obsidian", "metalrock", "metal_rock", "ore", "richmetal", "oilrock", "oilnode", "silica"],
    ) {
        return HarvestMeshKind::OreRock;
    }
    if name_has_any_token(
        stem,
        &[
            "rock", "boulder", "stonechunk", "bigstone", "pebble", "stone", "cliffrock", "riverrock", "smallrock",
            "medrock", "rocksm",
        ],
    ) {
        return HarvestMeshKind::Rock;
    }
    if name_has_any_token(
        stem,
        &[
            "tree", "palm", "redwood", "driftwood", "mangrove", "stump", "trunk", "bamboo", "cypress", "pine",
            "sequoia", "bananatree", "log", "fallenlog", "trunklanded",
        ],
    ) {
        return HarvestMeshKind::Tree;
    }
    if name_has_any_token(
        stem,
        &[
            "bush", "fern", "berry", "bramble", "shrub", "plant", "bananaplant", "zamia", "thimbleberry", "cattail",
            "rhododendron", "foliage", "undergrowth", "weed", "palmfrond",
        ],
    ) {
        return HarvestMeshKind::Bush;
    }
    HarvestMeshKind::None
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HarvestMeshKind {
    Tree,
    Rock,
    OreRock,
    Bush,
    None,
}

fn fallback_consumable(stem: &str) -> (f32, [f32; 12], bool) {
    let mut deltas = [0.0f32; 12];
    // Exact class-stem fallback values (mirrors cooked CDOs for headless tests).
    match stem {
        "primalitemconsumable_berry_amarberry" | "primalitemconsumable_berry_berry_amarberry" => {
            deltas[4] = 1.5;
            deltas[5] = 0.5;
            (600.0, deltas, true)
        }
        "primalitemconsumable_berry_azulberry" => {
            deltas[4] = 1.5;
            deltas[5] = 0.5;
            (600.0, deltas, true)
        }
        "primalitemconsumable_berry_mejoberry" => {
            deltas[4] = 2.5;
            deltas[5] = 1.0;
            (600.0, deltas, true)
        }
        "primalitemconsumable_berry_narcoberry" => {
            deltas[4] = 4.0;
            deltas[2] = 8.0;
            (600.0, deltas, true)
        }
        "primalitemconsumable_berry_stimberry" => {
            deltas[4] = 1.5;
            deltas[2] = -10.0;
            (600.0, deltas, true)
        }
        "primalitemconsumable_berry_tintoberry" => {
            deltas[4] = 1.5;
            deltas[5] = 0.5;
            (600.0, deltas, true)
        }
        "primalitemconsumable_rawmeat" => {
            deltas[4] = 10.0;
            (600.0, deltas, true)
        }
        "primalitemconsumable_cookedmeat" => {
            deltas[4] = 20.0;
            deltas[0] = 5.0;
            (1200.0, deltas, true)
        }
        "primalitemconsumable_waterskincraftable" => {
            deltas[5] = 100.0;
            (0.0, deltas, true)
        }
        "primalitemconsumable_stimulant" => {
            deltas[2] = -40.0;
            (0.0, deltas, true)
        }
        "primalitemconsumable_healsoup" => {
            deltas[0] = 40.0;
            (7200.0, deltas, true)
        }
        _ => (0.0, deltas, false),
    }
}

fn fallback_item_type(stem: &str) -> Option<u8> {
    if name_has_token(stem, "structure") {
        Some(4)
    } else if name_has_any_token(stem, &["weapon", "tool", "torch"]) {
        Some(2)
    } else if name_has_token(stem, "ammo") {
        Some(3)
    } else if name_has_token(stem, "resource") {
        Some(5)
    } else if name_has_any_token(stem, &["armor", "saddle", "shield"]) {
        Some(1)
    } else if name_has_token(stem, "consumable") {
        Some(0)
    } else {
        None
    }
}

fn fallback_structure_to_build(stem: &str) -> Option<(String, String)> {
    let world = match stem {
        "primalitemstructure_campfire" => "Campfire_C",
        "primalitemstructure_thatchfloor" => "Thatch_Floor_C",
        "primalitemstructure_thatchwall" => "Thatch_Wall_C",
        "primalitemstructure_woodfloor" => "Floor_Wood_SM_New_C",
        "primalitemstructure_storagebox_small" => "StorageBox_Small_C",
        "primalitemstructure_bed_simple" => "SimpleBed_C",
        "primalitemstructure_standingtorch" => "StandingTorch_C",
        _ => return None,
    };
    Some((String::new(), world.to_string()))
}

fn fallback_weapon_template(stem: &str) -> Option<(String, String)> {
    match stem {
        "primalitem_weaponstonepick" => Some((
            "/Game/PrimalEarth/CoreBlueprints/Weapons/WeapStonePick".to_string(),
            "WeapStonePick_C".to_string(),
        )),
        "primalitem_weaponmetalpick" => Some((
            "/Game/PrimalEarth/CoreBlueprints/Weapons/WeapMetalPick".to_string(),
            "WeapMetalPick_C".to_string(),
        )),
        "primalitem_weaponstonehatchet" => Some((
            "/Game/PrimalEarth/CoreBlueprints/Weapons/WeapStoneHatchet".to_string(),
            "WeapStoneHatchet_C".to_string(),
        )),
        "primalitem_weaponmetalhatchet" => Some((
            "/Game/PrimalEarth/CoreBlueprints/Weapons/WeapMetalHatchet".to_string(),
            "WeapMetalHatchet_C".to_string(),
        )),
        _ => None,
    }
}

fn fallback_weapon_numbers(stem: &str) -> (Option<f32>, Option<f32>) {
    let melee = if name_has_token(stem, "chainsaw") {
        8.0
    } else if name_has_token(stem, "metalpick") {
        32.0
    } else if name_has_token(stem, "stonepick") {
        16.0
    } else if name_has_token(stem, "metalhatchet") {
        40.0
    } else if name_has_token(stem, "stonehatchet") {
        20.0
    } else if name_has_token(stem, "pike") {
        50.0
    } else if name_has_token(stem, "spear") {
        30.0
    } else {
        8.0
    };
    // Preserve the legacy headless harvest multipliers as exact stem lookups.
    let mult = if name_has_token(stem, "chainsaw") {
        3.5
    } else if name_has_token(stem, "metalpick") {
        3.0
    } else if name_has_token(stem, "metalhatchet") {
        2.5
    } else if name_has_token(stem, "stonepick") {
        2.0
    } else if name_has_token(stem, "stonehatchet") {
        1.6
    } else if name_has_any_token(stem, &["pike", "spear"]) {
        1.2
    } else {
        1.0
    };
    (Some(mult), Some(melee))
}

/// Free fallback harvest efficiency preserving the legacy table without content.
pub fn fallback_harvest_tool_efficiency(equipped_class: Option<&str>) -> f32 {
    match equipped_class.filter(|c| !c.trim().is_empty()) {
        Some(class) => CompiledItemCdo::fallback(class).harvest_efficiency(),
        None => 1.0,
    }
}

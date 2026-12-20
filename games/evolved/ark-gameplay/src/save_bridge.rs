//! Bridge between `ark-save` (`.ark` v9 serialized objects), `ark-package` (cooked `.uasset`
//! class default objects), and `ark-gameplay` runtime state.
//!
//! Hydrates `UPrimalCharacterStatusComponent`, `UPrimalItem`, and `APrimalStructure` objects
//! directly from `ark_save::Save` tagged properties and `ark_package::props::Props` CDOs so
//! gameplay formulas can be cross-checked against cooked assets and live world saves.

use ark_package::props::{Props as PackageProps, Value as PackageValue};
use ark_save::value::{Value, decode};
use ark_save::{Object, Save};
use ue_archive::{ArkStr, NameRef};

use crate::inventory::{ITEM_STAT_COUNT, ItemId, PrimalItem};
use crate::status::{CharacterStatus, STAT_COUNT, StatMultipliers, StatusSpeciesDefaults};
use crate::structures::{Structure, StructureId, StructureMaterial};
use crate::{Rotator, Vec3};

fn pkg_name(names: &[ArkStr], r: NameRef) -> String {
    let base = usize::try_from(r.index)
        .ok()
        .and_then(|i| names.get(i))
        .map_or_else(|| format!("?{}", r.index), ArkStr::to_string_lossy);
    if r.instance > 0 {
        format!("{base}_{}", r.instance - 1)
    } else {
        base
    }
}

fn pkg_f32(v: &PackageValue) -> Option<f32> {
    match *v {
        PackageValue::F32(bits) => Some(f32::from_bits(bits)),
        PackageValue::F64(bits) => Some(f64::from_bits(bits) as f32),
        PackageValue::I32(i) => Some(i as f32),
        PackageValue::U32(u) => Some(u as f32),
        _ => None,
    }
}

fn pkg_bool(v: &PackageValue, tag: &ark_package::props::Tag) -> Option<bool> {
    match (v, tag) {
        (PackageValue::Bool, ark_package::props::Tag::Bool(b)) => Some(*b != 0),
        (PackageValue::BoolItem(b) | PackageValue::Byte(b), _) => Some(*b != 0),
        _ => None,
    }
}

/// Applies cooked `.uasset` Class Default Object (`RF_ClassDefaultObject`) properties for
/// `UPrimalCharacterStatusComponent` onto `defaults`.
pub fn apply_cdo_status_defaults(
    defaults: &mut StatusSpeciesDefaults,
    names: &[ArkStr],
    cdo_props: &PackageProps,
) {
    for prop in &cdo_props.props {
        let name = pkg_name(names, prop.name);
        let idx = usize::try_from(prop.index).ok().filter(|&i| i < STAT_COUNT);
        match name.as_str() {
            "MaxStatusValues" => {
                if let (Some(i), Some(v)) = (idx, pkg_f32(&prop.value)) {
                    defaults.base_max_values[i] = v;
                }
            }
            "AmountMaxGainedPerLevelUpValue" => {
                if let (Some(i), Some(v)) = (idx, pkg_f32(&prop.value)) {
                    defaults.amount_gained_per_level[i] = v;
                }
            }
            "AmountMaxGainedPerLevelUpValueTamed" => {
                if let (Some(i), Some(v)) = (idx, pkg_f32(&prop.value)) {
                    defaults.amount_gained_per_level_tamed[i] = v;
                }
            }
            "MaxGainedPerLevelUpValueIsPercent" => {
                if let (Some(i), Some(b)) = (idx, pkg_bool(&prop.value, &prop.tag)) {
                    defaults.max_gained_is_percent[i] = b;
                }
            }
            "TamingMaxStatAdditions" => {
                if let (Some(i), Some(v)) = (idx, pkg_f32(&prop.value)) {
                    defaults.taming_max_stat_additions[i] = v;
                }
            }
            "TamingMaxStatMultipliers" => {
                if let (Some(i), Some(v)) = (idx, pkg_f32(&prop.value)) {
                    defaults.taming_max_stat_multipliers[i] = v;
                }
            }
            "DinoMaxStatAddMultiplierImprinting" => {
                if let (Some(i), Some(v)) = (idx, pkg_f32(&prop.value)) {
                    defaults.imprint_stat_multipliers[i] = v;
                }
            }
            "TheMaxTorporIncreasePerBaseLevel" => {
                if let Some(v) = pkg_f32(&prop.value) {
                    defaults.max_torpor_increase_per_base_level = v;
                }
            }
            "TamedBaseHealthMultiplier" => {
                if let Some(v) = pkg_f32(&prop.value) {
                    defaults.tamed_base_health_multiplier = v;
                }
            }
            "ExtraTamedHealthMultiplier" => {
                if let Some(v) = pkg_f32(&prop.value) {
                    defaults.extra_tamed_health_multiplier = v;
                }
            }
            "TamingIneffectivenessMultiplier" => {
                if let Some(v) = pkg_f32(&prop.value) {
                    defaults.taming_ineffectiveness_multiplier = v;
                }
            }
            _ => {}
        }
    }
}

fn as_f32(v: &Value) -> Option<f32> {
    match *v {
        Value::Float(f) => Some(f as f32),
        Value::Int(i) => Some(i as f32),
        Value::UInt(u) => Some(u as f32),
        _ => None,
    }
}

fn as_f64(v: &Value) -> Option<f64> {
    match *v {
        Value::Float(f) => Some(f),
        Value::Int(i) => Some(i as f64),
        Value::UInt(u) => Some(u as f64),
        _ => None,
    }
}

fn as_i64(v: &Value) -> Option<i64> {
    match *v {
        Value::Int(i) => Some(i),
        Value::UInt(u) => i64::try_from(u).ok(),
        Value::Byte(b) => Some(b as i64),
        _ => None,
    }
}

fn as_u64(v: &Value) -> Option<u64> {
    match *v {
        Value::UInt(u) => Some(u),
        Value::Int(i) => u64::try_from(i).ok(),
        Value::Byte(b) => Some(b as u64),
        _ => None,
    }
}

/// Hydrates a [`CharacterStatus`] from a serialized `UPrimalCharacterStatusComponent` save object.
pub fn status_from_save_object(
    save: &Save,
    obj: &Object,
    defaults: StatusSpeciesDefaults,
    is_tamed: bool,
    multipliers: &StatMultipliers,
) -> CharacterStatus {
    let mut wild_points = [0u8; STAT_COUNT];
    let mut tamed_points = [0u8; STAT_COUNT];
    let mut saved_current = [None; STAT_COUNT];
    let mut base_level = None;
    let mut extra_level = 0u16;
    let mut xp = 0.0f32;
    let mut imprint = 0.0f32;
    let mut ineffectiveness = 0.0f32;

    for prop in &obj.properties {
        let name = save.name(prop.name);
        let idx = usize::try_from(prop.index).ok();
        let val = decode(save, prop);
        match name.as_str() {
            "NumberOfLevelUpPointsApplied" => {
                if let (Some(i), Some(v)) = (idx.filter(|&i| i < STAT_COUNT), as_u64(&val)) {
                    wild_points[i] = v.min(u8::MAX as u64) as u8;
                }
            }
            "NumberOfLevelUpPointsAppliedTamed" => {
                if let (Some(i), Some(v)) = (idx.filter(|&i| i < STAT_COUNT), as_u64(&val)) {
                    tamed_points[i] = v.min(u8::MAX as u64) as u8;
                }
            }
            "CurrentStatusValues" => {
                if let (Some(i), Some(v)) = (idx.filter(|&i| i < STAT_COUNT), as_f32(&val)) {
                    saved_current[i] = Some(v);
                }
            }
            "BaseCharacterLevel" => {
                if let Some(v) = as_i64(&val) {
                    base_level = Some(v as i32);
                }
            }
            "ExtraCharacterLevel" => {
                if let Some(v) = as_u64(&val) {
                    extra_level = v.min(u16::MAX as u64) as u16;
                }
            }
            "ExperiencePoints" => {
                if let Some(v) = as_f32(&val) {
                    xp = v;
                }
            }
            "DinoImprintingQuality" => {
                if let Some(v) = as_f32(&val) {
                    imprint = v;
                }
            }
            "TamedIneffectivenessModifier" => {
                if let Some(v) = as_f32(&val) {
                    ineffectiveness = v;
                }
            }
            _ => {}
        }
    }

    let mut status = CharacterStatus::new(defaults, wild_points, is_tamed, multipliers);
    if let Some(bl) = base_level {
        status.base_character_level = bl;
    }
    status.tamed_points = tamed_points;
    status.extra_character_level = extra_level;
    status.experience_points = xp;
    status.imprinting_quality = imprint;
    status.tamed_ineffectiveness_modifier = ineffectiveness;
    // Native `Serialize` strips points spent on `CanLevelUpValue == false` stats
    // (e.g. flyer speed) and drops the levels by the same amounts before it
    // recomputes. This bridge has no owner/GameMode context, so the flyer-speed
    // override stays off (its GameMode default is `false`).
    status.strip_non_levelable_points(false, false);
    status.rescale_all_max_stats(multipliers);

    for (i, cur) in saved_current.into_iter().enumerate() {
        if let Some(v) = cur {
            status.current_values[i] = v;
        }
    }
    status
}

/// Hydrates a [`PrimalItem`] from a serialized `UPrimalItem` save object.
pub fn item_from_save_object(save: &Save, obj: &Object, fallback_id: ItemId) -> PrimalItem {
    let class_name = save.name(obj.class);
    let mut item = PrimalItem::resource(fallback_id, class_name, 1, 100, 0.1);
    for prop in &obj.properties {
        let name = save.name(prop.name);
        let idx = usize::try_from(prop.index).ok();
        let val = decode(save, prop);
        match name.as_str() {
            "CustomItemID" => {
                if let Some(id) = as_i64(&val) {
                    item.custom_item_id = id as i32;
                }
            }
            "ItemQuantity" => {
                if let Some(v) = as_u64(&val) {
                    item.quantity = v.max(1) as u32;
                }
            }
            "WeaponClipAmmo" => {
                if let Some(n) = as_u64(&val).and_then(|n| u32::try_from(n).ok()) {
                    item.weapon_clip_ammo = n;
                }
            }
            "ItemDurability" => {
                if let Some(v) = as_f32(&val) {
                    item.uses_durability = true;
                    item.durability = v;
                    if item.max_durability < v {
                        item.max_durability = v;
                    }
                }
            }
            "ItemRating" => {
                if let Some(v) = as_f32(&val) {
                    item.rating = v;
                }
            }
            "ItemStatValues" => {
                if let (Some(i), Some(v)) = (idx.filter(|&i| i < ITEM_STAT_COUNT), as_u64(&val)) {
                    item.stat_values[i] = v.min(u16::MAX as u64) as u16;
                }
            }
            "bIsBlueprint" => {
                if let Value::Bool(b) = val {
                    item.is_blueprint = b;
                }
            }
            "bIsEngram" => {
                if let Value::Bool(b) = val {
                    item.is_engram = b;
                }
            }
            "NextSpoilingTime" => {
                if let Some(v) = as_f64(&val) {
                    let rem = (v - save.game_time as f64).max(0.0) as f32;
                    item.remaining_spoil_time = rem;
                }
            }
            _ => {}
        }
    }
    item
}

/// Hydrates a [`Structure`] from a serialized `APrimalStructure` save object.
pub fn structure_from_save_object(
    save: &Save,
    obj: &Object,
    id: StructureId,
    material: StructureMaterial,
    is_foundation: bool,
) -> Structure {
    let class_name = save.name(obj.class);
    let (loc, rot) = match obj.location {
        Some([x, y, z, pitch, yaw, roll]) => (Vec3::new(x, y, z), Rotator::new(pitch, yaw, roll)),
        None => (Vec3::ZERO, Rotator::ZERO),
    };
    let mut s = Structure::new(
        id,
        class_name,
        material,
        loc,
        0,
        0,
        10_000.0,
        is_foundation,
        save.game_time as f64,
    );
    s.rotation = rot;
    for prop in &obj.properties {
        let name = save.name(prop.name);
        let val = decode(save, prop);
        match name.as_str() {
            "Health" => {
                if let Some(v) = as_f32(&val) {
                    s.health = v;
                }
            }
            "MaxHealth" => {
                if let Some(v) = as_f32(&val) {
                    s.max_health = v;
                }
            }
            "TargetingTeam" => {
                if let Some(v) = as_i64(&val) {
                    s.targeting_team = v as i32;
                }
            }
            "OriginalPlacerPlayerID" => {
                if let Some(v) = as_u64(&val) {
                    s.original_placer_player_id = v;
                }
            }
            "OwnerName" => {
                if let Value::Str(st) = val {
                    s.owner_name = st;
                }
            }
            "LastInAllyRangeTime" => {
                if let Some(v) = as_f64(&val) {
                    s.last_in_ally_range_time = v;
                }
            }
            "bWasPlacementSnapped" => {
                if let Value::Bool(b) = val {
                    s.was_placement_snapped = b;
                }
            }
            _ => {}
        }
    }
    s
}

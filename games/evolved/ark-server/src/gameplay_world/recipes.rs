use super::*;

/// Built-in survival crafting recipe table — fallback only (Stage 150-A): cooked
/// `ItemCdoCache` crafting requirements resolve FIRST in
/// `GameplayWorld::craft_item_by_class`; this table covers synthetic tests where
/// no cooked content is mounted.
pub struct SurvivalRecipe {
    pub output_class: &'static str,
    pub output_qty: u32,
    pub ingredients: &'static [(&'static str, u32)],
}

/// Owned recipe resolved CDO-first (Stage 150-A) for `craft_item_by_class`.
pub(super) struct OwnedRecipe {
    pub(super) output_class: String,
    pub(super) output_qty: u32,
    pub(super) ingredients: Vec<(String, u32)>,
}

pub fn builtin_survival_recipe(class_name: &str) -> Option<SurvivalRecipe> {
    match class_name.to_ascii_lowercase().as_str() {
        "primalitem_weaponstonepick_c" => Some(SurvivalRecipe {
            output_class: "PrimalItem_WeaponStonePick_C",
            output_qty: 1,
            ingredients: &[
                ("PrimalItemResource_Stone_C", 1),
                ("PrimalItemResource_Wood_C", 1),
                ("PrimalItemResource_Thatch_C", 10),
            ],
        }),
        "primalitem_weaponstonehatchet_c" => Some(SurvivalRecipe {
            output_class: "PrimalItem_WeaponStoneHatchet_C",
            output_qty: 1,
            ingredients: &[
                ("PrimalItemResource_Flint_C", 1),
                ("PrimalItemResource_Wood_C", 1),
                ("PrimalItemResource_Thatch_C", 10),
            ],
        }),
        "primalitem_weapontorch_c" => Some(SurvivalRecipe {
            output_class: "PrimalItem_WeaponTorch_C",
            output_qty: 1,
            ingredients: &[
                ("PrimalItemResource_Flint_C", 1),
                ("PrimalItemResource_Stone_C", 1),
                ("PrimalItemResource_Wood_C", 1),
            ],
        }),
        "primalitem_weaponspear_c" => Some(SurvivalRecipe {
            output_class: "PrimalItem_WeaponSpear_C",
            output_qty: 1,
            ingredients: &[
                ("PrimalItemResource_Wood_C", 8),
                ("PrimalItemResource_Fibers_C", 12),
                ("PrimalItemResource_Flint_C", 2),
            ],
        }),
        "primalitemstructure_campfire_c" => Some(SurvivalRecipe {
            output_class: "PrimalItemStructure_Campfire_C",
            output_qty: 1,
            ingredients: &[
                ("PrimalItemResource_Thatch_C", 12),
                ("PrimalItemResource_Flint_C", 1),
                ("PrimalItemResource_Stone_C", 16),
                ("PrimalItemResource_Wood_C", 2),
            ],
        }),
        "primalitemstructure_thatchfloor_c" => Some(SurvivalRecipe {
            output_class: "PrimalItemStructure_ThatchFloor_C",
            output_qty: 1,
            ingredients: &[
                ("PrimalItemResource_Thatch_C", 20),
                ("PrimalItemResource_Wood_C", 6),
                ("PrimalItemResource_Fibers_C", 15),
            ],
        }),
        "primalitemstructure_thatchwall_c" => Some(SurvivalRecipe {
            output_class: "PrimalItemStructure_ThatchWall_C",
            output_qty: 1,
            ingredients: &[
                ("PrimalItemResource_Thatch_C", 10),
                ("PrimalItemResource_Wood_C", 2),
                ("PrimalItemResource_Fibers_C", 7),
            ],
        }),
        "primalitemstructure_storagebox_small_c" => Some(SurvivalRecipe {
            output_class: "PrimalItemStructure_StorageBox_Small_C",
            output_qty: 1,
            ingredients: &[
                ("PrimalItemResource_Wood_C", 25),
                ("PrimalItemResource_Thatch_C", 20),
                ("PrimalItemResource_Fibers_C", 10),
            ],
        }),
        _ => None,
    }
}

/// Maps a structure inventory item class (e.g. `PrimalItemStructure_Campfire_C`) to its world
/// `APrimalStructure` Blueprint class (`Campfire_C`).
pub fn structure_class_for_item(item_class: &str) -> &'static str {
    match item_class.to_ascii_lowercase().as_str() {
        "primalitemstructure_campfire_c" => "Campfire_C",
        "primalitemstructure_thatchfloor_c" => "Thatch_Floor_C",
        "primalitemstructure_thatchwall_c" => "Thatch_Wall_C",
        "primalitemstructure_woodfloor_c" => "Floor_Wood_SM_New_C",
        "primalitemstructure_storagebox_small_c" => "StorageBox_Small_C",
        "primalitemstructure_bed_simple_c" => "SimpleBed_C",
        "primalitemstructure_standingtorch_c" => "StandingTorch_C",
        _ => "Campfire_C",
    }
}

/// Extracts the leaf Blueprint class name from an engram/item reference given as a
/// full object path (`/Game/.../EngramEntry_Note.EngramEntry_Note_C`), a bare class
/// name (`EngramEntry_Note_C`), or a dotted path — normalized without the `_C` suffix.
pub(super) fn engram_leaf_stem(class_or_path: &str) -> String {
    let tail = class_or_path
        .rsplit(['.', '/'])
        .next()
        .unwrap_or(class_or_path)
        .trim()
        .trim_end_matches("_C");
    tail.to_string()
}

/// Engram-point cost for an engram/entry/item class. `EngramEntry_Note_C` costs exactly
/// `3` EP at Level 1 in stock; classes without a cooked-cost table entry yet (Stage 149-B
/// CDO ground truth) use the sanctioned `3` EP default instead of an invented number.
pub fn engram_points_cost(engram_class: &str) -> i32 {
    match engram_leaf_stem(engram_class).to_ascii_lowercase().as_str() {
        "engramentry_note" | "note" | "primalitem_startingnote" => 3,
        _ => 3,
    }
}

/// Minimum character level required to unlock an engram class.
pub fn engram_level_requirement(engram_class: &str) -> i32 {
    match engram_leaf_stem(engram_class).to_ascii_lowercase().as_str() {
        "engramentry_note" | "note" | "primalitem_startingnote" => 1,
        _ => 1,
    }
}

/// Stock engram points granted when reaching `level` (L2-9 +8, L10-19 +12, L20-29 +16,
/// L30-39 +20, L40-49 +24, L50-59 +28, L60-72 +40, L73-99 +50, L100+ +60).
pub fn engram_points_gain_for_level(level: i32) -> i32 {
    match level {
        ..=1 => 0,
        2..=9 => 8,
        10..=19 => 12,
        20..=29 => 16,
        30..=39 => 20,
        40..=49 => 24,
        50..=59 => 28,
        60..=72 => 40,
        73..=99 => 50,
        _ => 60,
    }
}

/// True for item classes whose default item uses durability (armor, saddles, shields, tools,
/// weapons, torches, and water containers). Only used when no cooked item CDO resolves;
/// exact class-stem lookup table lives in `cdo_compiler`.
pub fn item_class_uses_durability(class_name: &str) -> bool {
    crate::cdo_compiler::CompiledItemCdo::fallback(class_name)
        .use_item_durability
        .unwrap_or(false)
}

/// Fallback full durability when cooked CDOs are unavailable.
pub fn default_item_durability(class_name: &str) -> f32 {
    crate::cdo_compiler::CompiledItemCdo::fallback(class_name)
        .item_durability
        .unwrap_or(40.0)
}

pub(super) fn apply_saved_wear(item: &mut PrimalItem, fraction: Option<f32>, full: f32) {
    if !item.uses_durability {
        return;
    }
    if let Some(f) = fraction {
        item.max_durability = full;
        item.durability = f.clamp(0.0, 1.0) * full;
    } else {
        item.max_durability = full.max(item.durability);
    }
}

/// Marks a non-explicitly-saved item with class-default durability when it uses durability.
pub(super) fn mark_item_default_durability(item: &mut PrimalItem, class_name: &str) {
    if item.uses_durability && item.durability > 0.0 {
        return;
    }
    if item_class_uses_durability(class_name) {
        let full = default_item_durability(class_name);
        item.uses_durability = true;
        item.durability = full;
        item.max_durability = item.max_durability.max(full);
    }
}

pub(super) fn saved_survivor_points(world: &World, sid: ObjectId) -> [u8; STAT_COUNT] {
    std::array::from_fn(|i| {
        world_indexed_byte(world, sid, "NumberOfLevelUpPointsApplied", i as i32).unwrap_or_default()
    })
}

pub(super) fn saved_survivor_values(world: &World, sid: ObjectId) -> [f32; STAT_COUNT] {
    std::array::from_fn(|i| {
        world_indexed_f32(world, sid, "CurrentStatusValues", i as i32)
            .or_else(|| world_indexed_f32(world, sid, "ReplicatedCurrentStatusValues", i as i32))
            .filter(|v| v.is_finite())
            .unwrap_or(f32::NAN)
    })
}

// Serialize recomputes maxima with the current server rates. Missing slots
// keep their fresh values, and actual carried weight can exceed capacity.
pub(super) fn apply_survivor_values(status: &mut CharacterStatus, values: &[f32; STAT_COUNT]) {
    for (i, &v) in values.iter().enumerate() {
        if v.is_finite() {
            status.current_values[i] = if i == Stat::Weight.index() { v } else { v.min(status.max_values[i]) };
        }
    }
}

pub(super) fn world_indexed_byte(world: &World, id: ObjectId, prop_name: &str, index: i32) -> Option<u8> {
    let p = world.objects().find_property(id, world.names(), prop_name, index)?;
    let b = world.objects().property_bytes(&p);
    (b.len() == 1).then(|| b[0])
}

pub(super) fn world_indexed_f32(world: &World, id: ObjectId, prop_name: &str, index: i32) -> Option<f32> {
    let p = world.objects().find_property(id, world.names(), prop_name, index)?;
    let b = world.objects().property_bytes(&p);
    (b.len() == 4).then(|| f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

pub(super) fn world_small_u32(world: &World, id: ObjectId, prop_name: &str) -> Option<u32> {
    let p = world.objects().find_property(id, world.names(), prop_name, 0)?;
    let b = world.objects().property_bytes(&p);
    match b.len() {
        1 => Some(u32::from(b[0])),
        2 => Some(u32::from(u16::from_le_bytes([b[0], b[1]]))),
        4 => Some(u32::from_le_bytes([b[0], b[1], b[2], b[3]])),
        _ => None,
    }
}

/// Copies saved quality tier (`ItemQualityIndex`), `ItemRating`, rolled stat array
/// (`ItemStatValues[0..8]`), blueprint flag, and custom name from an `.ark` `UPrimalItem`
/// object onto a live [`PrimalItem`] so Ramshackle/Apprentice/Journeyman/Mastercraft/Ascendant
/// gear keeps its real damage %, armor %, durability %, and quality color on the wire.
pub(super) fn populate_item_quality_and_stats_from_world(world: &World, id: ObjectId, item: &mut PrimalItem) {
    item.weapon_clip_ammo = world.objects().get_u32(id, world.names(), "WeaponClipAmmo").unwrap_or(0);
    if let Some(rating) = world.objects().get_f32(id, world.names(), "ItemRating") {
        item.rating = rating;
    }
    if let Some(q) = world_small_u32(world, id, "ItemQualityIndex") {
        item.quality_index = Some(q.min(u8::MAX as u32) as u8);
    }
    for (si, slot) in item.stat_values.iter_mut().enumerate() {
        if let Some(p) = world
            .objects()
            .find_property(id, world.names(), "ItemStatValues", si as i32)
        {
            let b = world.objects().property_bytes(&p);
            *slot = match b.len() {
                2 => u16::from_le_bytes([b[0], b[1]]),
                4 => u32::from_le_bytes([b[0], b[1], b[2], b[3]]).min(u16::MAX as u32) as u16,
                1 => u16::from(b[0]),
                _ => 0,
            };
        }
    }
    item.custom_item_id = world.objects().get_i32(id, world.names(), "CustomItemID").unwrap_or(0);
    if let Some(name) = world.objects().get_str(id, world.names(), "CustomItemName") {
        item.custom_name = name;
    }
    if let Some(bp) = world.objects().get_bool(id, world.names(), "bIsBlueprint") {
        item.is_blueprint = bp;
    }
}

/// Maps a wire `EngramEntry_*_C` class (the `ServerRequestApplyEngramPoints`
/// `forItemEntry` ClassProperty) to the `PrimalItem*` Blueprint class stored in
/// `unlocked_engrams` / replicated via `ShooterPlayerState::EngramItemBlueprints`.
/// Already-item class names pass through as their leaf name.
pub fn engram_entry_to_item_class(entry_class_or_path: &str) -> String {
    let leaf = engram_leaf_stem(entry_class_or_path);
    let lower = leaf.to_ascii_lowercase();
    let Some(rest_lower) = lower.strip_prefix("engramentry_") else {
        return format!("{leaf}_C");
    };
    let rest = &leaf[lower.find("engramentry_").unwrap() + "engramentry_".len()..];
    match rest_lower {
        "note" => "PrimalItem_StartingNote_C".to_string(),
        "stonehatchet" => "PrimalItem_WeaponStoneHatchet_C".to_string(),
        "stonepick" => "PrimalItem_WeaponStonePick_C".to_string(),
        "torch" => "PrimalItem_WeaponTorch_C".to_string(),
        "spear" => "PrimalItem_WeaponSpear_C".to_string(),
        "campfire" => "PrimalItemStructure_Campfire_C".to_string(),
        "thatchfoundation" | "thatchfloor" => "PrimalItemStructure_ThatchFloor_C".to_string(),
        _ => format!("PrimalItem_{rest}_C"),
    }
}

/// Constructs an authoritative `PrimalItem` with realistic stack size, weight, and durability.
/// Fallback weights (Stage 150-A spec, used only when cooked CDO content is not
/// mounted): Stone/Wood `0.5`, Thatch `0.02`, Fiber `0.01`, Flint `0.05`,
/// berries/raw meat `0.1`, Hide `0.01`, Implant `0.01`. [`GameplayWorld::make_item`]
/// overrides these with CDO-exact values whenever a cooked package resolves.
pub fn make_survival_item(id: u64, class_name: &str, quantity: u32) -> PrimalItem {
    let facts = crate::cdo_compiler::CompiledItemCdo::fallback(class_name);
    let mut item = PrimalItem::resource(
        id,
        class_name.to_string(),
        quantity.max(1),
        facts.max_item_quantity.max(1) as u32,
        facts.base_item_weight,
    );
    if facts.use_item_durability.unwrap_or(false) {
        let full = facts.item_durability.unwrap_or(40.0);
        item.uses_durability = true;
        item.durability = full;
        item.max_durability = full;
    }
    if facts.spoiling_time > 0.0 {
        item.base_spoiling_time = facts.spoiling_time;
    }
    if let Some(into) = facts.spoils_into {
        item.spoils_into = Some(into);
    }
    mark_item_default_durability(&mut item, class_name);
    item
}

pub(super) fn is_known_engine_class(lower: &str) -> bool {
    const KNOWN_TOKENS: &[&str] = &[
        "character",
        "dino",
        "structure",
        "primalitem",
        "inventory",
        "statuscomponent",
        "playerpawn",
        "playercontroller",
        "playerstate",
        "gamemode",
        "gamestate",
        "worldsettings",
        "npczone",
        "supplycrate",
        "droppeditem",
        "primalbuff",
        "buff",
        "foliage",
        "harvest",
        "explorer",
        "note",
        "obelisk",
        "tribute",
        "artifact",
        "boss",
        "mission",
        "emitter",
        "particle",
        "component",
        "actor",
        "spawner",
        "manager",
        "volume",
        "trigger",
        "level",
        "brush",
        "camera",
        "light",
        "sound",
        "audio",
        "nav",
        "paint",
        "raft",
        "motorboat",
        "skiff",
        "turret",
        "crop",
        "pipe",
        "wire",
        "cable",
        "generator",
        "elevator",
        "platform",
        "teleporter",
        "replicator",
        "cryo",
        "shiny",
        "splus",
        "spyglass",
        "reusable",
        "spoiler",
        "torch",
        "engram",
        "daycycle",
        "elementwall",
        "horde",
        "volcano",
        "iceworm",
        "weather",
    ];
    crate::cdo_compiler::name_has_any_token(lower, KNOWN_TOKENS)
}

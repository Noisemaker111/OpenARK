//! Native `UPrimalCharacterStatusComponent::Serialize` load behavior (dino branch):
//! points spent on `CanLevelUpValue == false` stats are stripped on load and the
//! character levels drop by the same amounts, before max/base-level values are
//! recomputed. Measured against the pinned Island save/captures: the tamed flyer
//! Ptero (wild speed 8, tamed speed 15) loads at Base 176 / Extra 33 in stock,
//! not the saved 184 / 48; ground dinos with levelable speed keep their points.

use ark_gameplay::save_bridge::status_from_save_object;
use ark_gameplay::status::{
    CharacterStatus, STAT_COUNT, Stat, StatMultipliers, StatusSpeciesDefaults,
};
use ark_save::{NameRef, Object, Property, Save, Tag, VERSION};
use ue_archive::ArkStr;

fn approx_eq(a: f32, b: f32, eps: f32) {
    assert!(
        (a - b).abs() <= eps,
        "expected {a} ~= {b} (diff {}, eps {eps})",
        (a - b).abs()
    );
}

/// Rex-shaped defaults with flyer speed non-levelable (the cooked
/// `DinoCharacterStatusComponent_BP_FlyerRide` CDO sets `CanLevelUpValue[9] = 0`).
fn flyer_defaults() -> StatusSpeciesDefaults {
    let mut d = StatusSpeciesDefaults::rex();
    d.can_level_up[Stat::SpeedMultiplier.index()] = false;
    d
}

/// Ptero's saved points from the pinned Island save (wild sum 183 -> Base 184,
/// tamed sum 48 -> Extra 48).
fn ptero_points() -> ([u8; STAT_COUNT], [u8; STAT_COUNT]) {
    let mut wild = [0u8; STAT_COUNT];
    wild[Stat::Health.index()] = 34;
    wild[Stat::Stamina.index()] = 40;
    wild[Stat::Oxygen.index()] = 21;
    wild[Stat::Food.index()] = 23;
    wild[Stat::Weight.index()] = 27;
    wild[Stat::MeleeDamageMultiplier.index()] = 30;
    wild[Stat::SpeedMultiplier.index()] = 8;
    let mut tamed = [0u8; STAT_COUNT];
    tamed[Stat::Health.index()] = 4;
    tamed[Stat::Stamina.index()] = 4;
    tamed[Stat::Weight.index()] = 18;
    tamed[Stat::MeleeDamageMultiplier.index()] = 7;
    tamed[Stat::SpeedMultiplier.index()] = 15;
    (wild, tamed)
}

fn restored_ptero(defaults: StatusSpeciesDefaults) -> CharacterStatus {
    let mults = StatMultipliers::unity();
    let (wild, tamed) = ptero_points();
    let mut s = CharacterStatus::new(defaults, wild, true, &mults);
    s.tamed_points = tamed;
    s.extra_character_level = 48;
    s.tamed_ineffectiveness_modifier = 0.0546875;
    s
}

#[test]
fn serialize_strip_drops_flyer_speed_points_and_levels() {
    let mut s = restored_ptero(flyer_defaults());
    assert_eq!(s.base_character_level, 184);
    assert_eq!(s.extra_character_level, 48);

    s.strip_non_levelable_points(true, false);

    // Stock replicated values for this dino: Base 176, Extra 33.
    assert_eq!(s.base_character_level, 184 - 8);
    assert_eq!(s.extra_character_level, 48 - 15);
    assert_eq!(s.wild_points[Stat::SpeedMultiplier.index()], 0);
    assert_eq!(s.tamed_points[Stat::SpeedMultiplier.index()], 0);
    // Levelable stats keep their points.
    assert_eq!(s.wild_points[Stat::Health.index()], 34);
    assert_eq!(s.tamed_points[Stat::Weight.index()], 18);

    // Torpor base level max uses the stripped base level:
    // 1550 + 1550 * 0.06 * (176 - 1) = 17825 (the unstripped 184 would give 18572).
    let mults = StatMultipliers::unity();
    s.rescale_all_max_stats(&mults);
    approx_eq(
        s.base_level_max_values[Stat::Torpidity.index()],
        1550.0 + 1550.0 * 0.06 * 175.0,
        0.01,
    );
}

#[test]
fn serialize_strip_respects_allow_flyer_speed_leveling_counterexample() {
    let mut s = restored_ptero(flyer_defaults());
    s.strip_non_levelable_points(true, true);
    assert!(s.defaults.can_level_up[Stat::SpeedMultiplier.index()]);
    assert_eq!(s.base_character_level, 184);
    assert_eq!(s.extra_character_level, 48);
    assert_eq!(s.wild_points[Stat::SpeedMultiplier.index()], 8);
    assert_eq!(s.tamed_points[Stat::SpeedMultiplier.index()], 15);
}

#[test]
fn serialize_strip_leaves_ground_dino_speed_points_alone() {
    // Control: same points, but speed levelable (ground-dino CDO) -> no strip,
    // even when the owner is reported as a flyer.
    let mut s = restored_ptero(StatusSpeciesDefaults::rex());
    s.strip_non_levelable_points(true, false);
    assert_eq!(s.base_character_level, 184);
    assert_eq!(s.extra_character_level, 48);
    assert_eq!(s.wild_points[Stat::SpeedMultiplier.index()], 8);
    assert_eq!(s.tamed_points[Stat::SpeedMultiplier.index()], 15);
}

#[test]
fn serialize_strip_covers_every_non_levelable_stat() {
    // Torpor is non-levelable on dino CDOs: saved torpor points strip too.
    let mults = StatMultipliers::unity();
    let mut wild = [0u8; STAT_COUNT];
    wild[Stat::Torpidity.index()] = 5;
    wild[Stat::Health.index()] = 10;
    let mut s = CharacterStatus::new(flyer_defaults(), wild, true, &mults);
    s.tamed_points[Stat::Torpidity.index()] = 3;
    s.extra_character_level = 13;
    assert_eq!(s.base_character_level, 16);

    s.strip_non_levelable_points(true, false);

    assert_eq!(s.base_character_level, 16 - 5);
    assert_eq!(s.extra_character_level, 13 - 3);
    assert_eq!(s.wild_points[Stat::Torpidity.index()], 0);
    assert_eq!(s.tamed_points[Stat::Torpidity.index()], 0);
    assert_eq!(s.wild_points[Stat::Health.index()], 10);
}

#[test]
fn food_base_level_max_uses_taming_multiplier_from_cdo() {
    // Carno/Doed/Ptero cooked CDOs set TamingMaxStatMultipliers[Food] = 0.15.
    // Carno numbers from the pinned save: food CDO 2000, wild food 26 at +10%
    // -> 7200 before taming; effectiveness 1 / (1 + 0.105) at unity affinity.
    let mut defaults = StatusSpeciesDefaults::rex();
    defaults.base_max_values[Stat::Food.index()] = 2000.0;
    defaults.taming_max_stat_multipliers[Stat::Food.index()] = 0.15;
    defaults.taming_max_stat_additions[Stat::Food.index()] = 0.0;
    let mut wild = [0u8; STAT_COUNT];
    wild[Stat::Food.index()] = 26;
    let mults = StatMultipliers::unity();

    let mut s = CharacterStatus::new(defaults.clone(), wild, true, &mults);
    s.tamed_ineffectiveness_modifier = 0.105;
    s.rescale_all_max_stats(&mults);
    let te = 1.0f32 / (1.0 + 0.105);
    approx_eq(
        s.base_level_max_values[Stat::Food.index()],
        7200.0 * (1.0 + 0.15 * te),
        0.01,
    );

    // Counterexample: without the CDO multiplier the snapshot stays 7200
    // (the previous Rust result for this dino).
    defaults.taming_max_stat_multipliers[Stat::Food.index()] = 0.0;
    let mut s = CharacterStatus::new(defaults, wild, true, &mults);
    s.tamed_ineffectiveness_modifier = 0.105;
    s.rescale_all_max_stats(&mults);
    approx_eq(s.base_level_max_values[Stat::Food.index()], 7200.0, 0.01);
}

#[test]
fn save_bridge_restore_strips_flyer_speed_like_serialize() {
    let names = [
        "None",
        "DinoCharacterStatusComponent_BP_Ptero_C",
        "NumberOfLevelUpPointsApplied",
        "ByteProperty",
        "NumberOfLevelUpPointsAppliedTamed",
        "BaseCharacterLevel",
        "IntProperty",
        "ExtraCharacterLevel",
        "UInt16Property",
        "TamedIneffectivenessModifier",
        "FloatProperty",
    ];
    let n = |s: &str| {
        let pos = names.iter().position(|&x| x == s).unwrap() as i32;
        NameRef { index: pos + 1, instance: 0 }
    };
    let (wild, tamed) = ptero_points();
    let mut properties = Vec::new();
    for (i, v) in wild.iter().enumerate() {
        if *v != 0 {
            properties.push(Property {
                name: n("NumberOfLevelUpPointsApplied"),
                ty: n("ByteProperty"),
                size: 1,
                index: i as i32,
                tag: Tag::Byte(n("None")),
                value: vec![*v],
            });
        }
    }
    for (i, v) in tamed.iter().enumerate() {
        if *v != 0 {
            properties.push(Property {
                name: n("NumberOfLevelUpPointsAppliedTamed"),
                ty: n("ByteProperty"),
                size: 1,
                index: i as i32,
                tag: Tag::Byte(n("None")),
                value: vec![*v],
            });
        }
    }
    properties.push(Property {
        name: n("BaseCharacterLevel"),
        ty: n("IntProperty"),
        size: 4,
        index: 0,
        tag: Tag::None,
        value: 184i32.to_le_bytes().to_vec(),
    });
    properties.push(Property {
        name: n("ExtraCharacterLevel"),
        ty: n("UInt16Property"),
        size: 2,
        index: 0,
        tag: Tag::None,
        value: 48u16.to_le_bytes().to_vec(),
    });
    properties.push(Property {
        name: n("TamedIneffectivenessModifier"),
        ty: n("FloatProperty"),
        size: 4,
        index: 0,
        tag: Tag::None,
        value: 0.0546875f32.to_le_bytes().to_vec(),
    });
    let obj = Object {
        guid: [1; 16],
        class: n("DinoCharacterStatusComponent_BP_Ptero_C"),
        is_item: 0,
        names: vec![n("DinoCharacterStatusComponent_BP_Ptero_C")],
        from_data_file: 0,
        data_file_index: 0,
        location: None,
        properties_offset: 0,
        trailing: 0,
        properties,
        extra: vec![],
    };
    let save = Save {
        version: VERSION,
        header_zero: 0,
        game_time: 0.0,
        save_count: 1,
        data_files: vec![ArkStr::new("TheIsland")],
        embedded: vec![],
        object_map: vec![],
        objects: vec![obj],
        hibernation: vec![],
        names: names.iter().map(|s| ArkStr::new(s)).collect(),
    };

    let s = status_from_save_object(
        &save,
        &save.objects[0],
        flyer_defaults(),
        true,
        &StatMultipliers::unity(),
    );
    assert_eq!(s.base_character_level, 176);
    assert_eq!(s.extra_character_level, 33);
    assert_eq!(s.wild_points[Stat::SpeedMultiplier.index()], 0);
    assert_eq!(s.tamed_points[Stat::SpeedMultiplier.index()], 0);
}

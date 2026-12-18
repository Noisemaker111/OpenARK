//! Wire/save parity proofs for the Stock C++ vs Rust item fixes:
//! cooked-CDO `ItemQuantity` defaults (delta-saved `.ark` omits the property at the CDO
//! value), broken-item `SavedDurability` delta-omission, `FItemNetInfo::NetSerialize`
//! durability packing against `0.0`, and the 1-based snapshot hotbar `slot_index`.
//!
//! The real-asset test is gated on `OPENARK_CONTENT_DIR` pointing at a
//! `ShooterGame/Content` tree (with the Ultra Stacks mod 761535755 mounted) and skips
//! cleanly elsewhere, matching `cdo_compiler_e2e`.

use ark_server::cdo_compiler::{
    CdoRegistry, CompiledPackageFacts, effective_max_durability, register_global_context, resolve_item_cdo_with,
};
use ark_server::item_cdo::{ITEM_STAT_MAX_DURABILITY, ItemStatScaling};
use ark_server::live_world_sync::hydrate_live_dispatchers_from_world;
use ark_server::net_bridge::LiveDispatchers;
use ark_gameplay::structures::TribeRegistry;
use ark_server_net::bitstream::{BitReader, BitWriter, Guid};
use ark_server_net::netguid::{NetGuidCache, PackageMapClient};
use ark_server_net::replayout::ItemNetInfo;
use ark_world::World;
use ark_world::store::ObjectId;
use std::collections::HashMap;
use std::path::PathBuf;

// --- fixture property setters (same tagged-property shapes as live_world_sync_e2e) ---
fn set_u32(w: &mut World, id: ObjectId, name: &str, v: u32) {
    let n = w.names_mut().intern(name);
    let ty = w.names_mut().intern("UInt32Property");
    w.objects_mut().set_property(id, ue_archive::tagged::Property {
        name: n,
        ty,
        size: 4,
        index: 0,
        tag: ue_archive::tagged::Tag::None,
        value: v.to_le_bytes().to_vec(),
    });
}
fn set_f32(w: &mut World, id: ObjectId, name: &str, v: f32) {
    let n = w.names_mut().intern(name);
    let ty = w.names_mut().intern("FloatProperty");
    w.objects_mut().set_property(id, ue_archive::tagged::Property {
        name: n,
        ty,
        size: 4,
        index: 0,
        tag: ue_archive::tagged::Tag::None,
        value: v.to_le_bytes().to_vec(),
    });
}
fn set_bool(w: &mut World, id: ObjectId, name: &str, v: bool) {
    let n = w.names_mut().intern(name);
    let ty = w.names_mut().intern("BoolProperty");
    w.objects_mut().set_property(id, ue_archive::tagged::Property {
        name: n,
        ty,
        size: 0,
        index: 0,
        tag: ue_archive::tagged::Tag::Bool(u8::from(v)),
        value: Vec::new(),
    });
}
fn set_indexed_u16(w: &mut World, id: ObjectId, name: &str, index: i32, v: u16) {
    let n = w.names_mut().intern(name);
    let ty = w.names_mut().intern("UInt16Property");
    w.objects_mut().set_property(id, ue_archive::tagged::Property {
        name: n,
        ty,
        size: 2,
        index,
        tag: ue_archive::tagged::Tag::None,
        value: v.to_le_bytes().to_vec(),
    });
}

fn content_dir() -> Option<PathBuf> {
    std::env::var("OPENARK_CONTENT_DIR")
        .or_else(|_| std::env::var("ARK_CONTENT_DIR"))
        .ok()
        .map(PathBuf::from)
}

/// Synthetic chain mirroring the measured live assets: the resource-generic head sets
/// `ItemQuantity=15`; the weapon-generic head sets `ItemStatInfos[2]` with
/// `InitialValueConstant=40` + `bUsed`. Leaves set neither.
#[test]
fn synthetic_cdo_chain_supplies_quantity_and_durability_scaling() {
    let mut generic_slots = [None; 8];
    generic_slots[ITEM_STAT_MAX_DURABILITY] = Some(ItemStatScaling {
        used: Some(true),
        initial_value_constant: Some(40.0),
        ..ItemStatScaling::default()
    });
    let mut wood_us = CompiledPackageFacts::default();
    wood_us.parent_stem = Some("primalitemresource_wood".to_string());
    wood_us.item.parent_stem = Some("primalitemresource_wood".to_string());
    let mut wood = CompiledPackageFacts::default();
    wood.parent_stem = Some("primalitemresourcegeneric".to_string());
    wood.item.parent_stem = Some("primalitemresourcegeneric".to_string());
    let mut generic = CompiledPackageFacts::default();
    generic.parent_stem = Some("primalitem".to_string());
    generic.item.parent_stem = Some("primalitem".to_string());
    generic.item.own_item_quantity = Some(15);
    let mut pick = CompiledPackageFacts::default();
    pick.parent_stem = Some("primalitemweapongeneric".to_string());
    pick.item.parent_stem = Some("primalitemweapongeneric".to_string());
    let mut weapon_generic = CompiledPackageFacts::default();
    weapon_generic.parent_stem = Some("primalitem".to_string());
    weapon_generic.item.parent_stem = Some("primalitem".to_string());
    weapon_generic.item.own_item_stat_slots = generic_slots;
    weapon_generic.world.item_durability = Some(40.0);
    weapon_generic.world.b_use_item_durability = Some(true);

    let table: HashMap<&str, CompiledPackageFacts> = [
        ("primalitemresource_wood_us", wood_us),
        ("primalitemresource_wood", wood),
        ("primalitemresourcegeneric", generic),
        ("primalitem_weaponstonepick", pick),
        ("primalitemweapongeneric", weapon_generic),
    ]
    .into_iter()
    .collect();
    let mut read = |stem: &str, _vpath: Option<&str>| table.get(stem).cloned();

    let wood = resolve_item_cdo_with("PrimalItemResource_Wood_US_C", None, &mut read).expect("wood_us resolves");
    assert_eq!(
        wood.default_item_quantity,
        Some(15),
        "delta-saved Wood_US quantity must resolve to the generic-head CDO value 15, not 1"
    );

    let mut read = |stem: &str, _vpath: Option<&str>| table.get(stem).cloned();
    let pick = resolve_item_cdo_with("PrimalItem_WeaponStonePick_C", None, &mut read).expect("pick resolves");
    assert_eq!(pick.default_item_quantity, None);
    assert_eq!(pick.effective_max_durability(0), 40.0, "primitive MaxDurability roll");
    assert_eq!(pick.effective_max_durability(1000), 80.0, "synthetic scaling sets no RRM: native default 1");
    assert_eq!(effective_max_durability(40.0, 0), 40.0);
    assert_eq!(effective_max_durability(40.0, 1000), 50.0, "stock PrimalItem_Base slot-2 RRM=0.25");
    assert_eq!(effective_max_durability(0.0, 1000), 0.0);
}

/// `FItemNetInfo::NetSerialize` (`0x1408ac318..0x1408ac46f`): full tools pack against CDO
/// `default_durability`, broken primitive tools omit the block (-> `0.0`), and broken
/// quality tools emit explicit `0.0` inside the block.
#[test]
fn item_net_info_broken_and_full_tools_keep_explicit_durability() {
    let mut cache = NetGuidCache::new();
    let (_, pick_cls, _) = cache.register_class_and_archetype(
        "/Game/PrimalEarth/CoreBlueprints/Weapons/PrimalItem_WeaponStonePick",
        "PrimalItem_WeaponStonePick_C",
        Guid::ZERO,
    );
    let mut spm = PackageMapClient::new();
    let mut cpm = PackageMapClient::new();
    let base = ItemNetInfo {
        item_archetype: pick_cls,
        item_id1: 42,
        item_id2: 1,
        item_quantity: 0,
        slot_index: 1,
        creation_time: 10.0,
        use_item_stats: true,
        item_stat_values: [100, 0, 0, 0, 0, 0, 0, 0],
        ..ItemNetInfo::default()
    };

    let full = ItemNetInfo { durability: 40.0, default_durability: 40.0, ..base.clone() };
    let mut w = BitWriter::new();
    full.write_net_serialize(&mut w, &mut spm, &cache);
    let mut r = BitReader::new(w.as_bytes(), w.num_bits()).unwrap();
    let decoded = ItemNetInfo::read_net_serialize_with_default(&mut r, &mut cpm, true, 40.0).unwrap();
    assert!(r.at_end(), "full tool consumes exactly");
    assert_eq!(decoded.durability, 40.0, "full durability restores CDO default 40.0");

    let broken = ItemNetInfo { durability: 0.0, default_durability: 40.0, ..base.clone() };
    let mut w = BitWriter::new();
    broken.write_net_serialize(&mut w, &mut spm, &cache);
    let mut r = BitReader::new(w.as_bytes(), w.num_bits()).unwrap();
    let decoded = ItemNetInfo::read_net_serialize_with_default(&mut r, &mut cpm, true, 40.0).unwrap();
    assert!(r.at_end(), "broken primitive tool omits durability block");
    assert_eq!(decoded.durability, 0.0);

    let broken_apprentice = ItemNetInfo {
        durability: 0.0,
        default_durability: 40.0,
        item_rating: 2.5,
        item_quality_index: 2,
        ..base
    };
    let mut w = BitWriter::new();
    broken_apprentice.write_net_serialize(&mut w, &mut spm, &cache);
    let mut r = BitReader::new(w.as_bytes(), w.num_bits()).unwrap();
    let decoded = ItemNetInfo::read_net_serialize_with_default(&mut r, &mut cpm, true, 40.0).unwrap();
    assert!(r.at_end(), "broken Apprentice tool emits explicit 0.0");
    assert_eq!(decoded.durability, 0.0);
}

/// Real cooked assets + `.ark` hydration: delta-omitted quantities take the CDO value,
/// and a pick with neither durability property saved hydrates BROKEN (0.0) with the
/// CDO-derived max durability retained.
#[test]
fn delta_omitted_quantity_and_broken_durability_hydrate_from_real_cdos() {
    let Some(content) = content_dir() else { return };
    let wood_us_path = content.join("Mods/761535755/Resources/PrimalItemResource_Wood_US.uasset");
    let pick_path = content.join("PrimalEarth/CoreBlueprints/Weapons/PrimalItem_WeaponStonePick.uasset");
    if !wood_us_path.is_file() || !pick_path.is_file() {
        return;
    }

    let mut stem_to_vpath: HashMap<String, String> = HashMap::new();
    for (stem, vpath) in [
        (
            "primalitemresource_wood_us",
            "/Game/Mods/761535755/Resources/PrimalItemResource_Wood_US",
        ),
        (
            "primalitemresource_thatch_us",
            "/Game/Mods/761535755/Resources/PrimalItemResource_Thatch_US",
        ),
        (
            "primalitemresource_sparkpowder_us",
            "/Game/Mods/761535755/Resources/PrimalItemResource_Sparkpowder_US",
        ),
        (
            "primalitem_weaponstonepick",
            "/Game/PrimalEarth/CoreBlueprints/Weapons/PrimalItem_WeaponStonePick",
        ),
    ] {
        stem_to_vpath.insert(stem.to_string(), vpath.to_string());
    }

    // Registry-level CDO defaults straight from the cooked packages.
    let mut reg = CdoRegistry::new();
    reg.set_roots(vec![content.clone()], Vec::new());
    reg.stem_to_vpath.clone_from(&stem_to_vpath);
    assert_eq!(
        reg.compile_item("PrimalItemResource_Wood_US_C").and_then(|f| f.default_item_quantity),
        Some(15),
        "Wood_US inherits ItemQuantity=15 from PrimalItemResourceGeneric_C"
    );
    assert_eq!(
        reg.compile_item("PrimalItemResource_Thatch_US_C").and_then(|f| f.default_item_quantity),
        Some(15),
        "Thatch_US inherits ItemQuantity=15"
    );
    assert_eq!(
        reg.compile_item("PrimalItemResource_Sparkpowder_US_C").and_then(|f| f.default_item_quantity),
        Some(2),
        "Sparkpowder_US inherits ItemQuantity=2 from PrimalItemResource_Sparkpowder_C"
    );
    let pick_cdo = reg.compile_item("PrimalItem_WeaponStonePick_C").expect("cooked pick CDO");
    assert_eq!(pick_cdo.effective_max_durability(0), 40.0, "generic weapon ItemStatInfos[2] initial 40");
    assert_eq!(
        pick_cdo.effective_max_durability(1000),
        50.0,
        "PrimalItem_Base ItemStatInfos[2] RRM=0.25 over the generic-weapon initial 40"
    );

    // World-level hydration through the registered global CDO context.
    register_global_context(vec![content], Vec::new(), stem_to_vpath);
    let mut world = World::new();
    let loc = [0.0f32, 0.0, 100.0, 0.0, 0.0, 0.0];
    let pawn = world.spawn_actor("PlayerPawnTest_Male_C", loc);
    let inv = world
        .spawn_component(pawn, "PrimalInventoryBP_Player_C", "PrimalInventoryBP_Player_C_1")
        .expect("player inventory component");

    let spawn_item = |w: &mut World, class: &str| {
        let id = w.spawn_actor(class, loc);
        w.objects_mut().set_outer(id, inv);
        id
    };
    // Delta-omitted quantities: NO ItemQuantity property at all.
    let _wood_us = spawn_item(&mut world, "PrimalItemResource_Wood_US_C");
    let _thatch_us = spawn_item(&mut world, "PrimalItemResource_Thatch_US_C");
    let _spark_us = spawn_item(&mut world, "PrimalItemResource_Sparkpowder_US_C");
    // Broken pick: quantity saved, neither durability property saved, blueprint flag set.
    let broken_pick = spawn_item(&mut world, "PrimalItem_WeaponStonePick_C");
    set_u32(&mut world, broken_pick, "ItemQuantity", 1);
    set_bool(&mut world, broken_pick, "bIsBlueprint", true);
    // Full pick: absolute ItemDurability saved.
    let full_pick = spawn_item(&mut world, "PrimalItem_WeaponStonePick_C");
    set_u32(&mut world, full_pick, "ItemQuantity", 1);
    set_f32(&mut world, full_pick, "ItemDurability", 33.0);
    // Fraction-saved pick: SavedDurability=0.5 with a MaxDurability roll of 1000 (-> max 50).
    let saved_pick = spawn_item(&mut world, "PrimalItem_WeaponStonePick_C");
    set_u32(&mut world, saved_pick, "ItemQuantity", 1);
    set_f32(&mut world, saved_pick, "SavedDurability", 0.5);
    set_indexed_u16(&mut world, saved_pick, "ItemStatValues", ITEM_STAT_MAX_DURABILITY as i32, 1000);

    let mut live = LiveDispatchers::new();
    let _report = hydrate_live_dispatchers_from_world(
        &world,
        &HashMap::new(),
        &HashMap::new(),
        &TribeRegistry::new(),
        &mut live,
    );
    let items = &live
        .container_inventories
        .get(&inv)
        .expect("player inventory container hydrated")
        .inv
        .items;
    let by_class = |class: &str| items.iter().filter(|i| i.class_name == class).collect::<Vec<_>>();

    assert_eq!(by_class("PrimalItemResource_Wood_US_C")[0].quantity, 15, "Wood_US delta-omitted qty");
    assert_eq!(by_class("PrimalItemResource_Thatch_US_C")[0].quantity, 15, "Thatch_US delta-omitted qty");
    assert_eq!(by_class("PrimalItemResource_Sparkpowder_US_C")[0].quantity, 2, "Sparkpowder_US delta-omitted qty");

    let picks = by_class("PrimalItem_WeaponStonePick_C");
    assert_eq!(picks.len(), 3, "three picks hydrated: {picks:?}");
    let broken = picks.iter().find(|i| i.is_blueprint).expect("broken pick carries bIsBlueprint");
    assert_eq!(broken.durability, 0.0, "delta-omitted SavedDurability => BROKEN, never full");
    assert_eq!(broken.max_durability, 40.0, "CDO max retained so the wire sends has_dur + 0.0");
    let full = picks.iter().find(|i| i.durability == 33.0).expect("full pick keeps saved durability");
    assert!(full.max_durability >= 33.0, "full pick max covers saved durability: {}", full.max_durability);
    let saved = picks.iter().find(|i| i.durability == 25.0).expect("SavedDurability fraction applied");
    assert_eq!(saved.max_durability, 50.0, "MaxDurability roll 1000 scales 40 -> 50 (RRM=0.25)");
    assert_eq!(saved.durability, 25.0, "0.5 * 50");
}

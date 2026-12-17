//! Stage 151-B: real survival fidelity proofs for the pure-Rust `ark-server`.
//!
//! Pins:
//! - fresh Level 1 survivors start with `0` engram points while restored `.arkprofile`
//!   survivors keep their saved EP;
//! - hydrated wild dinos receive per-species status defaults (Coelacanth ~30 HP, Dodo ~40 HP,
//!   Rex ~1100 HP) scaled cleanly by saved wild level points — never Rex stats everywhere;
//! - armor/waterskin items saved without `ItemDurability` hydrate with full non-zero
//!   durability (`uses_durability = true`), while damaged items keep their exact saved value;
//! - `ServerCheckDrinkingWater` refills Water when submerged and ratio <= 0.97, and on dry
//!   land routes to E-gathering a nearby bush.

use ark_gameplay::ServerRules;
use ark_gameplay::status::Stat;
use ark_server::gameplay_world::{
    DrinkingWaterOutcome, GameplayWorld, WATER_SURFACE_Z_CM,
};
use ark_server::world_cdo::{WorldCdoCache, species_archetype_defaults};
use ark_server_net::netguid::NetworkGuid;
use ark_world::World;
use ark_world::store::ObjectId;

fn temp_dir(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "openark_survival_parity_{tag}_{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn spawn_gp_player(
    gp: &mut GameplayWorld,
    world: &mut World,
    connection_id: u32,
    steam_id: u64,
    pos: [f32; 3],
) {
    gp.spawn_player_for_connection(
        world,
        connection_id,
        steam_id,
        "FidelityTester".into(),
        NetworkGuid(200 + connection_id),
        NetworkGuid(300 + connection_id),
        pos,
    );
}

fn set_f32(world: &mut World, id: ObjectId, name: &str, value: f32) {
    let n = world.names_mut().intern(name);
    let ty = world.names_mut().intern("FloatProperty");
    world.objects_mut().set_property(
        id,
        ue_archive::tagged::Property {
            name: n,
            ty,
            size: 4,
            index: 0,
            tag: ue_archive::tagged::Tag::None,
            value: value.to_le_bytes().to_vec(),
        },
    );
}

fn set_u32(world: &mut World, id: ObjectId, name: &str, value: u32) {
    let n = world.names_mut().intern(name);
    let ty = world.names_mut().intern("UInt32Property");
    world.objects_mut().set_property(
        id,
        ue_archive::tagged::Property {
            name: n,
            ty,
            size: 4,
            index: 0,
            tag: ue_archive::tagged::Tag::None,
            value: value.to_le_bytes().to_vec(),
        },
    );
}

fn set_str(world: &mut World, id: ObjectId, name: &str, value: &str) {
    let n = world.names_mut().intern(name);
    let ty = world.names_mut().intern("StrProperty");
    let mut wr = ue_archive::Writer::default();
    wr.string(&ue_archive::ArkStr::new(value));
    let bytes = wr.into_vec();
    let size = i32::try_from(bytes.len()).unwrap_or(0);
    world.objects_mut().set_property(
        id,
        ue_archive::tagged::Property {
            name: n,
            ty,
            size,
            index: 0,
            tag: ue_archive::tagged::Tag::None,
            value: bytes,
        },
    );
}

fn set_indexed_byte(world: &mut World, id: ObjectId, name: &str, index: i32, value: u8) {
    let n = world.names_mut().intern(name);
    let ty = world.names_mut().intern("ByteProperty");
    let tag_name = world.names_mut().intern("None");
    world.objects_mut().set_property(
        id,
        ue_archive::tagged::Property {
            name: n,
            ty,
            size: 1,
            index,
            tag: ue_archive::tagged::Tag::Byte(tag_name),
            value: vec![value],
        },
    );
}

#[test]
fn fresh_level1_survivor_starts_with_zero_engram_points_and_restored_keeps_saved_ep() {
    let dir = temp_dir("engram_ep");
    let steam_id = 76561198000015101u64;
    let mut world = World::new();
    let mut gp = GameplayWorld::new(ServerRules::default());
    spawn_gp_player(&mut gp, &mut world, 1, steam_id, [0.0, 0.0, 98.0]);
    assert_eq!(
        gp.players[&1].engram_points_remaining, 0,
        "stock Level 1 survivors start with 0 engram points"
    );

    // A restored survivor keeps the saved engram point balance.
    gp.players.get_mut(&1).unwrap().engram_points_remaining = 17;
    gp.players
        .get_mut(&1)
        .unwrap()
        .unlocked_engrams
        .push("PrimalItem_WeaponStonePick_C".to_string());
    gp.despawn_player_for_connection(&mut world, 1);
    gp.write_profiles_to_dir(&dir).expect("write .arkprofile");
    let save_path = dir.join("TheIsland.ark");
    std::fs::write(&save_path, world.export_save_bytes()).unwrap();

    let (world2, _) = World::load_save_bytes(&std::fs::read(&save_path).unwrap()).unwrap();
    let mut gp2 = GameplayWorld::new(ServerRules::default());
    let (profiles, _) = gp2.load_profiles_and_tribes(&dir);
    assert_eq!(profiles, 1);
    let restored = gp2
        .find_saved_player(&world2, steam_id)
        .expect("saved survivor restores");
    assert_eq!(
        restored.engram_points_remaining, 17,
        "restored profile keeps its saved engram points"
    );
    assert!(
        restored
            .unlocked_engrams
            .iter()
            .any(|e| e == "PrimalItem_WeaponStonePick_C"),
        "restored engrams preserved: {:?}",
        restored.unlocked_engrams
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn wild_dinos_get_real_species_base_stats_scaled_by_wild_points() {
    // Fallback table directly: Coelacanth/Dodo far below Rex.
    let coel_fallback = species_archetype_defaults("Coel_Character_BP_C");
    let dodo_fallback = species_archetype_defaults("Dodo_Character_BP_C");
    let rex_fallback = species_archetype_defaults("Rex_Character_BP_C");
    assert!(
        (20.0..=60.0).contains(&coel_fallback.base_max_values[Stat::Health.index()]),
        "coel fallback HP={}",
        coel_fallback.base_max_values[Stat::Health.index()]
    );
    assert!(
        (20.0..=60.0).contains(&dodo_fallback.base_max_values[Stat::Health.index()]),
        "dodo fallback HP={}",
        dodo_fallback.base_max_values[Stat::Health.index()]
    );
    assert!(
        (1000.0..=1200.0).contains(&rex_fallback.base_max_values[Stat::Health.index()]),
        "rex fallback HP={}",
        rex_fallback.base_max_values[Stat::Health.index()]
    );
    let mut cache = WorldCdoCache::new();
    assert!(
        cache
            .species_status_defaults("Coel_Character_BP_C")
            .base_max_values[Stat::Health.index()]
            < 100.0
    );

    let mut world = World::new();
    let coel = world.spawn_actor("Coel_Character_BP_C", [100.0, 0.0, -400.0, 0.0, 0.0, 0.0]);
    let coel_status = world
        .spawn_component(coel, "DinoCharacterStatusComponent_BP_Coel_C", "MyCharacterStatusComponent")
        .expect("coel status");
    let dodo = world.spawn_actor("Dodo_Character_BP_C", [200.0, 0.0, 98.0, 0.0, 0.0, 0.0]);
    let dodo_status = world
        .spawn_component(dodo, "DinoCharacterStatusComponent_BP_Dodo_C", "MyCharacterStatusComponent")
        .expect("dodo status");
    let rex = world.spawn_actor("Rex_Character_BP_C", [300.0, 0.0, 98.0, 0.0, 0.0, 0.0]);
    let rex_status = world
        .spawn_component(rex, "DinoCharacterStatusComponent_BP_Rex_C", "MyCharacterStatusComponent")
        .expect("rex status");
    // Leveled Coelacanth: 3 wild health points scale above the Level-1 base.
    let coel_lv = world.spawn_actor("Coel_Character_BP_C", [150.0, 0.0, -400.0, 0.0, 0.0, 0.0]);
    let coel_lv_status = world
        .spawn_component(coel_lv, "DinoCharacterStatusComponent_BP_Coel_C", "MyCharacterStatusComponent")
        .expect("leveled coel status");
    set_indexed_byte(&mut world, coel_lv_status, "NumberOfLevelUpPointsApplied", 0, 3);

    let mut gp = GameplayWorld::new(ServerRules::default());
    gp.hydrate_from_world(&mut world, 15.0);

    let coel_hp = gp.statuses[&coel_status].max_values[Stat::Health.index()];
    let dodo_hp = gp.statuses[&dodo_status].max_values[Stat::Health.index()];
    let rex_hp = gp.statuses[&rex_status].max_values[Stat::Health.index()];
    let coel_lv_hp = gp.statuses[&coel_lv_status].max_values[Stat::Health.index()];
    assert!(
        (20.0..=60.0).contains(&coel_hp),
        "Coelacanth base HP must be ~30, got {coel_hp}"
    );
    assert!(
        (20.0..=60.0).contains(&dodo_hp),
        "Dodo base HP must be ~40, got {dodo_hp}"
    );
    assert!(
        (1000.0..=1200.0).contains(&rex_hp),
        "Rex base HP must stay ~1100, got {rex_hp}"
    );
    assert!(
        coel_lv_hp > coel_hp && coel_lv_hp < 100.0,
        "wild health points must scale Coelacanth cleanly ({coel_hp} -> {coel_lv_hp})"
    );
}

#[test]
fn undamaged_armor_and_waterskin_hydrate_with_durability_while_damaged_keeps_saved() {
    let steam_id = 76561198000015102u64;
    let mut world = World::new();
    let pawn = world.spawn_actor("PlayerPawnTest_Male_C", [0.0, 0.0, 98.0, 0.0, 0.0, 0.0]);
    set_str(&mut world, pawn, "OpenArkSteamId", &steam_id.to_string());
    let inv = world
        .spawn_component(pawn, "PrimalInventoryBP_Player_C", "MyInventoryComponent")
        .expect("player inventory");

    let armor = world.spawn_actor("PrimalItemArmor_ChitinShirt_C", [0.0; 6]);
    world.objects_mut().set_outer(armor, inv);
    set_u32(&mut world, armor, "ItemQuantity", 1);
    set_str(&mut world, armor, "OpenArkItemId", "151001");

    let waterskin = world.spawn_actor("PrimalItemConsumable_WaterskinCraftable_C", [0.0; 6]);
    world.objects_mut().set_outer(waterskin, inv);
    set_u32(&mut world, waterskin, "ItemQuantity", 1);
    set_str(&mut world, waterskin, "OpenArkItemId", "151002");

    let damaged = world.spawn_actor("PrimalItemArmor_ClothShirt_C", [0.0; 6]);
    world.objects_mut().set_outer(damaged, inv);
    set_u32(&mut world, damaged, "ItemQuantity", 1);
    set_str(&mut world, damaged, "OpenArkItemId", "151003");
    set_f32(&mut world, damaged, "ItemDurability", 37.5);

    let mut gp = GameplayWorld::new(ServerRules::default());
    let restored = gp
        .find_saved_player(&world, steam_id)
        .expect("saved survivor with inventory");
    let find = |needle: &str| {
        restored
            .items
            .iter()
            .find(|(it, _, _)| it.class_name.contains(needle))
            .map(|(it, _, _)| it)
            .unwrap_or_else(|| panic!("missing restored item {needle}"))
    };
    let armor_item = find("ChitinShirt");
    assert!(armor_item.uses_durability, "undamaged armor uses durability");
    assert!(
        armor_item.durability > 0.0 && armor_item.max_durability >= armor_item.durability,
        "undamaged armor gets full non-zero durability ({}/{})",
        armor_item.durability,
        armor_item.max_durability
    );
    let waterskin_item = find("Waterskin");
    assert!(waterskin_item.uses_durability, "waterskin uses durability");
    assert!(
        waterskin_item.durability > 0.0,
        "waterskin gets non-zero durability, got {}",
        waterskin_item.durability
    );
    let damaged_item = find("ClothShirt");
    assert!(damaged_item.uses_durability);
    assert_eq!(
        damaged_item.durability, 37.5,
        "explicit saved ItemDurability stays exact"
    );
    assert!(damaged_item.max_durability >= 37.5);

    // Freshly made items also get real defaults.
    let fresh_armor = gp.make_item(900_001, "PrimalItemArmor_FlakChestplate_C", 1);
    assert!(fresh_armor.uses_durability && fresh_armor.durability > 0.0);
    let fresh_waterskin = gp.make_item(900_002, "PrimalItemConsumable_WaterskinCraftable_C", 1);
    assert!(fresh_waterskin.uses_durability && fresh_waterskin.durability > 0.0);
    let stone = gp.make_item(900_003, "PrimalItemResource_Stone_C", 5);
    assert!(!stone.uses_durability);
}

#[test]
fn server_check_drinking_water_refills_in_water_and_gathers_bush_on_dry_land() {
    let mut world = World::new();
    let mut gp = GameplayWorld::new(ServerRules::default());
    spawn_gp_player(&mut gp, &mut world, 1, 76561198000015103u64, [0.0, 0.0, 98.0]);

    // In water with Water <= 97%: refill to 100%.
    {
        let p = gp.players.get_mut(&1).unwrap();
        let water_idx = Stat::Water.index();
        let max_water = p.status.max_values[water_idx];
        p.movement.location.z = WATER_SURFACE_Z_CM - 10.0;
        p.status.current_values[water_idx] = max_water * 0.5;
    }
    let max_water = {
        let p = &gp.players[&1];
        p.status.max_values[Stat::Water.index()]
    };
    match gp.check_drinking_water(&world, 1) {
        DrinkingWaterOutcome::Refilled { water } => assert_eq!(water, max_water),
        other => panic!("expected water refill, got {other:?}"),
    }
    assert_eq!(
        gp.players[&1].status.current_values[Stat::Water.index()],
        max_water,
        "Water refilled to 100%"
    );

    // In water at > 97%: leave untouched (no bush gathering while swimming).
    {
        let p = gp.players.get_mut(&1).unwrap();
        let water_idx = Stat::Water.index();
        p.status.current_values[water_idx] = max_water * 0.99;
    }
    assert!(matches!(
        gp.check_drinking_water(&world, 1),
        DrinkingWaterOutcome::NoEffect
    ));
    assert!(
        (gp.players[&1].status.current_values[Stat::Water.index()] - max_water * 0.99).abs() < 1e-3
    );

    // Dry land near a berry bush: E press gathers Fiber + berries.
    {
        let p = gp.players.get_mut(&1).unwrap();
        p.movement.location.z = 98.0;
        let water_idx = Stat::Water.index();
        p.status.current_values[water_idx] = max_water;
    }
    gp.set_foliage_instances(vec![(
        "/Game/PrimalEarth/Environment/WorldMeshes/Foliage/BerryBush_01".to_string(),
        [150.0, 0.0, 98.0],
    )]);
    let weight_before = gp.players[&1].inventory.total_weight();
    let classes = match gp.check_drinking_water(&world, 1) {
        DrinkingWaterOutcome::Harvested { items_added } => {
            items_added.into_iter().map(|i| i.class_name).collect::<Vec<_>>()
        }
        other => panic!("expected dry-land bush gather, got {other:?}"),
    };
    assert!(
        classes.iter().any(|c| c.contains("Fibers")),
        "bush yields Fiber: {classes:?}"
    );
    assert!(
        classes.iter().any(|c| c.contains("Berry")),
        "bush yields a berry: {classes:?}"
    );
    assert!(gp.players[&1].inventory.total_weight() > weight_before);
}

//! Stock C++ 1:1 player-identity / saved-status / engram / day-clock hydration proofs.
//!
//! Pins the mechanical save-hydration fixes proved by the `cppref` vs Rust
//! `ark-wire-tool diff` on `TheIsland.ark`:
//! - `DayNumber`/`DayTime` come from the saved `ShooterGameState` object and the
//!   day counter advances when the clock wraps past `86_400.0`;
//! - restored players keep exact saved `CurrentStatusValues` (Food `36.42`,
//!   Water `32.13`, ...) and Fortitude-boosted thermal insulation
//!   (`267.5` hypo / `278.9` hyper at Fortitude `102`);
//! - identity/appearance/hair/colors, saved engram items, engram-point totals,
//!   spawn day, equipped weapon (`CurrentWeapon` <-> `AssociatedWeapon`), and
//!   hotbar slot classes all survive;
//! - stock broken items (no `ItemDurability`, no `SavedDurability`) stay broken
//!   at `0.0` durability, blueprints keep their flag, and restored item ids are
//!   preserved verbatim (never reassigned `1..` by `Inventory::add_item`);
//! - `.arktribe` hydrates the FULL member list (names + data ids).

use ark_gameplay::ServerRules;
use ark_gameplay::status::Stat;
use ark_mods_runtime::profiles::{ArkProfile, ArkTribe, StrProperty};
use ark_server::gameplay_world::GameplayWorld;
use ark_server::physics_bridge::PhysicsWorld;
use ark_server_net::netguid::NetworkGuid;
use ark_world::World;
use ark_world::store::ObjectId;
use ue_archive::tagged::{Property, Tag};

const STEAM_ID: u64 = 76561198000016101;
const PLAYER_DATA_ID: u64 = 424_242_424;

fn temp_dir(tag: &str) -> std::path::PathBuf {
    let dir =
        std::env::temp_dir().join(format!("openark_player_parity_{tag}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn set_prop(world: &mut World, id: ObjectId, name: &str, ty: &str, index: i32, value: Vec<u8>) {
    let n = world.names_mut().intern(name);
    let t = world.names_mut().intern(ty);
    let size = value.len() as i32;
    world.objects_mut().set_property(
        id,
        Property {
            name: n,
            ty: t,
            size,
            index,
            tag: Tag::None,
            value,
        },
    );
}

fn set_f32(world: &mut World, id: ObjectId, name: &str, value: f32) {
    set_prop(world, id, name, "FloatProperty", 0, value.to_le_bytes().to_vec());
}

fn set_i32(world: &mut World, id: ObjectId, name: &str, value: i32) {
    set_prop(world, id, name, "IntProperty", 0, value.to_le_bytes().to_vec());
}

fn set_u32(world: &mut World, id: ObjectId, name: &str, value: u32) {
    set_prop(world, id, name, "UInt32Property", 0, value.to_le_bytes().to_vec());
}

fn set_u64(world: &mut World, id: ObjectId, name: &str, value: u64) {
    set_prop(world, id, name, "UInt64Property", 0, value.to_le_bytes().to_vec());
}

fn set_str(world: &mut World, id: ObjectId, name: &str, value: &str) {
    let mut wr = ue_archive::Writer::default();
    wr.string(&ue_archive::ArkStr::new(value));
    set_prop(world, id, name, "StrProperty", 0, wr.into_vec());
}

fn set_bool(world: &mut World, id: ObjectId, name: &str, value: bool) {
    let n = world.names_mut().intern(name);
    let t = world.names_mut().intern("BoolProperty");
    world.objects_mut().set_property(
        id,
        Property {
            name: n,
            ty: t,
            size: 0,
            index: 0,
            tag: Tag::Bool(u8::from(value)),
            value: Vec::new(),
        },
    );
}

fn set_obj_ref_index(world: &mut World, id: ObjectId, name: &str, target: ObjectId) {
    set_prop(
        world,
        id,
        name,
        "ObjectProperty",
        0,
        (target.index as i32).to_le_bytes().to_vec(),
    );
}

fn set_indexed_f32(world: &mut World, id: ObjectId, name: &str, index: usize, value: f32) {
    set_prop(
        world,
        id,
        name,
        "FloatProperty",
        index as i32,
        value.to_le_bytes().to_vec(),
    );
}

fn set_body_color(world: &mut World, pawn: ObjectId, index: usize, rgba: [f32; 4]) {
    let mut bytes = Vec::with_capacity(16);
    for v in rgba {
        bytes.extend_from_slice(&v.to_le_bytes());
    }
    set_prop(world, pawn, "BodyColors", "StructProperty", index as i32, bytes);
}

/// Stock-shaped `.arkprofile`: platform `"Jon"`, character `"Human"`, Fortitude
/// 51 points (max 102), 120 total / 45 purchased engram points, spawn day 200.
fn stock_profile() -> ArkProfile {
    let mut profile = ArkProfile::new_minimal(
        &STEAM_ID.to_string(),
        PLAYER_DATA_ID,
        "Jon",
        "Human",
        Some(1_000_050_001),
        "TheIsland",
    );
    let root = profile.container.root_mut().expect("profile root");
    root.properties
        .mutate_struct("MyData", |md| {
            md.upsert(StrProperty::new_i32("SpawnDayNumber", 200));
            md.upsert(StrProperty::new_f32("SpawnDayTime", 12_345.0));
            md.mutate_struct("MyPersistentCharacterStats", |st| {
                st.upsert(StrProperty::new_i32("PlayerState_TotalEngramPoints", 120));
                st.upsert(StrProperty::new_i32("PlayerState_PurchasedEngramPoints", 45));
                st.upsert(StrProperty::new_byte(
                    "CharacterStatusComponent_NumberOfLevelUpPointsApplied",
                    Stat::TemperatureFortitude.index() as i32,
                    51,
                ));
                Ok(())
            })
        })
        .expect("mutate profile");
    profile
}

#[test]
fn saved_day_clock_hydrates_from_shooter_game_state_and_wraps() {
    let mut world = World::new();
    let game_state = world.spawn_actor("ShooterGameState", [0.0; 6]);
    set_i32(&mut world, game_state, "DayNumber", 214);
    set_f32(&mut world, game_state, "DayTime", 58_580.8);

    let mut gp = GameplayWorld::new(ServerRules::default());
    assert_eq!(gp.day_number, 1, "fresh worlds default to day 1");
    gp.hydrate_from_world(&mut world, 15.0);
    assert_eq!(gp.day_number, 214, "DayNumber from saved ShooterGameState");
    assert!(
        (gp.day_time_s - 58_580.8).abs() < 0.01,
        "DayTime from saved ShooterGameState, got {}",
        gp.day_time_s
    );
    assert_eq!(gp.day_time_secs, gp.day_time_s, "aliases stay in sync");

    // Boot calls `init_cooked_world_spawners` AFTER hydration: it must not
    // blanket-reset the adopted clock back to 25_200 / day 1.
    gp.init_cooked_world_spawners(&world, Vec::new(), Vec::new());
    assert_eq!(gp.day_number, 214, "init must preserve saved DayNumber");
    assert!(
        (gp.day_time_s - 58_580.8).abs() < 0.01,
        "init must preserve saved DayTime, got {}",
        gp.day_time_s
    );

    // Wrap past 86_400 advances the day counter by exactly one.
    gp.day_time_secs = 86_390.0;
    let physics = PhysicsWorld::empty_with_fallback_floor(0.0);
    let _ = gp.tick_world_spawners_and_crates(&mut world, &physics, 1.0);
    assert_eq!(gp.day_number, 215, "day advances on wrap past 86_400");
    assert!(
        (gp.day_time_s - 18.8).abs() < 0.01,
        "clock wrapped to ~18.8s, got {}",
        gp.day_time_s
    );
    assert_eq!(gp.day_time_secs, gp.day_time_s);
}

#[test]
fn restored_player_identity_status_insulation_engrams_weapon_and_items() {
    let mut world = World::new();
    let loc = [100.0f32, 200.0, 300.0, 0.0, 90.0, 0.0];
    let pawn = world.spawn_actor("PlayerPawnTest_Male_C", loc);
    set_u64(&mut world, pawn, "LinkedPlayerDataID", PLAYER_DATA_ID);
    set_body_color(&mut world, pawn, 0, [0.11, 0.22, 0.33, 1.0]);
    set_body_color(&mut world, pawn, 1, [0.44, 0.55, 0.66, 1.0]);
    set_body_color(&mut world, pawn, 2, [0.77, 0.88, 0.99, 0.5]);
    set_f32(&mut world, pawn, "PercentOfFullFacialHairGrowth", 0.6);
    set_f32(&mut world, pawn, "PercentOfFullHeadHairGrowth", 0.8);

    // Status component (explicit `MyCharacterStatusComponent` ref, stock shape).
    let status_comp = world
        .spawn_component(pawn, "CharacterStatusComponent_BP_C", "MyCharacterStatusComponent")
        .expect("status component");
    set_obj_ref_index(&mut world, pawn, "MyCharacterStatusComponent", status_comp);
    let mut saved_values = [0.0f32; 12];
    saved_values[Stat::Health.index()] = 88.0;
    saved_values[Stat::Weight.index()] = 300.0;
    saved_values[Stat::Oxygen.index()] = 1_000.0;
    saved_values[Stat::Food.index()] = 36.42;
    saved_values[Stat::Water.index()] = 32.13;
    saved_values[Stat::Stamina.index()] = 55.5;
    for (i, v) in saved_values.iter().enumerate() {
        set_indexed_f32(&mut world, status_comp, "CurrentStatusValues", i, *v);
    }
    set_f32(&mut world, status_comp, "LastHypothermalCharacterInsulationValue", 33.92);
    set_f32(&mut world, status_comp, "LastHyperthermalCharacterInsulationValue", 44.3);

    let inv = world
        .spawn_component(pawn, "PrimalInventoryBP_Player_C", "MyInventoryComponent")
        .expect("player inventory");

    // Equipped weapon actor + links (pawn CurrentWeapon <-> item AssociatedWeapon).
    let weapon_actor = world.spawn_actor("WeapStonePick_C", loc);
    set_obj_ref_index(&mut world, pawn, "CurrentWeapon", weapon_actor);

    // Hotbar slot 0: undamaged hatchet with a saved ItemDurability.
    let hatchet = world.spawn_actor("PrimalItem_WeaponStoneHatchet_C", loc);
    world.objects_mut().set_outer(hatchet, inv);
    set_u32(&mut world, hatchet, "ItemQuantity", 2);
    set_i32(&mut world, hatchet, "SlotIndex", 0);
    set_f32(&mut world, hatchet, "ItemDurability", 40.0);
    set_obj_ref_index(&mut world, hatchet, "AssociatedWeapon", weapon_actor);
    let hatchet_saved_id = u64::from(hatchet.index) + 10_000;

    // Hotbar slot 1: blueprint pick with partial saved durability.
    let pick = world.spawn_actor("PrimalItem_WeaponStonePick_C", loc);
    world.objects_mut().set_outer(pick, inv);
    set_u32(&mut world, pick, "ItemQuantity", 1);
    set_i32(&mut world, pick, "SlotIndex", 1);
    set_f32(&mut world, pick, "ItemDurability", 37.5);
    set_bool(&mut world, pick, "bIsBlueprint", true);

    // Broken flak chestplate: durable class, NO durability properties at all
    // (UE4 delta-omits 0.0) — must restore BROKEN, never refilled to full.
    let broken = world.spawn_actor("PrimalItemArmor_FlakChestplate_C", loc);
    world.objects_mut().set_outer(broken, inv);
    set_u32(&mut world, broken, "ItemQuantity", 1);

    // Learned-engram entry: recorded separately, never carried as an item.
    let engram_item = world.spawn_actor("PrimalItem_WeaponTorch_C", loc);
    world.objects_mut().set_outer(engram_item, inv);
    set_u32(&mut world, engram_item, "ItemQuantity", 3);
    set_f32(&mut world, engram_item, "SavedDurability", 0.25);
    set_bool(&mut world, engram_item, "bIsEngram", true);
    set_i32(&mut world, engram_item, "SlotIndex", 8);
    set_i32(&mut world, engram_item, "CustomItemID", 11);
    set_i32(&mut world, hatchet, "CustomItemID", 17);
    set_prop(&mut world, engram_item, "CreationTime", "DoubleProperty", 0, 123.5_f64.to_le_bytes().to_vec());
    set_str(&mut world, engram_item, "OpenArkItemId", "777001");

    let mut gp = GameplayWorld::new(ServerRules::default());
    gp.profiles.insert(STEAM_ID.to_string(), stock_profile());

    let restored = gp
        .find_saved_player(&world, STEAM_ID)
        .expect("stock survivor restores");
    assert_eq!(restored.character_name, "Human");
    assert_eq!(restored.platform_profile_name, "Jon");
    assert_eq!(restored.total_engram_points, 120);
    assert_eq!(restored.purchased_engram_points, 45);
    assert_eq!(restored.engram_points_remaining, 75);
    assert_eq!(restored.spawn_day_number, Some(200));
    assert_eq!(restored.spawn_day_time, Some(12_345.0));
    assert_eq!(
        restored.saved_engram_items,
        vec![ark_server::gameplay_world::SavedEngram {
            class: "PrimalItem_WeaponTorch_C".to_string(), id: 777_001, creation_time: 123.5,
            custom_item_id: 11, slot: Some(8), quantity: 3, durability: 10.0, base_durability: 40.0,
        }]
    );
    assert_eq!(restored.restored_weapon_item_id, Some(hatchet_saved_id));
    assert_eq!(
        restored.default_slot_classes[0].as_deref(),
        Some("PrimalItem_WeaponStoneHatchet_C")
    );
    assert_eq!(
        restored.default_slot_classes[1].as_deref(),
        Some("PrimalItem_WeaponStonePick_C")
    );
    let saved_status = restored.current_status_values.expect("saved status values");
    assert_eq!(saved_status[Stat::Food.index()], 36.42);
    assert_eq!(saved_status[Stat::Water.index()], 32.13);
    let broken_restored = restored
        .items
        .iter()
        .find(|(it, _, _)| it.class_name.contains("FlakChestplate"))
        .map(|(it, _, _)| it)
        .expect("broken chestplate restored");
    assert!(broken_restored.uses_durability);
    assert_eq!(
        broken_restored.durability, 0.0,
        "stock broken item restores at 0.0 durability"
    );
    assert!(broken_restored.max_durability > 0.0);

    gp.spawn_player_for_connection(
        &mut world,
        1,
        STEAM_ID,
        "Jon".into(),
        NetworkGuid(401),
        NetworkGuid(501),
        [0.0, 0.0, 0.0],
    );
    let p = &gp.players[&1];
    assert_eq!(p.hotbar_slots.get(&777_001), Some(&8));
    assert_eq!(p.inventory.items.iter().find(|it| it.id == hatchet_saved_id).unwrap().custom_item_id, 17);
    assert_eq!(p.character_name, "Human");
    assert_eq!(p.platform_profile_name, "Jon");
    assert_eq!(p.body_colors[0], [0.11, 0.22, 0.33, 1.0]);
    assert_eq!(p.body_colors[1], [0.44, 0.55, 0.66, 1.0]);
    assert_eq!(p.body_colors[2], [0.77, 0.88, 0.99, 0.5]);
    assert_eq!(p.facial_hair_growth, 0.6);
    assert_eq!(p.head_hair_growth, 0.8);
    assert_eq!(p.total_engram_points, 120);
    assert_eq!(p.purchased_engram_points, 45);
    assert_eq!(p.spawn_day_number, 200);
    assert_eq!(p.spawn_day_time, 12_345.0);
    assert_eq!(p.restored_weapon_item_id, Some(hatchet_saved_id));
    assert_eq!(p.equipped_item_id, Some(hatchet_saved_id));
    assert_eq!(
        p.default_slot_classes[0].as_deref(),
        Some("PrimalItem_WeaponStoneHatchet_C")
    );

    // Exact saved status values — NOT a blind refill to max.
    assert_eq!(p.status.current_values[Stat::Food.index()], 36.42);
    assert_eq!(p.status.current_values[Stat::Water.index()], 32.13);
    assert_eq!(p.status.current_values[Stat::Health.index()], 88.0);
    assert_eq!(p.status.max_values[Stat::Oxygen.index()], 100.0);
    assert_eq!(p.status.current_values[Stat::Oxygen.index()], 100.0);
    assert_eq!(p.status.max_values[Stat::Weight.index()], 100.0);
    assert_eq!(p.status.current_values[Stat::Weight.index()], 300.0);
    assert_eq!(p.status.current_values[Stat::Stamina.index()], 55.5);

    // Insulation = saved clothing + Fortitude(max 102) * 2.29 / 2.30.
    assert_eq!(p.status.max_values[Stat::TemperatureFortitude.index()], 102.0);
    assert!(
        (p.hypo_insulation - 267.5).abs() < 0.01,
        "hypo insulation {}, want 267.5",
        p.hypo_insulation
    );
    assert!(
        (p.hyper_insulation - 278.9).abs() < 0.01,
        "hyper insulation {}, want 278.9",
        p.hyper_insulation
    );

    // Exact restored item ids preserved (hatchet keeps index+10000, blueprint
    // pick keeps its partial durability + blueprint flag, chestplate stays broken).
    let hatchet_live = p
        .inventory
        .items
        .iter()
        .find(|it| it.class_name.contains("StoneHatchet"))
        .expect("hatchet carried");
    assert_eq!(hatchet_live.id, hatchet_saved_id);
    let pick_live = p
        .inventory
        .items
        .iter()
        .find(|it| it.class_name.contains("StonePick"))
        .expect("pick carried");
    assert!(pick_live.is_blueprint, "blueprint flag preserved");
    assert!(
        (pick_live.stack_weight(1.0) - 0.1).abs() < 1e-4,
        "blueprint must weigh BlueprintWeight (0.1), not BaseItemWeight (got {})",
        pick_live.stack_weight(1.0)
    );
    assert_eq!(pick_live.durability, 37.5);
    let broken_live = p
        .inventory
        .items
        .iter()
        .find(|it| it.class_name.contains("FlakChestplate"))
        .expect("chestplate carried");
    assert!(broken_live.uses_durability);
    assert_eq!(broken_live.durability, 0.0, "broken item stays broken in live inventory");
    assert!(broken_live.max_durability > 0.0);
    assert!(
        !p.inventory
            .items
            .iter()
            .any(|it| it.class_name.contains("WeaponTorch")),
        "engram entries are not carried items"
    );

    // Inventory id counter advanced past every restored id: fresh allocations
    // can never collide with a preserved saved id.
    let restored_ids: Vec<u64> = p.inventory.items.iter().map(|it| it.id).collect();
    let fresh_id = gp.players.get_mut(&1).unwrap().inventory.alloc_id();
    assert!(
        !restored_ids.contains(&fresh_id) && fresh_id > *restored_ids.iter().max().unwrap(),
        "next inventory id {fresh_id} must pass restored ids {restored_ids:?}"
    );
    let item = gp.players.get_mut(&1).unwrap().inventory.items.iter_mut().find(|it| it.id == hatchet_saved_id).unwrap();
    assert_eq!(item.quantity, 2);
    item.quantity = 1;
    gp.persist_player_to_world_and_profile(&mut world, 1, "TheIsland");
    assert_eq!(world.objects().get_u32(hatchet, world.names(), "ItemQuantity"), Some(1));
}

#[test]
fn tribe_file_hydrates_all_members_names_and_ids() {
    let dir = temp_dir("tribe_members");
    let tribe_id: i32 = 1_000_050_777;
    let mut tribe = ArkTribe::new_minimal(tribe_id, "ParityTribe", 111, "Human", "TheIsland");
    let root = tribe.container.root_mut().expect("tribe root");
    root.properties
        .mutate_struct("TribeData", |td| {
            td.upsert(StrProperty::new_string_array(
                "MembersPlayerName",
                &["Human".to_string(), "Sismeel".to_string()],
            ));
            td.upsert(StrProperty::new_u32_array("MembersPlayerDataID", &[111, 222]));
            Ok(())
        })
        .expect("mutate tribe");
    std::fs::write(dir.join(format!("{tribe_id}.arktribe")), tribe.write()).unwrap();

    let mut gp = GameplayWorld::new(ServerRules::default());
    let (profiles, tribes) = gp.load_profiles_and_tribes(&dir);
    assert_eq!(profiles, 0);
    assert_eq!(tribes, 1);

    let record = gp.tribe_files.get(&tribe_id).expect("tribe file kept");
    assert_eq!(record.members_player_names(), vec!["Human", "Sismeel"]);
    assert_eq!(record.members_player_data_ids(), vec![111, 222]);

    let registry = gp.tribes.tribes.get(&tribe_id).expect("tribe registered");
    assert!(registry.members.contains_key(&111), "Human hydrated as member");
    assert!(registry.members.contains_key(&222), "Sismeel hydrated as member");
    assert_eq!(gp.tribes.tribe_of(222), Some(tribe_id));

    let _ = std::fs::remove_dir_all(&dir);
}

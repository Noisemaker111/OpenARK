//! End-to-end proof for the unified cooked CDO compiler (`cdo_compiler`).
//!
//! Hermetic tests feed synthetic `CompiledPackageFacts` chains through the same resolvers the
//! disk registry uses (item, structure, foliage, species). A final gated test exercises real
//! cooked ARK assets when `OPENARK_CONTENT_DIR` (or `ARK_CONTENT_DIR`) points at a
//! `ShooterGame/Content` tree; it skips cleanly on machines without the assets.

use ark_server::cdo_compiler::{
    CompiledCdoFacts, CompiledPackageFacts, CompiledSpeciesCdo, CompiledStructureCdo, CdoRegistry,
    StructureClassKind, resolve_foliage_cdo_with, resolve_item_cdo_with, resolve_species_cdo_with,
    resolve_structure_cdo_with,
};
use ark_gameplay::ServerRules;
use ark_gameplay::inventory::PrimalItem;
use ark_gameplay::structures::StructureMaterial;
use ark_server::gameplay_world::{GameplayWorld, MeleeHarvestOutcome};
use ark_server::item_cdo::CraftingIngredientCdo;
use ark_server::world_cdo::HarvestResourceEntryCdo;
use ark_server_net::netguid::NetworkGuid;
use ark_world::World;
use std::collections::HashMap;
use std::path::PathBuf;

fn facts_reader(
    table: HashMap<&'static str, CompiledPackageFacts>,
) -> impl FnMut(&str, Option<&str>) -> Option<CompiledPackageFacts> {
    move |stem, _vpath| table.get(stem).cloned()
}

fn slots(pairs: &[(usize, f32)]) -> [Option<f32>; 12] {
    let mut out = [None; 12];
    for &(i, v) in pairs {
        out[i] = Some(v);
    }
    out
}

#[test]
fn item_weights_inherit_independently_and_zero_is_an_override() {
    let mut parent = CompiledPackageFacts::default();
    parent.parent_stem = Some("primalitem".into());
    parent.item.parent_stem = parent.parent_stem.clone();
    parent.item.own_blueprint_weight = Some(0.375);
    let mut child = CompiledPackageFacts::default();
    child.parent_stem = Some("primalitem_parent".into());
    child.item.parent_stem = child.parent_stem.clone();
    child.item.own_base_item_weight = Some(0.0);
    let mut other = child.clone();
    other.item.own_base_item_weight = None;
    other.item.own_blueprint_weight = Some(0.0);

    let table = HashMap::from([
        ("primalitem_parent", parent),
        ("primalitem_child", child),
        ("primalitem_other", other),
    ]);
    for (class, base, blueprint) in [
        ("PrimalItem_Child_C", 0.0, 0.375),
        ("PrimalItem_Other_C", 0.5, 0.0),
    ] {
        let package = ark_server::item_cdo::resolve_item_cdo_with(class, None, &mut |stem, _| {
            table.get(stem).map(|f| f.item.clone())
        }).unwrap();
        assert_eq!((package.base_item_weight, package.blueprint_weight), (base, blueprint));
        let compiled = resolve_item_cdo_with(class, None, &mut |stem, _| table.get(stem).cloned()).unwrap();
        let mut item = PrimalItem::resource(1, class, 3, 10, 9.0);
        compiled.apply_weights(&mut item);
        assert_eq!(item.stack_weight(0.5), base * 3.0 * 0.5);
        item.is_blueprint = true;
        assert_eq!(item.stack_weight(0.5), blueprint);
        item.is_engram = true;
        assert_eq!(item.stack_weight(0.5), 0.0);
    }
}

#[test]
fn item_chain_compiles_consumable_structure_recipe_and_weapon() {
    let mut berry = CompiledPackageFacts::default();
    berry.parent_stem = Some("primalitemconsumable".to_string());
    berry.item.parent_stem = Some("primalitemconsumable".to_string());
    berry.world.parent_stem = Some("primalitemconsumable".to_string());
    berry.item.own_base_item_weight = Some(0.1);
    berry.item.own_max_item_quantity = Some(100);
    berry.own_spoiling_time = Some(600.0);
    berry.own_spoiling_item = Some((
        "/Game/PrimalEarth/CoreBlueprints/Items/Consumables/PrimalItemConsumable_SpoiledMeat".to_string(),
        "PrimalItemConsumable_SpoiledMeat_C".to_string(),
    ));
    berry.own_is_food_item = Some(true);
    let mut deltas = [0.0f32; 12];
    deltas[4] = 1.5;
    deltas[5] = 0.5;
    berry.own_consumable_status_deltas = Some(deltas);

    let mut campfire = CompiledPackageFacts::default();
    campfire.parent_stem = Some("primalitemstructure".to_string());
    campfire.item.parent_stem = Some("primalitemstructure".to_string());
    campfire.world.parent_stem = Some("primalitemstructure".to_string());
    campfire.item.own_base_item_weight = Some(4.0);
    campfire.item.own_max_item_quantity = Some(100);
    campfire.item.own_crafting_requirements = Some(vec![CraftingIngredientCdo {
        resource_item_type: Some((
            "/Game/PrimalEarth/CoreBlueprints/Resources/PrimalItemResource_Stone".to_string(),
            "PrimalItemResource_Stone_C".to_string(),
        )),
        base_resource_requirement: 2.0,
        b_crafting_require_exact_resource_type: true,
    }]);
    campfire.own_structure_to_build = Some((
        "/Game/PrimalEarth/CoreBlueprints/Structures/PrimalStructureCampfire".to_string(),
        "PrimalStructureCampfire_C".to_string(),
    ));

    let mut pick = CompiledPackageFacts::default();
    pick.parent_stem = Some("primalitem_weaponbasepick".to_string());
    pick.item.parent_stem = Some("primalitem_weaponbasepick".to_string());
    pick.world.parent_stem = Some("primalitem_weaponbasepick".to_string());
    pick.item.weapon_template = Some((
        "/Game/PrimalEarth/CoreBlueprints/Weapons/WeaponTemplate_StonePick".to_string(),
        "WeaponTemplate_StonePick_C".to_string(),
    ));
    pick.world.item_durability = Some(100.0);
    pick.world.b_use_item_durability = Some(true);

    let template = CompiledPackageFacts {
        own_melee_damage_amount: Some(16.0),
        own_harvest_damage_mult: Some(2.0),
        ..CompiledPackageFacts::default()
    };

    let table: HashMap<&'static str, CompiledPackageFacts> = [
        ("primalitemconsumable_berry_amarberry", berry),
        ("primalitemstructure_campfire", campfire),
        ("primalitem_weaponstonepick", pick),
        ("weapontemplate_stonepick", template),
    ]
    .into_iter()
    .collect();

    let mut read = facts_reader(table);

    let berry = resolve_item_cdo_with("PrimalItemConsumable_Berry_Amarberry_C", None, &mut read).expect("berry resolves");
    assert!(berry.is_food_item);
    assert_eq!(berry.base_item_weight, 0.1);
    assert_eq!(berry.max_item_quantity, 100);
    assert_eq!(berry.spoiling_time, 600.0);
    assert_eq!(berry.spoils_into.as_deref(), Some("PrimalItemConsumable_SpoiledMeat_C"));
    assert_eq!(berry.consumable_status_deltas[4], 1.5);
    assert_eq!(berry.consumable_status_deltas[5], 0.5);

    let campfire = resolve_item_cdo_with("PrimalItemStructure_Campfire_C", None, &mut read).expect("campfire resolves");
    assert_eq!(campfire.base_item_weight, 4.0);
    assert_eq!(campfire.crafting_requirements.len(), 1);
    assert_eq!(campfire.crafting_requirements[0].base_resource_requirement, 2.0);
    assert_eq!(
        campfire.structure_to_build.as_ref().map(|(_, c)| c.as_str()),
        Some("PrimalStructureCampfire_C")
    );

    let pick = resolve_item_cdo_with("PrimalItem_WeaponStonePick_C", None, &mut read).expect("pick resolves");
    assert!(pick.use_item_stats == false, "bUseItemStats unset on synthetic chain");
    assert_eq!(pick.use_item_durability, Some(true));
    assert_eq!(pick.item_durability, Some(100.0));
    assert_eq!(pick.melee_damage_amount, Some(16.0));
    assert_eq!(pick.harvest_damage_mult, Some(2.0));
    assert_eq!(pick.harvest_efficiency(), 2.0);
    assert!(pick.weapon_template.is_some());
}

#[test]
fn structure_chain_compiles_kind_bools_health_material_and_inventory() {
    let mut floor = CompiledPackageFacts::default();
    floor.parent_stem = Some("primalstructurefloor".to_string());
    floor.world.parent_stem = Some("primalstructurefloor".to_string());
    floor.own_health = Some(5_000.0);
    floor.own_structure_material = Some("Wood".to_string());
    floor.own_b_is_foundation = Some(true);

    let mut generator = CompiledPackageFacts::default();
    generator.parent_stem = Some("primalstructure".to_string());
    generator.world.parent_stem = Some("primalstructure".to_string());
    generator.own_health = Some(2_500.0);
    generator.own_b_is_electrical_generator = Some(true);
    generator.own_b_requires_power = Some(false);

    let mut campfire = CompiledPackageFacts::default();
    campfire.parent_stem = Some("primalstructure".to_string());
    campfire.world.parent_stem = Some("primalstructure".to_string());
    campfire.own_health = Some(1_000.0);
    campfire.own_max_inventory_items = Some(30);
    campfire.own_b_can_have_inventory = Some(true);
    campfire.own_structure_material = Some("Stone".to_string());

    let mut door = CompiledPackageFacts::default();
    door.parent_stem = Some("primalstructuredoor".to_string());
    door.world.parent_stem = Some("primalstructuredoor".to_string());
    let mut unlocked = door.clone();
    unlocked.own_b_is_locked = Some(false);
    unlocked.own_force_door_open_out = Some(true);

    let table: HashMap<&'static str, CompiledPackageFacts> = [
        ("floor_wood_sm_new", floor),
        ("primalstructurepowergenerator", generator),
        ("primalstructurecampfire", campfire),
        ("door_wood_sm", door),
        ("door_unlocked", unlocked),
        ("doorframe_stone", CompiledPackageFacts::default()),
    ]
    .into_iter()
    .collect();
    let mut read = facts_reader(table);

    let floor = resolve_structure_cdo_with("Floor_Wood_SM_New_C", None, &mut read).expect("floor resolves");
    assert_eq!(floor.kind, StructureClassKind::Foundation);
    assert!(floor.is_foundation());
    assert!(floor.is_foundation_flag);
    assert_eq!(floor.max_health, Some(5_000.0));
    assert_eq!(floor.structure_material, StructureMaterial::Wood);

    let generator =
        resolve_structure_cdo_with("PrimalStructurePowerGenerator_C", None, &mut read).expect("generator resolves");
    assert_eq!(generator.kind, StructureClassKind::ElectricalGenerator);
    assert!(generator.is_electrical_generator);
    assert!(!generator.requires_power);

    let campfire = resolve_structure_cdo_with("PrimalStructureCampfire_C", None, &mut read).expect("campfire resolves");
    assert_eq!(campfire.kind, StructureClassKind::CraftingStation);
    assert!(campfire.has_inventory());
    assert_eq!(campfire.max_inventory_items, Some(30));
    assert_eq!(campfire.structure_material, StructureMaterial::Stone);
    assert_eq!(campfire.spoil_preset(), ark_gameplay::inventory::ContainerSpoilPreset::PlayerOrGround);

    let door = resolve_structure_cdo_with("Door_Wood_SM_C", None, &mut read).expect("door resolves");
    assert_eq!(door.kind, StructureClassKind::Door);
    assert!(door.locked_by_default);
    let unlocked = resolve_structure_cdo_with("Door_Unlocked_C", None, &mut read).unwrap();
    assert!(!unlocked.locked_by_default);
    assert!(unlocked.force_door_open_out);
    assert!(!unlocked.force_door_open_in);
    let frame = resolve_structure_cdo_with("Doorframe_Stone_C", None, &mut read).unwrap();
    assert_eq!(frame.kind, StructureClassKind::Wall);
    assert!(!frame.locked_by_default);
    assert!(door.turret_kind().is_none());
    assert!(door.bed_kind().is_none());
}

#[test]
fn foliage_chain_compiles_harvest_entries_health_and_mesh() {
    let mut wood = CompiledPackageFacts::default();
    wood.parent_stem = Some("primalharvestingcomponent".to_string());
    wood.world.parent_stem = Some("primalharvestingcomponent".to_string());
    wood.own_harvest_health = Some(135.0);
    wood.own_mesh = Some("/Game/PrimalEarth/Environment/Foliage/SM_Wood_Tree".to_string());
    wood.world.harvest_entries = Some(vec![
        HarvestResourceEntryCdo {
            resource_item: Some((
                "/Game/PrimalEarth/CoreBlueprints/Resources/PrimalItemResource_Wood".to_string(),
                "PrimalItemResource_Wood_C".to_string(),
            )),
            resource_quantity_multiplier: 1.0,
            resource_weight: 0.5,
            b_give_to_inventory: true,
        },
        HarvestResourceEntryCdo {
            resource_item: Some((
                "/Game/PrimalEarth/CoreBlueprints/Resources/PrimalItemResource_Thatch".to_string(),
                "PrimalItemResource_Thatch_C".to_string(),
            )),
            resource_quantity_multiplier: 1.0,
            resource_weight: 0.25,
            b_give_to_inventory: false,
        },
    ]);

    let table: HashMap<&'static str, CompiledPackageFacts> = [("woodharvestcomponent", wood)].into_iter().collect();
    let mut read = facts_reader(table);
    let facts = resolve_foliage_cdo_with("WoodHarvestComponent_C", None, &mut read).expect("foliage resolves");
    assert_eq!(facts.harvest_health, Some(135.0));
    assert_eq!(facts.mesh.as_deref(), Some("/Game/PrimalEarth/Environment/Foliage/SM_Wood_Tree"));
    assert_eq!(facts.harvest_resource_entries.len(), 2);
    assert_eq!(
        facts.harvest_resource_entries[0].resource_item.as_ref().map(|(_, c)| c.as_str()),
        Some("PrimalItemResource_Wood_C")
    );
    assert!(facts.harvest_resource_entries[0].b_give_to_inventory);
    assert!(!facts.harvest_resource_entries[1].b_give_to_inventory);
}

#[test]
fn species_chain_compiles_carnivore_taming_melee_and_status() {
    let mut rex = CompiledPackageFacts::default();
    rex.parent_stem = Some("primaldinocharacter".to_string());
    rex.world.parent_stem = Some("primaldinocharacter".to_string());
    rex.own_b_is_carnivore = Some(true);
    rex.own_b_can_be_tamed = Some(true);
    rex.own_taming_affinity_base = Some(1_200.0);
    rex.own_melee_damage_amount = Some(60.0);
    rex.world.max_status_slots = slots(&[(0, 1_100.0), (4, 3_000.0)]);

    let mut dodo = CompiledPackageFacts::default();
    dodo.parent_stem = Some("primaldinocharacter".to_string());
    dodo.world.parent_stem = Some("primaldinocharacter".to_string());
    dodo.own_b_is_carnivore = Some(false);
    dodo.own_b_can_be_tamed = Some(true);
    dodo.own_melee_damage_amount = Some(5.0);
    dodo.world.max_status_slots = slots(&[(0, 250.0), (4, 400.0)]);

    let table: HashMap<&'static str, CompiledPackageFacts> = [
        ("rex_character_bp", rex),
        ("dodo_character_bp", dodo),
    ]
    .into_iter()
    .collect();
    let mut read = facts_reader(table);

    let rex = resolve_species_cdo_with("Rex_Character_BP_C", None, &mut read).expect("rex resolves");
    assert!(rex.b_is_carnivore);
    assert!(rex.b_can_be_tamed);
    assert_eq!(rex.taming_affinity_base, 1_200.0);
    assert_eq!(rex.base_melee_damage, 60.0);
    assert_eq!(rex.facts.max_status_values[0], 1_100.0);
    assert_eq!(rex.facts.max_status_values[4], 3_000.0);

    let dodo = resolve_species_cdo_with("Dodo_Character_BP_C", None, &mut read).expect("dodo resolves");
    assert!(!dodo.b_is_carnivore);
    assert_eq!(dodo.base_melee_damage, 5.0);
    assert_eq!(dodo.facts.max_status_values[0], 250.0);
}

fn content_dir() -> Option<PathBuf> {
    std::env::var("OPENARK_CONTENT_DIR")
        .or_else(|_| std::env::var("ARK_CONTENT_DIR"))
        .ok()
        .map(PathBuf::from)
}

fn registry_for(content: &PathBuf, entries: &[(&str, &str)]) -> CdoRegistry {
    let mut reg = CdoRegistry::new();
    reg.set_roots(vec![content.clone()], Vec::new());
    for (stem, vpath) in entries {
        reg.stem_to_vpath.insert((*stem).to_string(), (*vpath).to_string());
    }
    reg
}

fn spawn_harvest_player(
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
        "HarvestMergeTester".into(),
        NetworkGuid(200 + connection_id),
        NetworkGuid(300 + connection_id),
        pos,
    );
}

#[test]
fn real_cooked_consumable_deltas_resolve_via_gameplay_world() {
    let mut gp = GameplayWorld::new(ServerRules::default());
    assert_eq!(
        gp.resolve_consumable_deltas("PrimalItemConsumable_Berry_Amarberry_C"),
        None,
        "unmounted content yields no consumable deltas"
    );

    let Some(content) = content_dir() else {
        return;
    };
    let item_path = content
        .join("PrimalEarth/CoreBlueprints/Items/Consumables/PrimalItemConsumable_Berry_Amarberry.uasset");
    if !item_path.is_file() {
        return;
    }
    let mut stem_to_vpath = HashMap::new();
    stem_to_vpath.insert(
        "primalitemconsumable_berry_amarberry".to_string(),
        "/Game/PrimalEarth/CoreBlueprints/Items/Consumables/PrimalItemConsumable_Berry_Amarberry"
            .to_string(),
    );
    gp.set_cdo_context(vec![content], Vec::new(), stem_to_vpath);

    let deltas = gp
        .resolve_consumable_deltas("PrimalItemConsumable_Berry_Amarberry_C")
        .expect("real cooked Amarberry deltas");
    assert_eq!(deltas[4], 1.5, "food delta from cooked CDO");
    assert_eq!(deltas[5], 0.2, "water delta from cooked CDO (not fallback 0.5)");
    assert!(deltas.iter().all(|v| v.is_finite()));
    let facts = gp
        .cdos
        .resolve_item("PrimalItemConsumable_Berry_Amarberry_C")
        .expect("cooked item CDO");
    assert_eq!(deltas, facts.consumable_status_deltas);
    assert_eq!(facts.spoiling_time, 600.0);
    assert_eq!(
        gp.resolve_consumable_deltas("PrimalItemResource_Wood_C"),
        None,
        "unknown/unmapped class with zero deltas yields None"
    );
}

#[test]
fn two_consecutive_tree_harvests_merge_into_one_stack() {
    let mut world = World::new();
    let mut gp = GameplayWorld::new(ServerRules::default());
    spawn_harvest_player(&mut gp, &mut world, 1, 76561198000015701u64, [0.0, 0.0, 98.0]);
    gp.set_foliage_instances(vec![(
        "/Game/PrimalEarth/Environment/WorldMeshes/Foliage/SM_PalmTree_01".to_string(),
        [200.0, 0.0, 98.0],
    )]);

    let first = match gp.perform_melee_or_harvest(&mut world, 1) {
        MeleeHarvestOutcome::Harvested { items_added } => items_added,
        other => panic!("first tree swing must harvest, got {other:?}"),
    };
    let first_wood = first
        .iter()
        .find(|i| i.class_name == "PrimalItemResource_Wood_C")
        .expect("first harvest yields Wood");
    assert_eq!(first_wood.quantity, 3);
    assert_eq!(
        first.iter()
            .filter(|i| i.class_name == "PrimalItemResource_Thatch_C")
            .map(|i| i.quantity)
            .sum::<u32>(),
        4
    );
    let wood_id = first_wood.id;

    let second = match gp.perform_melee_or_harvest(&mut world, 1) {
        MeleeHarvestOutcome::Harvested { items_added } => items_added,
        other => panic!("second tree swing must harvest, got {other:?}"),
    };
    let second_wood = second
        .iter()
        .find(|i| i.class_name == "PrimalItemResource_Wood_C")
        .expect("second harvest reports merged Wood stack");
    assert_eq!(second_wood.id, wood_id, "merged stack keeps the existing item id");
    assert_eq!(second_wood.quantity, 6, "3 + 3 = 6 merged Wood");

    let p = &gp.players[&1];
    let wood_stacks: Vec<_> = p
        .inventory
        .items
        .iter()
        .filter(|i| i.class_name == "PrimalItemResource_Wood_C")
        .collect();
    assert_eq!(wood_stacks.len(), 1, "two tree harvests share one Wood stack");
    assert_eq!(wood_stacks[0].quantity, 6);
    let thatch_stacks: Vec<_> = p
        .inventory
        .items
        .iter()
        .filter(|i| i.class_name == "PrimalItemResource_Thatch_C")
        .collect();
    assert_eq!(thatch_stacks.len(), 1, "two tree harvests share one Thatch stack");
    assert_eq!(thatch_stacks[0].quantity, 8);
}

#[test]
fn harvest_overflow_spills_only_above_max_stack() {
    let mut world = World::new();
    let mut gp = GameplayWorld::new(ServerRules::default());
    spawn_harvest_player(&mut gp, &mut world, 1, 76561198000015702u64, [0.0, 0.0, 98.0]);
    let mut seeded_wood = gp.make_item(7_777, "PrimalItemResource_Wood_C", 4);
    seeded_wood.max_stack = 5;
    gp.players
        .get_mut(&1)
        .unwrap()
        .inventory
        .items
        .push(seeded_wood);

    gp.set_foliage_instances(vec![(
        "/Game/PrimalEarth/Environment/WorldMeshes/Foliage/SM_PalmTree_01".to_string(),
        [200.0, 0.0, 98.0],
    )]);
    let items_added = match gp.perform_melee_or_harvest(&mut world, 1) {
        MeleeHarvestOutcome::Harvested { items_added } => items_added,
        other => panic!("tree swing must harvest, got {other:?}"),
    };

    let p = &gp.players[&1];
    assert_eq!(p.inventory.count_item("PrimalItemResource_Wood_C"), 7);
    let wood_stacks: Vec<_> = p
        .inventory
        .items
        .iter()
        .filter(|i| i.class_name == "PrimalItemResource_Wood_C")
        .collect();
    assert_eq!(wood_stacks.len(), 2, "overflow above max_stack creates a second stack");
    let mut qtys: Vec<u32> = wood_stacks.iter().map(|i| i.quantity).collect();
    qtys.sort_unstable();
    assert_eq!(qtys, vec![2, 5], "existing stack fills to max_stack=5, overflow=2");

    let mut added_wood: Vec<(u64, u32)> = items_added
        .iter()
        .filter(|i| i.class_name == "PrimalItemResource_Wood_C")
        .map(|i| (i.id, i.quantity))
        .collect();
    added_wood.sort_unstable();
    assert!(
        added_wood.contains(&(7_777, 5)),
        "existing stack reported at max_stack: {added_wood:?}"
    );
    let new_id = added_wood
        .iter()
        .find(|(id, _)| *id != 7_777)
        .map(|(id, qty)| (*id, *qty))
        .expect("overflow stack reported");
    assert_eq!(new_id.1, 2);
    assert!(
        p.inventory.items.iter().any(|s| s.id == new_id.0 && s.quantity == 2),
        "overflow item id matches the real inventory stack"
    );
}

#[test]
fn real_cooked_content_compiles_all_four_domains() {
    let Some(content) = content_dir() else {
        return;
    };

    let reg = registry_for(
        &content,
        &[
            (
                "primalitemconsumable_berry_amarberry",
                "/Game/PrimalEarth/CoreBlueprints/Items/Consumables/PrimalItemConsumable_Berry_Amarberry",
            ),
            (
                "primalitemstructure_campfire",
                "/Game/PrimalEarth/CoreBlueprints/Items/Structures/Misc/PrimalItemStructure_Campfire",
            ),
            ("primalitem_weaponstonepick", "/Game/PrimalEarth/CoreBlueprints/Weapons/PrimalItem_WeaponStonePick"),
            ("weapstonepick", "/Game/PrimalEarth/CoreBlueprints/Weapons/WeapStonePick"),
            ("floor_wood_sm_new", "/Game/PrimalEarth/Structures/Wooden/Floor_Wood_SM_New"),
            ("door_wood_sm", "/Game/PrimalEarth/Structures/Wooden/Door_Wood_SM"),
            ("simplebed", "/Game/PrimalEarth/Structures/SimpleBed"),
            ("woodharvestcomponent", "/Game/PrimalEarth/CoreBlueprints/HarvestComponents/WoodHarvestComponent"),
            ("dodo_character_bp", "/Game/PrimalEarth/Dinos/Dodo/Dodo_Character_BP"),
            ("rex_character_bp", "/Game/PrimalEarth/Dinos/Rex/Rex_Character_BP"),
        ],
    );

    // Item: consumable status deltas + spoiling.
    let amarberry_path = content.join("PrimalEarth/CoreBlueprints/Items/Consumables/PrimalItemConsumable_Berry_Amarberry.uasset");
    if amarberry_path.is_file() {
        let berry = reg
            .compile_item("PrimalItemConsumable_Berry_Amarberry_C")
            .expect("cooked Amarberry facts");
        assert!(berry.is_food_item, "Amarberry is a food item");
        assert!(berry.spoiling_time > 0.0, "Amarberry spoils (got {})", berry.spoiling_time);
        assert!(
            berry.consumable_status_deltas.iter().any(|v| *v != 0.0),
            "Amarberry has cooked UseItemAddCharacterStatusValues: {:?}",
            berry.consumable_status_deltas
        );
    }

    // Item: StructureToBuild + crafting recipe.
    let campfire_path = content.join("PrimalEarth/CoreBlueprints/Items/Structures/Misc/PrimalItemStructure_Campfire.uasset");
    if campfire_path.is_file() {
        let campfire = reg
            .compile_item("PrimalItemStructure_Campfire_C")
            .expect("cooked Campfire item facts");
        assert!(
            campfire
                .structure_to_build
                .as_ref()
                .is_some_and(|(_, c)| c.eq_ignore_ascii_case("Campfire_C")),
            "Campfire StructureToBuild={:?}",
            campfire.structure_to_build
        );
        assert!(campfire.base_item_weight > 0.0);
        assert!(!campfire.crafting_requirements.is_empty(), "Campfire has a cooked recipe");
    }

    // Item: weapon template melee numbers + durability.
    let pick_path = content.join("PrimalEarth/CoreBlueprints/Weapons/PrimalItem_WeaponStonePick.uasset");
    if pick_path.is_file() {
        let pick = reg
            .compile_item("PrimalItem_WeaponStonePick_C")
            .expect("cooked StonePick item facts");
        assert!(pick.weapon_template.is_some(), "StonePick inherits WeaponTemplate");
        assert!(
            pick.melee_damage_amount.unwrap_or(0.0) > 8.0,
            "StonePick melee damage {:?} beats fists",
            pick.melee_damage_amount
        );
        assert!(pick.harvest_efficiency() > 1.0);
        assert_eq!(pick.use_item_durability, Some(true));
    }

    // Structures: cooked super chain + CDO bools + Health + material.
    let floor_path = content.join("PrimalEarth/Structures/Wooden/Floor_Wood_SM_New.uasset");
    if floor_path.is_file() {
        let floor = reg
            .compile_structure("Floor_Wood_SM_New_C")
            .expect("cooked wood floor facts");
        assert_eq!(floor.kind, StructureClassKind::Foundation);
        assert!(floor.is_foundation());
        assert_eq!(floor.structure_material, StructureMaterial::Wood);
        assert!(floor.max_health.unwrap_or(0.0) > 0.0);
    }
    let door_path = content.join("PrimalEarth/Structures/Wooden/Door_Wood_SM.uasset");
    if door_path.is_file() {
        let door = reg
            .compile_structure("Door_Wood_SM_C")
            .expect("cooked wood door facts");
        assert_eq!(door.kind, StructureClassKind::Door);
        assert_eq!(door.structure_material, StructureMaterial::Wood);
    }
    let bed_path = content.join("PrimalEarth/Structures/SimpleBed.uasset");
    if bed_path.is_file() {
        let bed = reg.compile_structure("SimpleBed_C").expect("cooked simple bed facts");
        assert_eq!(bed.kind, StructureClassKind::Bed);
        assert!(bed.bed_kind().is_some());
    }

    // Foliage: harvest entries + harvest health + mesh.
    let wood_path = content.join("PrimalEarth/CoreBlueprints/HarvestComponents/WoodHarvestComponent.uasset");
    if wood_path.is_file() {
        let wood = reg
            .compile_foliage("WoodHarvestComponent_C")
            .expect("cooked wood harvest facts");
        assert!(!wood.harvest_resource_entries.is_empty(), "wood harvest entries resolved");
        assert!(wood.harvest_health.unwrap_or(0.0) > 0.0, "wood harvest health");
    }

    // Species: carnivore/taming/melee/status facts.
    let rex_path = content.join("PrimalEarth/Dinos/Rex/Rex_Character_BP.uasset");
    if rex_path.is_file() {
        let rex = reg.compile_species("Rex_Character_BP_C").expect("cooked Rex species facts");
        assert!(rex.b_is_carnivore, "Rex is a cooked carnivore");
        assert!(rex.base_melee_damage > 0.0, "Rex melee={}", rex.base_melee_damage);
        // A full install also resolves the status component package's base max-health array.
        if rex.facts.max_status_values[0] > 0.0 {
            assert!(rex.status_defaults().base_max_values[0] > 0.0);
        }
    }
    let dodo_path = content.join("PrimalEarth/Dinos/Dodo/Dodo_Character_BP.uasset");
    if dodo_path.is_file() {
        let dodo = reg.compile_species("Dodo_Character_BP_C").expect("cooked Dodo species facts");
        assert!(!dodo.b_is_carnivore, "Dodo is not a carnivore");
        assert!(dodo.base_melee_damage > 0.0, "Dodo melee={}", dodo.base_melee_damage);
    }

    // Whole-registry domain dispatch sanity: `compile()` routes each stem to its typed domain.
    if floor_path.is_file() {
        assert!(matches!(
            reg.compile("Floor_Wood_SM_New_C"),
            Some(CompiledCdoFacts::Structure(_))
        ));
    }
    if wood_path.is_file() {
        assert!(matches!(
            reg.compile("WoodHarvestComponent_C"),
            Some(CompiledCdoFacts::Foliage(_))
        ));
    }
    if rex_path.is_file() {
        assert!(matches!(
            reg.compile("Rex_Character_BP_C"),
            Some(CompiledCdoFacts::Species(_))
        ));
    }
}

#[test]
fn no_content_falls_back_to_exact_stem_tables() {
    let reg = CdoRegistry::new();
    let item = reg.compile_item_or_fallback("PrimalItem_WeaponStonePick_C");
    assert!(item.use_item_durability == Some(true));
    let structure: CompiledStructureCdo = reg.compile_structure_or_fallback("Floor_Wood_C");
    assert_eq!(structure.kind, StructureClassKind::Foundation);
    let species: CompiledSpeciesCdo = reg.compile_species_or_fallback("Rex_Character_BP_C");
    assert!(species.b_is_carnivore);
}


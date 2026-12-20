//! Hermetic ground-truth tests for cooked CDO extraction (Stage 149-A): synthetic
//! `Default__<Class>` inheritance chains fed through the same resolvers the disk cache
//! uses, proving item weight/crafting inheritance, engram level/EP/blueprint resolution,
//! species flags + status-array overlay, and harvest entries — without any game assets.
//!
//! The final test additionally exercises real cooked content when
//! `OPENARK_CONTENT_DIR` (or `ARK_CONTENT_DIR`) points at a `ShooterGame/Content` tree
//! that actually contains the probed files; it skips gracefully otherwise and can never
//! fail on a machine without the assets.

use ark_server::item_cdo::{
    CraftingIngredientCdo, ItemCdoCache, PackageFacts, resolve_item_cdo_with,
};
use ark_server::world_cdo::{
    EngramCdoFacts, HarvestCdoFacts, HarvestResourceEntryCdo, SpeciesCdoFacts, WorldCdoCache, WorldPackageFacts,
    resolve_engram_with, resolve_harvest_with, resolve_species_with,
};
use std::collections::HashMap;
use std::path::PathBuf;

mod common;

fn item_reader(
    table: HashMap<&str, PackageFacts>,
) -> impl FnMut(&str, Option<&str>) -> Option<PackageFacts> {
    move |stem, _vpath| table.get(stem).cloned()
}

fn world_reader(
    table: HashMap<&str, WorldPackageFacts>,
) -> impl FnMut(&str, Option<&str>) -> Option<WorldPackageFacts> {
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
fn item_weight_and_crafting_requirements_inherit_down_the_chain() {
    let table: HashMap<&str, PackageFacts> = [
        (
            "primalitem_weaponstonepick",
            PackageFacts {
                own_base_item_weight: Some(2.5),
                parent_stem: Some("primalitem_weaponbasepick".to_string()),
                ..PackageFacts::default()
            },
        ),
        (
            "primalitem_weaponbasepick",
            PackageFacts {
                own_use_item_stats: Some(true),
                own_max_item_quantity: Some(1),
                own_item_type: Some(2),
                own_crafting_requirements: Some(vec![
                    CraftingIngredientCdo {
                        resource_item_type: Some((
                            "/Game/PrimalEarth/CoreBlueprints/Resources/PrimalItemResource_Wood".to_string(),
                            "PrimalItemResource_Wood_C".to_string(),
                        )),
                        base_resource_requirement: 1.0,
                        b_crafting_require_exact_resource_type: false,
                    },
                    CraftingIngredientCdo {
                        resource_item_type: Some((
                            "/Game/PrimalEarth/CoreBlueprints/Resources/PrimalItemResource_Flint".to_string(),
                            "PrimalItemResource_Flint_C".to_string(),
                        )),
                        base_resource_requirement: 2.0,
                        b_crafting_require_exact_resource_type: true,
                    },
                ]),
                parent_stem: Some("primalitem".to_string()),
                ..PackageFacts::default()
            },
        ),
    ]
    .into_iter()
    .collect();
    let mut read = item_reader(table);
    let facts = resolve_item_cdo_with("PrimalItem_WeaponStonePick_C", None, &mut read).expect("chain resolves");
    assert_eq!(facts.base_item_weight, 2.5, "child weight wins");
    assert_eq!(facts.max_item_quantity, 1, "parent stack cap");
    assert_eq!(facts.item_type, Some(2), "parent weapon item type");
    assert!(facts.use_item_stats);
    assert_eq!(facts.crafting_requirements.len(), 2, "parent recipe inherited whole");
    assert_eq!(facts.crafting_requirements[1].base_resource_requirement, 2.0);
    assert!(facts.crafting_requirements[1].b_crafting_require_exact_resource_type);
    assert_eq!(
        facts.crafting_requirements[0].resource_item_type,
        Some((
            "/Game/PrimalEarth/CoreBlueprints/Resources/PrimalItemResource_Wood".to_string(),
            "PrimalItemResource_Wood_C".to_string(),
        ))
    );
}

#[test]
fn engram_level_points_blueprint_and_prereqs_resolve() {
    let table: HashMap<&str, WorldPackageFacts> = [
        (
            "engramentry_stonepick",
            WorldPackageFacts {
                required_character_level: Some(2),
                required_engram_points: Some(3),
                parent_stem: Some("engramentry_base".to_string()),
                ..WorldPackageFacts::default()
            },
        ),
        (
            "engramentry_base",
            WorldPackageFacts {
                blueprint_entry: Some((
                    "/Game/PrimalEarth/CoreBlueprints/Weapons/PrimalItem_WeaponStonePick".to_string(),
                    "PrimalItem_WeaponStonePick_C".to_string(),
                )),
                engram_pre_reqs: Some(vec!["EngramEntry_Pick_C".to_string()]),
                parent_stem: Some("primalengramentry".to_string()),
                ..WorldPackageFacts::default()
            },
        ),
    ]
    .into_iter()
    .collect();
    let mut read = world_reader(table);
    let facts = resolve_engram_with("EngramEntry_StonePick_C", None, &mut read).expect("chain resolves");
    assert_eq!(facts.engram_class, "EngramEntry_StonePick_C");
    assert_eq!(facts.required_character_level, 2);
    assert_eq!(facts.required_engram_points, 3);
    assert_eq!(
        facts.item_class,
        Some((
            "/Game/PrimalEarth/CoreBlueprints/Weapons/PrimalItem_WeaponStonePick".to_string(),
            "PrimalItem_WeaponStonePick_C".to_string(),
        ))
    );
    assert_eq!(facts.required_engram_pre_reqs, vec!["EngramEntry_Pick_C".to_string()]);

    // Unresolvable engram: no cooked package anywhere in the reader.
    let mut read = world_reader(HashMap::new());
    assert_eq!(resolve_engram_with("EngramEntry_Nope_C", None, &mut read), None);
    // Native defaults are available for callers that must substitute.
    let default = EngramCdoFacts::default_for("EngramEntry_Nope_C");
    assert_eq!((default.required_character_level, default.required_engram_points), (1, 0));
}

#[test]
fn species_water_flyer_flags_and_status_arrays_resolve() {
    let table: HashMap<&str, WorldPackageFacts> = [
        (
            "pteranodon_character_bp",
            WorldPackageFacts {
                b_is_flyer_dino: Some(true),
                status_component_class: Some((
                    "/Game/PrimalEarth/CoreBlueprints/DinoCharacterStatusComponent_BP_Ptero".to_string(),
                    "DinoCharacterStatusComponent_BP_Ptero_C".to_string(),
                )),
                status_object_name: Some("MyCharacterStatusComponent".to_string()),
                parent_stem: Some("dino_character_bp_flyerbase".to_string()),
                ..WorldPackageFacts::default()
            },
        ),
        (
            "dino_character_bp_flyerbase",
            WorldPackageFacts {
                b_can_swim: Some(true),
                parent_stem: Some("primaldinocharacter".to_string()),
                ..WorldPackageFacts::default()
            },
        ),
        (
            "dinocharacterstatuscomponent_bp_ptero",
            WorldPackageFacts {
                max_status_slots: slots(&[(0, 320.0), (4, 360.0)]),
                wild_per_level_slots: slots(&[(0, 0.08)]),
                tamed_per_level_slots: slots(&[(0, 0.16)]),
                parent_stem: Some("dinocharacterstatuscomponent".to_string()),
                ..WorldPackageFacts::default()
            },
        ),
        (
            "megalodon_character_bp",
            WorldPackageFacts {
                b_is_water_dino: Some(true),
                b_can_swim: Some(true),
                b_flee_when_damaged: Some(true),
                parent_stem: Some("primaldinocharacter".to_string()),
                ..WorldPackageFacts::default()
            },
        ),
    ]
    .into_iter()
    .collect();

    let mut read = world_reader(table.clone());
    let ptero = resolve_species_with("Pteranodon_Character_BP_C", None, &mut read).expect("chain resolves");
    assert!(ptero.is_flyer_dino);
    assert!(ptero.is_amphibious, "swims but is not a water dino");
    assert!(!ptero.is_water_dino);
    assert_eq!(ptero.max_status_values[0], 320.0);
    assert_eq!(ptero.max_status_values[4], 360.0);
    assert_eq!(ptero.wild_per_level[0], 0.08);
    assert_eq!(ptero.tamed_per_level[0], 0.16);
    assert_eq!(ptero.tamed_base_health_mult, 1.0, "native default when unset");
    assert_eq!(
        ptero.status_component_class,
        Some((
            "/Game/PrimalEarth/CoreBlueprints/DinoCharacterStatusComponent_BP_Ptero".to_string(),
            "DinoCharacterStatusComponent_BP_Ptero_C".to_string(),
        ))
    );

    let mut read = world_reader(table);
    let meg = resolve_species_with("Megalodon_Character_BP_C", None, &mut read).expect("chain resolves");
    assert!(meg.is_water_dino);
    assert!(!meg.is_amphibious, "strictly water");
    assert!(meg.flee_when_damaged);
    assert!(!meg.aggro_on_sight, "fleeing prey does not aggro on sight");
}

#[test]
fn harvest_resource_entries_resolve_from_component_chain() {
    let table: HashMap<&str, WorldPackageFacts> = [(
        "primalharvestingcomponent_metalrock",
        WorldPackageFacts {
            harvest_entries: Some(vec![
                HarvestResourceEntryCdo {
                    resource_item: Some((
                        "/Game/PrimalEarth/CoreBlueprints/Resources/PrimalItemResource_Metal".to_string(),
                        "PrimalItemResource_Metal_C".to_string(),
                    )),
                    resource_quantity_multiplier: 2.0,
                    resource_weight: 0.25,
                    b_give_to_inventory: true,
                },
                HarvestResourceEntryCdo {
                    resource_item: Some((
                        "/Game/PrimalEarth/CoreBlueprints/Resources/PrimalItemResource_Stone".to_string(),
                        "PrimalItemResource_Stone_C".to_string(),
                    )),
                    resource_quantity_multiplier: 1.0,
                    resource_weight: 0.5,
                    b_give_to_inventory: false,
                },
            ]),
            parent_stem: Some("primalharvestingcomponent".to_string()),
            ..WorldPackageFacts::default()
        },
    )]
    .into_iter()
    .collect();
    let mut read = world_reader(table);
    let facts = resolve_harvest_with("PrimalHarvestingComponent_MetalRock_C", None, &mut read).expect("chain resolves");
    assert_eq!(facts.entries.len(), 2);
    assert_eq!(facts.entries[0].resource_item.as_ref().map(|(_, c)| c.as_str()), Some("PrimalItemResource_Metal_C"));
    assert_eq!(facts.entries[0].resource_quantity_multiplier, 2.0);
    assert_eq!(facts.entries[0].resource_weight, 0.25);
    assert!(facts.entries[0].b_give_to_inventory);
    assert!(!facts.entries[1].b_give_to_inventory);
}

#[test]
fn disk_cache_without_content_is_graceful_and_defaults_are_native() {
    let mut world = WorldCdoCache::new();
    assert_eq!(world.engram_entry("EngramEntry_StonePick_C"), None);
    assert_eq!(world.engram_entry("/Game/PrimalEarth/CoreBlueprints/Engrams/EngramEntry_StonePick"), None);
    assert_eq!(world.species("Rex_Character_BP_C"), None);
    assert_eq!(world.harvest_entries("PrimalHarvestingComponent_MetalRock_C"), None);
    let native = world.harvest_entries("PrimalHarvestingComponent_C").expect("native head defaults");
    assert!(native.entries.is_empty());

    let mut items = ItemCdoCache::new();
    assert_eq!(items.item_cdo_facts("PrimalItem_WeaponStonePick_C"), None);

    let species = SpeciesCdoFacts::default_for("Rex_Character_BP_C");
    assert_eq!(species.tamed_base_health_mult, 1.0);
    assert_eq!(species.max_status_values, [0.0; 12]);
    assert_eq!(HarvestCdoFacts::default_for("PrimalHarvestingComponent_C").entries.len(), 0);
}

/// Real cooked-asset proof, only when a content tree is actually present: probes the
/// StonePick item (weight/crafting via the disk cache) and the Rex species (status
/// arrays via its status component chain), each guarded by the probed file existing.
#[test]
fn real_cooked_content_resolves_when_present() {
    let content = std::env::var("OPENARK_CONTENT_DIR")
        .or_else(|_| std::env::var("ARK_CONTENT_DIR"))
        .ok()
        .map(PathBuf::from);
    let Some(content) = content else {
        return;
    };
    let pick = content.join("PrimalEarth/CoreBlueprints/Weapons/PrimalItem_WeaponStonePick.uasset");
    if pick.is_file() {
        let mut items = ItemCdoCache::new();
        items.set_roots(vec![content.clone()], Vec::new());
        items.stem_to_vpath.insert(
            "primalitem_weaponstonepick".to_string(),
            "/Game/PrimalEarth/CoreBlueprints/Weapons/PrimalItem_WeaponStonePick".to_string(),
        );
        let facts = items.item_cdo_facts("PrimalItem_WeaponStonePick_C").expect("cooked StonePick facts");
        assert!(facts.use_item_stats, "StonePick uses item stats (proven cooked fact)");
        assert!(facts.base_item_weight > 0.0, "StonePick weight={}", facts.base_item_weight);
        assert!(!facts.crafting_requirements.is_empty(), "StonePick has a cooked recipe");
    }
    let rex = content.join("PrimalEarth/Dinos/Rex/Rex_Character_BP.uasset");
    if rex.is_file() {
        let mut world = WorldCdoCache::new();
        world.set_roots(vec![content.clone()], Vec::new());
        world.stem_to_vpath.insert(
            "rex_character_bp".to_string(),
            "/Game/PrimalEarth/Dinos/Rex/Rex_Character_BP".to_string(),
        );
        let facts = world.species("Rex_Character_BP_C").expect("cooked Rex species facts");
        assert!(facts.max_status_values[0] > 0.0, "Rex base health={}", facts.max_status_values[0]);
        assert!(facts.status_component_class.is_some(), "Rex status component class resolved");
        // Generic DinoCharacterStatusComponent_BP sets melee TamingMaxStatMultipliers[8]=0.4
        // and CanLevelUpValue slots as ByteProperty entries (measured on the Steam assets).
        assert_eq!(facts.taming_multipliers[8], Some(0.4), "generic melee taming multiplier");
        assert_eq!(facts.can_level_up_value[0], Some(true), "generic health levelable");
        assert_eq!(facts.can_level_up_value[9], Some(true), "generic speed levelable (flyer child clears it)");
    }
}

/// The survivor fixture contentless tests install must equal what the cooked
/// `PlayerPawnTest*` packages resolve to; skips when no content tree is present.
#[test]
fn survivor_fixture_matches_cooked_packages() {
    let content = std::env::var("OPENARK_CONTENT_DIR")
        .or_else(|_| std::env::var("ARK_CONTENT_DIR"))
        .ok()
        .map(PathBuf::from)
        .filter(|c| c.join("PrimalEarth/CoreBlueprints/PlayerPawnTest.uasset").is_file());
    let Some(content) = content else {
        return;
    };
    let mut cooked = ark_server::cdo_compiler::CdoRegistry::new();
    cooked.set_roots(vec![content], Vec::new());
    let mut fixture = ark_server::cdo_compiler::CdoRegistry::new();
    common::install_survivor_content_fixture(&mut fixture);
    for class in ["PlayerPawnTest_Male", "PlayerPawnTest_Female"] {
        let vpath = format!("/Game/PrimalEarth/CoreBlueprints/{class}");
        let from_disk = cooked.resolve_pawn_movement(class, Some(&vpath)).expect("cooked survivor chain");
        assert_eq!(fixture.resolve_pawn_movement(class, None).unwrap(), from_disk, "{class}");
    }
}

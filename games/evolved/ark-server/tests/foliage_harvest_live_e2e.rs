//! Stage 152-A: live TheIsland foliage harvesting & ground gathering on `ark-server`.
//!
//! Pins the end-to-end fixes: real cooked TheIsland mesh path classification, cylinder
//! reach over tall trees with offset pivots, bare-fists melee + `E` gather yields with
//! real items/XP/stamina/weight, dry-ground `E` beach pickup vs underwater no-op, and
//! `FoliageInstancedStaticMeshComponent` decode with an offset outer-actor transform.

use ark_gameplay::ServerRules;
use ark_gameplay::status::Stat;
use ark_package::summary::{ChunkIds, EngineVersion, Summary};
use ark_package::{Export, Import, Package, Region};
use ark_server::gameplay_world::{
    FoliageHarvestIndex, GameplayWorld, HarvestNodeKind, MeleeHarvestOutcome, WATER_LEVEL_Z,
    classify_harvest_mesh,
};
use ark_server_net::netguid::NetworkGuid;
use ark_world::World;
use ue_archive::tagged::Tag as TaggedTag;
use ue_archive::{ArkStr, NameRef, Writer};

fn spawn_player(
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
        "FoliageTester".into(),
        NetworkGuid(200 + connection_id),
        NetworkGuid(300 + connection_id),
        pos,
    );
}

#[test]
fn real_theisland_mesh_paths_classify_to_harvest_kinds() {
    let cases: &[(&str, HarvestNodeKind)] = &[
        (
            "/Game/PrimalEarth/Environment/WorldMeshes/Foliage/Plant01_SM",
            HarvestNodeKind::Bush,
        ),
        (
            "/Game/PrimalEarth/Environment/WorldMeshes/Foliage/BananaPlant01_SM",
            HarvestNodeKind::Bush,
        ),
        (
            "/Game/PrimalEarth/Environment/WorldMeshes/Foliage/SM_Stump",
            HarvestNodeKind::Tree,
        ),
        (
            "/Game/PrimalEarth/Environment/WorldMeshes/Foliage/TrunkLanded_01_SM",
            HarvestNodeKind::Tree,
        ),
        (
            "/Game/PrimalEarth/Environment/WorldMeshes/Foliage/Pebble_01",
            HarvestNodeKind::Rock,
        ),
        (
            "/Game/PrimalEarth/Environment/WorldMeshes/Foliage/Thimbleberry01",
            HarvestNodeKind::Bush,
        ),
        (
            "/Game/PrimalEarth/Environment/WorldMeshes/Foliage/Zamia_SM",
            HarvestNodeKind::Bush,
        ),
        (
            "/Game/PrimalEarth/Environment/WorldMeshes/Foliage/Bamboo_SM",
            HarvestNodeKind::Tree,
        ),
        (
            "/Game/PrimalEarth/Environment/WorldMeshes/Foliage/Crystal_SM",
            HarvestNodeKind::OreRock,
        ),
        (
            "/Game/PrimalEarth/Environment/WorldMeshes/Foliage/RiverRock_SM",
            HarvestNodeKind::Rock,
        ),
    ];
    for (path, kind) in cases {
        assert_eq!(
            classify_harvest_mesh(path),
            Some(*kind),
            "unexpected classification for {path}"
        );
    }
}

#[test]
fn cylinder_reach_hits_tall_tree_offset_below_player_including_z_bucket() {
    // 380 cm horizontally and 420 cm below the player: Euclidean distance is ~566.5 cm
    // (> 550 cm), so the old sphere query missed it; the cylinder must hit.
    let mut index = FoliageHarvestIndex::from_instances(vec![(
        "/Game/PrimalEarth/Environment/WorldMeshes/Foliage/JungleTree_SM".to_string(),
        [380.0, 0.0, 98.0 - 420.0],
    )]);
    assert_eq!(index.len(), 1);
    assert!(
        index.nearest_alive([0.0, 0.0, 98.0], 550.0, 0.0).is_some(),
        "tall tree 380 cm out / 420 cm below must be within 550 cm cylinder reach"
    );
    assert!(
        index.nearest_alive([0.0, 0.0, 98.0], 300.0, 0.0).is_none(),
        "horizontal reach still gates the cylinder"
    );

    // Pivot 600 cm below lands in the Z cell one bucket farther than a 550 cm lookup;
    // the grid Z-range must include radius_cm.max(600.0).
    let mut deep = FoliageHarvestIndex::from_instances(vec![(
        "/Game/PrimalEarth/Environment/WorldMeshes/Foliage/Redwood_SM".to_string(),
        [380.0, 0.0, 98.0 - 600.0],
    )]);
    assert!(
        deep.nearest_alive([0.0, 0.0, 98.0], 550.0, 0.0).is_some(),
        "600 cm vertical offset must still be found across the Z cell boundary"
    );

    // Beyond the 600 cm vertical floor at 550 cm reach: no hit.
    let mut too_deep = FoliageHarvestIndex::from_instances(vec![(
        "/Game/PrimalEarth/Environment/WorldMeshes/Foliage/Redwood_SM".to_string(),
        [380.0, 0.0, 98.0 - 700.0],
    )]);
    assert!(
        too_deep.nearest_alive([0.0, 0.0, 98.0], 550.0, 0.0).is_none(),
        "vertical reach is capped at radius_cm.max(600.0)"
    );
}

#[test]
fn fists_melee_punch_and_e_gather_yield_real_items_xp_stamina_and_weight() {
    // --- Bare-fists melee swing at a tall tree with an offset pivot ---
    let mut world = World::new();
    let mut gp = GameplayWorld::new(ServerRules::default());
    spawn_player(&mut gp, &mut world, 1, 76561198000015201u64, [0.0, 0.0, 98.0]);
    gp.set_foliage_instances(vec![(
        "/Game/PrimalEarth/Environment/WorldMeshes/Foliage/JungleTree_SM".to_string(),
        [380.0, 0.0, 98.0 - 420.0],
    )]);
    let (weight_before, stamina_before, xp_before) = {
        let p = &gp.players[&1];
        (
            p.inventory.total_weight(),
            p.status.current_values[Stat::Stamina.index()],
            p.status.experience_points,
        )
    };
    let melee_items = match gp.perform_melee_or_harvest(&mut world, 1) {
        MeleeHarvestOutcome::Harvested { items_added } => items_added,
        other => panic!("fists punch at tall tree must harvest, got {other:?}"),
    };
    let classes: Vec<&str> = melee_items.iter().map(|i| i.class_name.as_str()).collect();
    assert!(
        classes.contains(&"PrimalItemResource_Wood_C"),
        "tree punch yields Wood: {classes:?}"
    );
    assert!(
        classes.contains(&"PrimalItemResource_Thatch_C"),
        "tree punch yields Thatch: {classes:?}"
    );
    let p = &gp.players[&1];
    assert!(
        p.status.current_values[Stat::Stamina.index()] < stamina_before,
        "melee punch drains stamina"
    );
    assert!(
        p.status.experience_points > xp_before,
        "melee harvest grants XP ({} -> {})",
        xp_before,
        p.status.experience_points
    );
    assert!(
        p.inventory.total_weight() > weight_before,
        "melee harvest increases carried weight ({} -> {})",
        weight_before,
        p.inventory.total_weight()
    );
    assert!(
        gp.foliage.nodes[0].health < gp.foliage.nodes[0].max_health,
        "tree node health depletes"
    );

    // --- E gather near a bush (plus 550..850 cm retry) ---
    let mut world2 = World::new();
    let mut gp2 = GameplayWorld::new(ServerRules::default());
    spawn_player(&mut gp2, &mut world2, 1, 76561198000015202u64, [0.0, 0.0, 98.0]);
    gp2.set_foliage_instances(vec![
        (
            "/Game/PrimalEarth/Environment/WorldMeshes/Foliage/Thimbleberry01".to_string(),
            [200.0, 0.0, 98.0],
        ),
        (
            "/Game/PrimalEarth/Environment/WorldMeshes/Foliage/BananaPlant01_SM".to_string(),
            [700.0, 0.0, 98.0],
        ),
    ]);
    let (weight_before, stamina_before, xp_before) = {
        let p = &gp2.players[&1];
        (
            p.inventory.total_weight(),
            p.status.current_values[Stat::Stamina.index()],
            p.status.experience_points,
        )
    };
    let e_items = match gp2.gather_foliage(&world2, 1) {
        MeleeHarvestOutcome::Harvested { items_added } => items_added,
        other => panic!("E gather near bush must harvest, got {other:?}"),
    };
    let classes: Vec<&str> = e_items.iter().map(|i| i.class_name.as_str()).collect();
    assert!(
        classes.contains(&"PrimalItemResource_Fibers_C"),
        "bush E-gather yields Fiber: {classes:?}"
    );
    assert!(
        classes.iter().any(|c| c.contains("Berry")),
        "bush E-gather yields a berry: {classes:?}"
    );
    let p = &gp2.players[&1];
    assert!(p.status.current_values[Stat::Stamina.index()] < stamina_before);
    assert!(p.status.experience_points > xp_before);
    assert!(p.inventory.total_weight() > weight_before);

    // Node 700 cm away is beyond the 550 cm melee reach but inside the 850 cm E retry.
    let e_far = match gp2.gather_foliage(&world2, 1) {
        MeleeHarvestOutcome::Harvested { items_added } => items_added,
        other => panic!("E gather must retry reach up to 850 cm, got {other:?}"),
    };
    assert!(
        e_far
            .iter()
            .any(|i| i.class_name == "PrimalItemResource_Fibers_C"),
        "850 cm retry harvests the BananaPlant01_SM bush"
    );
}

#[test]
fn e_ground_pickup_fallback_works_on_dry_terrain_and_is_noop_underwater() {
    let mut world = World::new();
    let mut gp = GameplayWorld::new(ServerRules::default());
    spawn_player(&mut gp, &mut world, 1, 76561198000015203u64, [500.0, 500.0, 98.0]);
    // Loaded index with only a far-away node: exercises the miss diagnostic + ground pickup.
    gp.set_foliage_instances(vec![(
        "/Game/PrimalEarth/Environment/WorldMeshes/Foliage/JungleTree_SM".to_string(),
        [100_000.0, 0.0, 98.0],
    )]);
    {
        let p = gp.players.get_mut(&1).unwrap();
        p.movement.current_floor.blocking_hit = true;
        p.movement.current_floor.walkable_floor = true;
    }
    let (weight_before, stamina_before, xp_before) = {
        let p = &gp.players[&1];
        (
            p.inventory.total_weight(),
            p.status.current_values[Stat::Stamina.index()],
            p.status.experience_points,
        )
    };
    let items_added = match gp.gather_foliage(&world, 1) {
        MeleeHarvestOutcome::Harvested { items_added } => items_added,
        other => panic!("dry grounded E gather with no node must ground-pickup, got {other:?}"),
    };
    let stone = items_added
        .iter()
        .find(|i| i.class_name == "PrimalItemResource_Stone_C");
    let berry = items_added
        .iter()
        .find(|i| i.class_name == "PrimalItemConsumable_Berry_Amarberry_C");
    assert!(
        stone.is_some() ^ berry.is_some(),
        "ground pickup yields either Stone or Amarberry: {:?}",
        items_added.iter().map(|i| i.class_name.as_str()).collect::<Vec<_>>()
    );
    let primary = stone.or(berry).unwrap();
    assert!(
        (1..=2).contains(&primary.quantity),
        "ground pickup primary quantity is 1-2, got {}",
        primary.quantity
    );
    assert!(
        items_added
            .iter()
            .any(|i| i.class_name == "PrimalItemResource_Fibers_C"),
        "ground pickup also yields Fibers"
    );
    let p = &gp.players[&1];
    assert!(p.status.current_values[Stat::Stamina.index()] < stamina_before);
    assert!(p.status.experience_points > xp_before);
    assert!(p.inventory.total_weight() > weight_before);

    // Underwater: same grounded lookup is a no-op and adds nothing.
    let item_count_before = gp.players[&1].inventory.items.len();
    let weight_before = gp.players[&1].inventory.total_weight();
    {
        let p = gp.players.get_mut(&1).unwrap();
        p.movement.location.z = WATER_LEVEL_Z - 10.0;
    }
    assert!(
        matches!(gp.gather_foliage(&world, 1), MeleeHarvestOutcome::NoEffect),
        "underwater E gather must be a no-op, never ground pickup"
    );
    assert_eq!(
        gp.players[&1].inventory.items.len(),
        item_count_before,
        "underwater no-op adds no items"
    );
    assert_eq!(
        gp.players[&1].inventory.total_weight(),
        weight_before,
        "underwater no-op does not change carried weight"
    );
}

fn n(index: i32) -> NameRef {
    NameRef { index, instance: 0 }
}

fn prop_stream(props: &[(NameRef, NameRef, TaggedTag, Vec<u8>)], end: NameRef) -> Vec<u8> {
    let entries: Vec<ue_archive::tagged::Property> = props
        .iter()
        .map(|(name, ty, tag, value)| ue_archive::tagged::Property {
            name: *name,
            ty: *ty,
            size: value.len() as i32,
            index: 0,
            tag: *tag,
            value: value.clone(),
        })
        .collect();
    let mut w = Writer::default();
    ue_archive::tagged::write(&mut w, &entries, end);
    w.into_vec()
}

fn build_foliage_ism_package() -> Vec<u8> {
    // Names table
    let names: Vec<ArkStr> = [
        "/Script/CoreUObject",
        "Class",
        "Package",
        "/Script/Engine",
        "FoliageInstancedStaticMeshComponent",
        "InstancedFoliageActor",
        "SceneComponent",
        "StaticMesh",
        "/Game/PrimalEarth/Environment/WorldMeshes/Foliage/SM_PalmTree_01",
        "StaticMesh",
        "RootComponent",
        "RelativeLocation",
        "ObjectProperty",
        "StructProperty",
        "Vector",
        "None",
        "InstancedFoliageActor_0",
        "DefaultSceneRoot",
        "FoliageISM_0",
    ]
    .into_iter()
    .map(ArkStr::new)
    .collect::<Vec<_>>();
    let imports = vec![
        Import {
            class_package: n(0),
            class_name: n(1),
            outer: 0,
            object_name: n(4),
        },
        Import {
            class_package: n(0),
            class_name: n(1),
            outer: 0,
            object_name: n(5),
        },
        Import {
            class_package: n(0),
            class_name: n(1),
            outer: 0,
            object_name: n(6),
        },
        Import {
            class_package: n(3),
            class_name: n(7),
            outer: 0,
            object_name: n(8),
        },
    ];

    let mut root_prop_value = Vec::new();
    root_prop_value.extend_from_slice(&2i32.to_le_bytes()); // export 2 = root SceneComponent
    let actor_body = {
        let mut b = prop_stream(
            &[(
                n(10), // RootComponent
                n(12), // ObjectProperty
                TaggedTag::None,
                root_prop_value,
            )],
            n(15),
        );
        b.extend_from_slice(&0u32.to_le_bytes()); // object GUID flag
        b
    };

    let mut rel_loc_value = Vec::new();
    rel_loc_value.extend_from_slice(&1234.5f32.to_le_bytes());
    rel_loc_value.extend_from_slice(&256735.7f32.to_le_bytes());
    rel_loc_value.extend_from_slice(&(-10965.9f32).to_le_bytes());
    let root_body = {
        let mut b = prop_stream(
            &[(
                n(11), // RelativeLocation
                n(13), // StructProperty
                TaggedTag::Struct(n(14)),
                rel_loc_value,
            )],
            n(15),
        );
        b.extend_from_slice(&0u32.to_le_bytes());
        b
    };

    let mut mesh_value = Vec::new();
    mesh_value.extend_from_slice(&(-4i32).to_le_bytes()); // import 4 (1-based) = -4
    let mut native = Vec::new();
    native.extend_from_slice(&42i32.to_le_bytes()); // subclass field, neither 0 nor 80
    native.extend_from_slice(&[0u8; 20]);
    native.extend_from_slice(&80i32.to_le_bytes()); // PerInstanceSMData elem_size
    native.extend_from_slice(&1i32.to_le_bytes()); // count
    let mut matrix = [0.0f32; 16];
    matrix[0] = 1.0;
    matrix[5] = 1.0;
    matrix[10] = 1.0;
    matrix[15] = 1.0;
    matrix[12] = 100.0;
    matrix[13] = 200.0;
    matrix[14] = 300.0;
    for f in matrix {
        native.extend_from_slice(&f.to_le_bytes());
    }
    native.extend_from_slice(&[0u8; 16]); // LightmapUVBias + ShadowmapUVBias
    let ism_body = {
        let mut b = prop_stream(
            &[(
                n(9),  // StaticMesh
                n(12), // ObjectProperty
                TaggedTag::None,
                mesh_value,
            )],
            n(15),
        );
        b.extend_from_slice(&0u32.to_le_bytes());
        b.extend_from_slice(&native);
        b
    };

    let bodies = [actor_body, root_body, ism_body];
    let mut exports: Vec<Export> = vec![
        Export {
            class: -2, // InstancedFoliageActor
            super_index: 0,
            outer: 0,
            object_name: n(16),
            object_flags: 0,
            serial_size: 0,
            serial_offset: 0,
            forced_export: 0,
            not_for_client: 0,
            not_for_server: 0,
            package_guid: [0; 16],
            package_flags: 0,
            not_for_editor_game: 0,
        },
        Export {
            class: -3, // SceneComponent
            super_index: 0,
            outer: 1, // child of actor export 1
            object_name: n(17),
            object_flags: 0,
            serial_size: 0,
            serial_offset: 0,
            forced_export: 0,
            not_for_client: 0,
            not_for_server: 0,
            package_guid: [0; 16],
            package_flags: 0,
            not_for_editor_game: 0,
        },
        Export {
            class: -1, // FoliageInstancedStaticMeshComponent
            super_index: 0,
            outer: 1,
            object_name: n(18),
            object_flags: 0,
            serial_size: 0,
            serial_offset: 0,
            forced_export: 0,
            not_for_client: 0,
            not_for_server: 0,
            package_guid: [0; 16],
            package_flags: 0,
            not_for_editor_game: 0,
        },
    ];
    for (e, body) in exports.iter_mut().zip(&bodies) {
        e.serial_size = body.len() as i64;
    }

    let mut summary = Summary {
        legacy_file_version: -3,
        legacy_ue3_version: Some(864),
        file_version_ue4: 405,
        file_version_licensee_ue4: 10,
        custom_versions: vec![],
        total_header_size: 0,
        folder_name: ArkStr::new("None"),
        package_flags: 0x8000_0000,
        name_count: names.len() as i32,
        name_offset: 0,
        export_count: exports.len() as i32,
        export_offset: 0,
        import_count: imports.len() as i32,
        import_offset: 0,
        depends_offset: 0,
        string_asset_refs: Some((1, 0)),
        thumbnail_table_offset: 0,
        guid: [7; 16],
        generations: vec![(exports.len() as i32, names.len() as i32)],
        engine_version: EngineVersion {
            major: 0,
            minor: 0,
            patch: 0,
            changelist: 0,
            branch: ArkStr::Empty,
        },
        compression_flags: 0,
        compressed_chunks: vec![],
        package_source: 0x1221,
        package_id: Some(0x1234),
        additional_packages_to_cook: vec![],
        texture_allocations: Some(0),
        asset_registry_data_offset: Some(0),
        bulk_data_start_offset: Some(0),
        world_tile_info_data_offset: Some(0),
        chunk_ids: ChunkIds::Array(vec![]),
    };
    let regions = [
        Region::Summary,
        Region::Names,
        Region::Imports,
        Region::Exports,
        Region::Depends,
        Region::StringAssetRefs,
        Region::AssetRegistry,
    ];
    let mut pkg = Package {
        summary: summary.clone(),
        names,
        imports,
        exports: exports.clone(),
        depends: vec![vec![-1]; bodies.len()],
        string_asset_refs: vec![ArkStr::new("/Game/PrimalEarth/UI/Icons/HUD")],
        asset_registry: vec![],
        world_tile: None,
        regions: regions.iter().map(|r| (0, 0, r.clone())).collect(),
    };
    let size = |p: &Package, i: usize| {
        let one = Package {
            regions: vec![(0, 0, p.regions[i].2.clone())],
            ..p.clone()
        };
        one.write_header().len()
    };
    let mut at = 0;
    let mut starts = vec![];
    for i in 0..regions.len() {
        starts.push(at);
        at += size(&pkg, i);
    }
    summary.name_offset = starts[1] as i32;
    summary.import_offset = starts[2] as i32;
    summary.export_offset = starts[3] as i32;
    summary.depends_offset = starts[4] as i32;
    summary.string_asset_refs = Some((1, starts[5] as i32));
    summary.asset_registry_data_offset = Some(starts[6] as i32);
    summary.total_header_size = at as i32;
    let mut data_at = at as i64;
    for (e, body) in exports.iter_mut().zip(&bodies) {
        e.serial_offset = data_at;
        data_at += body.len() as i64;
    }
    summary.bulk_data_start_offset = Some(data_at);
    pkg.summary = summary;
    pkg.exports = exports;
    let mut bytes = pkg.write_header();
    for body in &bodies {
        bytes.extend_from_slice(body);
    }
    bytes.extend_from_slice(&ark_package::summary::PACKAGE_FILE_TAG.to_le_bytes());
    bytes
}

#[test]
fn foliage_instanced_static_mesh_component_decodes_instances_and_outer_actor_transform() {
    let bytes = build_foliage_ism_package();
    let col = ark_physics::package::extract_package_collision(&bytes)
        .expect("extract FoliageInstancedStaticMeshComponent package");
    assert_eq!(
        col.instanced_meshes.len(),
        1,
        "FoliageInstancedStaticMeshComponent must be decoded: {col:?}"
    );
    let group = &col.instanced_meshes[0];
    assert_eq!(group.export_name, "FoliageISM_0");
    assert!(
        group
            .mesh_path
            .contains("SM_PalmTree_01"),
        "mesh path: {}",
        group.mesh_path
    );
    assert!(
        (group.component_transform.translation.x - 1234.5).abs() < 1e-3
            && (group.component_transform.translation.y - 256735.7).abs() < 1e-3
            && (group.component_transform.translation.z + 10965.9).abs() < 1e-3,
        "component transform must inherit outer actor root placement, got {:?}",
        group.component_transform.translation
    );
    assert_eq!(group.instances.len(), 1, "scan must find PerInstanceSMData header");
    let inst = &group.instances[0].translation;
    assert!(
        (inst.x - 100.0).abs() < 1e-3
            && (inst.y - 200.0).abs() < 1e-3
            && (inst.z - 300.0).abs() < 1e-3,
        "instance matrix translation decoded, got {inst:?}"
    );
}

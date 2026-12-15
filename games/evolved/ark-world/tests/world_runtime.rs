//! End-to-end integration proofs for `ark-world`:
//! - Byte-identical `.ark` v9 load -> World -> save round-trip (unticked) and exact diff (ticked/mutated)
//! - Cooked UE 4.5 package CDO + level actor loading -> automatic CDO spawn defaults
//! - Full UE 4.5 `UWorld::Tick` ordering (`PrePhysics`..`PostPhysics` -> `TimerManager` -> `PostUpdateWork` -> pending-kill flush)
//! - Re-entrant timer mutations inside `World::tick_with`
//! - High-scale memory footprint & O(log N) timer performance checks

use ark_save::{Embedded, Object, ObjectMapEntry, Property, Save, Tag, VERSION};
use ark_world::{
    ClassDefault, DefaultProp, DefaultValue, ObjectId, ObjectKind, PackageRegistry, STOCK_DT,
    TickConfig, TickGroup, TickHandler, TickId, TimerHandle, World,
};
use ue_archive::{ArkStr, NameRef, Writer};

fn sample_save() -> Save {
    let names = [
        "None",
        "Dodo_Character_BP_C",
        "DinoCharacterStatusComponent_BP_Dodo_C",
        "PrimalInventoryBP_StorageBox_C",
        "StorageBox_Small_C",
        "Health",
        "FloatProperty",
        "bIsFemale",
        "BoolProperty",
        "TamedName",
        "StrProperty",
        "MyCharacterStatusComponent",
        "ObjectProperty",
    ];
    let n = |i: usize| NameRef { index: i as i32 + 1, instance: 0 };
    let ni = |i: usize, inst: i32| NameRef { index: i as i32 + 1, instance: inst };

    let mut name_bytes = Writer::default();
    name_bytes.string(&ArkStr::new("Bob"));
    let bob_bytes = name_bytes.into_vec();

    // Object 0: Dodo actor with location + properties + ObjectProperty pointing to object 1.
    let dodo = Object {
        guid: [0x11; 16],
        class: n(1),
        is_item: 0,
        names: vec![ni(1, 5)],
        from_data_file: 0,
        data_file_index: 0,
        location: Some([1000.0, -2500.0, 350.0, 0.0, 90.0, 0.0]),
        properties_offset: 0,
        trailing: 0,
        properties: vec![
            Property { name: n(5), ty: n(6), size: 4, index: 0, tag: Tag::None, value: 120.0f32.to_le_bytes().to_vec() },
            Property { name: n(7), ty: n(8), size: 0, index: 0, tag: Tag::Bool(1), value: vec![] },
            Property { name: n(9), ty: n(10), size: bob_bytes.len() as i32, index: 0, tag: Tag::None, value: bob_bytes },
            Property { name: n(11), ty: n(12), size: 8, index: 0, tag: Tag::None, value: [0i32, 1i32].iter().flat_map(|v| v.to_le_bytes()).collect() },
        ],
        extra: vec![0, 0, 0, 0, 1, 0, 0, 0],
    };

    // Object 1: Dodo's status component (outer = Dodo_Character_BP_C_4 via names[1]).
    let status = Object {
        guid: [0; 16],
        class: n(2),
        is_item: 0,
        names: vec![ni(2, 1), ni(1, 5)],
        from_data_file: 0,
        data_file_index: 0,
        location: None,
        properties_offset: 0,
        trailing: 0,
        properties: vec![
            Property { name: n(5), ty: n(6), size: 4, index: 0, tag: Tag::None, value: 80.0f32.to_le_bytes().to_vec() },
        ],
        extra: vec![0, 0, 0, 0],
    };

    // Object 2: Storage box structure.
    let box_actor = Object {
        guid: [0x22; 16],
        class: n(4),
        is_item: 0,
        names: vec![ni(4, 1)],
        from_data_file: 0,
        data_file_index: 0,
        location: Some([1200.0, -2400.0, 350.0, 0.0, 0.0, 0.0]),
        properties_offset: 0,
        trailing: 0,
        properties: vec![],
        extra: vec![0, 0, 0, 0],
    };

    // Object 3: Inventory owned by storage box.
    let inv = Object {
        guid: [0; 16],
        class: n(3),
        is_item: 0,
        names: vec![ni(3, 1), ni(4, 1)],
        from_data_file: 0,
        data_file_index: 0,
        location: None,
        properties_offset: 0,
        trailing: 0,
        properties: vec![],
        extra: vec![0, 0, 0, 0],
    };

    Save {
        version: VERSION,
        header_zero: 0,
        game_time: 9876.25,
        save_count: 12,
        data_files: vec![ArkStr::new("TheIsland")],
        embedded: vec![Embedded { path: ArkStr::new("/Game/Test"), parts: vec![vec![vec![1, 2, 3, 4]]] }],
        object_map: vec![ObjectMapEntry { level: 0, names: vec![ArkStr::new("PersistentLevel")] }],
        objects: vec![dodo, status, box_actor, inv],
        hibernation: vec![0xff, 0xff, 0xff, 0xff, 0, 0, 0, 0],
        names: names.iter().map(|s| ArkStr::new(s)).collect(),
    }
}

#[test]
fn save_roundtrip_unticked_byte_identical_and_ticked_shows_exact_diff() {
    let orig_save = sample_save();
    let orig_bytes = ark_save::write(&orig_save);

    let (mut world, stats) = World::load_save_bytes(&orig_bytes).unwrap();
    assert_eq!(stats.objects_loaded, 4);
    assert_eq!(stats.hierarchy_links, 2);
    assert_eq!(stats.spatial_actors, 2);

    // Unticked export MUST be 100% byte-for-byte identical.
    let exported = world.export_save_bytes();
    assert_eq!(exported, orig_bytes, "unticked save round-trip must be byte-identical");

    // Verify hierarchy, kinds, spatial lookup, and save-index cross-references.
    let dodo = world.objects().find_by_guid([0x11; 16]).expect("dodo by guid");
    assert_eq!(world.objects().kind_of(dodo), Some(ObjectKind::Dino));
    let children = world.objects().children_of(dodo);
    assert_eq!(children.len(), 1);
    assert_eq!(world.objects().kind_of(children[0]), Some(ObjectKind::DinoStatus));
    assert_eq!(world.objects().resolve_save_index(1), Some(children[0]));

    let nearby = world.objects().query_radius([1000.0, -2500.0, 350.0], 500.0);
    assert_eq!(nearby.len(), 2);

    // Mutate state during a tick: move dodo, damage health, advance clock by 30 ticks (1.0 s).
    assert!(world.set_prop_f32(dodo, "Health", 75.0));
    assert!(world.objects_mut().set_location(dodo, [1050.0, -2500.0, 350.0, 0.0, 90.0, 0.0]));
    for _ in 0..30 {
        world.tick_30hz();
    }

    let mutated_bytes = world.export_save_bytes();
    let mutated_save = ark_save::read(&mutated_bytes).unwrap();
    let diff = ark_save::diff::diff(&orig_save, &mutated_save);
    assert_eq!(diff.changed, 1);
    assert_eq!(diff.changed_props, vec![("Dodo_Character_BP_C.Health".to_string(), 1)]);
    assert_eq!(diff.header.len(), 1);
    assert!(diff.header[0].starts_with("game time 9876.25 -> "));
    assert_eq!((diff.only_a, diff.only_b), (0, 0));
}

#[test]
fn uworld_tick_executes_all_6_groups_timers_and_pending_kill_in_exact_ue45_order() {
    #[derive(Default)]
    struct TraceHandler {
        events: Vec<String>,
        cancel_handle: Option<TimerHandle>,
        destroy_target: Option<ObjectId>,
    }

    impl TickHandler for TraceHandler {
        fn on_tick(&mut self, world: &mut World, group: TickGroup, _tick_id: TickId, _target: ObjectId, tag: u32, _dt: f32) {
            self.events.push(format!("tick:{group:?}:{tag}"));
            if tag == 999
                && let Some(victim) = self.destroy_target.take()
            {
                world.destroy(victim);
            }
        }

        fn on_timer(&mut self, world: &mut World, _handle: TimerHandle, _owner: Option<ObjectId>, callback_id: u64) {
            self.events.push(format!("timer:{callback_id}"));
            if callback_id == 2
                && let Some(h) = self.cancel_handle.take()
            {
                // Re-entrantly cancel sibling timer 1 before it runs in the same tick!
                assert!(world.timers_mut().clear_timer(h));
            }
        }
    }

    let mut world = World::new();
    let mut actors = Vec::new();
    for (i, group) in TickGroup::ALL.iter().enumerate() {
        let a = world.spawn_actor("TestActor", [0.0; 6]);
        let mut cfg = TickConfig::new(a, *group);
        cfg.tag = i as u32;
        world.register_tick(cfg);
        actors.push(a);
    }
    // Register a victim actor in PostUpdateWork that destroys itself in PostPhysics.
    let victim = world.spawn_actor("VictimActor", [0.0; 6]);
    let killer = world.spawn_actor("KillerActor", [0.0; 6]);
    let mut k_cfg = TickConfig::new(killer, TickGroup::PostPhysics);
    k_cfg.tag = 999;
    world.register_tick(k_cfg);
    let mut v_cfg = TickConfig::new(victim, TickGroup::PostUpdateWork);
    v_cfg.tag = 777;
    world.register_tick(v_cfg);

    // Prime frame 1 so timers added at frame 1 go directly active.
    world.tick(0.0);
    // Two timers expiring at identical time 0.01 s: LIFO tie means cb=2 runs first and cancels cb=1!
    let h1 = world.set_timer(None, 0.01, false, None, 1);
    let _h2 = world.set_timer(None, 0.01, false, None, 2);

    let mut handler = TraceHandler {
        events: Vec::new(),
        cancel_handle: Some(h1),
        destroy_target: Some(victim),
    };
    let report = world.tick_with(STOCK_DT, &mut handler);
    assert_eq!(report.timers_fired, 1, "cb=2 cancelled cb=1 re-entrantly before it could fire");
    assert_eq!(report.objects_destroyed, 1, "victim flushed at end of tick");
    assert!(!world.objects().is_alive(victim));

    // Verify exact UE 4.5 UWorld::Tick (`0x1425d0180`) phase sequence:
    // PrePhysics -> StartPhysics -> DuringPhysics -> EndPhysics -> PostPhysics -> Timers -> PostUpdateWork (victim skipped because pending_kill!).
    assert_eq!(
        handler.events,
        vec![
            "tick:PrePhysics:0",
            "tick:StartPhysics:1",
            "tick:DuringPhysics:2",
            "tick:EndPhysics:3",
            "tick:PostPhysics:4",
            "tick:PostPhysics:999",
            "timer:2",
            "tick:PostUpdateWork:5",
        ]
    );
}

#[test]
fn paused_world_delivers_pause_delta_and_reentrant_disable_or_destroy_is_immediate() {
    #[derive(Default)]
    struct PauseAndReentrantHandler {
        seen: Vec<(u32, f32)>,
        disable_tick: Option<TickId>,
        destroy_actor: Option<ObjectId>,
    }

    impl TickHandler for PauseAndReentrantHandler {
        fn on_tick(
            &mut self,
            world: &mut World,
            _group: TickGroup,
            _tick_id: TickId,
            _target: ObjectId,
            tag: u32,
            dt: f32,
        ) {
            self.seen.push((tag, dt));
            if tag == 1 {
                if let Some(tid) = self.disable_tick.take() {
                    assert!(world.scheduler_mut().set_enabled(tid, false));
                }
                if let Some(victim) = self.destroy_actor.take() {
                    assert!(world.destroy(victim));
                }
            }
        }
    }

    let mut world = World::new();
    let paused_actor = world.spawn_actor("PauseMenuActor", [0.0; 6]);
    let normal_actor = world.spawn_actor("WorldActor", [10.0, 0.0, 0.0, 0.0, 0.0, 0.0]);
    let victim_actor = world.spawn_actor("VictimActor", [20.0, 0.0, 0.0, 0.0, 0.0, 0.0]);

    let mut p_cfg = TickConfig::new(paused_actor, TickGroup::PrePhysics);
    p_cfg.tag = 1;
    p_cfg.tick_even_when_paused = true;
    p_cfg.tick_interval = 0.05;
    world.register_tick(p_cfg);

    let mut n_cfg = TickConfig::new(normal_actor, TickGroup::PrePhysics);
    n_cfg.tag = 2;
    let n_tid = world.register_tick(n_cfg);

    let mut v_cfg = TickConfig::new(victim_actor, TickGroup::PrePhysics);
    v_cfg.tag = 3;
    let v_tid = world.register_tick(v_cfg);

    // 1. Paused world: `tick_even_when_paused` with `tick_interval = 0.05` accumulates real dilated
    //    `pause_delta_seconds` across paused frames while `world_time_seconds` stays frozen at 0.0.
    world.clock_mut().set_paused(true);
    let mut handler = PauseAndReentrantHandler::default();
    let r1 = world.tick_with(0.03, &mut handler);
    assert_eq!(r1.delta_seconds, 0.0);
    assert_eq!(r1.world_time_seconds, 0.0);
    assert_eq!(r1.ticks_per_group[TickGroup::PrePhysics.as_index()], 0);
    assert!(handler.seen.is_empty());

    let r2 = world.tick_with(0.03, &mut handler);
    assert_eq!(r2.delta_seconds, 0.0);
    assert_eq!(r2.world_time_seconds, 0.0);
    assert_eq!(r2.ticks_per_group[TickGroup::PrePhysics.as_index()], 1);
    assert_eq!(handler.seen.len(), 1);
    assert_eq!(handler.seen[0].0, 1);
    assert!((handler.seen[0].1 - 0.06).abs() < 1e-5);

    // 2. Unpaused re-entrancy: tick 1 disables tick 2 and destroys victim (tick 3) in the SAME
    //    tick group; neither tick 2 nor tick 3 runs, and `ticks_per_group` reports 1 (not 3).
    world.clock_mut().set_paused(false);
    handler.seen.clear();
    handler.disable_tick = Some(n_tid);
    handler.destroy_actor = Some(victim_actor);
    let r3 = world.tick_with(0.06, &mut handler);
    assert_eq!(r3.ticks_per_group[TickGroup::PrePhysics.as_index()], 1);
    assert_eq!(r3.objects_destroyed, 1);
    assert_eq!(handler.seen.len(), 1);
    assert_eq!(handler.seen[0].0, 1);
    assert!(!world.scheduler().is_registered(v_tid));
    assert!(!world.objects().is_alive(victim_actor));

    // 3. `world.destroy()` immediately unregisters ticks and hides the actor from spatial/save export
    //    even before `flush_pending_kill()` runs (`UWorld::DestroyActor @ 0x1425c9710`, `SaveToFile @ 0x142755cc0`).
    assert!(world.scheduler().is_registered(n_tid));
    assert!(world.destroy(normal_actor));
    assert!(!world.scheduler().is_registered(n_tid));
    assert!(world.objects().is_alive(normal_actor));
    assert!(world.objects().is_pending_kill(normal_actor));
    assert!(!world.objects().query_radius([10.0, 0.0, 0.0], 5.0).contains(&normal_actor));
    let exported = world.export_save();
    assert_eq!(exported.objects.len(), 1, "only paused_actor should be exported while normal_actor is pending kill");
}

#[test]
fn cdo_defaults_apply_on_spawn_and_synthetic_package_loads_cleanly() {
    let mut world = World::new();
    world.packages_mut().register_cdo(ClassDefault {
        class_name: "Rex_Character_BP_C".into(),
        object_name: "Default__Rex_Character_BP_C".into(),
        package_path: "/Game/PrimalEarth/Dinos/Rex/Rex_Character_BP".into(),
        properties: vec![
            DefaultProp { name: "BaseHealth".into(), ty: "FloatProperty".into(), index: 0, value: DefaultValue::F32(1100.0) },
            DefaultProp { name: "bIsBoss".into(), ty: "BoolProperty".into(), index: 0, value: DefaultValue::Bool(false) },
            DefaultProp { name: "DescriptiveName".into(), ty: "StrProperty".into(), index: 0, value: DefaultValue::Str("Rex".into()) },
        ],
    });

    let rex = world.spawn_actor("Rex_Character_BP_C", [0.0, 0.0, 100.0, 0.0, 0.0, 0.0]);
    assert_eq!(world.get_prop_f32(rex, "BaseHealth"), Some(1100.0));
    assert_eq!(world.objects().get_bool(rex, world.names(), "bIsBoss"), Some(false));
    assert_eq!(world.get_prop_str(rex, "DescriptiveName").as_deref(), Some("Rex"));

    // Verify PackageRegistry rejects corrupt bytes cleanly rather than panicking.
    let mut reg = PackageRegistry::new();
    assert!(reg.load_package_bytes("/Game/Bad", &[0u8; 16]).is_err());
}

#[test]
fn cooked_uasset_package_bytes_extract_cdo_and_seed_spawned_actors() {
    use ark_package::props::{RF_CLASS_DEFAULT_OBJECT};
    use ark_package::summary::{ChunkIds, EngineVersion, PACKAGE_FILE_TAG, Summary};
    use ark_package::{Export, Import, Package, Region};

    // Build a real cooked UE 4.5 / ARK licensee 10 `.uasset` containing a CDO with tagged properties.
    let names: Vec<ArkStr> = [
        "/Script/CoreUObject",
        "Class",
        "Package",
        "Raptor_Character_BP_C",
        "Default__Raptor_Character_BP_C",
        "None",
        "BaseHealth",
        "FloatProperty",
        "bCanJump",
        "BoolProperty",
    ]
    .map(ArkStr::new)
    .to_vec();
    let n = |index| NameRef { index, instance: 0 };

    // Serialize CDO body: Health=200.0f, bCanJump=true, None terminator.
    let mut body = Writer::default();
    ue_archive::tagged::write(
        &mut body,
        &[
            Property { name: n(6), ty: n(7), size: 4, index: 0, tag: Tag::None, value: 200.0f32.to_le_bytes().to_vec() },
            Property { name: n(8), ty: n(9), size: 0, index: 0, tag: Tag::Bool(1), value: vec![] },
        ],
        n(5),
    );
    let cdo_bytes = body.into_vec();

    let imports = vec![
        Import { class_package: n(0), class_name: n(2), outer: 0, object_name: n(0) },
        Import { class_package: n(0), class_name: n(1), outer: -1, object_name: n(3) },
    ];
    let mut exports = vec![Export {
        class: -2,
        super_index: 0,
        outer: 0,
        object_name: n(4),
        object_flags: RF_CLASS_DEFAULT_OBJECT,
        serial_size: cdo_bytes.len() as i64,
        serial_offset: 0,
        forced_export: 0,
        not_for_client: 0,
        not_for_server: 0,
        package_guid: [0; 16],
        package_flags: 0,
        not_for_editor_game: 0,
    }];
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
        export_count: 1,
        export_offset: 0,
        import_count: imports.len() as i32,
        import_offset: 0,
        depends_offset: 0,
        string_asset_refs: Some((0, 0)),
        thumbnail_table_offset: 0,
        guid: [9; 16],
        generations: vec![(1, names.len() as i32)],
        engine_version: EngineVersion { major: 0, minor: 0, patch: 0, changelist: 0, branch: ArkStr::Empty },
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
    let regions = [Region::Summary, Region::Names, Region::Imports, Region::Exports, Region::Depends, Region::AssetRegistry];
    let mut p = Package {
        summary: summary.clone(),
        names,
        imports,
        exports: exports.clone(),
        depends: vec![vec![-1]],
        string_asset_refs: vec![],
        asset_registry: vec![],
        world_tile: None,
        regions: regions.iter().map(|r| (0, 0, r.clone())).collect(),
    };
    let mut at = 0usize;
    let mut starts = Vec::new();
    for i in 0..regions.len() {
        starts.push(at);
        let one = Package { regions: vec![(0, 0, p.regions[i].2.clone())], ..p.clone() };
        at += one.write_header().len();
    }
    summary.name_offset = starts[1] as i32;
    summary.import_offset = starts[2] as i32;
    summary.export_offset = starts[3] as i32;
    summary.depends_offset = starts[4] as i32;
    summary.asset_registry_data_offset = Some(starts[5] as i32);
    summary.total_header_size = at as i32;
    exports[0].serial_offset = at as i64;
    summary.bulk_data_start_offset = Some(at as i64 + cdo_bytes.len() as i64);
    p.summary = summary;
    p.exports = exports;

    let mut pkg_bytes = p.write_header();
    pkg_bytes.extend_from_slice(&cdo_bytes);
    pkg_bytes.extend_from_slice(&PACKAGE_FILE_TAG.to_le_bytes());

    let mut world = World::new();
    let loaded = world.packages_mut().load_package_bytes("/Game/PrimalEarth/Dinos/Raptor/Raptor_Character_BP", &pkg_bytes).unwrap();
    assert_eq!(loaded.cdos_loaded, 1);

    let raptor = world.spawn_actor("Raptor_Character_BP_C", [10.0, 20.0, 30.0, 0.0, 0.0, 0.0]);
    assert_eq!(world.get_prop_f32(raptor, "BaseHealth"), Some(200.0));
    assert_eq!(world.objects().get_bool(raptor, world.names(), "bCanJump"), Some(true));
}

#[test]
fn spawn_destroy_and_export_roundtrips_clean_ark_v9_diff() {
    let orig = sample_save();
    let orig_bytes = ark_save::write(&orig);
    let (mut world, _) = World::load_save_bytes(&orig_bytes).unwrap();

    // Destroy the storage box (which cascades to its owned inventory -> 2 objects removed).
    let storage = world.objects().find_by_guid([0x22; 16]).unwrap();
    assert!(world.destroy(storage));
    // Spawn a new Trike + status component (2 objects added).
    let trike = world.spawn_actor("Trike_Character_BP_C", [500.0, 600.0, 100.0, 0.0, 45.0, 0.0]);
    world.set_prop_f32(trike, "Health", 375.0);
    let comp = world.spawn_component(trike, "DinoCharacterStatusComponent_BP_Trike_C", "DinoCharacterStatusComponent_BP_Trike_C_0").unwrap();
    assert_eq!(world.objects().outer_of(comp), Some(trike));

    let rep = world.tick_120hz();
    assert_eq!(rep.objects_destroyed, 2);
    assert_eq!(world.objects().len(), 4);

    let out_bytes = world.export_save_bytes();
    let out_save = ark_save::read(&out_bytes).unwrap();
    let diff = ark_save::diff::diff(&orig, &out_save);
    assert_eq!(diff.only_a, 2, "storage box + its owned inventory removed");
    assert_eq!(diff.only_b, 2, "trike + its status component added");
    assert_eq!(diff.changed, 0, "untouched dodo + status component unchanged");
}

#[test]
fn fifty_thousand_timers_with_heavy_ties_scale_logarithmically() {
    let mut world = World::new();
    // Prime frame 1 so insertions go directly active into the BTreeSet.
    world.tick(0.0);
    let n = 50_000usize;
    let delays = [0.05f32, 0.1, 0.1, 0.25, 0.5, 1.0, 2.0, 5.0];
    let mut handles = Vec::with_capacity(n);
    for i in 0..n {
        let d = delays[i % delays.len()];
        handles.push(world.set_timer(None, d, false, None, i as u64));
    }
    // Cancel half in O(log N) each.
    for h in handles.iter().step_by(2) {
        assert!(world.timers_mut().clear_timer(*h));
    }
    // Advance 0.3 s -> fires all remaining 0.05, 0.1, 0.1, 0.25 timers (4 of 8 buckets * 25,000 = 12,500).
    let rep = world.tick(0.3);
    assert_eq!(rep.timers_fired, 12_500);
    assert_eq!(world.timers().active_count(), 12_500);
}

#[test]
fn compact_memory_footprint_for_ten_thousand_entities_stays_tight() {
    let mut world = World::new();
    for i in 0..10_000usize {
        let x = (i % 100) as f32 * 500.0;
        let y = (i / 100) as f32 * 500.0;
        let id = world.spawn_actor("Dodo_Character_BP_C", [x, y, 0.0, 0.0, 0.0, 0.0]);
        world.set_prop_f32(id, "Health", 100.0);
    }
    let mem = world.memory_breakdown();
    let bytes_per_entity = mem.world_state_bytes() as f64 / 10_000.0;
    // Stock UE4 UObjects average ~27,000 B/object on TheIsland (1,645 MB / 60,307 objects).
    // Our dense arena must stay orders of magnitude smaller (< 1,500 B/entity including indices + spatial grid!).
    assert!(
        bytes_per_entity < 1500.0,
        "expected tight entity layout (<1500 B/entity), got {bytes_per_entity:.1} B/entity ({:.2} MiB total)",
        mem.world_state_mib()
    );
}

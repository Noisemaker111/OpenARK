    use super::*;

    fn active_actor_count(world: &World) -> usize {
        world.objects().iter_ids().filter(|&id| world.objects().is_active(id)).count()
    }

    /// Stage 147-B: transient crates never hydrate as permanent structures,
    /// and a destroyed mapped structure is dropped by flush — never
    /// resurrected — across repeated hydrate/flush cycles (the
    /// `970 -> 1091 -> ... -> 1299` handover creep). A truly newly placed
    /// (unmapped) structure still spawns exactly once.
    #[test]
    fn crates_never_hydrate_and_destroyed_structures_never_resurrect_on_flush() {
        // Classifier-level guard.
        assert!(!is_structure_class("supplycrate_level03_c"));
        assert!(!is_structure_class("artifactcrate_1_c"));
        assert!(!is_structure_class("orbitalcrate_c"));
        assert!(is_structure_class("floor_wood_c"), "real structures still classify");

        let mut world = World::new();
        let foundation = world.spawn_actor("Floor_Wood_C", [0.0, 0.0, 100.0, 0.0, 0.0, 0.0]);
        let supply = world.spawn_actor("SupplyCrate_Level03_C", [1_000.0, 0.0, 100.0, 0.0, 0.0, 0.0]);
        let artifact = world.spawn_actor("ArtifactCrate_1_C", [2_000.0, 0.0, 100.0, 0.0, 0.0, 0.0]);
        // Crates classify as Structure kind in the store; hydration must
        // still skip them (managed by GameplayWorld's crate volumes).
        assert_eq!(world.objects().kind_of(supply), Some(ObjectKind::Structure));
        assert_eq!(world.objects().kind_of(artifact), Some(ObjectKind::Structure));

        let empty_profiles: HashMap<String, ArkProfile> = HashMap::new();
        let empty_tribes: HashMap<i32, ArkTribe> = HashMap::new();
        let mut live = LiveDispatchers::new();
        let report = hydrate_live_dispatchers_from_world(
            &world,
            &empty_profiles,
            &empty_tribes,
            &TribeRegistry::new(),
            &mut live,
        );
        assert_eq!(report.structures, 1, "only the foundation hydrates as a permanent structure");
        assert_eq!(live.structure_world.structures.len(), 1);
        let foundation_sid = *live
            .structure_world_ids
            .iter()
            .find(|(_, oid)| **oid == foundation)
            .expect("foundation mapped")
            .0;
        assert!(
            !live
                .structure_world
                .structures
                .values()
                .any(|s| crate::cdo_compiler::name_has_any_token(&s.class_name, &["supplycrate", "artifactcrate"])),
            "no crate may enter the permanent structure set"
        );

        // Destroy the mapped foundation outside the dispatcher (demolished /
        // decayed in-world), then flush twice: zero resurrection, the sid is
        // dropped from every live map, and the active world-object census is
        // strictly conserved (the two crates remain unmanaged world actors).
        assert!(world.destroy(foundation));
        world.flush_pending_kill();
        assert!(!world.objects().is_active(foundation));
        let census_after_destroy = active_actor_count(&world);

        let first = flush_live_mutations_to_world(&mut world, &mut live);
        assert_eq!(first.structures_spawned, 0, "inactive mapped oid must never respawn");
        assert!(!live.structure_world_ids.contains_key(&foundation_sid), "dropped mapping");
        assert!(!live.structure_world.structures.contains_key(&foundation_sid), "dropped live structure");
        assert_eq!(active_actor_count(&world), census_after_destroy, "flush 1 conserves the census");

        let second = flush_live_mutations_to_world(&mut world, &mut live);
        assert_eq!(second.structures_spawned, 0, "second flush must not resurrect the dropped sid either");
        assert_eq!(active_actor_count(&world), census_after_destroy, "flush 2 conserves the census");
        assert!(world.objects().is_active(supply) && world.objects().is_active(artifact));

        // A truly newly placed structure (no world mapping) still spawns
        // exactly once and is then mapped/tracked.
        let new_sid = 999_001u32;
        live.structure_world.structures.insert(
            new_sid,
            Structure::new(
                new_sid,
                "Campfire_C".to_string(),
                ark_gameplay::structures::StructureMaterial::Thatch,
                ark_gameplay::Vec3::new(500.0, 500.0, 100.0),
                7,
                0,
                100.0,
                false,
                0.0,
            ),
        );
        let third = flush_live_mutations_to_world(&mut world, &mut live);
        assert_eq!(third.structures_spawned, 1, "unmapped newly placed structure spawns once");
        let campfire_oid = live.structure_world_ids[&new_sid];
        assert!(world.objects().is_active(campfire_oid));
        let fourth = flush_live_mutations_to_world(&mut world, &mut live);
        assert_eq!(fourth.structures_spawned, 0, "mapped active structure never double-spawns");
        assert_eq!(live.structure_world_ids[&new_sid], campfire_oid);
    }

    #[test]
    fn overdue_survivor_stacks_settle_once_and_keep_their_fraction_on_rejoin() {
        let mut world = World::new();
        *world.clock_mut() = ark_world::WorldClock::from_save_game_time(10_000.0);
        let pawn = world.spawn_actor("PlayerPawnTest_Male_C", [0.0; 6]);
        assert!(world.set_prop_str(pawn, "OpenArkSteamId", "42"));
        let inv = world.spawn_actor("PrimalInventoryComponent", [0.0; 6]);
        assert!(world.objects_mut().set_outer(inv, pawn));
        let mut add = |class, qty, id| {
            let oid = world.spawn_actor(class, [0.0; 6]);
            assert!(set_obj_ref(&mut world, oid, "OwnerInventory", inv));
            set_item_net_id(&mut world, oid, id);
            set_u32(&mut world, oid, "ItemQuantity", qty);
            oid
        };
        let single = add("PrimalItemConsumable_CookedMeat_C", 1, 11);
        let stack = add("PrimalItemConsumable_RawMeat_C", 4, 12);
        let spoiled = add("PrimalItemConsumable_SpoiledMeat_C", 1, 13);
        set_i32(&mut world, single, "SlotIndex", 4);
        // Both deadlines are in the past. The second has missed one
        // full period plus half of another under the old multiplier.
        write_spoil_deadline(&mut world, single, 100.0, -10.0);
        write_spoil_deadline(&mut world, stack, 100.0, -150.0);
        let join = |world: &mut World| {
            let mut gp = GameplayWorld::new(ark_gameplay::ServerRules::default());
            gp.spawn_player_for_connection(world, 7, 42, "survivor".into(),
                NetworkGuid(71), NetworkGuid(72), [0.0; 3]);
            let p = &gp.players[&7];
            assert!(!p.hotbar_slots.contains_key(&11));
            assert_eq!(p.inventory.items.len(), 2);
            let raw = p.inventory.items.iter().find(|i| i.id == 12).unwrap();
            assert_eq!(raw.quantity, 2);
            assert_eq!(raw.remaining_spoil_time, 0.5 * p.inventory.item_spoiling_time(raw, gp.rules.global_spoiling_time_multiplier));
            assert_eq!(p.inventory.items.iter().find(|i| i.id == 13).unwrap().quantity, 4);
            gp
        };
        let mut gp = join(&mut world);
        assert_eq!(gp.items_spoiled, 3);
        gp.persist_player_to_world_and_profile(&mut world, 7, "TheIsland");
        assert!(!world.objects().is_active(single));
        assert_eq!(world.objects().get_u32(spoiled, world.names(), "ItemQuantity"), Some(4));
        assert_eq!(join(&mut world).items_spoiled, 0);
    }

    #[test]
    fn weapon_clip_delta_is_not_a_capacity_stat_or_an_inventory_quantity() {
        let mut world = World::new();
        let class = "PrimalItem_WeaponShotgun_C";
        let oid = world.spawn_actor(class, [0.0; 6]);
        assert!(set_u32(&mut world, oid, "WeaponClipAmmo", 5));
        let cdos = crate::cdo_compiler::CdoRegistry::new();
        let mut inv = FullInventory::new(10, 1000.0, ark_gameplay::inventory::ContainerSpoilPreset::PlayerOrGround);
        inv.inv.items.push(item_from_world(&world, oid, class, 42, &cdos));
        assert_eq!(inv.inv.items[0].weapon_clip_ammo, 5);
        assert_eq!(inv.inv.items[0].quantity, 1);
        let baseline = InventoryBaseline::capture(&inv);
        inv.inv.items[0].weapon_clip_ammo = 0;
        assert_ne!(baseline.items[&42], InventoryBaseline::capture(&inv).items[&42]);
        write_item_props(&mut world, oid, &inv.inv.items[0], None, false, None, false);
        assert_eq!(world.objects().get_u32(oid, world.names(), "WeaponClipAmmo"), Some(0));
    }

    #[test]
    fn saved_creation_time_is_preserved_hydration_to_writeback() {
        // Synthetic .ark item carrying CreationTime (stock compare
        // run-GyPPd6: the 2 shared consumables with a saved CreationTime
        // sent 743051.875 on the wire, i.e. this value PackTime-truncated).
        let mut world = World::new();
        let oid = world.spawn_actor("PrimalItemConsumable_RawMeat_C", [0.0; 6]);
        assert!(set_i32(&mut world, oid, "CustomItemID", 29));
        assert!(set_f64(&mut world, oid, "CreationTime", 743051.897020014));
        let cdos = crate::cdo_compiler::CdoRegistry::new();
        let item = item_from_world(&world, oid, "PrimalItemConsumable_RawMeat_C", 42, &cdos);
        assert_eq!(item.creation_time, Some(743051.897020014));

        // Delta-omitted in the save (stock default) hydrates as Some(0.0),
        // which the wire sender must send verbatim as 0.0.
        let oid2 = world.spawn_actor("PrimalItemArmor_ClothShirt_C", [0.0; 6]);
        let item2 = item_from_world(&world, oid2, "PrimalItemArmor_ClothShirt_C", 43, &cdos);
        assert_eq!(item2.creation_time, Some(0.0));

        // Write-back: non-zero creation times round-trip, zero stays omitted
        // exactly like a stock delta-save.
        let out = world.spawn_actor("PrimalItemConsumable_RawMeat_C", [0.0; 6]);
        write_item_props(&mut world, out, &item, None, false, None, false);
        assert_eq!(world.objects().get_i32(out, world.names(), "CustomItemID"), Some(29));
        assert_eq!(get_f64(&world, out, "CreationTime"), Some(743051.897020014));
        let out2 = world.spawn_actor("PrimalItemArmor_ClothShirt_C", [0.0; 6]);
        write_item_props(&mut world, out2, &item2, None, false, None, false);
        assert_eq!(get_f64(&world, out2, "CreationTime"), None);
    }

    #[test]
    fn creation_time_mutation_is_in_inventory_baseline() {
        let mut inv = FullInventory::new(10, 1000.0, ark_gameplay::inventory::ContainerSpoilPreset::PlayerOrGround);
        let mut item = PrimalItem::resource(7, "PrimalItemConsumable_RawMeat_C", 1, 100, 0.1);
        item.creation_time = Some(743051.897020014);
        inv.inv.items.push(item.clone());
        let before = InventoryBaseline::capture(&inv);
        inv.inv.items[0].creation_time = Some(743052.5);
        let after = InventoryBaseline::capture(&inv);
        assert_ne!(before.items[&7], after.items[&7], "creation-time change must flush");
        inv.inv.items[0].creation_time = item.creation_time;
        assert_eq!(before.items[&7], InventoryBaseline::capture(&inv).items[&7]);
    }

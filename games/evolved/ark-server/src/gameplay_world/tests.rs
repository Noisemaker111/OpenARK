    #[test]
    fn flyer_speed_leveling_uses_the_game_mode_setting() {
        for (config, expected) in [("", false), ("bAllowFlyerSpeedLeveling=True", true),
                                   ("bAllowFlyerSpeedLeveling=False", false)] {
            let game = format!("[/Script/ShooterGame.ShooterGameMode]\n{config}\n");
            let cfg = ServerConfig::from_ini_texts("", &game, None);
            assert_eq!(GameplayWorld::rules_from_config(&cfg).allow_flyer_speed_leveling, expected);
        }
    }

    #[test]
    fn saved_wear_uses_cooked_maximum_even_when_the_fallback_was_higher() {
        let mut armor = super::make_survival_item(42, "PrimalItemArmor_HideBoots_C", 1);
        armor.uses_durability = true;
        armor.durability = 100.0;
        super::apply_saved_wear(&mut armor, Some(0.5), 75.0);
        assert_eq!((armor.max_durability, armor.durability), (75.0, 37.5));
        super::apply_saved_wear(&mut armor, Some(0.0), 75.0);
        assert_eq!(armor.durability, 0.0);
    }

    use super::*;

    #[test]
    fn sleeping_survivor_retains_injuries_points_and_overloaded_weight_without_a_profile() {
        let mut world = World::new();
        let pawn = world.spawn_actor("PlayerPawnTest_Male_C", [0.0; 6]);
        let sid = world.spawn_component(pawn, "PlayerCharacterStatusComponent_BP_C", "PlayerCharacterStatus").unwrap();
        set_world_bool_prop(&mut world, pawn, "bIsSleeping", true);
        set_world_f32_prop(&mut world, sid, "CurrentStatusValues", 41.25);
        for (field, ty, index, value) in [
            ("NumberOfLevelUpPointsApplied", "ByteProperty", 0, vec![2]),
            ("CurrentStatusValues", "FloatProperty", 7, 151.5_f32.to_le_bytes().to_vec()),
            ("ReplicatedCurrentStatusValues", "FloatProperty", 5, 0_f32.to_le_bytes().to_vec()),
        ] {
            let name = world.names_mut().intern(field);
            let ty = world.names_mut().intern(ty);
            world.objects_mut().set_property(sid, TaggedProp {
                name, ty, index, size: value.len() as i32, tag: TaggedTag::None, value,
            });
        }
        let mut gp = GameplayWorld::new(ServerRules::default());
        gp.hydrate_from_world(&mut world, 15.0);
        let status = &gp.statuses[&pawn];
        assert_eq!(status.wild_points[0], 2);
        assert!(status.max_values[0] > 100.0);
        assert_eq!(status.current_values[0], 41.25);
        assert_eq!(status.current_values[1], status.max_values[1]);
        assert_eq!(status.current_values[5], 0.0);
        assert_eq!(status.current_values[7], 151.5);
        assert_eq!(status.max_values[7], 100.0);
    }

    #[test]
    fn hydrate_keeps_wild_team_ids_and_classifies_the_tribe_boundary() {
        let mut world = World::new();
        let mut actors = Vec::new();
        for raw in [0, 2, 5, 49_999, 50_000, 111_123] {
            let id = world.spawn_actor("Raptor_Character_BP_C", [0.0; 6]);
            set_world_u32_prop(&mut world, id, "TargetingTeam", raw);
            actors.push((id,raw));
        }
        let mut gp = GameplayWorld::new(ServerRules::default());
        gp.hydrate_from_world(&mut world,15.0);
        for (id,raw) in actors {
            let stub = &gp.dino_stubs[&id];
            assert_eq!(stub.team.raw_team_id(),raw);
            assert_eq!(stub.is_tamed,raw >= 50_000);
            assert_eq!(stub.is_land_walker, raw < 50_000);
        }
        // A fresh hydration must use changed species data, even with
        // the same name table, while team membership stays per actor.
        gp.stasis_range_multipliers.insert("raptor_character_bp_c".into(), 2.0);
        gp.hydrate_from_world(&mut world,15.0);
        for stub in gp.dino_stubs.values() {
            assert_eq!(stub.stasis_mult, 2.0);
        }
    }

    #[test]
    fn cooked_crate_033_cadence_gen2_bee_interval_and_combat_death_refill() {
        let mut world = World::new();
        let physics = PhysicsWorld::empty_with_fallback_floor(0.0);
        let wild_a = world.spawn_actor("Raptor_Character_BP_C", [1000.0, 2000.0, 100.0, 0.0, 0.0, 0.0]);
        let _wild_b = world.spawn_actor("Stego_Character_BP_C", [1500.0, 2000.0, 100.0, 0.0, 0.0, 0.0]);

        let mut gp = GameplayWorld::new(ServerRules::default());
        let _hyd = gp.hydrate_from_world(&mut world, 15.0);

        let crate_vol = SupplyCrateVolumeSpec {
            volume_name: "CrateSpawningVolume_Eden_Landscape1".into(),
            crate_classes: vec!["SupplyCrate_Space_01_Ambergris_C".into()],
            max_num_crates: 4,
            delay_first_min: 30.0,
            delay_first_max: 30.0,
            interval_min: 300.0,
            interval_max: 300.0,
            instantaneous: true,
            is_artifact: false,
            spawn_points: vec![[5000.0, 5000.0, 100.0]],
        };
        let gen2_bee = CookedNpcZoneSpec {
            zone_name: "BeeZoneManager".into(),
            location: [9000.0, 9000.0, 100.0],
            min_desired_npc: 6,
            increase_interval_min: 10_000.0,
            increase_interval_max: 16_000.0,
            is_bee_zone: true,
            spawn_class: "Bee_Queen_Character_BP_C".into(),
        };
        let land_zone = CookedNpcZoneSpec {
            zone_name: "NPCZoneManager_Eden".into(),
            location: [1200.0, 2000.0, 100.0],
            min_desired_npc: 2,
            increase_interval_min: 45.0,
            increase_interval_max: 60.0,
            is_bee_zone: false,
            spawn_class: "Dodo_Character_BP_C".into(),
        };
        gp.init_cooked_world_spawners(&world, vec![crate_vol], vec![gen2_bee, land_zone]);

        // Step 60 s empty: 1st space crate spawns at t=30 s, 0 bee spawns (interval 10000 s),
        // and 0 land spawns (zone starts full at 2/2).
        let mut crates_empty = 0usize;
        let mut dinos_empty = 0usize;
        for _ in 0..60 {
            let _ = world.tick(1.0);
            let ev = gp.tick_world_spawners_and_crates(&mut world, &physics, 1.0);
            crates_empty += ev.spawned_crates.len();
            dinos_empty += ev.spawned_dinos.len();
        }
        assert_eq!(crates_empty, 1, "1st Gen2 space crate must spawn at DelayBeforeFirstCrate=30s");
        assert_eq!(dinos_empty, 0, "full zones and 10000s Gen2 bee zones must stay quiet during empty");

        // Kill one wild dino in World -> nearest full zone dips below cap and refills within 40 s.
        world.destroy(wild_a);
        world.flush_pending_kill();

        let mut crates_route = 0usize;
        let mut bee_spawns_route = 0usize;
        let mut land_refills_route = 0usize;
        for _ in 0..80 {
            let _ = world.tick(1.0);
            let ev = gp.tick_world_spawners_and_crates(&mut world, &physics, 1.0);
            crates_route += ev.spawned_crates.len();
            for &(_, prevent_stasis, _) in &ev.spawned_dinos {
                if prevent_stasis {
                    bee_spawns_route += 1;
                } else {
                    land_refills_route += 1;
                }
            }
        }
        assert_eq!(
            crates_route, 1,
            "2nd Gen2 space crate must spawn at 30 + 300*0.33 = 129s (inside 60..140s window)"
        );
        assert_eq!(
            bee_spawns_route, 0,
            "Gen2 10000s editor bee zone must honor its cooked interval and not spam route bee hives"
        );
        assert_eq!(
            land_refills_route, 1,
            "wild death must trigger exactly 1 zone refill back to min_desired_npc=2"
        );
    }

    #[test]
    fn extinction_orphaned_horde_walls_and_orbital_drop_descent() {
        let mut world = World::new();
        let wall = world.spawn_actor("ElementWall_Horde_C", [100.0, 200.0, 0.0, 0.0, 0.0, 0.0]);
        let _ = world.objects_mut().set_kind(wall, ObjectKind::Structure);
        let term = world.spawn_actor(
            "PrimalStructure_CityTerminal_BP_C",
            [500.0, 500.0, 0.0, 0.0, 0.0, 0.0],
        );
        let _ = world.objects_mut().set_kind(term, ObjectKind::Structure);

        let mut gp = GameplayWorld::new(ServerRules::default());
        let hyd = gp.hydrate_from_world(&mut world, 15.0);
        assert_eq!(hyd.structures_hydrated, 1, "orphaned ElementWall_Horde_C must be destroyed at boot");
        assert!(!world.objects().is_active(wall));
        assert!(world.objects().is_active(term));

        let osd_vol = SupplyCrateVolumeSpec {
            volume_name: "HordeCrateManager_Extinction".into(),
            crate_classes: vec!["SupplyCrate_Base_Horde_Easy_C".into()],
            max_num_crates: 1,
            delay_first_min: 1.0,
            delay_first_max: 1.0,
            interval_min: 120.0,
            interval_max: 120.0,
            instantaneous: false,
            is_artifact: false,
            spawn_points: vec![[0.0, 0.0, 0.0]],
        };
        assert!(osd_vol.is_orbital_drop());
        gp.init_cooked_world_spawners(&world, vec![osd_vol], Vec::new());

        let physics = PhysicsWorld::empty_with_fallback_floor(0.0);
        let mut spawned = None;
        for _ in 0..15 {
            let _ = world.tick(1.0);
            let ev = gp.tick_world_spawners_and_crates(&mut world, &physics, 1.0);
            if let Some(&id) = ev.spawned_crates.first() {
                spawned = Some(id);
            }
        }
        let cid = spawned.expect("OSD should spawn after post_load_gate + delay");
        let z0 = world.objects().location_of(cid).unwrap()[2];
        let _ = world.tick(1.0);
        let _ = gp.tick_world_spawners_and_crates(&mut world, &physics, 1.0);
        let z1 = world.objects().location_of(cid).unwrap()[2];
        let fall_rate = z0 - z1;
        assert!(
            (fall_rate - ORBITAL_DROP_FALL_SPEED_CM_S).abs() < 10.0,
            "OSD must fall at ~{ORBITAL_DROP_FALL_SPEED_CM_S} cm/s, got {fall_rate}"
        );
    }

    #[test]
    fn aberration_surface_drops_blocked_in_daytime_and_allowed_at_night() {
        let mut world = World::new();
        let surf_vol = SupplyCrateVolumeSpec {
            volume_name: "NE_Surface_SupplyDrop".into(),
            crate_classes: vec!["SupplyCrate_Level50_Aberrant_Surface_C".into()],
            max_num_crates: 1,
            delay_first_min: 1.0,
            delay_first_max: 1.0,
            interval_min: 120.0,
            interval_max: 120.0,
            instantaneous: false,
            is_artifact: false,
            spawn_points: vec![[0.0, 0.0, 0.0]],
        };
        assert!(surf_vol.is_aberration_surface_drop());

        let mut gp = GameplayWorld::new(ServerRules::default());
        gp.init_cooked_world_spawners(&world, vec![surf_vol], Vec::new());
        let physics = PhysicsWorld::empty_with_fallback_floor(0.0);

        // Daytime (default 07:00 = 25,200 s): BPAllowSpawningCrate blocks surface drops.
        let mut day_spawns = 0usize;
        for _ in 0..20 {
            let _ = world.tick(1.0);
            day_spawns += gp.tick_world_spawners_and_crates(&mut world, &physics, 1.0).spawned_crates.len();
        }
        assert_eq!(day_spawns, 0, "Aberration surface drops must not spawn during burning daylight");

        // Switch to night (22:00 = 79,200 s): surface drop spawns once retry timer elapses.
        gp.day_time_s = 79_200.0;
        let mut night_spawns = 0usize;
        for _ in 0..10 {
            let _ = world.tick(1.0);
            night_spawns += gp.tick_world_spawners_and_crates(&mut world, &physics, 1.0).spawned_crates.len();
        }
        assert_eq!(night_spawns, 1, "Aberration surface drop must spawn at night");
    }

    /// Stage 147-B: boot adoption takes ALL saved supply + artifact crates
    /// into their volumes (previously only artifact crates were counted,
    /// so every volume spawned a brand-new set on each boot/handover).
    /// Ticking satisfied volumes spawns zero duplicates, the world crate
    /// census is strictly conserved, and adopted crates still expire
    /// through the normal cleanup path.
    #[test]
    fn saved_supply_and_artifact_crates_adopted_at_boot_without_duplicate_spawns() {
        let mut world = World::new();
        let crate_a = world.spawn_actor("SupplyCrate_Level03_C", [1_000.0, 1_000.0, 100.0, 0.0, 0.0, 0.0]);
        let crate_b = world.spawn_actor("SupplyCrate_Level03_C", [1_100.0, 1_000.0, 100.0, 0.0, 0.0, 0.0]);
        let artifact = world.spawn_actor("ArtifactCrate_1_C", [5_000.0, 5_000.0, 100.0, 0.0, 0.0, 0.0]);
        let active_crate_census = |world: &World| {
            world
                .objects()
                .iter_ids()
                .filter(|&id| {
                    world.objects().is_active(id)
                        && world
                            .objects()
                            .class_of(id)
                            .is_some_and(|c| {
                                let l = world.names().resolve(c);
                                crate::cdo_compiler::name_has_any_token(&l, &["supplycrate", "artifactcrate"])
                            })
                })
                .count()
        };
        assert_eq!(active_crate_census(&world), 3);

        let supply_vol = SupplyCrateVolumeSpec {
            volume_name: "CrateSpawningVolume_TheIsland".into(),
            crate_classes: vec!["SupplyCrate_Level03_C".into()],
            max_num_crates: 2,
            delay_first_min: 0.5,
            delay_first_max: 0.5,
            interval_min: 300.0,
            interval_max: 300.0,
            instantaneous: true,
            is_artifact: false,
            spawn_points: vec![[1_000.0, 1_000.0, 100.0]],
        };
        let artifact_vol = SupplyCrateVolumeSpec {
            volume_name: "ArtifactCrateSpawningVolume_TheIsland".into(),
            crate_classes: vec!["ArtifactCrate_1_C".into()],
            max_num_crates: 1,
            delay_first_min: 0.5,
            delay_first_max: 0.5,
            interval_min: 300.0,
            interval_max: 300.0,
            instantaneous: true,
            is_artifact: true,
            spawn_points: vec![[5_000.0, 5_000.0, 100.0]],
        };

        let physics = PhysicsWorld::empty_with_fallback_floor(0.0);
        let mut gp = GameplayWorld::new(ServerRules::default());
        gp.init_cooked_world_spawners(&world, vec![supply_vol, artifact_vol], Vec::new());

        // All three saved crates adopted: supply pair into the supply
        // volume, artifact into the artifact volume, each registered live.
        assert_eq!(gp.crate_volumes.len(), 2);
        assert!(gp.crate_volumes[0].active_crate_ids.contains(&crate_a));
        assert!(gp.crate_volumes[0].active_crate_ids.contains(&crate_b));
        assert_eq!(gp.crate_volumes[1].active_crate_ids, vec![artifact]);
        assert_eq!(gp.active_crates.len(), 3, "every adopted crate is registered in active_crates");
        assert!(gp.active_crates.iter().any(|c| c.id == crate_a && c.volume_idx == 0));
        assert!(gp.active_crates.iter().any(|c| c.id == artifact && c.volume_idx == 1));

        // Tick well past both volumes' first-spawn delays: both volumes are
        // at their caps with adopted crates, so zero duplicates may spawn.
        let mut spawned = 0usize;
        for _ in 0..120 {
            let _ = world.tick(1.0);
            spawned += gp.tick_world_spawners_and_crates(&mut world, &physics, 1.0).spawned_crates.len();
        }
        assert_eq!(spawned, 0, "adopted crates must suppress duplicate volume spawns");
        assert_eq!(active_crate_census(&world), 3, "crate census strictly conserved");

        // Adopted crates carry a real remaining lifetime (instantaneous
        // floor is 1800 s): past it they expire through the normal despawn
        // path and leave `active_crates` (respawns, if any, are new ids).
        for _ in 0..1_900 {
            let _ = world.tick(1.0);
            let _ = gp.tick_world_spawners_and_crates(&mut world, &physics, 1.0);
        }
        assert!(!world.objects().is_active(crate_a), "adopted supply crate expires after its lifetime");
        assert!(!world.objects().is_active(crate_b), "adopted supply crate expires after its lifetime");
        assert!(!world.objects().is_active(artifact), "adopted artifact crate expires after its lifetime");
        assert!(
            gp.active_crates.iter().all(|c| c.id != crate_a && c.id != crate_b && c.id != artifact),
            "expired adopted crates leave active_crates"
        );
    }

    #[test]
    fn stock_cpp_pawn_restores_by_linked_player_data_id_without_openark_steam_id() {
        // Stock C++ save shape: `PlayerPawnTest_Female_C` keyed ONLY by
        // `LinkedPlayerDataID == <steam_id>.arkprofile`'s `PlayerDataID`, inventory component
        // attached by outer chain, items attached to it (one of them an engram entry).
        let steam_id = 76561198000000099u64;
        let player_data_id = 424_242u64;
        let loc = [1234.5f32, -678.25, 98.0, 10.0, 45.0, 0.0];

        let mut world = World::new();
        let pawn = world.spawn_actor("PlayerPawnTest_Female_C", loc);
        set_world_i64_prop(&mut world, pawn, "LinkedPlayerDataID", player_data_id as i64);
        let inv = world.spawn_actor("PrimalInventoryBP_Player_C", loc);
        assert!(world.objects_mut().set_outer(inv, pawn));
        let hatchet = world.spawn_actor("PrimalItem_WeaponStoneHatchet_C", loc);
        assert!(world.objects_mut().set_outer(hatchet, inv));
        set_world_u32_prop(&mut world, hatchet, "ItemQuantity", 1);
        set_world_i32_prop(&mut world, hatchet, "SlotIndex", 0);
        let engram = world.spawn_actor("PrimalItem_WeaponStonePick_C", loc);
        assert!(world.objects_mut().set_outer(engram, inv));
        set_world_bool_prop(&mut world, engram, "bIsEngram", true);

        let mut gp = GameplayWorld::new(ServerRules::default());
        gp.profiles.insert(
            steam_id.to_string(),
            ArkProfile::new_minimal(
                &steam_id.to_string(),
                player_data_id,
                "StockSurvivor",
                "StockSurvivor",
                Some(50_001),
                "TheIsland",
            ),
        );

        let restored = gp
            .find_saved_player(&world, steam_id)
            .expect("stock pawn must restore by LinkedPlayerDataID");
        assert_eq!(restored.existing_pawn_id, Some(pawn));
        assert_eq!(restored.existing_inv_id, Some(inv));
        assert_eq!(restored.player_data_id, Some(player_data_id));
        assert_eq!(restored.location, [loc[0], loc[1], loc[2]]);
        assert_eq!(restored.rotation, [loc[3], loc[4], loc[5]]);
        assert_eq!(restored.items.len(), 1, "engram entries must be excluded");
        assert_eq!(restored.items[0].0.class_name, "PrimalItem_WeaponStoneHatchet_C");
        assert_eq!(restored.items[0].0.quantity, 1);

        let pawn_id = gp.spawn_player_for_connection(
            &mut world,
            7,
            steam_id,
            "StockSurvivor".into(),
            NetworkGuid(700),
            NetworkGuid(701),
            [0.0, 0.0, 98.0],
        );
        assert_eq!(pawn_id, pawn, "the exact stock pawn object must be reused");
        assert_eq!(
            prop_u64_value(&world, pawn, "LinkedPlayerDataID"),
            Some(player_data_id),
            "spawn must preserve the stock PlayerDataID, not overwrite it with the SteamID"
        );
        assert_eq!(gp.players[&7].inventory.items.len(), 1);
        assert_eq!(
            gp.players[&7].inventory.items[0].class_name,
            "PrimalItem_WeaponStoneHatchet_C"
        );

        // Re-save keeps `LinkedPlayerDataID`, `bIsSleeping=true`, and stock item/engram objects
        // intact in place so Stock C++ re-possesses the exact body and inventory on `Rust -> C++`.
        gp.persist_player_to_world_and_profile(&mut world, 7, "TheIsland");
        assert_eq!(
            prop_u64_value(&world, pawn, "LinkedPlayerDataID"),
            Some(player_data_id),
            "persist must keep the stock PlayerDataID on Rust -> C++ save"
        );
        assert_eq!(
            world.objects().get_bool(pawn, world.names(), "bIsSleeping"),
            Some(true),
            "persist must mark saved pawn sleeping so Stock C++ HandleNewPlayer wakes it"
        );
        assert!(
            world.objects().is_active(hatchet),
            "existing stock PrimalItem object must be preserved in place"
        );
        assert!(
            world.objects().is_active(engram),
            "engram PrimalItem object must never be destroyed on persist"
        );
    }

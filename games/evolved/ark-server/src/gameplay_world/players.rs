use super::*;

impl GameplayWorld {
    /// Looks up a previously saved survivor pawn + `.arkprofile` for `steam_id` so rejoining
    /// restores exact coordinates, rotation, stats, learned engrams, and inventory items.
    ///
    /// Matches stock C++ pawns (`PlayerPawnTest_Male_C`/`_Female_C` saved by `ShooterGameServer`)
    /// by `LinkedPlayerDataID == <steam_id>.arkprofile`'s `PlayerDataID` as well as Rust-native
    /// pawns by `OpenArkSteamId`, and matches the saved inventory/items by outer chain /
    /// `MyInventoryComponent` / `OwnerInventory` object references as well as
    /// `OpenArkOwnerSteamId`, so a `C++ -> Rust` handover restores the exact stock survivor.
    pub fn find_saved_player(&self, world: &World, steam_id: u64) -> Option<RestoredPlayerState> {
        let sid_str = steam_id.to_string();
        let profile = self.profiles.get(&sid_str);
        let profile_player_data_id = profile
            .and_then(ArkProfile::player_data_id)
            .filter(|&id| id != 0);

        // Search `World` for a saved `PlayerPawn*` linked to this player (stock or Rust-native).
        // Prefer an exact `LinkedPlayerDataID` match over `OpenArkSteamId` and skip dead pawns
        // so a stale dead pawn can never shadow a live Stock C++ survivor.
        let mut found_by_data_id: Option<(ObjectId, [f32; 6])> = None;
        let mut found_by_steam_id: Option<(ObjectId, [f32; 6])> = None;
        for id in world.objects().iter_ids() {
            if !world.objects().is_active(id) {
                continue;
            }
            let Some(cls_ref) = world.objects().class_of(id) else {
                continue;
            };
            let cls = world.names().resolve(cls_ref);
            if !crate::cdo_compiler::is_player_pawn_class_name(&cls) {
                continue;
            }
            if world.objects().get_bool(id, world.names(), "bIsDead") == Some(true) {
                continue;
            }
            let Some(loc) = world.objects().location_of(id) else {
                continue;
            };
            let by_player_data_id = profile_player_data_id
                .is_some_and(|pid| prop_u64_matches(world, id, "LinkedPlayerDataID", pid));
            if by_player_data_id {
                found_by_data_id = Some((id, loc));
                break;
            }
            let by_steam_id = world
                .objects()
                .get_str(id, world.names(), "OpenArkSteamId")
                .and_then(|s| s.parse::<u64>().ok())
                == Some(steam_id);
            if by_steam_id && found_by_steam_id.is_none() {
                found_by_steam_id = Some((id, loc));
            }
        }
        let found_pawn = found_by_data_id.or(found_by_steam_id);

        let (existing_pawn_id, loc) = found_pawn?;
        let player_data_id = profile_player_data_id
            .or_else(|| prop_u64_value(world, existing_pawn_id, "LinkedPlayerDataID"))
            .filter(|&id| id != 0);
        // Stock C++ pawn: matched via the profile's `PlayerDataID` (or carries a
        // `LinkedPlayerDataID` at all). Rust-native pawns match by `OpenArkSteamId` only.
        let is_stock_pawn = found_by_data_id.is_some()
            || prop_u64_value(world, existing_pawn_id, "LinkedPlayerDataID").is_some_and(|v| v != 0);

        // Saved status component: pawn `MyCharacterStatusComponent` ref (`Index` ->
        // `resolve_save_index`), falling back to a status child component by outer chain.
        let status_comp_id = resolve_saved_status_component(world, existing_pawn_id);
        // Missing indexed stats stay `NaN`: spawn skips non-finite slots so a
        // partially-saved status component never zeroes the unrecorded stats.
        let current_status_values = status_comp_id.map(|sid| saved_survivor_values(world, sid));
        let hypo_insulation_saved = status_comp_id
            .and_then(|sid| {
                world
                    .objects()
                    .get_f32(sid, world.names(), "LastHypothermalCharacterInsulationValue")
            })
            .filter(|v| v.is_finite())
            .unwrap_or(0.0);
        let hyper_insulation_saved = status_comp_id
            .and_then(|sid| {
                world
                    .objects()
                    .get_f32(sid, world.names(), "LastHyperthermalCharacterInsulationValue")
            })
            .filter(|v| v.is_finite())
            .unwrap_or(0.0);

        // Identity/appearance straight off the saved pawn.
        let body_colors = read_body_colors(world, existing_pawn_id);
        let facial_hair_growth = world
            .objects()
            .get_f32(existing_pawn_id, world.names(), "PercentOfFullFacialHairGrowth")
            .filter(|v| v.is_finite())
            .unwrap_or(0.25);
        let head_hair_growth = world
            .objects()
            .get_f32(existing_pawn_id, world.names(), "PercentOfFullHeadHairGrowth")
            .filter(|v| v.is_finite())
            .unwrap_or(0.25);
        let pawn_current_weapon_ref = world
            .objects()
            .get_obj_ref(existing_pawn_id, world.names(), "CurrentWeapon");

        // The pawn's own `MyInventoryComponent` object reference, when the stock save carries one.
        let pawn_inv_ref = world
            .objects()
            .get_obj_ref(existing_pawn_id, world.names(), "MyInventoryComponent");

        // Find the saved inventory component: by `OpenArkOwnerSteamId`, by outer == pawn,
        // or by the pawn's `MyInventoryComponent` reference — whichever the save recorded.
        let mut existing_inv_id = None;
        for id in world.objects().iter_ids() {
            if !world.objects().is_active(id) {
                continue;
            }
            let Some(cls_ref) = world.objects().class_of(id) else {
                continue;
            };
            if !crate::cdo_compiler::stem_has_token(&world.names().resolve(cls_ref), "primalinventory") {
                continue;
            }
            let owner_sid = world
                .objects()
                .get_str(id, world.names(), "OpenArkOwnerSteamId")
                .and_then(|s| s.parse::<u64>().ok());
            let by_outer = world.objects().outer_of(id) == Some(existing_pawn_id);
            let by_ref = pawn_inv_ref
                .as_ref()
                .is_some_and(|r| obj_ref_matches(world, r, id));
            if owner_sid == Some(steam_id) || by_outer || by_ref {
                existing_inv_id = Some(id);
                break;
            }
        }

        // Collect ALL non-engram saved items owned by this player: `OpenArkOwnerSteamId == steam_id`
        // (Rust-native) or `OwnerInventory`/`outer == inv_id` (stock C++). Never filter out mod items
        // whose class name does not start with `PrimalItem` (e.g. `Bola_LR_C`, `Torch_LR_C`).
        let mut items = Vec::new();
        let mut equipped = Vec::new();
        let mut item_world_ids = Vec::new();
        let mut saved_engram_items: Vec<SavedEngram> = Vec::new();
        let mut default_slot_classes: [Option<String>; 10] = profile
            .map(ArkProfile::default_item_slot_classes)
            .unwrap_or([None, None, None, None, None, None, None, None, None, None]);
        let default_slot_engrams: [u8; 10] = profile
            .map(ArkProfile::default_item_slot_engrams)
            .unwrap_or([0u8; 10]);
        // (world object id, saved item id, `AssociatedWeapon` ref) for weapon matching.
        let mut weapon_candidates: Vec<(ObjectId, u64, Option<SavedObjRef>)> = Vec::new();
        for id in world.objects().iter_ids() {
            if !world.objects().is_active(id) {
                continue;
            }
            let Some(cls_ref) = world.objects().class_of(id) else {
                continue;
            };
            let cls = world.names().resolve(cls_ref);
            let owner_sid = world
                .objects()
                .get_str(id, world.names(), "OpenArkOwnerSteamId")
                .and_then(|s| s.parse::<u64>().ok());
            let by_owner_prop = owner_sid == Some(steam_id);
            let by_outer = existing_inv_id.is_some_and(|inv| world.objects().outer_of(id) == Some(inv));
            let by_owner_ref = existing_inv_id.is_some_and(|inv| {
                world
                    .objects()
                    .get_obj_ref(id, world.names(), "OwnerInventory")
                    .is_some_and(|r| obj_ref_matches(world, &r, inv))
            });
            if !(by_owner_prop || by_outer || by_owner_ref) {
                continue;
            }
            // Skip the inventory component itself if it carries `OpenArkOwnerSteamId`.
            if existing_inv_id == Some(id)
                || crate::cdo_compiler::stem_has_token(&cls, "primalinventory")
                || crate::cdo_compiler::is_player_pawn_class_name(&cls)
            {
                continue;
            }
            let saved_id = world
                .objects()
                .get_item_net_id(id, world.names())
                .map(|(id1, id2)| crate::net_bridge::combine_item_id(id1, id2))
                .or_else(|| {
                    world
                        .objects()
                        .get_str(id, world.names(), "OpenArkItemId")
                        .and_then(|s| s.parse::<u64>().ok())
                })
                .unwrap_or(u64::from(id.index) + 10_000);
            let slot = world
                .objects()
                .get_i32(id, world.names(), "SlotIndex")
                .filter(|&s| (0..10).contains(&s))
                .map(|s| s as u8);
            let facts = self.cdos.compile_item(&cls);
            let qty = world.objects().get_u32(id, world.names(), "ItemQuantity")
                .or_else(|| facts.as_ref().and_then(|c| c.default_item_quantity))
                .unwrap_or(1).max(1);
            let saved_durability = world.objects().get_f32(id, world.names(), "SavedDurability")
                .filter(|v| v.is_finite() && *v >= 0.0);
            let item_durability = world.objects().get_f32(id, world.names(), "ItemDurability")
                .filter(|v| v.is_finite() && *v >= 0.0);
            if world.objects().get_bool(id, world.names(), "bIsEngram") == Some(true) {
                let base = facts.as_ref().and_then(|c| c.base_wire_durability())
                    .unwrap_or_else(|| default_item_durability(&cls));
                saved_engram_items.push(SavedEngram {
                    class: cls,
                    id: saved_id,
                    creation_time: crate::live_world_sync::saved_creation_time(world, id),
                    custom_item_id: world.objects().get_i32(id, world.names(), "CustomItemID").unwrap_or(0),
                    slot,
                    quantity: qty,
                    durability: item_durability.or_else(|| saved_durability.map(|f| f.min(1.0) * base)).unwrap_or(0.0),
                    base_durability: base,
                });
                continue;
            }
            let is_equipped = world.objects().get_bool(id, world.names(), "bEquippedItem") == Some(true);
            let has_openark_item_id = world
                .objects()
                .get_str(id, world.names(), "OpenArkItemId")
                .is_some();
            // UE4 delta-omits a `SavedDurability`/`ItemDurability` of exactly `0.0`, so a
            // broken stock item carries NEITHER property. Undamaged stock items carry a
            // non-zero value in at least one of them.
            let has_saved_durability = item_durability.is_some() || saved_durability.is_some();
            let mut saved_dur_frac = saved_durability;
            let mut item = make_survival_item(saved_id, &cls, qty);
            item.creation_time = Some(crate::live_world_sync::saved_creation_time(world, id));
            item.max_stack = item.max_stack.max(qty);
            if let Some(dur) = item_durability {
                item.uses_durability = true;
                item.durability = dur;
                item.max_durability = item.max_durability.max(dur);
                if dur == 0.0 {
                    saved_dur_frac = Some(0.0);
                }
            } else {
                mark_item_default_durability(&mut item, &cls);
            }
            populate_item_quality_and_stats_from_world(world, id, &mut item);
            if world.objects().get_bool(id, world.names(), "bIsBlueprint") == Some(true) {
                item.is_blueprint = true;
            }
            // Broken-item rule: a durable restored item with NO saved durability in
            // either property is broken (`0.0`), never silently refilled to full.
            // Stock saves (profile-matched pawn, or items without the Rust-native
            // `OpenArkItemId` marker) zero immediately here; the `Some(0.0)` fraction
            // marker carries the broken state through spawn for every save shape so
            // `reconcile_restored_item_durability` cannot resurrect it to full there.
            if item.uses_durability && !has_saved_durability {
                saved_dur_frac = Some(0.0);
                if is_stock_pawn || !has_openark_item_id {
                    item.durability = 0.0;
                }
            }
            if let Some(s) = slot {
                let idx = s as usize;
                if default_slot_classes[idx].is_none() {
                    default_slot_classes[idx] = Some(cls.clone());
                }
            }
            weapon_candidates.push((
                id,
                item.id,
                world.objects().get_obj_ref(id, world.names(), "AssociatedWeapon"),
            ));
            if is_equipped {
                equipped.push((item, id, saved_dur_frac));
            } else {
                item_world_ids.push((item.id, id));
                items.push((item, slot, saved_dur_frac));
            }
        }

        // Equipped weapon: saved pawn `CurrentWeapon` matched to an inventory
        // item's `AssociatedWeapon` object reference.
        let restored_weapon_item_id = pawn_current_weapon_ref
            .as_ref()
            .filter(|r| !matches!(r, SavedObjRef::Index(i) if *i < 0))
            .and_then(|cur_ref| {
                weapon_candidates
                    .iter()
                    .find(|(_, _, assoc)| assoc.as_ref().is_some_and(|a| obj_refs_match(world, cur_ref, a)))
                    .map(|(_, saved_id, _)| *saved_id)
            });

        let extra_level = profile.and_then(ArkProfile::extra_character_level).unwrap_or(0);
        let xp = profile.and_then(ArkProfile::experience_points).unwrap_or(0.0);
        let level_up_points = profile
            .map(ArkProfile::level_up_points_applied)
            .or_else(|| status_comp_id.map(|sid| saved_survivor_points(world, sid)))
            .unwrap_or_default();
        // Stock Level 1 survivors start with 0 engram points; restored profiles keep their saved EP.
        let total_ep = profile.and_then(ArkProfile::total_engram_points).unwrap_or(0);
        let purchased_ep = profile.and_then(ArkProfile::purchased_engram_points).unwrap_or(0);
        let unlocked_engrams = profile.map(ArkProfile::engram_blueprints).unwrap_or_default();
        let character_name = profile
            .and_then(ArkProfile::character_name)
            .unwrap_or_default();
        let platform_profile_name = profile
            .and_then(ArkProfile::player_name)
            .unwrap_or_default();
        let (spawn_day_number, spawn_day_time) = profile
            .map(profile_spawn_day)
            .unwrap_or((None, None));

        Some(RestoredPlayerState {
            existing_pawn_id: Some(existing_pawn_id),
            existing_inv_id,
            player_data_id,
            location: [loc[0], loc[1], loc[2]],
            rotation: [loc[3], loc[4], loc[5]],
            extra_level,
            xp,
            level_up_points,
            engram_points_remaining: (total_ep - purchased_ep).max(0),
            unlocked_engrams,
            items,
            equipped,
            item_world_ids,
            current_status_values,
            hypo_insulation_saved,
            hyper_insulation_saved,
            character_name,
            platform_profile_name,
            body_colors,
            facial_hair_growth,
            head_hair_growth,
            saved_engram_items,
            total_engram_points: total_ep,
            purchased_engram_points: purchased_ep,
            spawn_day_number,
            spawn_day_time,
            restored_weapon_item_id,
            default_slot_classes,
            default_slot_engrams,
        })
    }

    /// Spawns a live survivor pawn + controller for a newly joined client connection,
    /// restoring any persisted `.ark` + `.arkprofile` state or seeding starter survival items.
    #[allow(clippy::too_many_arguments)]
    pub fn spawn_player_for_connection(
        &mut self,
        world: &mut World,
        connection_id: u32,
        steam_id: u64,
        player_name: String,
        net_controller_guid: NetworkGuid,
        net_pawn_guid: NetworkGuid,
        spawn_pos: [f32; 3],
    ) -> ObjectId {
        self.spawn_player_with_collision(
            world,
            connection_id,
            steam_id,
            player_name,
            net_controller_guid,
            net_pawn_guid,
            spawn_pos,
            &ark_movement::AnalyticalWorld::default(),
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn spawn_player_with_collision(
        &mut self,
        world: &mut World,
        connection_id: u32,
        steam_id: u64,
        player_name: String,
        net_controller_guid: NetworkGuid,
        net_pawn_guid: NetworkGuid,
        spawn_pos: [f32; 3],
        collision: &impl ark_movement::CollisionQuery,
    ) -> ObjectId {
        let restored = self.find_saved_player(world, steam_id);
        let (eff_pos, eff_rot) = restored
            .as_ref()
            .map(|r| (r.location, r.rotation))
            .unwrap_or((spawn_pos, [0.0; 3]));
        let loc = [eff_pos[0], eff_pos[1], eff_pos[2], eff_rot[0], eff_rot[1], eff_rot[2]];
        let controller_id = world.spawn_actor("ShooterPlayerController", loc);
        let pawn_id = restored
            .as_ref()
            .and_then(|r| r.existing_pawn_id)
            .filter(|&id| world.objects().is_active(id))
            .unwrap_or_else(|| world.spawn_actor("PlayerPawnTest_Male_C", loc));
        let _ = world.objects_mut().set_location(pawn_id, loc);
        let _ = world.set_prop_str(pawn_id, "PlayerName", &player_name);
        // Preserve the exact stock `PlayerDataID` when restoring a stock pawn so the next
        // `Rust -> C++` handover matches the same survivor; only Rust-native saves fall back
        // to the SteamID (which `new_minimal` also records as their `PlayerDataID`).
        let is_stock_pawn = restored
            .as_ref()
            .and_then(|r| r.player_data_id)
            .is_some_and(|id| id != 0 && id != steam_id);
        let player_data_id = restored
            .as_ref()
            .and_then(|r| r.player_data_id)
            .filter(|&id| id != 0)
            .or_else(|| {
                self.profiles
                    .get(&steam_id.to_string())
                    .and_then(ArkProfile::player_data_id)
                    .filter(|&id| id != 0)
            })
            .unwrap_or(steam_id);
        if !is_stock_pawn {
            let _ = world.set_prop_str(pawn_id, "OpenArkSteamId", &steam_id.to_string());
        }
        set_world_u64_prop(world, pawn_id, "LinkedPlayerDataID", player_data_id);
        set_world_bool_prop(world, pawn_id, "bIsSleeping", false);

        let inv_id = restored
            .as_ref()
            .and_then(|r| r.existing_inv_id)
            .filter(|&id| world.objects().is_active(id))
            .unwrap_or_else(|| {
                let id = world.spawn_actor("PrimalInventoryBP_Player_C", loc);
                let _ = world.set_prop_str(id, "OpenArkOwnerSteamId", &steam_id.to_string());
                id
            });

        let mut tc = TickConfig::new(pawn_id, TickGroup::PrePhysics);
        tc.tag = tick_tags::PLAYER_MOVEMENT;
        world.register_tick(tc);

        let mut sc = TickConfig::new(pawn_id, TickGroup::PostPhysics);
        sc.tag = tick_tags::CHARACTER_STATUS;
        world.register_tick(sc);

        // Ensure an `.arkprofile` exists in memory for this SteamID.
        let sid_key = steam_id.to_string();
        let pawn_team = world
            .objects()
            .get_i32(pawn_id, world.names(), "TargetingTeam")
            .filter(|&t| t != 0);
        // Stock: a survivor in no tribe rides under `TargetingTeam == LinkedPlayerDataID`
        // (Stage 149-D), not a fabricated `50_000 + connection_id` tribe band.
        let targeting_team = self
            .profiles
            .get(&sid_key)
            .and_then(ArkProfile::tribe_id)
            .filter(|&t| t != 0)
            .or(pawn_team)
            .unwrap_or_else(|| solo_targeting_team(player_data_id));
        self.profiles.entry(sid_key.clone()).or_insert_with(|| {
            ArkProfile::new_minimal(
                &sid_key,
                player_data_id,
                &player_name,
                &player_name,
                Some(targeting_team),
                "TheIsland",
            )
        });

        // Preserve the survivor defaults for boots without cooked content.
        let mut move_cfg = MovementConfig {
            max_walk_speed: SURVIVOR_WALK_SPEED,
            max_walk_speed_crouched: 200.0,
            max_walk_speed_prone: 75.0,
            // CalcVelocity gates the cooked backwards cap on this flag.
            reduce_backwards_movement: true,
            water_submerged_depth_threshold: 0.8,
            backwards_max_speed_multiplier: 0.65,
            max_step_height: 70.0,
            jump_z_velocity: 500.0,
            walkable_floor_z: 0.64278764,
            ..MovementConfig::default()
        };
        let mut capsule = CapsuleShape { radius: 45.0, half_height: 86.0 };
        let class = world.objects().class_of(pawn_id).map(|name| world.names().resolve(name));
        let vpath = match class.as_deref() {
            Some("PlayerPawnTest_Male_C") => Some("/Game/PrimalEarth/CoreBlueprints/PlayerPawnTest_Male"),
            Some("PlayerPawnTest_Female_C") => Some("/Game/PrimalEarth/CoreBlueprints/PlayerPawnTest_Female"),
            Some("PlayerPawnTest_C") => Some("/Game/PrimalEarth/CoreBlueprints/PlayerPawnTest"),
            _ => None,
        };
        let running_speed_modifier = class.as_deref().and_then(|class| {
            self.cdos.apply_pawn_movement(class, vpath, &mut move_cfg, &mut capsule)
        }).unwrap_or(SURVIVOR_RUNNING_MODIFIER);
        let mut movement = CharacterMovement::new(
            MoveVec3::new(eff_pos[0], eff_pos[1], eff_pos[2]), capsule, move_cfg,
        );
        movement.rotation = ark_movement::math::Rotator {
            pitch: eff_rot[0],
            yaw: eff_rot[1],
            roll: eff_rot[2],
        };
        movement.world_time_secs = world.clock().world_time_seconds();
        // The newly created pawn is entering its initial movement mode on its creation tick.
        movement.owner_creation_time = Some(movement.world_time_secs);
        movement.movement_mode = MovementMode::None;
        movement.set_movement_mode(MovementMode::Walking, 0, collision);

        let mut status = CharacterStatus::new(
            StatusSpeciesDefaults::human_player(),
            [0u8; STAT_COUNT],
            false,
            &self.rules.stat_multipliers,
        );
        let mut inventory = Inventory::new(300, 300.0, ContainerSpoilPreset::PlayerOrGround);
        let mut item_world_ids = HashMap::new();
        let mut hotbar_slots = HashMap::new();
        let mut unlocked_engrams = Vec::new();
        // Stock Level 1 survivors start with 0 engram points (earned on level-up).
        let mut engram_points_remaining = 0i32;
        // Restored-identity defaults (fresh survivors): connection name doubles as
        // character/platform name, stock appearance, no saved engram items.
        let mut hypo_insulation_saved = 0.0f32;
        let mut hyper_insulation_saved = 0.0f32;
        let mut character_name = player_name.clone();
        let mut platform_profile_name = player_name.clone();
        let mut body_colors = default_body_colors();
        let mut facial_hair_growth = 0.25f32;
        let mut head_hair_growth = 0.25f32;
        let mut saved_engram_items: Vec<SavedEngram> = Vec::new();
        let mut total_engram_points = 0i32;
        let mut purchased_engram_points = 0i32;
        self.sync_day_time_aliases();
        let mut spawn_day_number = self.day_number;
        let mut spawn_day_time = self.day_time_secs as f32;
        let mut restored_weapon_item_id: Option<u64> = None;
        let mut default_slot_classes: [Option<String>; 10] =
            [None, None, None, None, None, None, None, None, None, None];
        let mut default_slot_engrams = [0u8; 10];

        if let Some(ref r) = restored {
            status.extra_character_level = r.extra_level;
            status.experience_points = r.xp;
            // Stage 145: `CharacterStatus::rescale_max_stat` player branch (`status.rs:939`)
            // applies `wild_points` (matching `apply_level_up` for `!is_dino`). Putting
            // `.arkprofile` points in `tamed_points` left every restored survivor at Level-1 stats.
            status.wild_points = r.level_up_points;
            status.rescale_all_max_stats(&self.rules.stat_multipliers);
            status.set_all_stats_to_max();
            if let Some(saved_values) = &r.current_status_values {
                apply_survivor_values(&mut status, saved_values);
            }
            hypo_insulation_saved = r.hypo_insulation_saved;
            hyper_insulation_saved = r.hyper_insulation_saved;
            if !r.character_name.is_empty() {
                character_name = r.character_name.clone();
            }
            if !r.platform_profile_name.is_empty() {
                platform_profile_name = r.platform_profile_name.clone();
            }
            body_colors = r.body_colors;
            facial_hair_growth = r.facial_hair_growth;
            head_hair_growth = r.head_hair_growth;
            saved_engram_items = r.saved_engram_items.clone();
            hotbar_slots.extend(saved_engram_items.iter().filter_map(|e| Some((e.id, e.slot?))));
            total_engram_points = r.total_engram_points;
            purchased_engram_points = r.purchased_engram_points;
            if let Some(d) = r.spawn_day_number {
                spawn_day_number = d;
            }
            if let Some(t) = r.spawn_day_time {
                spawn_day_time = t;
            }
            restored_weapon_item_id = r.restored_weapon_item_id;
            default_slot_classes = r.default_slot_classes.clone();
            default_slot_engrams = r.default_slot_engrams;
            inventory.max_weight = status.max_values[ark_gameplay::status::Stat::Weight.index()].max(100.0);
            unlocked_engrams = r.unlocked_engrams.clone();
            engram_points_remaining = r.engram_points_remaining;
            let global_spoil = self.rules.global_spoiling_time_multiplier;
            let mut max_restored_item_id = 0u64;
            for (idx, (item, slot, saved_dur_frac)) in r.items.iter().enumerate() {
                if item.id >= self.next_live_item_id {
                    self.next_live_item_id = item.id.wrapping_add(1);
                }
                max_restored_item_id = max_restored_item_id.max(item.id);
                let mut item = item.clone();
                self.apply_item_cdo_facts(&mut item);
                self.reconcile_restored_item_durability(&mut item, *saved_dur_frac);
                // Preserve the EXACT restored item id: push directly instead of
                // `add_item` (which reassigns `1..` ids, merges stacks, and splits
                // quantities — all of which break stock `AssociatedWeapon`/hotbar refs).
                if item.can_spoil() {
                    let period = inventory.item_spoiling_time(&item, global_spoil);
                    item.remaining_spoil_time = r.item_world_ids.get(idx)
                        .filter(|(iid, _)| *iid == item.id)
                        .and_then(|(_, oid)| crate::live_world_sync::saved_spoil_remaining(world, *oid, period))
                        .unwrap_or(period);
                    if let Some(into) = &item.spoils_into {
                        item.spoils_into = Some(self.remap_item_class(into));
                    }
                }
                let live_id = item.id;
                inventory.items.push(item);
                if let Some(&(_, obj_id)) = r.item_world_ids.get(idx) {
                    item_world_ids.insert(live_id, obj_id);
                }
                if let Some(s) = *slot {
                    hotbar_slots.insert(live_id, s);
                }
            }
            for (item, obj_id, saved_dur_frac) in &r.equipped {
                if item.id >= self.next_live_item_id {
                    self.next_live_item_id = item.id.wrapping_add(1);
                }
                max_restored_item_id = max_restored_item_id.max(item.id);
                let mut item = item.clone();
                self.apply_item_cdo_facts(&mut item);
                self.reconcile_restored_item_durability(&mut item, *saved_dur_frac);
                item_world_ids.insert(item.id, *obj_id);
                inventory.equipped.push(item);
            }
            // Advance the inventory's private id counter past every restored id in O(1)
            // so future `add_item`/`alloc_id` calls can never collide with a saved item.
            if max_restored_item_id > 0 {
                inventory.set_next_id_min(max_restored_item_id.saturating_add(1));
            }
            // A spoil product can merge into a stack later in the save.
            // Resolve only after every item and its original id are present.
            let spoiled = inventory.settle_saved_spoilage(global_spoil);
            if spoiled != 0 {
                self.items_spoiled += u64::from(spoiled);
                hotbar_slots.retain(|id, _| !item_world_ids.contains_key(id)
                    || inventory.items.iter().chain(&inventory.equipped).any(|it| it.id == *id));
            }
        }

        // Total insulation = saved clothing insulation + Fortitude contribution
        // (stock: `Fortitude * 2.29` hypo / `* 2.30` hyper, on the max value).
        let fortitude_max = status.max_values[ark_gameplay::status::Stat::TemperatureFortitude.index()];
        let hypo_insulation = hypo_insulation_saved + fortitude_max * 2.29;
        let hyper_insulation = hyper_insulation_saved + fortitude_max * 2.30;

        let tribe_name = self
            .tribes
            .tribes
            .get(&targeting_team)
            .map(|t| t.name.clone())
            .unwrap_or_default();

        // Keep the saved status intact until the first status tick.
        movement.config.character_speed_multiplier = status.movement_speed_modifier(false);
        let player = LivePlayer {
            connection_id,
            steam_id,
            player_name,
            targeting_team,
            tribe_name,
            world_pawn_id: pawn_id,
            world_controller_id: controller_id,
            world_inventory_id: inv_id,
            net_pawn_guid,
            net_controller_guid,
            mounted_dino: None,
            mounted_dino_guid: None,
            mounted_state: None,
            arkmods_capable: false,
            movement,
            prediction: ServerPredictionData::default(),
            status,
            buffs: BuffContainer::new(),
            inventory,
            item_world_ids,
            hotbar_slots,
            equipped_item_id: restored_weapon_item_id,
            unlocked_engrams,
            engram_points_remaining,
            server_moves_processed: 0,
            last_position_check: None,
            server_moves_corrected: 0,
            is_running: false,
            running_speed_modifier,
            move_diag_logged: 0,
            hypo_insulation,
            hyper_insulation,
            character_name,
            platform_profile_name,
            body_colors,
            facial_hair_growth,
            head_hair_growth,
            saved_engram_items,
            total_engram_points,
            purchased_engram_points,
            spawn_day_number,
            spawn_day_time,
            restored_weapon_item_id,
            default_slot_classes,
            default_slot_engrams,
        };
        self.players.insert(connection_id, player);
        self.friendly.add_controller(connection_id);
        // A returning survivor already has a possessed pawn. Materialize
        // nearby controllers before the first relevancy pass, without
        // advancing the clock or simulating any movement.
        if restored.is_some() {
            self.update_stasis_bubble(world, &self.build_unstasis_casters());
        }

        // Brand-new survivor (no restored pawn/profile): stock spawns them with ONLY the
        // Specimen Implant and bare fists — never the old hardcoded dev starter kit
        // (Stage 149-D, Stock C++ `wire-diff` minute-0 parity).
        if restored.is_none() && self.players[&connection_id].inventory.items.is_empty() {
            self.seed_fresh_survivor_inventory(connection_id);
        }
        pawn_id
    }

    /// Seeds the stock fresh-survivor inventory: one `PrimalItem_StartingNote_C`
    /// (Specimen Implant, weight `0.01`) and nothing else. Bare fists (`WeapFists_C`)
    /// are equipped on the wire by `net_bridge::equip_player_fists`, not carried as an item.
    pub fn seed_fresh_survivor_inventory(&mut self, connection_id: u32) {
        let global_spoil = self.rules.global_spoiling_time_multiplier;
        let id = self.alloc_item_id();
        let implant = self.make_item(id, FRESH_SURVIVOR_ITEM_CLASS, 1);
        if let Some(p) = self.players.get_mut(&connection_id) {
            let _ = p.inventory.add_item(implant, global_spoil);
        }
    }

    /// Explicitly seeds the old dev starter kit (tools + resources + structures).
    /// NOT called on fresh spawn anymore (stock fresh survivors get only the Specimen
    /// Implant — see `seed_fresh_survivor_inventory`); retained as an explicit helper
    /// for dev/test fixtures that need a stocked survivor.
    pub fn seed_starter_inventory(&mut self, connection_id: u32) {
        let global_spoil = self.rules.global_spoiling_time_multiplier;
        let starter_specs: &[(&str, u32, Option<u8>)] = &[
            ("PrimalItem_WeaponStonePick_C", 1, Some(0)),
            ("PrimalItem_WeaponTorch_C", 1, Some(1)),
            ("PrimalItemStructure_Campfire_C", 1, Some(2)),
            ("PrimalItemStructure_ThatchFloor_C", 2, Some(3)),
            ("PrimalItemResource_Thatch_C", 20, None),
            ("PrimalItemResource_Wood_C", 15, None),
            ("PrimalItemResource_Stone_C", 12, None),
            ("PrimalItemResource_Fibers_C", 20, None),
            ("PrimalItemResource_Flint_C", 8, None),
        ];
        let mut items = Vec::with_capacity(starter_specs.len());
        for &(cls, qty, slot) in starter_specs {
            let id = self.alloc_item_id();
            let item = self.make_item(id, cls, qty);
            items.push((item, slot));
        }
        if let Some(p) = self.players.get_mut(&connection_id) {
            for (item, slot) in items {
                if let Some(s) = slot {
                    p.hotbar_slots.insert(item.id, s);
                }
                let _ = p.inventory.add_item(item, global_spoil);
            }
        }
    }

    /// Persists a connected player's exact transform, stats, engrams, and inventory items into
    /// `World` (for `.ark` v9 export) and `self.profiles` (for `.arkprofile` export).
    pub fn persist_player_to_world_and_profile(
        &mut self,
        world: &mut World,
        connection_id: u32,
        map_name: &str,
    ) {
        let Some(p) = self.players.get(&connection_id) else {
            return;
        };
        let loc = [
            p.movement.location.x,
            p.movement.location.y,
            p.movement.location.z,
            p.movement.rotation.pitch,
            p.movement.rotation.yaw,
            p.movement.rotation.roll,
        ];
        let _ = world.objects_mut().set_location(p.world_pawn_id, loc);
        let _ = world.set_prop_str(p.world_pawn_id, "PlayerName", &p.player_name);
        // Keep the exact stock `PlayerDataID` (recorded in the `.arkprofile`) so a following
        // `Rust -> C++` handover re-matches this pawn; fall back to the SteamID for Rust-native
        // survivors whose profile `PlayerDataID` is the SteamID itself.
        let linked_player_data_id = self
            .profiles
            .get(&p.steam_id.to_string())
            .and_then(ArkProfile::player_data_id)
            .filter(|&id| id != 0)
            .unwrap_or(p.steam_id);
        let is_stock_pawn = linked_player_data_id != p.steam_id;
        if !is_stock_pawn {
            let _ = world.set_prop_str(p.world_pawn_id, "OpenArkSteamId", &p.steam_id.to_string());
            set_world_f32_prop(world, p.world_pawn_id, "Health", p.status.current_values[0]);
        }
        set_world_u64_prop(world, p.world_pawn_id, "LinkedPlayerDataID", linked_player_data_id);
        // Stock C++ `AShooterGameMode::HandleNewPlayer` only re-possesses a saved offline pawn
        // when `bIsSleeping == true` (matching every stock `SaveWorld` pawn).
        set_world_bool_prop(world, p.world_pawn_id, "bIsSleeping", true);
        set_world_i32_prop(world, p.world_pawn_id, "TargetingTeam", p.targeting_team);

        // Reconcile saved item actors for this player in `World` with the live inventory snapshot.
        // Existing stock `PrimalItem` objects still present in `p.inventory.items` are kept in
        // place so `PrimalInventoryBP_Player_C::InventoryItems` indices remain valid on `Rust -> C++`,
        // and engrams (`bIsEngram == true`) are never destroyed.
        let sid_str = p.steam_id.to_string();
        let inv_id = p.world_inventory_id;
        let mut held = None;
        let mut new_item_ids = Vec::new();
        let mut kept_world_ids = std::collections::HashSet::new();
        for item in p.inventory.items.iter().chain(p.inventory.equipped.iter()) {
            if let Some(&existing_id) = p.item_world_ids.get(&item.id)
                && world.objects().is_active(existing_id)
            {
                kept_world_ids.insert(existing_id);
                if p.equipped_item_id == Some(item.id) {
                    held = Some((existing_id, item));
                }
                crate::live_world_sync::write_weapon_clip(world, existing_id, item);
                crate::live_world_sync::write_spoil_deadline(
                    world, existing_id, p.inventory.item_spoiling_time(item, self.rules.global_spoiling_time_multiplier),
                    item.remaining_spoil_time,
                );
                if world.objects().get_u32(existing_id, world.names(), "ItemQuantity").unwrap_or(1) != item.quantity {
                    set_world_u32_prop(world, existing_id, "ItemQuantity", item.quantity);
                }
                if world.objects().get_i32(existing_id, world.names(), "CustomItemID").unwrap_or(0) != item.custom_item_id {
                    set_world_i32_prop(world, existing_id, "CustomItemID", item.custom_item_id);
                }
                if item.uses_durability {
                    set_world_f32_prop(world, existing_id, "ItemDurability", item.durability);
                }
            }
        }
        let restored_ids: std::collections::HashSet<_> = p.item_world_ids.values().copied().collect();
        let old_items: Vec<ObjectId> = world
            .objects()
            .iter_ids()
            .filter(|&id| {
                if !world.objects().is_active(id)
                    || kept_world_ids.contains(&id)
                    || (!restored_ids.contains(&id) && !world
                        .objects()
                        .class_of(id)
                        .is_some_and(|c| crate::cdo_compiler::is_item_like_class_name(&world.names().resolve(c))))
                {
                    return false;
                }
                if world.objects().get_bool(id, world.names(), "bIsEngram") == Some(true) {
                    return false;
                }
                world
                    .objects()
                    .get_str(id, world.names(), "OpenArkOwnerSteamId")
                    .as_deref()
                    == Some(sid_str.as_str())
                    || world.objects().outer_of(id) == Some(inv_id)
                    || (restored_ids.contains(&id)
                        && world.objects().get_obj_ref(id, world.names(), "OwnerInventory")
                            .is_some_and(|owner| obj_ref_matches(world, &owner, inv_id)))
            })
            .collect();
        for old_id in old_items {
            world.destroy(old_id);
        }
        world.flush_pending_kill();

        for item in &p.inventory.items {
            if let Some(&existing_id) = p.item_world_ids.get(&item.id)
                && kept_world_ids.contains(&existing_id)
            {
                continue;
            }
            let item_obj = world.spawn_actor(&item.class_name, loc);
            new_item_ids.push((item.id, item_obj));
            if p.equipped_item_id == Some(item.id) {
                held = Some((item_obj, item));
            }
            let _ = world.objects_mut().set_outer(item_obj, inv_id);
            let _ = world.set_prop_str(item_obj, "OpenArkOwnerSteamId", &sid_str);
            let _ = world.set_prop_str(item_obj, "OpenArkItemId", &item.id.to_string());
            set_world_u32_prop(world, item_obj, "ItemQuantity", item.quantity.max(1));
            crate::live_world_sync::write_weapon_clip(world, item_obj, item);
            crate::live_world_sync::write_spoil_deadline(
                world, item_obj, p.inventory.item_spoiling_time(item, self.rules.global_spoiling_time_multiplier),
                item.remaining_spoil_time,
            );
            if item.custom_item_id != 0 {
                set_world_i32_prop(world, item_obj, "CustomItemID", item.custom_item_id);
            }
            if let Some(&slot) = p.hotbar_slots.get(&item.id) {
                set_world_i32_prop(world, item_obj, "SlotIndex", i32::from(slot));
            }
            if item.uses_durability {
                set_world_f32_prop(world, item_obj, "ItemDurability", item.durability);
            }
        }

        saved_weapon::persist(self, world, connection_id, p.world_pawn_id, loc, held);
        // Update `.arkprofile` in memory with live level, XP, stat points, and learned engrams.
        let extra_level = p.status.extra_character_level;
        let xp = p.status.experience_points;
        let level_pts = p.status.wild_points;
        let engrams = p.unlocked_engrams.clone();
        let remaining_ep = p.engram_points_remaining;
        let player_name = p.player_name.clone();
        let steam_id = p.steam_id;
        let team = p.targeting_team;
        let in_real_tribe = self.tribes.tribes.contains_key(&team);

        // A later save must retain these objects and their weapon links
        // even if the item was created outside the inventory dispatcher.
        if !new_item_ids.is_empty() {
            self.players.get_mut(&connection_id).unwrap().item_world_ids.extend(new_item_ids);
        }

        let profile = self.profiles.entry(sid_str.clone()).or_insert_with(|| {
            ArkProfile::new_minimal(&sid_str, steam_id, &player_name, &player_name, in_real_tribe.then_some(team), map_name)
        });
        if let Some(root) = profile.container.root_mut() {
            let _ = root.properties.mutate_struct("MyData", |md| {
                md.upsert(StrProperty::new_str("PlayerName", &player_name));
                if in_real_tribe {
                    md.upsert(StrProperty::new_i32("TribeID", team));
                }
                let _ = md.mutate_struct("MyPersistentCharacterStats", |st| {
                    st.upsert(StrProperty::new_u16(
                        "CharacterStatusComponent_ExtraCharacterLevel",
                        extra_level,
                    ));
                    st.upsert(StrProperty::new_f32(
                        "CharacterStatusComponent_ExperiencePoints",
                        xp,
                    ));
                    st.upsert(StrProperty::new_i32(
                        "PlayerState_TotalEngramPoints",
                        remaining_ep.max(0) + (engrams.len() as i32 * 3),
                    ));
                    st.upsert(StrProperty::new_i32(
                        "PlayerState_PurchasedEngramPoints",
                        engrams.len() as i32 * 3,
                    ));
                    for (idx, &pts) in level_pts.iter().enumerate() {
                        if pts > 0 {
                            st.upsert(StrProperty::new_byte(
                                "CharacterStatusComponent_NumberOfLevelUpPointsApplied",
                                idx as i32,
                                pts,
                            ));
                        }
                    }
                    if !engrams.is_empty() {
                        st.upsert(StrProperty::new_object_path_array(
                            "PlayerState_EngramBlueprints",
                            &engrams,
                        ));
                    }
                    Ok(())
                });
                Ok(())
            });
        }
    }

    /// Persists all currently connected players into `World` + `self.profiles`.
    pub fn persist_all_players(&mut self, world: &mut World, map_name: &str) {
        self.persist_ally_range_times(world);
        let cids: Vec<u32> = self.players.keys().copied().collect();
        for cid in cids {
            self.persist_player_to_world_and_profile(world, cid, map_name);
        }
    }

    /// Publishes profiles and tribes as one rollback-capable batch.
    pub fn write_profiles_to_dir(&self, save_dir: &std::path::Path) -> Result<usize, String> {
        crate::runtime::persistence::write_siblings(save_dir, self, true)
    }

    /// Publishes only the tribe files.
    pub fn write_tribes_to_dir(&self, save_dir: &std::path::Path) -> Result<usize, String> {
        crate::runtime::persistence::write_siblings(save_dir, self, false)
    }

}

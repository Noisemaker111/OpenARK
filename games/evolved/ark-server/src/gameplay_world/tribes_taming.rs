use super::*;

impl GameplayWorld {
    /// Creates a new tribe owned by `connection_id`, persists it into `self.tribe_files`
    /// (`.arktribe`), updates the player's profile, pawn, tamed dinos & structures, and returns
    /// `(tribe_id, tribe_name)`.
    pub fn create_tribe(
        &mut self,
        world: &mut World,
        connection_id: u32,
        tribe_name: &str,
        map_name: &str,
    ) -> Option<(i32, String)> {
        let clean_name = tribe_name.trim();
        let final_name = if clean_name.is_empty() {
            "OpenARK Tribe".to_string()
        } else {
            clean_name.to_string()
        };
        let (steam_id, player_name, old_team, pawn_id) = {
            let p = self.players.get(&connection_id)?;
            (p.steam_id, p.player_name.clone(), p.targeting_team, p.world_pawn_id)
        };
        let player_data_id = self
            .profiles
            .get(&steam_id.to_string())
            .and_then(|pr| pr.player_data_id())
            .filter(|&id| id != 0)
            .unwrap_or(u64::from(connection_id.max(1))) as u32;

        while self.tribes.tribes.contains_key(&self.next_tribe_id)
            || self.tribe_files.contains_key(&self.next_tribe_id)
        {
            self.next_tribe_id = self.next_tribe_id.saturating_add(1);
        }
        let tid = self.next_tribe_id;
        self.next_tribe_id = self.next_tribe_id.saturating_add(1);

        self.tribes.create_tribe(
            tid,
            final_name.clone(),
            u64::from(player_data_id),
            TribeGovernance::default(),
        );
        let tribe_file = ArkTribe::new_minimal(tid, &final_name, player_data_id, &player_name, map_name);
        self.tribe_files.insert(tid, tribe_file);

        if let Some(p) = self.players.get_mut(&connection_id) {
            p.targeting_team = tid;
            p.tribe_name = final_name.clone();
        }
        set_world_i32_prop(world, pawn_id, "TargetingTeam", tid);
        let _ = world.set_prop_str(pawn_id, "TribeName", &final_name);

        if let Some(profile) = self.profiles.get_mut(&steam_id.to_string()) {
            let _ = profile.set_tribe_id(tid);
        }

        // Transfer player's existing personal structures & tamed dinos into the new tribe.
        for (&sid, st) in &mut self.structures {
            if st.targeting_team == old_team {
                st.targeting_team = tid;
                set_world_i32_prop(world, sid, "TargetingTeam", tid);
            }
        }
        for (&did, stub) in &mut self.dino_stubs {
            if stub.is_tamed && stub.team == TargetingTeam::Tribe(old_team as u32) {
                stub.team = TargetingTeam::Tribe(tid as u32);
                stub.owner_tribe = Some(tid as u32);
                set_world_i32_prop(world, did, "TargetingTeam", tid);
                let _ = world.set_prop_str(did, "TribeName", &final_name);
                let _ = world.set_prop_str(did, "TamerString", &final_name);
            }
        }

        Some((tid, final_name))
    }

    /// Adds `connection_id` to an existing tribe `tribe_id`, updating `.arktribe` membership &
    /// tribe log, `.arkprofile`, and pawn `TargetingTeam`/`TribeName`.
    pub fn join_tribe(
        &mut self,
        world: &mut World,
        connection_id: u32,
        tribe_id: i32,
    ) -> Option<(i32, String)> {
        let tribe_name = self.tribes.tribes.get(&tribe_id)?.name.clone();
        let (steam_id, player_name, pawn_id) = {
            let p = self.players.get(&connection_id)?;
            (p.steam_id, p.player_name.clone(), p.world_pawn_id)
        };
        let player_data_id = self
            .profiles
            .get(&steam_id.to_string())
            .and_then(|pr| pr.player_data_id())
            .filter(|&id| id != 0)
            .unwrap_or(u64::from(connection_id.max(1))) as u32;

        self.tribes.add_member(tribe_id, u64::from(player_data_id), false, 0);
        if let Some(tf) = self.tribe_files.get_mut(&tribe_id) {
            if let Some(root) = tf.container.root_mut() {
                let _ = root.properties.mutate_struct("TribeData", |td| {
                    let mut names = td
                        .find("MembersPlayerName")
                        .and_then(|p| p.as_string_array().ok())
                        .unwrap_or_default();
                    let mut ids = td
                        .find("MembersPlayerDataID")
                        .and_then(|p| p.as_u32_array().ok())
                        .unwrap_or_default();
                    if !ids.contains(&player_data_id) {
                        names.push(player_name.clone());
                        ids.push(player_data_id);
                        td.upsert(StrProperty::new_string_array("MembersPlayerName", &names));
                        td.upsert(StrProperty::new_u32_array("MembersPlayerDataID", &ids));
                    }
                    Ok(())
                });
            }
            let _ = tf.append_tribe_log(&format!("Day 1, 00:00:00: {player_name} joined the Tribe!"));
        }

        if let Some(p) = self.players.get_mut(&connection_id) {
            p.targeting_team = tribe_id;
            p.tribe_name = tribe_name.clone();
        }
        set_world_i32_prop(world, pawn_id, "TargetingTeam", tribe_id);
        let _ = world.set_prop_str(pawn_id, "TribeName", &tribe_name);
        if let Some(profile) = self.profiles.get_mut(&steam_id.to_string()) {
            let _ = profile.set_tribe_id(tribe_id);
        }
        Some((tribe_id, tribe_name))
    }

    /// Finds an existing tribe ID by case-insensitive tribe name or numeric ID string.
    pub fn find_tribe_by_name(&self, query: &str) -> Option<i32> {
        let q = query.trim();
        if let Ok(tid) = q.parse::<i32>()
            && self.tribes.tribes.contains_key(&tid)
        {
            return Some(tid);
        }
        self.tribes
            .tribes
            .iter()
            .find(|(_, t)| t.name.eq_ignore_ascii_case(q))
            .map(|(&tid, _)| tid)
    }

    /// Removes `connection_id` from their current tribe back to a personal targeting team.
    pub fn leave_tribe(&mut self, world: &mut World, connection_id: u32) -> Option<i32> {
        let (steam_id, pawn_id) = {
            let p = self.players.get(&connection_id)?;
            (p.steam_id, p.world_pawn_id)
        };
        // Stock solo team after leaving a tribe: back to `LinkedPlayerDataID`.
        let player_data_id = self
            .profiles
            .get(&steam_id.to_string())
            .and_then(ArkProfile::player_data_id)
            .filter(|&id| id != 0)
            .unwrap_or(steam_id);
        let personal_team = solo_targeting_team(player_data_id);
        if let Some(p) = self.players.get_mut(&connection_id) {
            p.targeting_team = personal_team;
            p.tribe_name.clear();
        }
        set_world_i32_prop(world, pawn_id, "TargetingTeam", personal_team);
        let _ = world.set_prop_str(pawn_id, "TribeName", "");
        if let Some(profile) = self.profiles.get_mut(&steam_id.to_string()) {
            let _ = profile.set_tribe_id(0);
        }
        Some(personal_team)
    }

    /// Authoritatively tames a wild dino for `connection_id` (or spawns a grounded rideable
    /// `Para_Character_BP_C` 420 cm in front of the player when `target_id` is `None` and no
    /// rideable wild dino is within 3,500 cm). Updates `TargetingTeam`, `TamerString`,
    /// `TamedName`, `OwningPlayerName`, `OwningPlayerID`, `bCheatForceTameRide`, and ensures
    /// the dino has a live `Inventory`.
    /// `cheat SpawnDino`/`Summon`: normalizes a Blueprint path or bare class
    /// name to a `*_C` class, spawns a wild dino 420 cm in front of the
    /// player (ground-snapped via physics trace, like the tame fallback),
    /// and registers its status/stub so AI, combat, and sync treat it as a
    /// normal wild spawn. `level` distributes wild level points round-robin.
    pub fn cheat_spawn_dino(
        &mut self,
        world: &mut World,
        physics: &PhysicsWorld,
        connection_id: u32,
        blueprint: &str,
        level: i32,
    ) -> Option<ObjectId> {
        let cls = cheat_normalize_class_name(blueprint);
        if cls.is_empty() {
            return None;
        }
        let p = self.players.get(&connection_id)?;
        let player_loc = [
            p.movement.location.x,
            p.movement.location.y,
            p.movement.location.z,
        ];
        let player_yaw = p.movement.rotation.yaw;
        let rad = player_yaw.to_radians();
        let sx = player_loc[0] + rad.cos() * 420.0;
        let sy = player_loc[1] + rad.sin() * 420.0;
        let mut sz = player_loc[2];
        if physics.scene.body_count() > 0
            && let Some(hit) = physics.line_trace(
                MoveVec3::new(sx, sy, sz + 1_000.0),
                MoveVec3::new(sx, sy, sz - 2_000.0),
            )
            && !hit.start_penetrating
        {
            sz = hit.impact_point.z + 110.0;
        }
        let dino_id = world.spawn_actor(&cls, [sx, sy, sz, 0.0, player_yaw, 0.0]);
        let dino_id1 = self.next_spawned_dino_id;
        self.next_spawned_dino_id = self.next_spawned_dino_id.wrapping_add(1);
        set_world_u32_prop(world, dino_id, "DinoID1", dino_id1);
        set_world_u32_prop(world, dino_id, "DinoID2", 1);
        set_world_f32_prop(world, dino_id, "WildRandomScale", 1.0);
        let defaults = self.world_cdos.species_status_defaults(&cls);
        let mut wild_points = [0u8; STAT_COUNT];
        for i in 0..(level - 1).max(0) {
            let slot = (i as usize) % STAT_COUNT;
            wild_points[slot] = wild_points[slot].saturating_add(1);
        }
        let st = CharacterStatus::new(
            defaults,
            wild_points,
            false,
            &self.rules.stat_multipliers,
        );
        self.statuses.insert(dino_id, st);
        let classification = classify_wild_dino(&cls);
        let cooked_flags = self
            .stasis_range_multipliers
            .get(&format!(
                "{META_FLAGS_PREFIX}{}",
                cls.to_ascii_lowercase()
            ))
            .copied()
            .unwrap_or(0.0) as u32;
        let is_land_walker = classification.habitat == DinoHabitat::Land
            && (cooked_flags & (DINO_FLAG_FLYER | DINO_FLAG_WATER)) == 0
            && !crate::cdo_compiler::stem_has_token(&cls, "bee_queen");
        let stasis_mult = self.stasis_range_multipliers.get(&cls.to_ascii_lowercase()).copied()
            .filter(|m| m.is_finite() && *m > 0.0).unwrap_or(1.0);
        self.max_dino_stasis_mult = self.max_dino_stasis_mult.max(stasis_mult);
        self.dino_stubs.insert(
            dino_id,
            StasisedDino {
                pos: [sx, sy, sz],
                team: TargetingTeam::Wild(1),
                is_tamed: false,
                owner_tribe: None,
                is_herbivore_flee: classification.temperament == DinoTemperament::HerbivoreFlee,
                habitat: classification.habitat,
                is_land_walker,
                bad_floor_penetrations: 0,
                ground_clearance_z: Some(110.0),
                stasis_mult,
                tick_id: None,
            },
        );
        Some(dino_id)
    }

    /// `cheat GiveItem`: creates a fresh item of the named class and adds it
    /// to the player's inventory. Returns the created item for replication.
    pub fn cheat_give_item(
        &mut self,
        connection_id: u32,
        class_name: &str,
        quantity: u32,
    ) -> Option<PrimalItem> {
        let cls = cheat_normalize_class_name(class_name);
        if cls.is_empty() {
            return None;
        }
        let new_id = self.alloc_item_id();
        let item = self.make_item(new_id, &cls, quantity.max(1));
        let global_spoil = self.rules.global_spoiling_time_multiplier;
        let p = self.players.get_mut(&connection_id)?;
        p.inventory.add_item(item.clone(), global_spoil);
        Some(item)
    }

    pub fn tame_dino(
        &mut self,
        world: &mut World,
        physics: &PhysicsWorld,
        connection_id: u32,
        target_id: Option<ObjectId>,
        custom_name: Option<&str>,
    ) -> Option<TamedDinoOutcome> {
        let (player_loc, player_yaw, player_name, tribe_name, team, steam_id) = {
            let p = self.players.get(&connection_id)?;
            (
                [p.movement.location.x, p.movement.location.y, p.movement.location.z],
                p.movement.rotation.yaw,
                p.player_name.clone(),
                p.tribe_name.clone(),
                p.targeting_team,
                p.steam_id,
            )
        };
        let owner_id = self
            .profiles
            .get(&steam_id.to_string())
            .and_then(|pr| pr.player_data_id())
            .filter(|&id| id != 0)
            .unwrap_or(u64::from(connection_id.max(1))) as i32;

        let is_rideable_class = |cls: &str| -> bool {
            crate::cdo_compiler::is_rideable_species_class_name(cls)
        };

        let chosen_id = if let Some(tid) = target_id
            && world.objects().is_active(tid)
            && self.dino_stubs.contains_key(&tid)
        {
            tid
        } else {
            let mut best: Option<(bool, f32, ObjectId)> = None;
            for (&did, stub) in &self.dino_stubs {
                if stub.is_tamed || !stub.is_land_walker || !world.objects().is_active(did) {
                    continue;
                }
                let Some(dloc) = world.objects().location_of(did) else {
                    continue;
                };
                let dx = dloc[0] - player_loc[0];
                let dy = dloc[1] - player_loc[1];
                let dz = dloc[2] - player_loc[2];
                let d2 = dx * dx + dy * dy + dz * dz;
                if d2 > 3_500.0 * 3_500.0 {
                    continue;
                }
                let cls = world
                    .objects()
                    .class_of(did)
                    .map(|r| world.names().resolve(r))
                    .unwrap_or_default();
                let rideable = is_rideable_class(&cls);
                let better = match best {
                    None => true,
                    Some((b_ride, b_d2, _)) => (rideable && !b_ride) || (rideable == b_ride && d2 < b_d2),
                };
                if better {
                    best = Some((rideable, d2, did));
                }
            }
            if let Some((true, _, did)) = best {
                did
            } else {
                let rad = player_yaw.to_radians();
                let sx = player_loc[0] + rad.cos() * 420.0;
                let sy = player_loc[1] + rad.sin() * 420.0;
                let mut sz = player_loc[2];
                if physics.scene.body_count() > 0
                    && let Some(hit) = physics.line_trace(
                        MoveVec3::new(sx, sy, sz + 1_000.0),
                        MoveVec3::new(sx, sy, sz - 2_000.0),
                    )
                    && !hit.start_penetrating
                {
                    sz = hit.impact_point.z + 110.0;
                }
                let dino_yaw = (player_yaw + 180.0) % 360.0;
                let did = world.spawn_actor(
                    "Para_Character_BP_C",
                    [sx, sy, sz, 0.0, dino_yaw, 0.0],
                );
                let dino_id1 = self.next_spawned_dino_id;
                self.next_spawned_dino_id = self.next_spawned_dino_id.wrapping_add(1);
                set_world_u32_prop(world, did, "DinoID1", dino_id1);
                set_world_u32_prop(world, did, "DinoID2", 1);
                set_world_f32_prop(world, did, "WildRandomScale", 1.0);
                let para_defaults = self.world_cdos.species_status_defaults("Para_Character_BP_C");
                let st = CharacterStatus::new(
                    para_defaults,
                    [0u8; STAT_COUNT],
                    false,
                    &self.rules.stat_multipliers,
                );
                self.statuses.insert(did, st);
                let stasis_mult = self.stasis_range_multipliers.get("para_character_bp_c").copied()
                    .filter(|m| m.is_finite() && *m > 0.0).unwrap_or(1.0);
                self.max_dino_stasis_mult = self.max_dino_stasis_mult.max(stasis_mult);
                self.dino_stubs.insert(
                    did,
                    StasisedDino {
                        pos: [sx, sy, sz],
                        team: TargetingTeam::Wild(1),
                        is_tamed: false,
                        owner_tribe: None,
                        is_herbivore_flee: true,
                        habitat: DinoHabitat::Land,
                        is_land_walker: true,
                        bad_floor_penetrations: 0,
                        ground_clearance_z: Some(110.0),
                        stasis_mult,
                        tick_id: None,
                    },
                );
                did
            }
        };

        let cls_name = world
            .objects()
            .class_of(chosen_id)
            .map(|r| world.names().resolve(r))
            .unwrap_or_else(|| "Para_Character_BP_C".into());
        let loc = world
            .objects()
            .location_of(chosen_id)
            .map(|l| [l[0], l[1], l[2]])
            .unwrap_or(player_loc);

        let tamer_string = if tribe_name.is_empty() {
            player_name.clone()
        } else {
            tribe_name.clone()
        };
        let tamed_name = custom_name
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| "OpenARK Steed".to_string());

        set_world_i32_prop(world, chosen_id, "TargetingTeam", team);
        set_world_i32_prop(world, chosen_id, "OwningPlayerID", owner_id);
        set_world_bool_prop(world, chosen_id, "bCheatForceTameRide", true);
        set_world_bool_prop(world, chosen_id, "bIsSleeping", false);
        let _ = world.set_prop_str(chosen_id, "TamerString", &tamer_string);
        let _ = world.set_prop_str(chosen_id, "TamedName", &tamed_name);
        let _ = world.set_prop_str(chosen_id, "OwningPlayerName", &player_name);
        if !tribe_name.is_empty() {
            let _ = world.set_prop_str(chosen_id, "TribeName", &tribe_name);
        }

        if let Some(stub) = self.dino_stubs.get_mut(&chosen_id) {
            self.friendly.restore_tame(world, chosen_id);
            stub.is_tamed = true;
            stub.team = TargetingTeam::Tribe(team as u32);
            stub.owner_tribe = Some(team as u32);
        }
        if let Some(ai) = self.active_dinos.get_mut(&chosen_id) {
            ai.is_tamed = true;
            ai.team = TargetingTeam::Tribe(team as u32);
        }
        self.inventories
            .entry(chosen_id)
            .or_insert_with(|| Inventory::new(300, 400.0, ContainerSpoilPreset::TamedDino));

        Some(TamedDinoOutcome {
            world_id: chosen_id,
            class_name: cls_name,
            targeting_team: team,
            tamer_string,
            tamed_name,
            owner_name: player_name,
            owner_id,
            location: loc,
        })
    }

    /// Ensures a remote container or dino `world_id` has a live `Inventory` entry.
    pub fn ensure_remote_inventory(&mut self, world_id: ObjectId, is_dino: bool) -> &mut Inventory {
        let preset = if is_dino {
            ContainerSpoilPreset::TamedDino
        } else {
            ContainerSpoilPreset::PlayerOrGround
        };
        self.inventories
            .entry(world_id)
            .or_insert_with(|| Inventory::new(60, 400.0, preset))
    }

    /// Transfers `requested_qty` (or full stack when `<= 0`) of `item_id` from `connection_id`'s
    /// player inventory into `remote_world_id`'s inventory (campfire/container/tamed dino).
    pub fn transfer_to_remote_inventory(
        &mut self,
        connection_id: u32,
        remote_world_id: ObjectId,
        item_id: u64,
        requested_qty: i32,
    ) -> Option<InventoryTransferOutcome> {
        self.players.get(&connection_id)?.inventory.items.iter().find(|it| it.id == item_id)?;
        self.ensure_remote_inventory(remote_world_id, self.dino_stubs.contains_key(&remote_world_id));
        self.players.get_mut(&connection_id)?.transfer_stack(
            self.inventories.get_mut(&remote_world_id)?,
            TransferDirection::Deposit,
            item_id,
            requested_qty,
            self.rules.global_spoiling_time_multiplier,
            &mut self.next_live_item_id,
        )
    }

    /// Transfers `requested_qty` (or full stack when `<= 0`) of `item_id` from `remote_world_id`'s
    /// inventory into `connection_id`'s player inventory.
    pub fn transfer_from_remote_inventory(
        &mut self,
        connection_id: u32,
        remote_world_id: ObjectId,
        item_id: u64,
        requested_qty: i32,
    ) -> Option<InventoryTransferOutcome> {
        self.players.get_mut(&connection_id)?.transfer_stack(
            self.inventories.get_mut(&remote_world_id)?,
            TransferDirection::Withdraw,
            item_id,
            requested_qty,
            self.rules.global_spoiling_time_multiplier,
            &mut self.next_live_item_id,
        )
    }

    /// Builds the stock `APrimalDinoCharacter::CanRide` fact sheet for
    /// (`connection_id` -> `dino_id`) from stubs, world props, statuses, buffs and
    /// cooked species/item CDOs. Unmodeled stock state defaults to its inert value
    /// (see `mount_rules::DinoMountFacts`).
    pub fn mount_facts(
        &mut self,
        world: &World,
        connection_id: u32,
        dino_id: ObjectId,
    ) -> Option<crate::mount_rules::DinoMountFacts> {
        let stub = *self.dino_stubs.get(&dino_id)?;
        // Snapshot the player scalars the fact sheet needs (later steps borrow `self`
        // mutably for the lazily-resolved CDO caches).
        let (p_targeting_team, p_tribe_name, p_player_name, p_world_pawn_id, p_loc,
            p_equipped_item_class) = {
            let player = self.players.get(&connection_id)?;
            let equipped_class = player
                .equipped_item_id
                .and_then(|id| player.inventory.items.iter().find(|it| it.id == id))
                .map(|it| it.class_name.clone());
            (
                player.targeting_team,
                player.tribe_name.clone(),
                player.player_name.clone(),
                player.world_pawn_id,
                [player.movement.location.x, player.movement.location.y, player.movement.location.z],
                equipped_class,
            )
        };
        let species_class = world
            .objects()
            .class_of(dino_id)
            .map(|c| world.names().resolve(c))
            .unwrap_or_default();
        let species = self.world_cdos.species(&species_class);
        let (b_allow_riding, b_rider_dont_require_saddle, b_riding_requires_tamed, b_cheat_force_tame_ride,
            b_can_ride_latched, b_target_everything, _b_allow_wild_equipment, b_supports_saddle_structures,
            b_allow_riding_in_water, b_ignore_flier_restrictions, _b_flyer_caves, custom_tag,
            allow_riding_max_distance, min_stamina_for_rider, is_flyer, _is_water) = match &species {
            Some(s) => (
                s.b_allow_riding,
                s.b_rider_dont_require_saddle,
                s.b_riding_requires_tamed,
                s.b_cheat_force_tame_ride,
                s.b_can_ride_latched,
                s.b_target_everything,
                s.b_allow_wild_dino_equipment,
                s.b_supports_saddle_structures,
                s.b_allow_riding_in_water,
                s.b_ignore_flier_riding_restrictions,
                s.b_flyer_allow_riding_in_caves,
                if s.custom_tag.is_empty()
                    && crate::cdo_compiler::name_has_token(&species_class, "managarmr")
                {
                    "Managarmr".to_string()
                } else {
                    s.custom_tag.clone()
                },
                s.allow_riding_max_distance,
                s.min_stamina_for_rider,
                s.is_flyer_dino,
                s.is_water_dino,
            ),
            None => {
                let classification = self.classify_wild_dino_class(&species_class);
                (
                    crate::cdo_compiler::is_rideable_species_class_name(&species_class),
                    false,
                    true,
                    false,
                    false,
                    false,
                    false,
                    crate::world_cdo::is_platform_base_class(&species_class),
                    true,
                    false,
                    false,
                    if crate::cdo_compiler::name_has_token(&species_class, "managarmr") {
                        "Managarmr".to_string()
                    } else {
                        String::new()
                    },
                    100.0,
                    0.0,
                    matches!(classification.habitat, DinoHabitat::Flyer { .. }),
                    classification.habitat.is_water(),
                )
            }
        };
        let _ = b_supports_saddle_structures;
        let targeting_team = world
            .objects()
            .get_i32(dino_id, world.names(), "TargetingTeam")
            .unwrap_or(match stub.team {
                TargetingTeam::Tribe(n) => n as i32,
                TargetingTeam::Wild(n) => n as i32,
            });
        let is_baby = world
            .objects()
            .get_f32(dino_id, world.names(), "BabyAge")
            .is_some_and(|age| age < 1.0);
        let status = self.statuses.get(&dino_id);
        let torpor_idx = Stat::Torpidity.index();
        let stamina_idx = Stat::Stamina.index();
        let unconscious = status.is_some_and(|s| {
            s.flags.unconscious
                || (s.max_values[torpor_idx] > 0.0
                    && s.current_values[torpor_idx] >= s.max_values[torpor_idx])
        }) || world
            .objects()
            .get_bool(dino_id, world.names(), "bIsSleeping")
            .unwrap_or(false);
        let stamina_current_plus_max = match status {
            Some(s) => s.current_values[stamina_idx] + s.max_values[stamina_idx],
            None => 0.0,
        };
        let saddle_equipped = self.dino_saddles.contains_key(&dino_id)
            || self
                .inventories
                .get(&dino_id)
                .is_some_and(|inv| {
                    inv.equipped
                        .iter()
                        .any(|it| crate::cdo_compiler::name_has_token(&it.class_name, "saddle"))
                })
            || world
                .objects()
                .get_f32(dino_id, world.names(), "SaddleArmor")
                .is_some_and(|a| a > 0.0);
        let current_rider = self
            .players
            .iter()
            .find(|(_, p)| p.mounted_dino == Some(dino_id))
            .map(|(cid, _)| *cid);
        let rider_is_of_tribe = stub.team == TargetingTeam::Tribe(p_targeting_team as u32);
        // RemoteInventoryAllowViewing, whole-function port inputs.
        let owning_player_id = world
            .objects()
            .get_i32(dino_id, world.names(), "OwningPlayerID")
            .unwrap_or(0);
        let controller_data_id = if rider_is_of_tribe && owning_player_id != 0 {
            owning_player_id as i64
        } else {
            -1
        };
        let in_tribe = !p_tribe_name.is_empty()
            || self.tribe_files.values().any(|tf| {
                tf.members_player_names().iter().any(|n| n == &p_player_name)
            });
        let remote_viewing = crate::mount_rules::remote_inventory_allow_viewing(
            &crate::mount_rules::RemoteViewFacts {
                has_controller: true,
                targeting_team,
                is_wild_owned: false,
                owning_player_id,
                controller_player_data_id: controller_data_id,
                controller_in_tribe: in_tribe,
                // TribeGovern_DinoOwnership read not yet wired from .arktribe gov
                // ranks; deny-by-default (2) keeps non-owners honest until it lands.
                tribe_dino_ownership: 2,
                linked_player_matches_owner: rider_is_of_tribe && owning_player_id != 0,
            },
        );
        let player_buffs_grappled = self
            .buffs
            .get(&p_world_pawn_id)
            .is_some_and(|c| {
                c.active
                    .iter()
                    .any(|b| crate::cdo_compiler::name_has_token(&b.def.class_name, "grappled"))
            });
        let rider_weapon_prevents_inventory = p_equipped_item_class
            .as_deref()
            .and_then(|c| self.item_cdos.item_cdo_facts(c))
            .is_some_and(|f| f.b_prevent_opening_inventory);
        let dloc = world.objects().location_of(dino_id).unwrap_or([0.0; 6]);
        let ploc = p_loc;
        let distance_cm = ((ploc[0] - dloc[0]).powi(2)
            + (ploc[1] - dloc[1]).powi(2)
            + (ploc[2] - dloc[2]).powi(2))
        .sqrt();
        let is_vehicle = crate::world_cdo::is_platform_base_class(&species_class)
            || crate::cdo_compiler::stem_has_any_token(&species_class, &["ship", "vehicle"]);
        Some(crate::mount_rules::DinoMountFacts {
            is_vehicle,
            world_disable_dino_riding: self.rules.disable_dino_riding,
            is_latched: false,
            b_can_ride_latched,
            dino_is_carried: false,
            current_rider,
            candidate_rider: Some(connection_id),
            dino_is_immobilized: false,
            has_buff_preventing_clear_rider_on_immobilized: false,
            is_baby,
            b_target_everything,
            is_flyer_dino: is_flyer,
            custom_tag,
            b_ignore_flier_riding_restrictions: b_ignore_flier_restrictions,
            b_cheat_force_tame_ride,
            world_b_allow_riding_fliers: self.rules.allow_riding_fliers,
            mission_can_ride: None,
            rider_has_grappled_buff: player_buffs_grappled,
            b_rider_dont_require_saddle,
            saddle_equipped,
            rider_any_buff_prevent_riding: false,
            dino_buff_prevents_riding_instigator: false,
            b_allow_riding: b_allow_riding
                || (species.is_none() && stub.is_tamed && b_supports_saddle_structures),
            rider_present: true,
            rider_is_carried: false,
            dino_is_conscious: !unconscious,
            rider_is_immobilized: false,
            current_rider_valid: current_rider.is_some(),
            targeting_team,
            b_riding_requires_tamed,
            rider_is_of_tribe,
            min_stamina_for_rider,
            stamina_current_plus_max,
            b_allow_riding_in_water,
            // No water-surface model yet: submerged stays false (aquatic species set
            // bAllowRidingInWater in stock, so the gate rarely binds either way).
            dino_is_submerged: false,
            allow_riding_max_distance,
            distance_cm,
            bounds_radius_xz_cm: 0.0,
            remote_inventory_allow_viewing: remote_viewing,
            trace_no_hit: true,
            saddle_struct_saddle_present: self.dino_saddles.contains_key(&dino_id),
            trace_hit_is_this_dino: None,
            trace_hit_actor_is_structure: false,
            trace_hit_structure_saddle_dino_is_this: false,
            flyer_cave_restricted: false,
            bp_prevent_riding: false,
            rider_grap_hook_pulling_me: false,
            rider_weapon_prevents_inventory,
        })
    }

    /// Mounts `connection_id` onto `dino_id` iff stock `CanRide` passes (whole-function
    /// port in `mount_rules::can_ride`). Rejection reasons land in
    /// `mount_last_reject` for diagnostics.
    pub fn mount_dino(
        &mut self,
        world: &mut World,
        connection_id: u32,
        dino_id: ObjectId,
        dino_guid: NetworkGuid,
    ) -> bool {
        let Some(stub) = self.dino_stubs.get(&dino_id).copied() else {
            return false;
        };
        let already = self
            .players
            .get(&connection_id)
            .is_some_and(|p| p.mounted_dino == Some(dino_id));
        if already {
            return true;
        }
        let Some(facts) = self.mount_facts(world, connection_id, dino_id) else {
            return false;
        };
        let outcome = crate::mount_rules::can_ride(&facts, false);
        if !outcome.can_ride {
            let reason = if !facts.saddle_equipped
                && !facts.b_rider_dont_require_saddle
                && !facts.b_cheat_force_tame_ride
            {
                "CanRide: no dino saddle equipped".to_string()
            } else if !stub.is_tamed {
                "CanRide: dino not tamed".to_string()
            } else if facts.is_baby {
                "CanRide: dino is a baby".to_string()
            } else if !facts.dino_is_conscious {
                "CanRide: dino unconscious".to_string()
            } else if !facts.b_allow_riding {
                "CanRide: species cannot be ridden".to_string()
            } else if !facts.rider_is_of_tribe && facts.b_riding_requires_tamed {
                "CanRide: not your tribe's tame".to_string()
            } else {
                format!(
                    "CanRide: refused (saddle={} in_range={} baby={} conscious={} flyer={})",
                    outcome.has_saddle,
                    outcome.in_range,
                    facts.is_baby,
                    facts.dino_is_conscious,
                    facts.is_flyer_dino
                )
            };
            eprintln!("net: mount refused cid={connection_id} dino={dino_id:?}: {reason}");
            self.mount_last_reject.insert(connection_id, reason);
            return false;
        }
        self.mount_last_reject.remove(&connection_id);
        let Some(p) = self.players.get_mut(&connection_id) else {
            return false;
        };
        p.mounted_dino = Some(dino_id);
        p.mounted_dino_guid = Some(dino_guid);
        if let Some(dloc) = world.objects().location_of(dino_id) {
            p.movement.location = MoveVec3::new(dloc[0], dloc[1], dloc[2] + 90.0);
            let _ = world
                .objects_mut()
                .set_location(p.world_pawn_id, [dloc[0], dloc[1], dloc[2] + 90.0, dloc[3], dloc[4], dloc[5]]);
        }
        self.init_mounted_state(connection_id, world, dino_id);
        true
    }

    /// Keeps platform-based structures glued to their moving bases (raft/platform
    /// saddles). Returns moved structure ids for caller-side wire resync. Called once
    /// per runtime tick; a no-op while nothing is based.
    pub fn sync_platform_basing(&self, world: &mut World) -> Vec<ObjectId> {
        self.platform_basing.sync(world)
    }

    /// Dismounts `connection_id` from their currently mounted dino onto grounded terrain beside it.
    pub fn dismount_dino(
        &mut self,
        world: &mut World,
        physics: &PhysicsWorld,
        connection_id: u32,
    ) -> Option<(ObjectId, NetworkGuid, [f32; 3])> {
        let p = self.players.get_mut(&connection_id)?;
        p.mounted_state = None;
        let dino_id = p.mounted_dino.take()?;
        let dino_guid = p.mounted_dino_guid.take().unwrap_or(NetworkGuid::INVALID);
        let base = world
            .objects()
            .location_of(dino_id)
            .map(|l| [l[0], l[1], l[2]])
            .unwrap_or([p.movement.location.x, p.movement.location.y, p.movement.location.z]);
        let mut dismount_pos = [base[0] + 180.0, base[1], base[2] + 20.0];
        if physics.scene.body_count() > 0
            && let Some(hit) = physics.line_trace(
                MoveVec3::new(dismount_pos[0], dismount_pos[1], dismount_pos[2] + 500.0),
                MoveVec3::new(dismount_pos[0], dismount_pos[1], dismount_pos[2] - 1_000.0),
            )
            && !hit.start_penetrating
        {
            dismount_pos[2] = hit.impact_point.z + 98.0;
        }
        p.movement.location = MoveVec3::new(dismount_pos[0], dismount_pos[1], dismount_pos[2]);
        p.movement.velocity = MoveVec3::ZERO;
        let rot = p.movement.rotation;
        let _ = world.objects_mut().set_location(
            p.world_pawn_id,
            [dismount_pos[0], dismount_pos[1], dismount_pos[2], rot.pitch, rot.yaw, rot.roll],
        );
        Some((dino_id, dino_guid, dismount_pos))
    }

    /// Moves a player's currently mounted dino forward by `forward_cm` along its yaw on grounded
    /// terrain (used by authoritative ride-step actions in addition to live `ServerMove`).
    pub fn ride_step(
        &mut self,
        world: &mut World,
        physics: &PhysicsWorld,
        connection_id: u32,
        forward_cm: f32,
    ) -> Option<(ObjectId, [f32; 3], [f32; 3])> {
        let (dino_id, pawn_id) = {
            let p = self.players.get(&connection_id)?;
            (p.mounted_dino?, p.world_pawn_id)
        };
        let dloc = world.objects().location_of(dino_id)?;
        let yaw_rad = dloc[4].to_radians();
        let nx = dloc[0] + yaw_rad.cos() * forward_cm;
        let ny = dloc[1] + yaw_rad.sin() * forward_cm;
        let mut nz = dloc[2];
        if physics.scene.body_count() > 0
            && let Some(hit) = physics.line_trace(
                MoveVec3::new(nx, ny, nz + 600.0),
                MoveVec3::new(nx, ny, nz - 1_200.0),
            )
            && !hit.start_penetrating
        {
            nz = hit.impact_point.z + 110.0;
        }
        let rot = [dloc[3], dloc[4], dloc[5]];
        let _ = world
            .objects_mut()
            .set_location(dino_id, [nx, ny, nz, rot[0], rot[1], rot[2]]);
        if let Some(stub) = self.dino_stubs.get_mut(&dino_id) {
            stub.pos = [nx, ny, nz];
        }
        if let Some(ai) = self.active_dinos.get_mut(&dino_id) {
            ai.pos = AiVec3::new(nx, ny, nz);
        }
        if let Some(p) = self.players.get_mut(&connection_id) {
            p.movement.location = MoveVec3::new(nx, ny, nz + 90.0);
        }
        let _ = world
            .objects_mut()
            .set_location(pawn_id, [nx, ny, nz + 90.0, rot[0], rot[1], rot[2]]);
        Some((dino_id, [nx, ny, nz], rot))
    }

}

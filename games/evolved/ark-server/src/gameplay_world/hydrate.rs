use super::*;

impl GameplayWorld {
    /// Hydrates all gameplay actors/components from `world` into compact typed subsystems
    /// and registers UE 4.5 tick groups & periodic `FTimerManager` timers.
    pub fn hydrate_from_world(
        &mut self,
        world: &mut World,
        auto_save_minutes: f32,
    ) -> HydrationReport {
        self.foundations.reset();
        let mut report = HydrationReport {
            total_world_objects: world.objects().len(),
            profiles_loaded: self.profiles.len(),
            tribes_loaded: self.tribe_files.len(),
            ..HydrationReport::default()
        };

        let world_time = world.clock().world_time_seconds();
        let all_ids: Vec<ObjectId> = world.objects().iter_ids().collect();

        // Saved day clock: stock `.ark` persists `DayNumber`/`DayTime` on the
        // `ShooterGameState` object (never derived from `world_time / 86400`).
        self.adopt_saved_day_clock(world);

        // Mount pre-pass (stock basing + saddle ground truth from the save):
        // - equipped saddle items (`bEquippedItem` + OwnerInventory -> dino) feed
        //   `dino_saddles`, the source for the CanRide saddle gate;
        // - structures carrying a `SaddleDino` weak ref register platform basing so
        //   they ride their platform/raft (`SetDinoSaddleAttachment` saved state).
        {
            let resolve_ref = |world: &World, id: ObjectId, prop: &str| -> Option<ObjectId> {
                let SavedObjRef::Index(idx) = world.objects().get_obj_ref(id, world.names(), prop)? else {
                    return None;
                };
                if idx < 0 {
                    return None;
                }
                world.objects().resolve_save_index(idx).or_else(|| {
                    let direct = ObjectId {
                        index: idx as u32,
                        generation: 0,
                    };
                    world.objects().is_active(direct).then_some(direct)
                })
            };
            for &id in &all_ids {
                if !world.objects().is_active(id) {
                    continue;
                }
                let kind = world.objects().kind_of(id).unwrap_or(ObjectKind::Object);
                if kind == ObjectKind::Structure {
                    if let Some(base) = resolve_ref(world, id, "SaddleDino") {
                        let mut basing = std::mem::take(&mut self.platform_basing);
                        basing.hydrate_from_saved(world, id, Some(base));
                        self.platform_basing = basing;
                    }
                    continue;
                }
                let cls = world
                    .objects()
                    .class_of(id)
                    .map(|c| world.names().resolve(c))
                    .unwrap_or_default();
                if cls.is_empty() || !crate::cdo_compiler::name_has_token(&cls, "saddle") {
                    continue;
                }
                if world.objects().get_bool(id, world.names(), "bEquippedItem") != Some(true) {
                    continue;
                }
                let Some(inv) = resolve_ref(world, id, "OwnerInventory") else {
                    continue;
                };
                if let Some(dino) = world.objects().outer_of(inv)
                    && world.objects().kind_of(dino) == Some(ObjectKind::Dino)
                {
                    self.dino_saddles.insert(dino, cls);
                }
            }
        }

        // Pre-pass: map saved dino status components to their owning species + tamed flag so
        // status hydration installs the real per-species `StatusSpeciesDefaults` instead of
        // the old Rex default for every dino.
        let mut dino_classes: HashMap<ObjectId, (String, bool)> = HashMap::new();
        for &id in &all_ids {
            if world.objects().kind_of(id) != Some(ObjectKind::Dino)
                || !world.objects().is_active(id)
            {
                continue;
            }
            let Some(cls_ref) = world.objects().class_of(id) else {
                continue;
            };
            let cls = world.names().resolve(cls_ref);
            let team = world
                .objects()
                .get_i32(id, world.names(), "TargetingTeam")
                .unwrap_or(0);
            dino_classes.insert(id, (cls, team >= 50_000));
        }
        let mut status_owners = HashMap::new();
        let mut dinos_with_status: HashSet<ObjectId> = HashSet::new();
        for &id in &all_ids {
            if !world.objects().is_active(id) {
                continue;
            }
            let kind = world.objects().kind_of(id).unwrap_or(ObjectKind::Object);
            if dino_classes.contains_key(&id) {
                if let Some(SavedObjRef::Index(idx)) = world
                    .objects()
                    .get_obj_ref(id, world.names(), "MyCharacterStatusComponent")
                    && idx >= 0
                {
                    let resolved = world
                        .objects()
                        .resolve_save_index(idx)
                        .or_else(|| {
                            let direct = ObjectId {
                                index: idx as u32,
                                generation: 0,
                            };
                            world.objects().is_active(direct).then_some(direct)
                        });
                    if let Some(sid) = resolved {
                        status_owners.insert(sid, id);
                        dinos_with_status.insert(id);
                    }
                }
                for child in world.objects().children_of(id) {
                    if !world.objects().is_active(child) {
                        continue;
                    }
                    let is_status = world
                        .objects()
                        .kind_of(child)
                        == Some(ObjectKind::DinoStatus)
                        || world
                            .objects()
                            .class_of(child)
                            .map(|c| crate::cdo_compiler::is_status_component_class_name(&world.names().resolve(c)))
                            .unwrap_or(false);
                    if is_status {
                        status_owners.insert(child, id);
                        dinos_with_status.insert(id);
                    }
                }
            } else if kind == ObjectKind::DinoStatus
                && let Some(outer) = world.objects().outer_of(id)
                && dino_classes.contains_key(&outer)
            {
                status_owners.insert(id, outer);
                dinos_with_status.insert(outer);
            }
        }

        let (structure_ids, aliases) = crate::live_world_sync::structure_ids(world, &all_ids);
        self.structure_aliases = aliases;
        self.reserved_structure_ids = structure_ids.values().copied().collect();
        let mut next_item_id: u64 = 1;
        let mut loose_items: Vec<(ObjectId, PrimalItem)> = Vec::new();
        let mut spawner_ids = Vec::new();
        let mut orphaned_horde_walls: Vec<ObjectId> = Vec::new();
        let has_active_horde_event = all_ids.iter().any(|&id| {
            world.objects().class_of(id).is_some_and(|c| {
                let cl = world.names().resolve(c);
                (crate::cdo_compiler::stem_has_token(&cl, "elementnode")
                    || crate::cdo_compiler::stem_has_token(&cl, "supplycrate_base_horde"))
                    && crate::cdo_compiler::stem_has_token(&cl, "horde")
            })
        });

        // Species data is constant for this load. Keep the memo local so
        // another save, new mod mounts or hot reloads always resolve afresh.
        let mut species = HashMap::new();
        let mut status_defaults = HashMap::new();
        for id in all_ids {
            let Some(class_ref) = world.objects().class_of(id) else {
                continue;
            };
            let class_name = world.names().resolve(class_ref);
            let kind = world.objects().kind_of(id).unwrap_or(ObjectKind::Object);
            let lower = class_name.to_ascii_lowercase();

            match kind {
                ObjectKind::Dino => {
                    let loc = world.objects().location_of(id).unwrap_or([0.0; 6]);
                    let saved_team = world
                        .objects()
                        .get_i32(id, world.names(), "TargetingTeam")
                        .and_then(|team| u32::try_from(team).ok());
                    // The wild/tribe boundary classifies an ID, it doesn't
                    // replace every saved wild species' team with 1.
                    let team = TargetingTeam::from_raw_team_id(saved_team.unwrap_or(1));
                    let is_tamed = team.is_tribe();
                    let (classification, stasis_mult, is_ground_species) = *species.entry(class_ref).or_insert_with(|| {
                        let mult = self.stasis_range_multipliers.get(&lower).copied()
                            .filter(|m| m.is_finite() && *m > 0.0).unwrap_or(1.0);
                        let classification = self.classify_wild_dino_class(&class_name);
                        let flags = self.stasis_range_multipliers.get(&format!("{META_FLAGS_PREFIX}{lower}"))
                            .copied().unwrap_or(0.0) as u32;
                        let ground = classification.habitat == DinoHabitat::Land
                            && (flags & (DINO_FLAG_FLYER | DINO_FLAG_WATER)) == 0
                            && !crate::cdo_compiler::stem_has_token(&class_name, "bee_queen");
                        (classification, mult, ground)
                    });
                    let is_herbivore_flee =
                        classification.temperament == DinoTemperament::HerbivoreFlee;
                    if is_tamed {
                        self.friendly.restore_tame(world, id);
                        report.tamed_dinos += 1;
                    } else {
                        report.wild_dinos += 1;
                    }
                    let is_land_walker = !is_tamed && is_ground_species;
                    // All dinos start stasised at boot (0 players) matching stock ARK
                    // `AWorldSettings::ShouldStasis`; waking around players registers their
                    // `TickScheduler` function and materializes `DinoAIController` lazily.
                    self.max_dino_stasis_mult = self.max_dino_stasis_mult.max(stasis_mult);
                    self.dino_stubs.insert(
                        id,
                        StasisedDino {
                            pos: [loc[0], loc[1], loc[2]],
                            team,
                            is_tamed,
                            owner_tribe: is_tamed.then_some(team.raw_team_id()),
                            is_herbivore_flee,
                            habitat: classification.habitat,
                            is_land_walker,
                            bad_floor_penetrations: 0,
                            ground_clearance_z: None,
                            stasis_mult,
                            tick_id: None,
                        },
                    );
                    report.dinos_hydrated += 1;
                }
                ObjectKind::Structure => {
                    // Extinction `ElementWall_Horde_C::ReceiveBeginPlay` calls `K2_DestroyActor`
                    // on load when no parent HordeCrate / ElementNode event is active (horde
                    // events never persist across server restart).
                    if !has_active_horde_event && lower.starts_with("elementwall_horde") {
                        orphaned_horde_walls.push(id);
                        continue;
                    }
                    if self.structure_aliases.contains_key(&id) {
                        continue;
                    }
                    let Some(&sid) = structure_ids.get(&id) else { continue };
                    let loc = world.objects().location_of(id).unwrap_or([0.0; 6]);
                    let (mat, is_foundation, cdo_max_hp) = {
                        let sfacts = self
                            .cdos
                            .compile_structure(&class_name)
                            .unwrap_or_else(|| crate::cdo_compiler::CompiledStructureCdo::fallback(&class_name));
                        self.structure_bounds.register(world, id, sfacts.spatial);
                        self.foundations.register(id, &sfacts);
                        let max_h = sfacts
                            .max_health
                            .filter(|v| v.is_finite() && *v > 0.0)
                            .unwrap_or(10_000.0);
                        (sfacts.structure_material, sfacts.is_foundation(), max_h)
                    };
                    let team = world
                        .objects()
                        .get_i32(id, world.names(), "TargetingTeam")
                        .unwrap_or(0);
                    let saved_hp = world
                        .objects()
                        .get_f32(id, world.names(), "Health")
                        .filter(|v| v.is_finite() && *v > 0.0);
                    let saved_max_hp = world
                        .objects()
                        .get_f32(id, world.names(), "MaxHealth")
                        .filter(|v| v.is_finite() && *v > 0.0);
                    let max_hp = saved_max_hp
                        .unwrap_or(cdo_max_hp)
                        .max(saved_hp.unwrap_or(0.0));
                    let hp = saved_hp.unwrap_or(max_hp).min(max_hp);
                    let mut st = Structure::new(
                        sid,
                        class_name,
                        mat,
                        GpVec3::new(loc[0], loc[1], loc[2]),
                        team,
                        0,
                        max_hp,
                        is_foundation,
                        world_time,
                    );
                    st.linked_structures = crate::live_world_sync::saved_structure_links(world, id, &structure_ids);
                    st.health = hp;
                    st.rotation = GpRotator::new(loc[3], loc[4], loc[5]);
                    if let Some(owner) = world.objects().get_str(id, world.names(), "OwnerName") {
                        st.owner_name = owner;
                    }
                    if let Some(snapped) =
                        world.objects().get_bool(id, world.names(), "bWasPlacementSnapped")
                    {
                        st.was_placement_snapped = snapped;
                    }
                    st.immune_to_auto_demolish = world
                        .objects()
                        .get_bool(id, world.names(), "bImmuneToAutoDemolish")
                        .unwrap_or(false);
                    st.last_in_ally_range_time = friendly::restored_time(world, id);
                    self.structures.insert(id, st);
                    report.structures_hydrated += 1;
                }
                ObjectKind::Item => {
                    let qty = world
                        .objects()
                        .get_u32(id, world.names(), "ItemQuantity")
                        .unwrap_or(1)
                        .max(1);
                    let mut item = PrimalItem::resource(next_item_id, class_name.clone(), qty, qty.max(100), 0.1);
                    if let Some(facts) = self.cdos.compile_item(&class_name) {
                        facts.apply_weights(&mut item);
                    }
                    if let Some(dur) = world.objects().get_f32(id, world.names(), "ItemDurability") {
                        item.uses_durability = true;
                        item.durability = dur;
                        item.max_durability = item.max_durability.max(dur);
                    } else {
                        mark_item_default_durability(&mut item, &class_name);
                    }
                    populate_item_quality_and_stats_from_world(world, id, &mut item);
                    next_item_id += 1;
                    loose_items.push((id, item));
                    report.items_hydrated += 1;
                }
                ObjectKind::DinoStatus => {
                    let actor = status_owners.get(&id).copied();
                    let owner = actor.and_then(|oid| dino_classes.get(&oid));
                    let is_dino = owner.is_some() || crate::cdo_compiler::stem_has_token(&class_name, "dino");
                    let is_tamed = owner.is_some_and(|(_, tamed)| *tamed);
                    let defaults = if is_dino {
                        let key = owner.map_or(&class_name, |(class, _)| class);
                        status_defaults.entry((key.clone(), class_ref))
                            .or_insert_with(|| self.world_cdos.saved_dino_defaults(key, &class_name)).clone()
                    } else {
                        StatusSpeciesDefaults::human_player()
                    };
                    let mut wild_points = [0u8; STAT_COUNT];
                    let mut tamed_points = [0u8; STAT_COUNT];
                    for i in 0..STAT_COUNT {
                        if let Some(v) = world_indexed_byte(world, id, "NumberOfLevelUpPointsApplied", i as i32) {
                            wild_points[i] = v;
                        }
                        if let Some(v) = world_indexed_byte(world, id, "NumberOfLevelUpPointsAppliedTamed", i as i32) {
                            tamed_points[i] = v;
                        }
                    }
                    let mut status =
                        CharacterStatus::new(defaults, wild_points, is_tamed, &self.rules.stat_multipliers);
                    status.tamed_points = tamed_points;
                    if let Some(bl) = world.objects().get_i32(id, world.names(), "BaseCharacterLevel") {
                        status.base_character_level = bl;
                    }
                    if let Some(el) = world_small_u32(world, id, "ExtraCharacterLevel") {
                        status.extra_character_level = el.min(u16::MAX as u32) as u16;
                    }
                    if let Some(xp) = world.objects().get_f32(id, world.names(), "ExperiencePoints") {
                        status.experience_points = xp;
                    }
                    if let Some(imp) = world.objects().get_f32(id, world.names(), "DinoImprintingQuality") {
                        status.imprinting_quality = imp;
                    }
                    if let Some(ineff) = world.objects().get_f32(id, world.names(), "TamedIneffectivenessModifier") {
                        status.tamed_ineffectiveness_modifier = ineff;
                    }
                    let is_flyer = owner.is_some_and(|(cls, _)| {
                        self.world_cdos.cached_species(cls).is_some_and(|facts| facts.is_flyer_dino)
                    });
                    status.strip_non_levelable_points(is_flyer, self.rules.allow_flyer_speed_leveling);
                    status.rescale_all_max_stats(&self.rules.stat_multipliers);
                    // APrimalDinoCharacter::BeginPlay 0067b306 -> 0067c1d7.
                    // On reload only the maximum is scaled. Current health in
                    // the save already belongs to this particular animal.
                    if let Some(oid) = actor
                        && world.objects().get_bool(oid, world.names(), "bServerInitializedDino") == Some(true)
                        && let Some(scale) = world.objects().get_f32(oid, world.names(), "WildRandomScale")
                            .filter(|s| s.is_finite() && *s > 0.0)
                    {
                        status.max_values[Stat::Health.index()] *= scale;
                    }
                    for stat in 0..STAT_COUNT {
                        if let Some(v) = world_indexed_f32(world, id, "CurrentStatusValues", stat as i32)
                            .or_else(|| world_indexed_f32(world, id, "ReplicatedCurrentStatusValues", stat as i32))
                        {
                            status.current_values[stat] = v;
                            if v.is_finite() && v > status.max_values[stat] {
                                status.max_values[stat] = v;
                            }
                        }
                    }
                    self.statuses.insert(id, status);
                    report.status_components_hydrated += 1;
                }
                ObjectKind::Inventory => {
                    let preset = crate::cdo_compiler::container_spoil_preset(&class_name);
                    self.inventories
                        .insert(id, Inventory::new(300, 10_000.0, preset));
                    report.inventories_hydrated += 1;
                }
                ObjectKind::Character => {
                    // Saved sleeping/offline survivor pawn: track status & inventory container.
                    let saved = resolve_saved_status_component(world, id);
                    let mut status = CharacterStatus::new(
                        StatusSpeciesDefaults::human_player(),
                        saved.map(|sid| saved_survivor_points(world, sid)).unwrap_or_default(),
                        false,
                        &self.rules.stat_multipliers,
                    );
                    if let Some(sid) = saved {
                        status.extra_character_level = world_small_u32(world, sid, "ExtraCharacterLevel")
                            .unwrap_or_default().min(u16::MAX as u32) as u16;
                        status.rescale_all_max_stats(&self.rules.stat_multipliers);
                        status.set_all_stats_to_max();
                        apply_survivor_values(&mut status, &saved_survivor_values(world, sid));
                    }
                    self.statuses.insert(id, status);
                    self.buffs.insert(id, BuffContainer::new());
                    report.status_components_hydrated += 1;
                }
                ObjectKind::Component => {
                    // Engine/character sub-components handled via parent actors.
                }
                ObjectKind::Actor | ObjectKind::Object => {
                    if crate::cdo_compiler::stem_has_token(&class_name, "npczonemanager") {
                        let mut zm = NpcZoneManager::new(24, 48);
                        zm.entries.push(NpcSpawnEntry::simple("Dodo_Character_BP_C", 1.0));
                        zm.entries.push(NpcSpawnEntry::simple("Para_Character_BP_C", 0.6));
                        zm.entries.push(NpcSpawnEntry::simple("Raptor_Character_BP_C", 0.4));
                        self.spawners.insert(id, zm);
                        spawner_ids.push(id);
                        report.spawners_hydrated += 1;
                    } else if !is_known_engine_class(&lower) {
                        *report.unhandled_classes.entry(class_name).or_insert(0) += 1;
                    }
                }
            }
        }

        if !orphaned_horde_walls.is_empty() {
            for wid in orphaned_horde_walls {
                world.destroy(wid);
            }
            world.flush_pending_kill();
        }

        // Hydrated dino actors whose saved status component was absent still need a live
        // species status so replication never falls back to a flat HP or Rex defaults.
        let dinos_needing_status: Vec<(ObjectId, String, bool)> = dino_classes
            .iter()
            .filter(|(id, _)| !dinos_with_status.contains(id) && !self.statuses.contains_key(id))
            .map(|(&id, (cls, tamed))| (id, cls.clone(), *tamed))
            .collect();
        for (dino_id, cls, is_tamed) in dinos_needing_status {
            let defaults = self.world_cdos.species_status_defaults(&cls);
            let status = CharacterStatus::new(
                defaults,
                [0u8; STAT_COUNT],
                is_tamed,
                &self.rules.stat_multipliers,
            );
            self.statuses.insert(dino_id, status);
        }

        // Attach hydrated items to their parent InventoryComponent via `OwnerInventory`
        // (real `.ark` saves) or outer chain, skipping hidden engram blueprint entries.
        let global_spoil = self.rules.global_spoiling_time_multiplier;
        for (item_obj_id, item) in loose_items {
            if world.objects().get_bool(item_obj_id, world.names(), "bIsEngram") == Some(true) {
                continue;
            }
            let owner = match world.objects().get_obj_ref(item_obj_id, world.names(), "OwnerInventory") {
                Some(SavedObjRef::Index(idx)) if idx >= 0 => world.objects().resolve_save_index(idx),
                _ => None,
            }
            .or_else(|| world.objects().outer_of(item_obj_id));
            if let Some(outer) = owner
                && let Some(inv) = self.inventories.get_mut(&outer)
            {
                let _ = inv.add_item(item, global_spoil);
            }
        }

        // Schedule standard periodic `FTimerManager` world maintenance timers.
        world.set_timer(None, 1.0, true, Some(1.0), timer_ids::SPOILAGE_PASS);
        world.set_timer(None, 30.0, true, Some(30.0), timer_ids::STRUCTURE_DECAY_PASS);
        world.set_timer(None, 60.0, true, Some(60.0), timer_ids::SPAWNER_REPLENISH);
        let auto_save_secs = (auto_save_minutes.max(1.0)) * 60.0;
        world.set_timer(
            None,
            auto_save_secs,
            true,
            Some(auto_save_secs),
            timer_ids::AUTO_SAVE,
        );
        report.timers_scheduled = 4;

        report
    }

}

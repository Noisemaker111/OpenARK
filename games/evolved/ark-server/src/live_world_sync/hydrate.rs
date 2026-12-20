use super::*;

/// Hydrates every live dispatcher from the booted `.ark` `World` (+ `.arktribe` files,
/// `.arkprofile`s, and the already-loaded `base_tribes` registry). Idempotent: re-running
/// on a standby `go` reload replaces the synced maps/baselines wholesale.
pub fn hydrate_live_dispatchers_from_world(
    world: &World,
    profiles: &HashMap<String, ArkProfile>,
    tribe_files: &HashMap<i32, ArkTribe>,
    base_tribes: &TribeRegistry,
    live: &mut LiveDispatchers,
) -> LiveHydrationReport {
    hydrate_live_dispatchers_from_world_with_rules(
        world,
        profiles,
        tribe_files,
        base_tribes,
        live,
        &ark_gameplay::ServerRules::default(),
    )
}

/// [`hydrate_live_dispatchers_from_world`] with the save's ini-derived
/// [`ark_gameplay::ServerRules`] (breeding/crop multipliers). The live runtime
/// uses this so rates come from the actual `Game.ini`, never hardcoded.
pub fn hydrate_live_dispatchers_from_world_with_rules(
    world: &World,
    profiles: &HashMap<String, ArkProfile>,
    tribe_files: &HashMap<i32, ArkTribe>,
    base_tribes: &TribeRegistry,
    live: &mut LiveDispatchers,
    rules: &ark_gameplay::ServerRules,
) -> LiveHydrationReport {
    let mut report = LiveHydrationReport::default();
    let world_time = world.clock().world_time_seconds();
    // Breeding/farming ini multipliers from the save's own ini config.
    live.structures.crop_growth_speed_multiplier = rules.crop_growth_speed_multiplier;
    live.structures.crop_decay_speed_multiplier = rules.crop_decay_speed_multiplier;
    live.dinos.apply_breeding_multipliers(ark_gameplay::dinos_breeding_cluster::BreedingMultipliers {
        mating_speed_multiplier: rules.mating_speed_multiplier,
        mating_interval_multiplier: rules.mating_interval_multiplier,
        egg_hatch_speed_multiplier: rules.egg_hatch_speed_multiplier,
        baby_mature_speed_multiplier: rules.baby_mature_speed_multiplier,
        baby_cuddle_interval_multiplier: rules.baby_cuddle_interval_multiplier,
        baby_imprint_amount_multiplier: rules.baby_imprint_amount_multiplier,
        baby_cuddle_grace_period_multiplier: rules.baby_cuddle_grace_period_multiplier,
        baby_cuddle_lose_imprint_quality_speed_multiplier: rules.baby_cuddle_lose_imprint_quality_speed_multiplier,
        baby_imprinting_stat_scale_multiplier: rules.baby_imprinting_stat_scale_multiplier,
        allow_anyone_baby_imprint_cuddle: rules.allow_anyone_baby_imprint_cuddle,
        ..Default::default()
    });

    // --- Tribes: start from the gameplay registry, overlay `.arktribe` files + profiles. ---
    live.tribes = base_tribes.clone();
    for (tid, tf) in tribe_files {
        let name = tf.tribe_name().unwrap_or_else(|| format!("Tribe_{tid}"));
        let owner = tf.owner_player_data_id().unwrap_or(0) as u64;
        if !live.tribes.tribes.contains_key(tid) {
            live.tribes.create_tribe(*tid, name, owner, TribeGovernance::default());
        }
        for member in tf.members_player_data_ids() {
            live.tribes.add_member(*tid, member as u64, member as u64 == owner, if member as u64 == owner { 10 } else { 0 });
        }
    }
    for prof in profiles.values() {
        if let (Some(tid), Some(pid)) = (prof.tribe_id().filter(|&t| t != 0), prof.player_data_id().filter(|&i| i != 0)) {
            live.tribes.player_tribe.insert(pid, tid);
            if let Some(tribe) = live.tribes.tribes.get_mut(&tid)
                && !tribe.members.contains_key(&pid)
            {
                tribe.members.insert(pid, ark_gameplay::structures::TribeMember { player_id: pid, is_admin: false, rank: 0 });
            }
        }
    }
    report.tribes = live.tribes.tribes.len();

    // --- Structures / turrets / beds / dinos / containers / items. -------------------------
    live.structure_world.structures.clear();
    live.structure_world_ids.clear();
    live.structures.turrets.clear();
    live.structures.beds.clear();
    live.structures.bed_ids.clear();
    live.structures.box_names.clear();
    live.structures.bed_world_time = world_time;
    live.structures.power_network = PowerNetwork::default();
    live.structures.generator_fuel_stacks.clear();
    live.structures.baseline_fuel.clear();
    live.structures.powered_structures.clear();
    live.structures.mark_grid_dirty();
    live.structures.activated.clear();
    live.structure_locked.clear();
    live.dinos.dinos.clear();
    live.dino_world_ids.clear();
    live.container_inventories.clear();
    live.baseline_containers.clear();
    live.item_world_ids.clear();

    let ids: Vec<ObjectId> = world.objects().iter_ids().collect();
    let (structure_ids, aliases) = structure_ids(world, &ids);
    live.structures.save_aliases.clear();
    for &alias in aliases.keys() {
        live.structures.save_aliases.entry(structure_ids[&alias]).or_default().push(alias);
    }
    // Status components by outer (dino -> status) for level/imprint reads.
    let mut status_by_outer: HashMap<ObjectId, ObjectId> = HashMap::new();
    for &id in &ids {
        if !world.objects().is_active(id) {
            continue;
        }
        let Some(cls) = world.objects().class_of(id) else { continue };
        let class_name = world.names().resolve(cls);
        if crate::cdo_compiler::is_status_component_class_name(&class_name)
            && let Some(outer) = world.objects().outer_of(id)
        {
            status_by_outer.insert(outer, id);
        }
    }
    // Stage 149-D: stock saves may reference the status component only via the
    // dino's `MyCharacterStatusComponent` object-ref (no Outer); resolve those
    // too so level/XP/stat hydration never falls back to species defaults.
    for &id in &ids {
        if !world.objects().is_active(id) || status_by_outer.contains_key(&id) {
            continue;
        }
        if let Some((status_id, _, _)) = crate::net_bridge::find_actor_status_subobject(world, id) {
            status_by_outer.insert(id, status_id);
        }
    }

    let mut loose_items: Vec<(ObjectId, PrimalItem, Option<ObjectId>)> = Vec::new();
    let cdos = crate::cdo_compiler::CdoRegistry::from_registered();

    for id in ids {
        if !world.objects().is_active(id) {
            continue;
        }
        let Some(cls_ref) = world.objects().class_of(id) else { continue };
        let class_name = world.names().resolve(cls_ref);
        let lower = class_name.to_ascii_lowercase();
        let kind = world.objects().kind_of(id).unwrap_or(ObjectKind::Object);
        let loc6 = world.objects().location_of(id).unwrap_or([0.0; 6]);
        let loc = [loc6[0], loc6[1], loc6[2]];

        // Transient supply/artifact/orbital crates and wild bee hives classify as
        // `ObjectKind::Structure` yet must never hydrate as permanent structures
        // (stock C++ never saves wild `BeeHive_C`/`Bee_Queen_Character_BP_C`/crates).
        if crate::cdo_compiler::is_transient_crate_or_bee_class(&class_name) {
            continue;
        }

        if kind == ObjectKind::Inventory || crate::cdo_compiler::is_inventory_class_name(&class_name) {
            let preset = crate::cdo_compiler::container_spoil_preset(&class_name);
            live.container_inventories.insert(id, FullInventory::new(300, 10_000.0, preset));
            report.container_inventories += 1;
            continue;
        }

        if kind == ObjectKind::Structure || is_structure_class(&lower) {
            if aliases.contains_key(&id) { continue; }
            let Some(&sid) = structure_ids.get(&id) else { continue };
            let team = world.objects().get_i32(id, world.names(), "TargetingTeam").unwrap_or(0);
            let hp = world.objects().get_f32(id, world.names(), "Health").unwrap_or(10_000.0);
            let max_hp = world.objects().get_f32(id, world.names(), "MaxHealth").unwrap_or(hp.max(10_000.0));
            let placer = world
                .objects()
                .get_u32(id, world.names(), "OriginalPlacerPlayerID")
                .map(u64::from)
                .unwrap_or(0);
            let sfacts = cdos.compile_structure_or_fallback(&class_name);
            let is_foundation = sfacts.is_foundation();
            let mut st = Structure::new(sid, class_name.clone(), sfacts.structure_material, ark_gameplay::Vec3::new(loc[0], loc[1], loc[2]), team, placer, max_hp, is_foundation, world_time);
            st.linked_structures = saved_structure_links(world, id, &structure_ids);
            st.health = hp;
            st.rotation = ark_gameplay::Rotator::new(loc6[3], loc6[4], loc6[5]);
            if let Some(owner) = world.objects().get_str(id, world.names(), "OwnerName") {
                st.owner_name = owner;
            }
            st.pin_code = structure_state::saved_pin(world, id);
            st.force_personal_ownership = world.objects().get_bool(id, world.names(), "bForcePersonalStructureOwnership").unwrap_or(false);
            st.use_tribe_group_rank = world.objects().get_bool(id, world.names(), "bUseTribeGroupStructureRank").unwrap_or(false);
            st.tribe_group_structure_rank = indexed_u8(world, id, "TribeGroupStructureRank", 0).unwrap_or(0);
            if let Some(snapped) = world.objects().get_bool(id, world.names(), "bWasPlacementSnapped") {
                st.was_placement_snapped = snapped;
            }
            let locked = world.objects().get_bool(id, world.names(), "bIsLocked").unwrap_or(sfacts.locked_by_default);
            live.structure_locked.insert(sid, locked);
            let is_generator = sfacts.is_electrical_generator
                || sfacts.kind == crate::cdo_compiler::StructureClassKind::ElectricalGenerator;
            let activated = world.objects().get_bool(id, world.names(), "bContainerActivated")
                .unwrap_or_else(|| is_generator && crate::net_bridge::find_actor_inventory_subobject(world, id).is_none());
            live.structures.activated.insert(sid, activated);
            if let Some(kind_t) = sfacts.turret_kind() {
                let mut t = Turret::new(kind_t, ark_gameplay::Vec3::new(loc[0], loc[1], loc[2]), team);
                if let Some(ammo) = world.objects().get_i32(id, world.names(), "TurretAmmoCount") {
                    t.ammo = ammo;
                }
                if let Some(r) = world.objects().get_i32(id, world.names(), "TurretTargetingMode") {
                    t.targeting = match r {
                        1 => ark_gameplay::structures_full::TurretTargeting::PlayersAndTamed,
                        2 => ark_gameplay::structures_full::TurretTargeting::PlayersOnly,
                        3 => ark_gameplay::structures_full::TurretTargeting::PlayersAndMounted,
                        4 => ark_gameplay::structures_full::TurretTargeting::WildOnly,
                        _ => ark_gameplay::structures_full::TurretTargeting::All,
                    };
                }
                if let Some(r) = world.objects().get_f32(id, world.names(), "TurretRange") {
                    t.range = if r <= 2100.0 {
                        ark_gameplay::structures_full::TurretRange::Low
                    } else if r <= 4200.0 {
                        ark_gameplay::structures_full::TurretRange::Medium
                    } else {
                        ark_gameplay::structures_full::TurretRange::High
                    };
                }
                live.structures.turrets.insert(sid, t);
                report.turrets += 1;
            }
            let box_name = world.objects().get_str(id, world.names(), "BoxName");
            if (sfacts.has_inventory() || box_name.is_some()) && sfacts.bed_kind().is_none() {
                live.structures.box_names.insert(sid, box_name.unwrap_or_default());
            }
            if let Some(kind_b) = sfacts.bed_kind() {
                let owner = world.objects().get_u32(id, world.names(), "LinkedPlayerID").map(u64::from).unwrap_or(placer);
                let mut b = Bed::new(kind_b, team, owner);
                b.name = world.objects().get_str(id, world.names(), "BedName").unwrap_or_default();
                b.next_allowed_use_time = get_f64(world, id, "NextAllowedUseTime").unwrap_or_default();
                if let Some(point) = world.objects().get_i32(id, world.names(), "BedID") {
                    live.structures.bed_ids.insert(sid, point);
                }
                live.structures.beds.insert(sid, b);
                report.beds += 1;
            }
            live.structure_world.structures.insert(sid, st);
            live.structure_world_ids.insert(sid, id);
            report.structures += 1;
            continue;
        }

        if kind == ObjectKind::Dino || is_dino_class(&lower) {
            let team = world.objects().get_i32(id, world.names(), "TargetingTeam").unwrap_or(0);
            let tamed_stamp = world.objects().get_f32(id, world.names(), "TamedTimeStamp").unwrap_or(0.0);
            let tamed = team >= TAMED_TEAM_BASE || tamed_stamp > 0.0;
            // Wild dinos (incl. wild babies such as Kairukus with BabyAge < 1.0)
            // are never hydrated/tracked/flushed as tamed records — flush must
            // leave their saved properties byte-identical. They still count in
            // the hydration telemetry's seen-dino total.
            if !tamed {
                report.dinos += 1;
                continue;
            }
            let dino_id = u64::from(id.index.saturating_add(1)).max(1);
            let mut rec = DinoRecord::new(dino_id, class_name.clone(), Sex::Female);
            // Exact world transform from `.ark` (Stage 88.48): `loc6` is
            // `[x, y, z, pitch, yaw, roll]`, matching `location_of`.
            rec.location = [loc6[0], loc6[1], loc6[2]];
            rec.rotation = [loc6[3], loc6[4], loc6[5]];
            rec.tamed = tamed;
            rec.tribe_id = if tamed { (team - TAMED_TEAM_BASE).max(0) as u64 } else { 0 };
            rec.owner_player_id = world.objects().get_u32(id, world.names(), "TamerPlayerID").map(u64::from).unwrap_or(0);
            rec.name = world.objects().get_str(id, world.names(), "TamedName").unwrap_or_default();
            rec.imprint_quality = world.objects().get_f32(id, world.names(), "DinoImprintingQuality").unwrap_or(0.0);
            rec.baby_age = world.objects().get_f32(id, world.names(), "BabyAge").unwrap_or(1.0);
            rec.is_baby = world.objects().get_bool(id, world.names(), "bIsBaby").unwrap_or(rec.baby_age < 1.0);
            // Stock property names are bEnableTamedMating/bEnableTamedWandering
            // (APrimalDinoCharacter fields); legacy saves may carry the short
            // spellings, so accept both, stock first.
            rec.enable_mating = world.objects().get_bool(id, world.names(), "bEnableTamedMating")
                .or_else(|| world.objects().get_bool(id, world.names(), "bEnableMating"))
                .unwrap_or(false);
            rec.enable_wandering = world.objects().get_bool(id, world.names(), "bEnableTamedWandering")
                .or_else(|| world.objects().get_bool(id, world.names(), "bEnableWandering"))
                .unwrap_or(false);
            rec.neutered = world.objects().get_bool(id, world.names(), "bIsNeutered").unwrap_or(false);
            rec.prevent_mating = world.objects().get_bool(id, world.names(), "bPreventMating").unwrap_or(false);
            rec.egg_boosted = world.objects().get_bool(id, world.names(), "bEggBoosted").unwrap_or(false);
            rec.has_rider = world.objects().get_bool(id, world.names(), "bHasRider").unwrap_or(false);
            rec.mating_progress = world.objects().get_f32(id, world.names(), "MatingProgress").unwrap_or(0.0);
            rec.next_allowed_mating_time = get_f64(world, id, "NextAllowedMatingTime").unwrap_or(0.0);
            rec.imprint_player_id = get_u64(world, id, "ImprinterPlayerDataID").unwrap_or(0);
            rec.next_cuddle_time = get_f64(world, id, "BabyNextCuddleTime").unwrap_or(0.0);
            rec.cuddle_type = world.objects().get_i8(id, world.names(), "BabyCuddleType").map(|v| v as u8).unwrap_or(0);
            rec.cuddle_food = world.objects().get_str(id, world.names(), "BabyCuddleFood").filter(|s| !s.is_empty());
            for (i, slot) in rec.colors.iter_mut().enumerate() {
                if let Some(c) = indexed_u8(world, id, "ColorSetIndices", i as i32) {
                    *slot = c;
                }
            }
            rec.mutations_female = world.objects().get_i32(id, world.names(), "RandomMutationsFemale").unwrap_or(0);
            rec.mutations_male = world.objects().get_i32(id, world.names(), "RandomMutationsMale").unwrap_or(0);
            // Gestation state on the female (`ServerUpdateGestation` props).
            rec.gestation_progress = world.objects().get_f32(id, world.names(), "BabyGestationProgress").unwrap_or(0.0);
            for (i, slot) in rec.gestation_wild_points.iter_mut().enumerate().take(STAT_COUNT) {
                if let Some(v) = indexed_u8(world, id, "GestationEggNumberOfLevelUpPointsApplied", i as i32) {
                    *slot = u32::from(v);
                }
            }
            for (i, slot) in rec.gestation_colors.iter_mut().enumerate() {
                if let Some(c) = indexed_u8(world, id, "GestationEggColorSetIndices", i as i32) {
                    *slot = c;
                }
            }
            rec.gestation_sex = match world.objects().get_i8(id, world.names(), "GestationGenderOverride") {
                Some(1) => Some(Sex::Female),
                Some(2) => Some(Sex::Male),
                _ => None,
            };
            rec.gestation_mutations_female = world.objects().get_i32(id, world.names(), "GestationEggRandomMutationsFemale").unwrap_or(0);
            rec.gestation_mutations_male = world.objects().get_i32(id, world.names(), "GestationEggRandomMutationsMale").unwrap_or(0);
            rec.gestation_tamed_ineffectiveness = world.objects().get_f32(id, world.names(), "GestationEggTamedIneffectivenessModifier").unwrap_or(0.0);
            if let Some(g) = world.objects().get_i32(id, world.names(), "TameOrderGroup") {
                rec.ordering_group = g.clamp(0, 10) as u8;
            }
            if let Some(sid) = status_by_outer.get(&id) {
                if let Some(bl) = world.objects().get_i32(*sid, world.names(), "BaseCharacterLevel") {
                    rec.level = (bl.max(1)) as u32;
                }
                if let Some(xp) = world.objects().get_f32(*sid, world.names(), "ExperiencePoints") {
                    rec.xp = xp;
                }
                if rec.imprint_quality == 0.0 {
                    rec.imprint_quality = world.objects().get_f32(*sid, world.names(), "DinoImprintingQuality").unwrap_or(0.0);
                }
            }
            // Combatant so combat RPCs can target hydrated tamed dinos immediately.
            // Disjoint id range (DINO_COMBATANT_ID_OFFSET) + species defaults read
            // back from the dino's own MyCharacterStatusComponent when present.
            let combatant_id = DINO_COMBATANT_ID_OFFSET + dino_id;
            let compiled_species = cdos.compile_species(&class_name);
            let species_defaults = compiled_species
                .as_ref()
                .map(|c| c.status_defaults())
                .unwrap_or_else(|| crate::cdo_compiler::fallback_species_status_defaults(&lower));
            // Sex: saved `bIsFemale` wins; delta saves omit it when it equals
            // the species CDO default (`bIsFemale` on the dino BP).
            match world.objects().get_bool(id, world.names(), "bIsFemale") {
                Some(true) => rec.sex = Sex::Female,
                Some(false) => rec.sex = Sex::Male,
                None => {
                    if let Some(c) = &compiled_species {
                        rec.sex = if !c.breeding.b_uses_gender {
                            Sex::None
                        } else if c.breeding.b_is_female_default {
                            Sex::Female
                        } else {
                            Sex::Male
                        };
                    }
                }
            }
            // Seed the dispatcher's species breeding cache from the same CDO.
            if let Some(c) = &compiled_species {
                live.dinos
                    .species_breeding_cache
                    .entry(crate::rpc_dinos_cluster::species_token_pub(&class_name))
                    .or_insert(c.breeding);
            }
            let mut status = CharacterStatus::new(species_defaults, [0; STAT_COUNT], tamed, &StatMultipliers::official_defaults());
            if let Some(sid) = status_by_outer.get(&id) {
                for (stat, slot) in status.current_values.iter_mut().enumerate().take(STAT_COUNT) {
                    if let Some(v) = indexed_f32(world, *sid, "CurrentStatusValues", stat as i32) {
                        *slot = v;
                    }
                }
                for (i, slot) in rec.wild_points.iter_mut().enumerate().take(STAT_COUNT) {
                    if let Some(v) = indexed_u8(world, *sid, "NumberOfLevelUpPointsApplied", i as i32) {
                        *slot = u32::from(v);
                    }
                }
            }
            let mut combatant = ark_gameplay::combat_full::Combatant::new(combatant_id, if rec.name.is_empty() { class_name.clone() } else { rec.name.clone() }, class_name.clone(), status);
            combatant.position = ark_gameplay::Vec3::new(loc[0], loc[1], loc[2]);
            combatant.saddle_armor = world.objects().get_f32(id, world.names(), "SaddleArmor").unwrap_or(0.0);
            live.combat.players.insert(combatant_id, crate::rpc_combat::PlayerCombatState {
                combatant,
                weapon: ark_gameplay::combat_full::WeaponInstance::new(ark_gameplay::combat_full::WeaponDef::stone_pick(), 100.0),
                reserve_ammo: 0,
                grapple: None,
                firing: false,
            });
            report.combatants += 1;
            live.dino_world_ids.insert(dino_id, id);
            live.dinos.dinos.push(rec);
            report.dinos += 1;
            if tamed {
                report.tamed_dinos += 1;
            }
            continue;
        }

        let has_owner_inv = world
            .objects()
            .get_obj_ref(id, world.names(), "OwnerInventory")
            .is_some();
        if kind == ObjectKind::Item
            || crate::cdo_compiler::is_item_like_class_name(&class_name)
            || has_owner_inv
        {
            if world.objects().get_bool(id, world.names(), "bIsEngram") == Some(true) {
                continue;
            }
            let item_id = world
                .objects()
                .get_item_net_id(id, world.names())
                .map(|(id1, id2)| crate::net_bridge::combine_item_id(id1, id2))
                .or_else(|| {
                    world
                        .objects()
                        .get_str(id, world.names(), "OpenArkItemId")
                        .and_then(|s| s.parse::<u64>().ok())
                })
                .unwrap_or(10_001 + u64::from(id.index));
            let item = item_from_world(world, id, &class_name, item_id, &cdos);
            live.item_world_ids.insert(item_id, id);
            // Real Stock items attach via `OwnerInventory` (no Outer); resolve
            // the hydrated container now so the placement pass below is exact.
            let owner = resolve_owner_inventory(world, id, &live.container_inventories);
            loose_items.push((id, item, owner.or_else(|| world.objects().outer_of(id))));
            continue;
        }
    }

    for (oid, item, outer) in &loose_items {
        // Re-resolve against the final container map (covers Path refs and
        // containers hydrated after the item in iteration order).
        let owner = (*outer).filter(|o| live.container_inventories.contains_key(o)).or_else(|| resolve_owner_inventory(world, *oid, &live.container_inventories));
        if let Some(outer_id) = owner
            && let Some(inv) = live.container_inventories.get_mut(&outer_id)
        {
            // Preserve equipped items (e.g., dino saddles with `bEquippedItem = true`)
            // in `inv.equipped` so `equipped_only` snapshots populate the SADDLE slot.
            let is_equipped = world.objects().get_bool(*oid, world.names(), "bEquippedItem") == Some(true);
            if is_equipped {
                inv.inv.equipped.push(item.clone());
            } else if inv.inv.items.len() < inv.inv.max_slots {
                inv.inv.items.push(item.clone());
            } else {
                let _ = inv.inv.add_item(item.clone(), 1.0);
            }
            report.container_items += 1;
        }
    }
    // Hotbar/equipment slots recorded on the item objects themselves.
    for (oid, item, outer) in &loose_items {
        let owner = (*outer).filter(|o| live.container_inventories.contains_key(o)).or_else(|| resolve_owner_inventory(world, *oid, &live.container_inventories));
        let Some(outer_id) = owner else { continue };
        let Some(inv) = live.container_inventories.get_mut(&outer_id) else { continue };
        if let Some(slot) = world.objects().get_i32(*oid, world.names(), "SlotIndex").filter(|&s| (0..10).contains(&s)) {
            inv.hotbar[slot as usize] = Some(item.id);
        }
        if let Some(eq) = world.objects().get_str(*oid, world.names(), "OpenArkEquipSlot") {
            match eq.as_str() {
                "Weapon" => inv.weapon = Some(item.id),
                "Shield" => inv.shield = Some(item.id),
                "Head" => inv.armor[0] = Some(item.id),
                "Chest" => inv.armor[1] = Some(item.id),
                "Legs" => inv.armor[2] = Some(item.id),
                "Hands" => inv.armor[3] = Some(item.id),
                "Feet" => inv.armor[4] = Some(item.id),
                _ => {}
            }
        }
    }

    // Use the same power graph as the first tick, after inventory hydration.
    // Loading a save advances neither the fuel clock nor any other subsystem.
    live.solve_electricity(world, 0.0, &live.grid_facts());
    report.powered_turrets = live.structures.turrets.values().filter(|t| t.powered).count();

    capture_baselines(world, live);
    report
}

/// Snapshot current live state as the flush baseline (called after hydration and after
/// every flush, so repeated `SaveWorld`s only write incremental changes).
pub fn capture_baselines(_world: &World, live: &mut LiveDispatchers) {
    live.baseline_structures = live.structure_world.structures.clone();
    live.baseline_turrets = live.structures.turrets.clone();
    live.baseline_beds = live.structures.beds.clone();
    live.structures.baseline_box_names.clone_from(&live.structures.box_names);
    live.baseline_activated = live.structures.activated.clone();
    live.structures.baseline_fuel.clone_from(&live.structures.generator_fuel_stacks);
    live.baseline_locked = live.structure_locked.clone();
    live.baseline_dinos = live.dinos.dinos.iter().map(|d| (d.id, d.clone())).collect();
    live.baseline_inventories = live.inventories.iter().map(|(c, inv)| (*c, InventoryBaseline::capture(inv))).collect();
    live.baseline_containers = live.container_inventories.iter().map(|(o, inv)| (*o, InventoryBaseline::capture(inv))).collect();
}

/// Seeds one joining player's `FullInventory` + combatant from their restored `.ark` pawn
/// and `.arkprofile`. Returns the number of seeded items (0 when no saved player exists —
/// the caller still gets a fresh combatant so combat RPCs never reject on missing state).
pub fn hydrate_player_into_live(
    world: &World,
    gameplay: &GameplayWorld,
    connection_id: u32,
    steam_id: u64,
    live: &mut LiveDispatchers,
) -> usize {
    let restored = gameplay.find_saved_player(world, steam_id);

    // Reuse the boot-hydrated container inventory when this pawn's saved inventory is known.
    let mut inv = match restored.as_ref().and_then(|r| r.existing_inv_id).and_then(|oid| live.container_inventories.remove(&oid)) {
        Some(existing) => existing,
        None => FullInventory::new(120, 300.0, ark_gameplay::inventory::ContainerSpoilPreset::PlayerOrGround),
    };
    let mut seeded = 0usize;
    if let Some(restored) = &restored {
        if inv.inv.items.is_empty() && inv.inv.equipped.is_empty() {
            for (item, slot, _) in &restored.items {
                // Preserve saved item ids so the flush maps back to the same `.ark` objects.
                if inv.inv.items.len() < inv.inv.max_slots {
                    inv.inv.items.push(item.clone());
                } else {
                    let _ = inv.inv.add_item(item.clone(), 1.0);
                }
                seeded += 1;
                if let Some(s) = slot {
                    inv.hotbar[(*s as usize).min(9)] = Some(item.id);
                }
                if let Some(oid) = restored.item_world_ids.iter().find(|(iid, _)| *iid == item.id).map(|(_, o)| *o) {
                    live.item_world_ids.insert(item.id, oid);
                }
            }
            for (item, oid, _) in &restored.equipped {
                inv.inv.equipped.push(item.clone());
                live.item_world_ids.insert(item.id, *oid);
                seeded += 1;
            }
        } else {
            seeded = inv.inv.items.len() + inv.inv.equipped.len();
        }
        if let Some(inv_id) = restored.existing_inv_id {
            live.inventory_world_ids.insert(connection_id, inv_id);
            live.baseline_containers.remove(&inv_id);
        }
        // Map real unlocked engram class names from `.arkprofile` onto the
        // dispatcher's recipe registry (recipe `engram_index` fields) plus its
        // class-name map — never invented pseudo-indices `1..=count`.
        for eng in &restored.unlocked_engrams {
            for (i, recipe) in live.inventory.recipes.iter().enumerate() {
                let is_match = recipe.blueprint_class.as_deref().is_some_and(|b| b.eq_ignore_ascii_case(eng))
                    || crate::cdo_compiler::name_has_token(eng, &recipe.recipe.output_class);
                if is_match {
                    live.inventory.learned_engrams.insert(i as i32);
                    if let Some(idx) = recipe.engram_index {
                        live.inventory.learned_engrams.insert(idx);
                    }
                    break;
                }
            }
        }
    }

    // Combatant: saved level/XP/points + current stat values from the pawn's status comp.
    let pid = u64::from(connection_id.max(1));
    let mut status = CharacterStatus::new(
        StatusSpeciesDefaults::human_player(),
        restored.as_ref().map(|r| r.level_up_points).unwrap_or([0; STAT_COUNT]),
        false,
        &StatMultipliers::official_defaults(),
    );
    if let Some(restored) = &restored {
        status.extra_character_level = restored.extra_level;
        status.experience_points = restored.xp;
        status.rescale_all_max_stats(&StatMultipliers::official_defaults());
        if let Some(pawn) = restored.existing_pawn_id {
            for id in world.objects().iter_ids() {
                if world.objects().outer_of(id) == Some(pawn)
                    && let Some(cls) = world.objects().class_of(id)
                    && crate::cdo_compiler::is_status_component_class_name(&world.names().resolve(cls))
                {
                    for (stat, slot) in status.current_values.iter_mut().enumerate().take(STAT_COUNT) {
                        if let Some(v) = indexed_f32(world, id, "CurrentStatusValues", stat as i32) {
                            *slot = v;
                        }
                    }
                }
            }
        }
    }
    let live_player = gameplay.players.get(&connection_id);
    let mut combatant = ark_gameplay::combat_full::Combatant::new(
        pid,
        live_player.map(|p| p.player_name.clone()).unwrap_or_else(|| format!("connection-{connection_id}")),
        "Player",
        status,
    );
    if let Some(p) = live_player {
        combatant.position = ark_gameplay::Vec3::new(p.movement.location.x, p.movement.location.y, p.movement.location.z);
    } else if let Some(restored_pawn) = restored.as_ref().and_then(|r| r.existing_pawn_id) {
        // No live `LivePlayer` yet (headless/unit paths): seed the combatant
        // at the restored `.ark` pawn transform so death/respawn/cryo
        // fallbacks never spawn at `[0, 0, 0]` (Stage 88.48).
        if let Some(ploc) = world.objects().location_of(restored_pawn) {
            combatant.position = ark_gameplay::Vec3::new(ploc[0], ploc[1], ploc[2]);
        }
    }
    // Real equipped/hotbar weapon (stone-pick fallback when unarmed) — never a
    // hardcoded simple pistol for every player.
    let (weapon_def, weapon_durability, reserve_ammo) = player_weapon_for_inventory(&inv);
    live.combat.players.insert(pid, crate::rpc_combat::PlayerCombatState {
        combatant,
        weapon: ark_gameplay::combat_full::WeaponInstance::new(weapon_def, weapon_durability),
        reserve_ammo,
        grapple: None,
        firing: false,
    });

    live.inventories.insert(connection_id, inv);
    if let Some(inv) = live.inventories.get(&connection_id) {
        let baseline = InventoryBaseline::capture(inv);
        live.baseline_inventories.insert(connection_id, baseline);
    }
    seeded
}


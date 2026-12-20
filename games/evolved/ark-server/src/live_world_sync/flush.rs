use super::*;

/// Writes every live mutation since the hydration baseline back into `World`. Call before
/// `SaveWorld` export (runtime does this in `persist_world_and_profiles_to_disk` and in the
/// RCON `SaveWorld` handler). Baselines are recaptured afterwards.
pub fn flush_live_mutations_to_world(world: &mut World, live: &mut LiveDispatchers) -> FlushReport {
    let mut report = FlushReport::default();

    // --- Structures (update / spawn / destroy by baseline diff). ---------------------------
    let current_sids: HashSet<StructureId> = live.structure_world.structures.keys().copied().collect();
    let baseline_sids: HashSet<StructureId> = live.baseline_structures.keys().copied().collect();
    // Resolve the old links before removing any mapping. Newly placed
    // endpoints must both exist before either side can write a reference.
    let mut sids: Vec<StructureId> = current_sids.iter().copied().collect();
    sids.sort_unstable();
    for &sid in &sids {
        if let std::collections::hash_map::Entry::Vacant(entry) = live.structure_world_ids.entry(sid) {
            let s = &live.structure_world.structures[&sid];
            let loc = s.location;
            let rot = s.rotation;
            entry.insert(world.spawn_actor(&s.class_name, [loc.x, loc.y, loc.z, rot.pitch, rot.yaw, rot.roll]));
            report.structures_spawned += 1;
        }
    }
    for &sid in &sids {
        let oid = live.structure_world_ids[&sid];
        if !world.objects().is_active(oid) { continue; }
        let s = &live.structure_world.structures[&sid];
        let mut changed = false;
        let before = live.baseline_structures.get(&sid).map_or(&[][..], |b| b.linked_structures.as_slice());
        let aliases = live.structures.save_aliases.get(&sid).into_iter().flatten().copied();
        for record in std::iter::once(oid).chain(aliases) {
            if !world.objects().is_active(record) { continue; }
            changed |= structure_state::write_changes(world, live, record, s);
            if before != s.linked_structures {
                if structure_state::write_links(world, record, before, &s.linked_structures, live) {
                    changed = true;
                } else {
                    report.structure_link_write_failures += 1;
                    eprintln!("structure {sid}: could not reconcile saved LinkedStructures, preserved original array");
                }
            }
        }
        if changed && baseline_sids.contains(&sid) {
            report.structures_updated += 1;
        }
    }
    for sid in baseline_sids.difference(&current_sids) {
        let aliases = live.structures.save_aliases.remove(sid).unwrap_or_default();
        for oid in live.structure_world_ids.remove(sid).into_iter().chain(aliases) {
            if world.objects().is_active(oid) {
                world.destroy(oid);
                report.structures_destroyed += 1;
            }
            // The destroyed structure's inventory component (and, via cascade,
            // its items) is gone from the world: drop the live container +
            // item mappings too so no later flush resurrects or rewrites them.
            let dead_invs: Vec<ObjectId> = live
                .container_inventories
                .keys()
                .copied()
                .filter(|&inv_oid| world.objects().outer_of(inv_oid) == Some(oid))
                .collect();
            for inv_oid in dead_invs {
                if let Some(dead_inv) = live.container_inventories.remove(&inv_oid) {
                    for it in dead_inv.inv.items.iter().chain(dead_inv.inv.equipped.iter()) {
                        live.item_world_ids.remove(&it.id);
                    }
                }
                live.baseline_containers.remove(&inv_oid);
            }
        }
        live.structures.turrets.remove(sid);
        live.structures.beds.remove(sid);
        live.structures.bed_ids.remove(sid);
        live.structures.box_names.remove(sid);
        live.structures.activated.remove(sid);
        live.structure_locked.remove(sid);
    }
    for sid in sids {
        // Inactive mapped actors were destroyed outside the dispatcher.
        if !world.objects().is_active(live.structure_world_ids[&sid]) {
            for alias in live.structures.save_aliases.remove(&sid).unwrap_or_default() {
                world.destroy(alias);
            }
            live.structure_world_ids.remove(&sid);
            live.structure_world.structures.remove(&sid);
            live.structures.turrets.remove(&sid);
            live.structures.beds.remove(&sid);
            live.structures.bed_ids.remove(&sid);
            live.structures.box_names.remove(&sid);
            live.structures.activated.remove(&sid);
            live.structure_locked.remove(&sid);
            continue;
        }
        // Turret settings.
        if let Some(t) = live.structures.turrets.get(&sid).cloned()
            && let Some(oid) = live.structure_world_ids.get(&sid).copied()
        {
            let tb = live.baseline_turrets.get(&sid);
            let tchanged = tb.is_none()
                || tb.is_some_and(|b| b.range != t.range || b.targeting != t.targeting || b.ammo != t.ammo || b.active != t.active || b.powered != t.powered);
            if tchanged {
                set_f32(world, oid, "TurretRange", t.range.radius_cm());
                set_i32(world, oid, "TurretTargetingMode", match t.targeting {
                    ark_gameplay::structures_full::TurretTargeting::All => 0,
                    ark_gameplay::structures_full::TurretTargeting::PlayersAndTamed => 1,
                    ark_gameplay::structures_full::TurretTargeting::PlayersOnly => 2,
                    ark_gameplay::structures_full::TurretTargeting::PlayersAndMounted => 3,
                    ark_gameplay::structures_full::TurretTargeting::WildOnly => 4,
                });
                set_i32(world, oid, "TurretAmmoCount", t.ammo);
                set_bool(world, oid, "bTurretActive", t.active);
                set_bool(world, oid, "bIsPowered", t.powered);
                report.turrets_updated += 1;
            }
        }
    }

    // --- Dinos (update / spawn / cryo-destroy by baseline diff, deduped by id). ------------
    let mut current_dinos: HashMap<u64, DinoRecord> = HashMap::new();
    for d in &live.dinos.dinos {
        current_dinos.insert(d.id, d.clone()); // last (released) record wins
    }
    let captured_ids: HashSet<u64> = live
        .dinos
        .pods
        .values()
        .filter_map(|p| p.snapshot.as_ref().map(|s| s.dino.id))
        .collect();
    // Preserve each destroyed dino's real TamedTimeStamp so a later
    // cryo-release respawn (a brand-new World object, often several flushes
    // later) carries the original stamp instead of a fresh clock value.
    for (did, base) in live.baseline_dinos.clone() {
        let now = current_dinos.get(&did);
        let captured = captured_ids.contains(&did);
        if (captured || (now.is_none() && base.tamed))
            && let Some(oid) = live.dino_world_ids.remove(&did)
            && world.objects().is_active(oid)
        {
            if let Some(stamp) = world.objects().get_f32(oid, world.names(), "TamedTimeStamp").filter(|&v| v > 0.0) {
                PRESERVED_TAMED_STAMPS.with(|m| {
                    m.borrow_mut().insert(did, stamp);
                });
            }
            world.destroy(oid);
            report.dinos_destroyed += 1;
        }
    }
    let mut dids: Vec<u64> = current_dinos.keys().copied().collect();
    dids.sort_unstable();
    for did in dids {
        if captured_ids.contains(&did) {
            continue;
        }
        let Some(d) = current_dinos.get(&did).cloned() else { continue };
        let changed = live.baseline_dinos.get(&did) != Some(&d);
        match live.dino_world_ids.get(&did).copied().filter(|oid| world.objects().is_active(*oid)) {
            Some(oid) => {
                if changed {
                    write_dino_props(world, oid, &d);
                    report.dinos_updated += 1;
                }
                // Existing saved dinos keep their exact saved object set on an idle
                // flush (byte-identical audits); only flush-spawned dinos below get a
                // fresh status subobject.
            }
            None => {
                // Stage 88.48: spawn at the dino's exact record transform —
                // never `[0, 0, 0]`. A still-unknown `[0; 3]` location (e.g. a
                // record created outside hydration/release) falls back to the
                // releasing player's grounded 250 cm forward offset when a
                // combatant owner position is known, else stays explicit at
                // the record value so the E2E zero-origin guard can flag it.
                let loc = d.location;
                let rot = d.rotation;
                let oid = world.spawn_actor(&d.species, [loc[0], loc[1], loc[2], rot[0], rot[1], rot[2]]);
                write_dino_props(world, oid, &d);
                // Freshly tamed/spawned dinos get stock identity props: split
                // DinoID1/DinoID2 from the record id and the tamer's name when
                // the owner combatant is live. Existing saved dinos keep theirs.
                set_u32(world, oid, "DinoID1", (did & 0xFFFF_FFFF) as u32);
                set_u32(world, oid, "DinoID2", ((did >> 32) as u32).max(1));
                if let Some(owner_name) = live.combat.players.get(&d.owner_player_id).map(|s| s.combatant.name.clone()).filter(|n| !n.is_empty()) {
                    set_str(world, oid, "TamerString", &owner_name);
                }
                let preserved = PRESERVED_TAMED_STAMPS.with(|m| m.borrow_mut().remove(&did));
                if let Some(stamp) = preserved {
                    set_f32(world, oid, "TamedTimeStamp", stamp);
                }
                // Stage 149-D: runtime-spawned (cryo-released) dinos get the same
                // `MyCharacterStatusComponent` subobject stock saves carry, so the
                // wire attach + next hydration both find it.
                if crate::net_bridge::find_actor_status_subobject(world, oid).is_none() {
                    let _ = world.spawn_component(oid, "PrimalCharacterStatusComponent", "MyCharacterStatusComponent");
                }
                live.dino_world_ids.insert(did, oid);
                report.dinos_spawned += 1;
            }
        }
    }

    // --- Inventories (per-connection players + boot containers). ---------------------------
    // Every item id live anywhere right now: an id absent from one inventory
    // but present here was transferred (see `flush_inventory`), not removed.
    let mut live_elsewhere: HashSet<u64> = HashSet::new();
    for inv in live.inventories.values().chain(live.container_inventories.values()) {
        for it in inv.inv.items.iter().chain(inv.inv.equipped.iter()) {
            live_elsewhere.insert(it.id);
        }
    }
    let conn_ids: Vec<u32> = live.inventories.keys().copied().collect();
    for cid in conn_ids {
        let Some(inv) = live.inventories.get(&cid).cloned() else { continue };
        let baseline = live.baseline_inventories.get(&cid).cloned().unwrap_or_default();
        let inv_oid = live.inventory_world_ids.get(&cid).copied();
        flush_inventory(world, live, inv_oid, &baseline, &inv, &live_elsewhere, &mut report);
        // Player combatant status -> indexed CurrentStatusValues[i] on the
        // pawn's MyCharacterStatusComponent (matching hydration), never
        // invented CurrentStatusValues_<idx> props on the pawn itself.
        let pid = u64::from(cid.max(1));
        if let Some(state) = live.combat.players.get(&pid) {
            let pawn_oid = inv_oid.and_then(|o| world.objects().outer_of(o));
            let status_comp = pawn_oid.and_then(|pawn| {
                world
                    .objects()
                    .iter_ids()
                    .find(|&id| world.objects().outer_of(id) == Some(pawn) && world.objects().class_of(id).is_some_and(|cls| {
                        crate::cdo_compiler::is_status_component_class_name(&world.names().resolve(cls))
                    }))
            });
            if let Some(comp) = status_comp {
                for (idx, v) in state.combatant.status.current_values.iter().enumerate() {
                    set_indexed_f32(world, comp, "CurrentStatusValues", idx as i32, *v);
                }
                set_i32(world, comp, "BaseCharacterLevel", state.combatant.status.base_character_level);
                set_i32(world, comp, "ExtraCharacterLevel", i32::from(state.combatant.status.extra_character_level));
                set_f32(world, comp, "ExperiencePoints", state.combatant.status.experience_points);
                report.player_status_updated += 1;
            }
        }
    }
    let container_oids: Vec<ObjectId> = live.container_inventories.keys().copied().collect();
    for oid in container_oids {
        // Container whose owner structure was destroyed outside the
        // dispatcher (cascade-killed in World): drop the live entry and its
        // item mappings instead of resurrecting fresh item actors under it.
        if !world.objects().is_active(oid) {
            if let Some(dead_inv) = live.container_inventories.remove(&oid) {
                for it in dead_inv.inv.items.iter().chain(dead_inv.inv.equipped.iter()) {
                    live.item_world_ids.remove(&it.id);
                }
            }
            live.baseline_containers.remove(&oid);
            continue;
        }
        let Some(inv) = live.container_inventories.get(&oid).cloned() else { continue };
        let baseline = live.baseline_containers.get(&oid).cloned().unwrap_or_default();
        flush_inventory(world, live, Some(oid), &baseline, &inv, &live_elsewhere, &mut report);
    }

    // --- Death bags for combatants that died since baseline (spawned once per owner). -----
    let dead_ids: Vec<u64> = live
        .combat
        .players
        .iter()
        .filter(|(_, s)| s.combatant.dead)
        .map(|(id, _)| *id)
        .collect();
    for owner in dead_ids {
        if owner >= DINO_COMBATANT_ID_OFFSET {
            continue; // dino combatants leave corpses, not player death bags
        }
        if live.spawned_death_bags.insert(owner) {
            let pos = live.combat.players.get(&owner).map(|s| s.combatant.position).unwrap_or(ark_gameplay::Vec3::ZERO);
            let oid = world.spawn_actor("DroppedItem_C", [pos.x, pos.y, pos.z, 0.0, 0.0, 0.0]);
            set_str(world, oid, "OpenArkDeathBagOwner", &owner.to_string());
            set_f32(world, oid, "DroppedItemLifeSpan", 1800.0);
            // Transfer (move, never copy) the dead player's real loot into the
            // bag's inventory component: existing item objects are re-parented
            // to the bag inventory so saves conserve every stack exactly.
            let bag_inv = world.spawn_component(oid, "PrimalInventoryBP_Container_C", "DeathBagInventory_C");
            let conn = owner as u32;
            let mut transferred_ids: Vec<u64> = Vec::new();
            if let Some(inv) = live.inventories.get(&conn) {
                for it in inv.inv.items.iter().chain(inv.inv.equipped.iter()) {
                    transferred_ids.push(it.id);
                }
            }
            for item_id in &transferred_ids {
                match live.item_world_ids.get(item_id).copied().filter(|o| world.objects().is_active(*o)) {
                    Some(item_oid) => {
                        if let Some(bi) = bag_inv {
                            let _ = world.objects_mut().set_outer(item_oid, bi);
                            set_obj_ref(world, item_oid, "OwnerInventory", bi);
                        }
                    }
                    None => {
                        let (class, qty, dur) = live
                            .inventories
                            .get(&conn)
                            .and_then(|inv| inv.find_item(*item_id).map(|it| (it.class_name.clone(), it.quantity, it.durability)))
                            .unwrap_or_default();
                        if !class.is_empty() {
                            let item_oid = world.spawn_actor(&class, [pos.x, pos.y, pos.z, 0.0, 0.0, 0.0]);
                            if let Some(bi) = bag_inv {
                                let _ = world.objects_mut().set_outer(item_oid, bi);
                                set_obj_ref(world, item_oid, "OwnerInventory", bi);
                            }
                            set_u32(world, item_oid, "ItemQuantity", qty.max(1));
                            set_f32(world, item_oid, "ItemDurability", sanitized_durability(dur));
                        }
                    }
                }
            }
            // Combatant-carried dropped items (typed DeathBag payload) spawn fresh.
            if let Some(state) = live.combat.players.get(&owner) {
                for d in &state.combatant.dropped_items {
                    let item_oid = world.spawn_actor(&d.class_name, [pos.x, pos.y, pos.z, 0.0, 0.0, 0.0]);
                    if let Some(bi) = bag_inv {
                        let _ = world.objects_mut().set_outer(item_oid, bi);
                        set_obj_ref(world, item_oid, "OwnerInventory", bi);
                    }
                    set_u32(world, item_oid, "ItemQuantity", d.quantity.max(1));
                    set_f32(world, item_oid, "ItemDurability", sanitized_durability(d.durability));
                }
            }
            // The loot left the player's inventory: drop it from live state so
            // later flushes neither resurrect nor destroy the bag's items.
            if transferred_ids.is_empty() {
                // nothing to remove
            } else if let Some(inv) = live.inventories.get_mut(&conn) {
                inv.inv.items.retain(|it| !transferred_ids.contains(&it.id));
                inv.inv.equipped.retain(|it| !transferred_ids.contains(&it.id));
                for slot in inv.hotbar.iter_mut() {
                    if slot.is_some_and(|id| transferred_ids.contains(&id)) {
                        *slot = None;
                    }
                }
                for slot in inv.armor.iter_mut() {
                    if slot.is_some_and(|id| transferred_ids.contains(&id)) {
                        *slot = None;
                    }
                }
                if inv.weapon.is_some_and(|id| transferred_ids.contains(&id)) {
                    inv.weapon = None;
                }
                if inv.shield.is_some_and(|id| transferred_ids.contains(&id)) {
                    inv.shield = None;
                }
            }
            for item_id in &transferred_ids {
                live.item_world_ids.remove(item_id);
            }
            report.death_bags_spawned += 1;
        }
    }
    let _ = world.flush_pending_kill();
    // Stage 88.58: persist `live.tribes` + TribeSocial state to `.arktribe`
    // alongside the `.ark` flush whenever a save dir is bound.
    if let Some(dir) = live.tribe_save_dir.clone() {
        let _ = flush_tribes_to_dir(live, &dir);
    }
    capture_baselines(world, live);
    report
}

/// Stage 88.58: writes every live tribe (registry membership/governance plus
/// TribeSocial logs/governments/rank assignments) to `<tribe_id>.arktribe`
/// in `save_dir`, atomically (tmp + rename), so tribe renames, promotions/
/// kicks, governance changes and the capped 400-entry tribe log survive a
/// restart instead of evaporating with the in-memory dispatchers.
pub fn flush_tribes_to_dir(live: &LiveDispatchers, save_dir: &std::path::Path) -> Result<usize, String> {
    std::fs::create_dir_all(save_dir).map_err(|e| format!("create tribe save dir {}: {e}", save_dir.display()))?;
    let mut tids: Vec<i32> = live.tribes.tribes.keys().copied().filter(|&t| t > 0).collect();
    tids.sort_unstable();
    let mut written = 0usize;
    for tid in tids {
        let Some(tribe) = live.tribes.tribes.get(&tid) else { continue };
        let owner_name = live
            .combat
            .players
            .get(&tribe.owner_id)
            .map(|s| s.combatant.name.clone())
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| format!("Player{}", tribe.owner_id));
        let mut tf = ArkTribe::new_minimal(tid, &tribe.name, tribe.owner_id as u32, &owner_name, "TheIsland");
        let mut member_ids: Vec<u64> = tribe.members.keys().copied().collect();
        member_ids.sort_unstable();
        if !member_ids.contains(&tribe.owner_id) {
            member_ids.insert(0, tribe.owner_id);
        }
        let member_names: Vec<String> = member_ids
            .iter()
            .map(|id| {
                live.combat
                    .players
                    .get(id)
                    .map(|s| s.combatant.name.clone())
                    .filter(|n| !n.is_empty())
                    .unwrap_or_else(|| format!("Player{id}"))
            })
            .collect();
        let admins: Vec<u32> = tribe
            .members
            .values()
            .filter(|m| m.is_admin)
            .map(|m| m.player_id as u32)
            .collect();
        let log: Vec<String> = live.tribe_social.logs.get(&tid).map(|q| q.iter().cloned().collect()).unwrap_or_default();
        let gov_state = live.tribe_social.governments.get(&tid).copied();
        let (pin_mode, dino_mode, struct_mode, taming_mode, unclaim_mode) = match gov_state {
            Some(g) => (g.pin_code_mode, g.dino_ownership_mode, g.structure_ownership_mode, g.dino_taming_mode, g.dino_unclaim_admin_only),
            None => (
                0,
                0,
                i32::from(!tribe.governance.tribe_owned_structures),
                0,
                i32::from(tribe.governance.only_admins_can_demolish),
            ),
        };
        let gov = StrProps {
            props: vec![
                StrProperty::new_i32("TribeGovern_PinCodeMode", pin_mode),
                StrProperty::new_i32("TribeGovern_DinoOwnership", dino_mode),
                StrProperty::new_i32("TribeGovern_StructureOwnership", struct_mode),
                StrProperty::new_i32("TribeGovern_DinoTamingMode", taming_mode),
                StrProperty::new_i32("TribeGovern_DinoUnclaimAdminOnly", unclaim_mode),
            ],
            end: ue_archive::ArkStr::new("None"),
        };
        let log_len = i32::try_from(log.len()).unwrap_or(i32::MAX);
        if let Some(root) = tf.container.root_mut() {
            let _ = root.properties.mutate_struct("TribeData", |td| {
                td.upsert(StrProperty::new_str("TribeName", &tribe.name));
                td.upsert(StrProperty::new_u32("OwnerPlayerDataID", tribe.owner_id as u32));
                td.upsert(StrProperty::new_i32("TribeId", tid));
                td.upsert(StrProperty::new_string_array("MembersPlayerName", &member_names));
                td.upsert(StrProperty::new_u32_array(
                    "MembersPlayerDataID",
                    &member_ids.iter().map(|id| *id as u32).collect::<Vec<_>>(),
                ));
                td.upsert(StrProperty::new_u32_array("TribeAdmins", &admins));
                td.upsert(StrProperty::new_bool("bSetGovernment", true));
                td.upsert(StrProperty::new_struct("TribeGovernment", "TribeGovernment", &gov));
                td.upsert(StrProperty::new_string_array("TribeLog", &log));
                td.upsert(StrProperty::new_i32("LogIndex", log_len));
                Ok(())
            });
        }
        let dest = save_dir.join(format!("{tid}.arktribe"));
        let tmp = save_dir.join(format!("{tid}.arktribe.{}.tmp", std::process::id()));
        std::fs::write(&tmp, tf.write()).map_err(|e| format!("write {}: {e}", tmp.display()))?;
        std::fs::rename(&tmp, &dest).map_err(|e| format!("rename {} -> {}: {e}", tmp.display(), dest.display()))?;
        written += 1;
    }
    Ok(written)
}

fn write_dino_props(world: &mut World, oid: ObjectId, d: &DinoRecord) {
    // Wild dinos are never tracked, so this only runs for tamed records:
    // TargetingTeam is the stock >=50_000 team, and the saved
    // TamedTimeStamp is preserved (never clobbered with a constant).
    if !d.tamed {
        return;
    }
    set_str(world, oid, "TamedName", &d.name);
    set_i32(world, oid, "TargetingTeam", TAMED_TEAM_BASE + d.tribe_id as i32);
    set_f32(world, oid, "DinoImprintingQuality", d.imprint_quality);
    set_f32(world, oid, "BabyAge", d.baby_age);
    set_bool(world, oid, "bIsBaby", d.is_baby);
    set_bool(world, oid, "bEnableTamedMating", d.enable_mating);
    set_bool(world, oid, "bEnableTamedWandering", d.enable_wandering);
    set_bool(world, oid, "bIsNeutered", d.neutered);
    set_bool(world, oid, "bPreventMating", d.prevent_mating);
    set_bool(world, oid, "bEggBoosted", d.egg_boosted);
    set_bool(world, oid, "bHasRider", d.has_rider);
    set_bool(world, oid, "bIsFemale", d.sex == Sex::Female);
    set_f32(world, oid, "MatingProgress", d.mating_progress);
    set_f64(world, oid, "NextAllowedMatingTime", d.next_allowed_mating_time);
    set_u64(world, oid, "ImprinterPlayerDataID", d.imprint_player_id);
    set_f64(world, oid, "BabyNextCuddleTime", d.next_cuddle_time);
    set_u8(world, oid, "BabyCuddleType", d.cuddle_type);
    for (i, &c) in d.colors.iter().enumerate() {
        set_indexed_u8(world, oid, "ColorSetIndices", i as i32, c);
    }
    set_i32(world, oid, "RandomMutationsFemale", d.mutations_female);
    set_i32(world, oid, "RandomMutationsMale", d.mutations_male);
    set_f32(world, oid, "BabyGestationProgress", d.gestation_progress);
    for (i, &pts) in d.gestation_wild_points.iter().enumerate().take(STAT_COUNT) {
        set_indexed_u8(world, oid, "GestationEggNumberOfLevelUpPointsApplied", i as i32, pts as u8);
    }
    for (i, &c) in d.gestation_colors.iter().enumerate() {
        set_indexed_u8(world, oid, "GestationEggColorSetIndices", i as i32, c);
    }
    set_u8(world, oid, "GestationGenderOverride", match d.gestation_sex {
        Some(Sex::Female) => 1,
        Some(Sex::Male) => 2,
        _ => 0,
    });
    set_i32(world, oid, "GestationEggRandomMutationsFemale", d.gestation_mutations_female);
    set_i32(world, oid, "GestationEggRandomMutationsMale", d.gestation_mutations_male);
    set_f32(world, oid, "GestationEggTamedIneffectivenessModifier", d.gestation_tamed_ineffectiveness);
    set_i32(world, oid, "TameOrderGroup", i32::from(d.ordering_group));
    set_u32(world, oid, "TamerPlayerID", d.owner_player_id as u32);
    if world.objects().get_f32(oid, world.names(), "TamedTimeStamp").is_none_or(|v| v <= 0.0) {
        set_f32(world, oid, "TamedTimeStamp", world.clock().world_time_seconds() as f32);
    }
    // Stage 149-D: persist level/XP onto the dino's `MyCharacterStatusComponent`
    // subobject when the saved dino carries one (runtime-spawned dinos get a
    // fresh one in the flush loop) so cold reload reads the real values, not
    // species defaults. Existing saved dinos keep their exact saved object set.
    if let Some((status_id, _, _)) = crate::net_bridge::find_actor_status_subobject(world, oid) {
        set_i32(world, status_id, "BaseCharacterLevel", d.level.max(1) as i32);
        set_f32(world, status_id, "ExperiencePoints", d.xp);
        set_f32(world, status_id, "DinoImprintingQuality", d.imprint_quality);
    }
    // Stage 88.48: keep the World object transform in lockstep with the
    // record so SaveWorld / cold reload preserves exact coordinates.
    world.objects_mut().set_location(oid, [d.location[0], d.location[1], d.location[2], d.rotation[0], d.rotation[1], d.rotation[2]]);
}


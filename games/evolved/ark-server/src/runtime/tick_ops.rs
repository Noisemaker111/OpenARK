use super::*;

impl BootedServer {
    pub(super) fn execute_rcon_command(&mut self, cmd: &str) -> (String, bool) {
        let trimmed = cmd.trim();
        let lower = trimmed.to_ascii_lowercase();
        match lower.as_str() {
            "saveworld" => match self.save_progress(None) {
                Ok(()) => ("World Saved".into(), false),
                Err(error) => (format!("SaveWorld failed: {error}"), false),
            },
            "doexit" => ("Exiting...".into(), true),
            "serverstatus" => {
                let mem = sample_os_memory();
                let tamed_count = self
                    .gameplay
                    .dino_stubs
                    .values()
                    .filter(|d| d.is_tamed)
                    .count();
                let mounted_count = self
                    .gameplay
                    .players
                    .values()
                    .filter(|p| p.mounted_dino.is_some())
                    .count();
                let remote_items_count: usize = self
                    .gameplay
                    .inventories
                    .values()
                    .map(|inv| inv.items.len())
                    .sum();
                let s = format!(
                    "map={} steam_id={} players={} objects={} dinos={} awake_dinos={} tamed={} mounted={} structs={} tribes={} remote_items={} bp_boot_ok={} nav_tiles={} rss={:.1}MiB",
                    self.launch.map_name,
                    self.steam_id,
                    self.gameplay.players.len(),
                    self.world.objects().len(),
                    self.gameplay.dino_stubs.len(),
                    self.gameplay.active_dinos.len(),
                    tamed_count,
                    mounted_count,
                    self.gameplay.structures.len(),
                    self.gameplay.tribe_files.len(),
                    remote_items_count,
                    self.gameplay.bp_boot_calls_ok,
                    self.physics.navmesh_tiles_loaded,
                    mem.rss_mib,
                );
                (s, false)
            }
            _ => {
                let reply = self
                    .network
                    .as_mut()
                    .map(|net| net.udp.net.handle_rcon_command(trimmed))
                    .unwrap_or_else(|| "Server not bound".into());
                (reply, false)
            }
        }
    }

    pub(super) fn sync_live_state_to_net(&mut self, tick_num: u64) {
        let Some(ref mut net) = self.network else {
            return;
        };
        let world_time = self.world.clock().world_time_seconds();
        let hz = (self.launch.tick_hz.round() as u64).max(1);
        let periodic_10hz = tick_num.is_multiple_of((hz / 10).max(1));
        let periodic_2hz = tick_num.is_multiple_of((hz / 2).max(1));
        // Stage 149-D: dynamic GameState counts/framerate/UTC + live rain flag (at ~10 Hz).
        if periodic_10hz {
            net.update_game_state(
                world_time,
                self.gameplay.day_number,
                self.gameplay.day_time_s as f32,
                self.gameplay.dino_stubs.len() as i32,
                self.gameplay.active_dinos.len() as i32,
                self.gameplay.dino_stubs.values().filter(|s| s.is_tamed).count() as i32,
                self.launch.tick_hz as f32,
            );
            net.sync_game_state_config(&self.gameplay.rules);
            net.sync_day_cycle_rain(self.gameplay.is_raining);
        }
        net.pump_inventory_snapshots();
        let mut player_cids = if periodic_10hz {
            Vec::with_capacity(self.gameplay.players.len())
        } else {
            Vec::new()
        };
        for p in self.gameplay.players.values() {
            let loc = p.movement.location;
            let vel = p.movement.velocity;
            let rot = p.movement.rotation;
            let net_loc = NetVec3::new(loc.x, loc.y, loc.z);
            net.sync_actor_transform(
                p.net_pawn_guid,
                [loc.x, loc.y, loc.z],
                [vel.x, vel.y, vel.z],
                [rot.pitch, rot.yaw, rot.roll],
            );
            if let Some(guids) = net.player_guids.get(&p.connection_id).copied() {
                net.udp.net.set_actor_property(
                    guids.player_controller,
                    "CurrentPlayerCharacterLocation",
                    PropValue::Vector(net_loc),
                );
            }
            if let Some(c) = net.udp.net.clients.get_mut(&p.connection_id) {
                c.viewer.location = net_loc;
            }
            if periodic_10hz {
                player_cids.push(p.connection_id);
                net.sync_player_status(p.connection_id, &p.status, p.inventory.total_weight());
            }
        }
        if periodic_10hz {
            // PlayerState (engrams + dynamic PlayerDataStruct) + nearby actors at ~10 Hz
            // (event handlers already push immediately on join/respawn/level-up/engram/harvest).
            for cid in player_cids {
                sync_player_state_to_net(net, &mut self.gameplay, cid, None);
            }
            net.sync_nearby_world_actors(&self.world, &self.gameplay);
        }
        if periodic_2hz {
            net.sync_a2s(world_time);
        }
    }

    /// Keeps live moving dino positions (both tamed and nearby replicated wild dinos)
    /// synchronized into `net.live.combat.players` before projectiles/turrets run hit
    /// detection so shots against any nearby wild or tamed dino hit its real current
    /// coordinates instead of stale boot positions or missing wild combatants.
    pub(super) fn sync_combat_dinos_before_tick(&mut self) {
        let Some(ref mut net) = self.network else {
            return;
        };
        if net.live.combat.projectiles.is_empty() && net.live.structures.turrets.is_empty() {
            return;
        }
        // Lazily register every currently replicated nearby wild/tamed dino into
        // `net.live.combat.players` without polluting `live.dinos` save-flush records.
        let nearby_dinos: Vec<ObjectId> = net
            .world_to_net_guid
            .keys()
            .copied()
            .filter(|oid| self.gameplay.dino_stubs.contains_key(oid))
            .collect();
        for oid in nearby_dinos {
            let dino_id = u64::from(oid.index.saturating_add(1)).max(1);
            net.live.dino_world_ids.entry(dino_id).or_insert(oid);
            let cid = crate::live_world_sync::DINO_COMBATANT_ID_OFFSET + dino_id;
            let loc = self
                .world
                .objects()
                .location_of(oid)
                .unwrap_or([0.0; 6]);
            if let Some(cs) = net.live.combat.players.get_mut(&cid) {
                cs.combatant.position = ark_gameplay::Vec3::new(loc[0], loc[1], loc[2]);
            } else {
                let cls_name = self
                    .world
                    .objects()
                    .class_of(oid)
                    .map(|r| self.world.names().resolve(r))
                    .unwrap_or_default();
                let is_tamed = self
                    .gameplay
                    .dino_stubs
                    .get(&oid)
                    .is_some_and(|s| s.is_tamed);
                let status = self.gameplay.statuses.get(&oid).cloned().unwrap_or_else(|| {
                    let defaults = self
                        .gameplay
                        .cdos
                        .compile_species(&cls_name)
                        .map(|c| c.status_defaults())
                        .unwrap_or_else(|| {
                            crate::cdo_compiler::fallback_species_status_defaults(
                                &cls_name.to_ascii_lowercase(),
                            )
                        });
                    ark_gameplay::status::CharacterStatus::new(
                        defaults,
                        [0; ark_gameplay::status::STAT_COUNT],
                        is_tamed,
                        &self.gameplay.rules.stat_multipliers,
                    )
                });
                let mut combatant = ark_gameplay::combat_full::Combatant::new(
                    cid,
                    cls_name.clone(),
                    cls_name,
                    status,
                );
                combatant.position = ark_gameplay::Vec3::new(loc[0], loc[1], loc[2]);
                combatant.saddle_armor = self
                    .world
                    .objects()
                    .get_f32(oid, self.world.names(), "SaddleArmor")
                    .unwrap_or(0.0);
                net.live.combat.players.insert(
                    cid,
                    crate::rpc_combat::PlayerCombatState {
                        combatant,
                        weapon: ark_gameplay::combat_full::WeaponInstance::new(
                            ark_gameplay::combat_full::WeaponDef::stone_pick(),
                            100.0,
                        ),
                        reserve_ammo: 0,
                        grapple: None,
                        firing: false,
                    },
                );
            }
        }
        for (&dino_id, &oid) in &net.live.dino_world_ids {
            let cid = crate::live_world_sync::DINO_COMBATANT_ID_OFFSET + dino_id;
            let Some(cs) = net.live.combat.players.get_mut(&cid) else {
                continue;
            };
            if let Some(loc) = self.world.objects().location_of(oid) {
                cs.combatant.position = ark_gameplay::Vec3::new(loc[0], loc[1], loc[2]);
            }
        }
    }

    /// Mirrors combat subsystem damage, torpor DoT, unconsciousness (`bIsSleeping`), and
    /// death (`bIsDead`) from `net.live.combat` back into `self.gameplay` (`statuses` +
    /// `active_dinos`), `self.world`, and immediately onto the wire actor + status subobject.
    pub(super) fn propagate_combat_events_to_dinos(
        &mut self,
        events: &[crate::live_world_sync::OutboundClientEvent],
        sim_now: f64,
    ) {
        use crate::live_world_sync::{DINO_COMBATANT_ID_OFFSET, OutboundClientEvent};
        use crate::rpc_combat::CombatClientEvent;

        let mut dirty_targets: Vec<u64> = Vec::new();
        // KO transition -> start unconscious-feeding taming tracking for wild
        // dinos (stock: torpor-full wild dino becomes tameable and eats from
        // its inventory). The tamer is the last attacker seen for the target.
        let mut ko_tamers: Vec<(u64, u64)> = Vec::new();
        let mut last_attacker: std::collections::HashMap<u64, u64> = std::collections::HashMap::new();
        for ev in events {
            let OutboundClientEvent::Combat(ce) = ev else {
                continue;
            };
            if let CombatClientEvent::HitNotify { attacker, target, .. } = ce
                && *attacker != 0
            {
                last_attacker.insert(*target, *attacker);
            }
            if let CombatClientEvent::KnockedOut { target, .. } = ce
                && *target >= DINO_COMBATANT_ID_OFFSET
            {
                ko_tamers.push((*target, last_attacker.get(target).copied().unwrap_or(0)));
            }
            let target = match ce {
                CombatClientEvent::HitNotify { target, .. }
                | CombatClientEvent::ProjectileHit { target, .. }
                | CombatClientEvent::KnockedOut { target, .. }
                | CombatClientEvent::WokeUp { target } => Some(*target),
                CombatClientEvent::Died { player, .. } => Some(*player),
                _ => None,
            };
            if let Some(t) = target
                && t >= DINO_COMBATANT_ID_OFFSET
                && !dirty_targets.contains(&t)
            {
                dirty_targets.push(t);
            }
        }
        if dirty_targets.is_empty() {
            return;
        }

        let mut synced_oids: Vec<ObjectId> = Vec::new();
        if let Some(ref net) = self.network {
            for target_id in dirty_targets {
                let dino_id = target_id - DINO_COMBATANT_ID_OFFSET;
                let Some(&oid) = net.live.dino_world_ids.get(&dino_id) else {
                    continue;
                };
                let Some(cs) = net.live.combat.players.get(&target_id) else {
                    continue;
                };
                let st = &cs.combatant.status;
                let hp = st.current_values[0].max(0.0);
                let torpor = st.current_values[2].max(0.0);
                let max_torpor = st.max_values[2].max(1.0);
                let sleeping = st.flags.unconscious || torpor >= max_torpor;
                let dead = cs.combatant.dead || hp <= 0.0;

                self.gameplay.statuses.insert(oid, st.clone());
                if let Some(ai) = self.gameplay.active_dinos.get_mut(&oid) {
                    ai.health = hp;
                    ai.torpor = torpor;
                    ai.config.max_torpor = max_torpor;
                }
                let set_f = |w: &mut World, prop: &str, v: f32| {
                    let n = w.names_mut().intern(prop);
                    let ty = w.names_mut().intern("FloatProperty");
                    w.objects_mut().set_property(
                        oid,
                        ue_archive::tagged::Property {
                            name: n,
                            ty,
                            size: 4,
                            index: 0,
                            tag: ue_archive::tagged::Tag::None,
                            value: v.to_le_bytes().to_vec(),
                        },
                    );
                };
                let set_b = |w: &mut World, prop: &str, v: bool| {
                    let n = w.names_mut().intern(prop);
                    let ty = w.names_mut().intern("BoolProperty");
                    w.objects_mut().set_property(
                        oid,
                        ue_archive::tagged::Property {
                            name: n,
                            ty,
                            size: 0,
                            index: 0,
                            tag: ue_archive::tagged::Tag::Bool(u8::from(v)),
                            value: Vec::new(),
                        },
                    );
                };
                set_f(&mut self.world, "ReplicatedCurrentHealth", hp);
                set_f(&mut self.world, "ReplicatedCurrentTorpor", torpor);
                set_b(&mut self.world, "bIsSleeping", sleeping);
                set_b(&mut self.world, "bIsDead", dead);
                synced_oids.push(oid);
                // Start (or keep) unconscious taming tracking on KO.
                if sleeping
                    && !dead
                    && self.gameplay.dino_stubs.get(&oid).is_some_and(|s| !s.is_tamed)
                {
                    let tamer_from_ko = ko_tamers
                        .iter()
                        .find(|(t, _)| *t == target_id)
                        .map(|(_, a)| *a)
                        .unwrap_or(0);
                    let tamer_cid = if tamer_from_ko > 0 {
                        tamer_from_ko as u32
                    } else {
                        net.player_guids.keys().next().copied().unwrap_or(0)
                    };
                    self.gameplay
                        .taming_progress
                        .entry(oid)
                        .or_insert((0.0, tamer_cid));
                }
            }
        }
        if let Some(ref mut net) = self.network {
            for oid in synced_oids {
                let tp = self.gameplay.taming_progress.get(&oid).map(|(p, _)| *p);
                net.sync_dino_state_immediate(&self.world, &self.gameplay, oid, tp, sim_now);
            }
        }
    }

    /// 1 Hz unconscious wild dino feeding & taming tick: drains food on sleeping wild dinos,
    /// consumes matching food (`berry`/`crops`/`kibble` for herbivores, `meat`/`kibble` for
    /// carnivores) from their hydrated `net.live.container_inventories`, advances
    /// `TameProgress` scaled by `rules.taming_speed_multiplier`, and completes `tame_dino`
    /// once progress reaches `1.0`.
    pub(super) fn tick_unconscious_dino_taming(&mut self, dt_secs: f32, sim_now: f64) {
        let candidates: Vec<(ObjectId, u32)> = self
            .gameplay
            .taming_progress
            .iter()
            .map(|(&oid, &(_, cid))| (oid, cid))
            .collect();
        if candidates.is_empty() {
            return;
        }
        let tame_mult = self.gameplay.rules.taming_speed_multiplier.max(0.1);
        let mut completed: Vec<(ObjectId, u32)> = Vec::new();
        let mut updated: Vec<(ObjectId, f32)> = Vec::new();

        for (oid, tamer_cid) in candidates {
            let is_wild = self
                .gameplay
                .dino_stubs
                .get(&oid)
                .is_some_and(|s| !s.is_tamed);
            if !is_wild {
                self.gameplay.taming_progress.remove(&oid);
                continue;
            }
            let sleeping = self
                .world
                .objects()
                .get_bool(oid, self.world.names(), "bIsSleeping")
                .unwrap_or(false)
                || self
                    .gameplay
                    .statuses
                    .get(&oid)
                    .is_some_and(|st| st.flags.unconscious);
            if !sleeping {
                continue;
            }
            let cls_name = self
                .world
                .objects()
                .class_of(oid)
                .map(|r| self.world.names().resolve(r))
                .unwrap_or_default();
            let carnivore = self
                .gameplay
                .cdos
                .compile_species(&cls_name)
                .is_some_and(|c| c.b_is_carnivore);

            // Drain food slightly while unconscious so food items get eaten cleanly.
            let food_deficit = if let Some(st) = self.gameplay.statuses.get_mut(&oid) {
                let max_food = st.max_values[4].max(50.0);
                st.current_values[4] = (st.current_values[4] - 5.0 * dt_secs).max(0.0);
                max_food - st.current_values[4]
            } else {
                25.0
            };
            if food_deficit < 10.0 {
                continue;
            }

            let consumed = if let Some(ref mut net) = self.network {
                let c_oid = resolve_live_container_oid(&self.world, &net.live, oid);
                if let Some(c_oid) = c_oid
                    && let Some(full) = net.live.container_inventories.get_mut(&c_oid)
                {
                    let idx = full.inv.items.iter().position(|it| {
                        let c = &it.class_name;
                        if crate::cdo_compiler::name_has_token(c, "kibble") {
                            return true;
                        }
                        if carnivore {
                            crate::cdo_compiler::name_has_any_token(c, &["meat", "fish", "mutton"])
                        } else {
                            crate::cdo_compiler::name_has_any_token(
                                c,
                                &["berry", "berries", "veggie", "crop", "savoroot", "longrass", "rockarrot", "citronal"],
                            )
                        }
                    });
                    if let Some(i) = idx {
                        let food_id = full.inv.items[i].id;
                        let rem = if full.inv.items[i].quantity > 1 {
                            full.inv.items[i].quantity -= 1;
                            full.inv.items[i].quantity
                        } else {
                            full.inv.items.remove(i);
                            0
                        };
                        if let Some(g) = net.player_guids.get(&tamer_cid).copied()
                            && let Some(&inv_guid) = net.world_to_inv_guid.get(&oid)
                        {
                            let (id1, id2) = split_item_id(food_id);
                            if rem > 0 {
                                let _ = net.udp.net.send_client_update_item_quantity(
                                    tamer_cid,
                                    g.player_controller,
                                    inv_guid,
                                    id1,
                                    id2,
                                    rem as i32,
                                );
                            } else {
                                let _ = net.udp.net.send_client_remove_actor_item(
                                    tamer_cid,
                                    g.player_controller,
                                    inv_guid,
                                    id1,
                                    id2,
                                    false,
                                );
                            }
                        }
                        true
                    } else {
                        false
                    }
                } else {
                    false
                }
            } else {
                false
            };

            if !consumed {
                continue;
            }
            if let Some(st) = self.gameplay.statuses.get_mut(&oid) {
                let max_food = st.max_values[4].max(50.0);
                st.current_values[4] = (st.current_values[4] + 25.0).min(max_food);
            }
            let step = (0.05 * tame_mult).clamp(0.02, 1.0);
            let new_prog = {
                let entry = self.gameplay.taming_progress.entry(oid).or_insert((0.0, tamer_cid));
                entry.0 = (entry.0 + step).min(1.0);
                entry.0
            };
            if new_prog >= 1.0 {
                completed.push((oid, tamer_cid));
            } else {
                updated.push((oid, new_prog));
            }
        }

        for (oid, prog) in updated {
            if let Some(ref mut net) = self.network {
                net.sync_dino_state_immediate(&self.world, &self.gameplay, oid, Some(prog), sim_now);
            }
        }
        for (oid, tamer_cid) in completed {
            self.gameplay.taming_progress.remove(&oid);
            if let Some(st) = self.gameplay.statuses.get_mut(&oid) {
                st.current_values[2] = 0.0;
                st.flags.unconscious = false;
            }
            if let Some(ai) = self.gameplay.active_dinos.get_mut(&oid) {
                ai.torpor = 0.0;
            }
            let _ = self
                .gameplay
                .tame_dino(&mut self.world, &self.physics, tamer_cid, Some(oid), None);
            if let Some(ref mut net) = self.network {
                if let Some((&did, _)) = net
                    .live
                    .dino_world_ids
                    .iter()
                    .find(|(_, wid)| **wid == oid)
                    && let Some(cs) = net.live.combat.players.get_mut(
                        &(crate::live_world_sync::DINO_COMBATANT_ID_OFFSET + did),
                    )
                {
                    cs.combatant.status.current_values[2] = 0.0;
                    cs.combatant.status.flags.unconscious = false;
                }
                net.sync_dino_state_immediate(&self.world, &self.gameplay, oid, Some(1.0), sim_now);
            }
        }
    }
}

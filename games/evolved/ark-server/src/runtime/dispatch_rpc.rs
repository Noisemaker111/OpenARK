use super::*;

impl BootedServer {
    pub(super) fn dispatch_pending_rpc(&mut self, rpc: PendingRpc, sim_now: f64) -> Result<(), String> {
        // Old moves do not include view. Resolve it here, after earlier
        // queued moves have updated the survivor or mounted pawn.
        let rpc = match rpc {
            PendingRpc::ServerMoveOld { connection_id, actor_guid, input } => {
                let Some(player) = self.gameplay.players.get(&connection_id) else {
                    return Ok(());
                };
                let movement = player.mounted_state.as_ref()
                    .filter(|_| player.mounted_dino_guid == Some(actor_guid))
                    .map_or(&player.movement, |state| &state.movement);
                PendingRpc::ServerMove {
                    connection_id,
                    actor_guid,
                    input: input.into_move(movement.rotation.to_packed_view()),
                }
            }
            other => other,
        };
        let Some(ref mut net) = self.network else {
            return Ok(());
        };
        match rpc {
            PendingRpc::ServerMoveOld { .. } => unreachable!("normalized above"),
            PendingRpc::MountedBlueprint { connection_id, actor_guid, rpc_name, args } => {
                // Recheck after draining earlier dismounts. A client-provided
                // object argument must never select the receiving dinosaur.
                let Some(player) = self.gameplay.players.get(&connection_id) else { return Ok(()) };
                let Some(target) = player.mounted_dino else { return Ok(()) };
                if player.mounted_dino_guid != Some(actor_guid) || net.net_guid_to_world.get(&actor_guid) != Some(&target) {
                    return Ok(());
                }
                if !try_dispatch_blueprint_server_rpc(net, &mut self.gameplay, &self.world,
                    connection_id, Some(target), rpc_name, &args)
                {
                    eprintln!("net: unresolved mounted Blueprint RPC {rpc_name} on {actor_guid:?}");
                }
            }
            PendingRpc::ServerSetRunning {
                connection_id,
                actor_guid,
                running,
            } => {
                // Stock lands sprint on the possessed pawn: the ridden
                // dino while mounted, the survivor otherwise.
                let Some(player) = self.gameplay.players.get(&connection_id) else {
                    return Ok(());
                };
                let on_mounted_dino = player.mounted_dino_guid == Some(actor_guid);
                if !on_mounted_dino && (player.mounted_dino_guid.is_some()
                    || !net.player_guids.get(&connection_id).is_some_and(|g| g.character == actor_guid))
                {
                    return Ok(());
                }
                self.gameplay.set_mounted_running(connection_id, on_mounted_dino, running);
            }
            PendingRpc::ServerMoveOnlyRotation {
                connection_id,
                actor_guid,
                timestamp,
                client_roll,
                view,
            } => {
                // Stock `ServerMoveOnlyRotation_Implementation`: apply
                // the packed rotation to the possessed pawn and ack the
                // timestamp on its CMC. The ack advances the client's
                // LastAckedMove; skipping it strands a mounted client's
                // LastAckedMove so it only ever sends rotation-only
                // moves and the dino never translates (Dec 18 proof).
                let on_mounted_dino = self.gameplay.players.get(&connection_id)
                    .is_some_and(|p| p.mounted_dino_guid == Some(actor_guid));
                let applied = self.gameplay.apply_rotation_only_move(
                    &mut self.world,
                    connection_id,
                    on_mounted_dino,
                    view,
                    client_roll,
                );
                if applied && let Some(p) = self.gameplay.players.get_mut(&connection_id) {
                    let ack = Some(ClientAdjustment::AckGoodMove { timestamp });
                    if on_mounted_dino {
                        if let Some(state) = &mut p.mounted_state {
                            state.prediction.pending_adjustment = ack;
                        }
                    } else {
                        p.prediction.pending_adjustment = ack;
                    }
                }
            }
            PendingRpc::ServerMove {
                connection_id,
                actor_guid,
                input,
            } => {
                // Ignore stale in-flight survivor `ServerMove` packets while riding a dino
                // (prevents an immediate mount-transition `VeryShortAdjustPosition` snap).
                if let Some(p) = self.gameplay.players.get(&connection_id)
                    && let Some(dguid) = p.mounted_dino_guid
                    && actor_guid != dguid
                    && net
                        .player_guids
                        .get(&connection_id)
                        .is_some_and(|g| actor_guid == g.character)
                {
                    return Ok(());
                }
                // Moves arriving on the ridden dino's CMC go through
                // its own movement state (stock dino path); survivor
                // moves keep the survivor handler.
                let on_mounted_dino = self
                    .gameplay
                    .players
                    .get(&connection_id)
                    .and_then(|p| p.mounted_dino_guid)
                    .is_some_and(|g| g == actor_guid);
                let move_outcome = if on_mounted_dino {
                    self.gameplay
                        .handle_mounted_server_move(&mut self.world, &self.physics, connection_id, input, sim_now)
                } else {
                    self.gameplay
                        .handle_server_move(&mut self.world, &self.physics, connection_id, input, sim_now)
                };
                if let Some(trace) = &net.udp.net.trace {
                    use ark_server_net::trace::{NetTraceRecord, TraceDir};
                    let decision = match move_outcome {
                        None => "no_player",
                        Some(ReconcileOutcome::Rejected { .. }) => "rejected",
                        Some(ReconcileOutcome::Accepted { .. }) => "accepted",
                        Some(ReconcileOutcome::Corrected { .. }) => "corrected",
                        Some(ReconcileOutcome::SimulatedNoCheck { .. }) => {
                            if on_mounted_dino {
                                "mounted_no_check"
                            } else if self.gameplay.players.get(&connection_id)
                                .is_some_and(|p| p.prediction.burst_spike_detected)
                            {
                                "burst_spike"
                            } else if input.client_loc == ark_movement::server_move::SKIP_CLIENT_ERROR_CHECK_LOC {
                                "sentinel"
                            } else {
                                "update_delay"
                            }
                        }
                    };
                    trace.record(&NetTraceRecord::new(sim_now, TraceDir::Event, "move_decision")
                        .with_conn(connection_id)
                        .with_name(decision)
                        .with_detail(format!("actor={} timestamp={}", actor_guid.0, input.timestamp)));
                }
                // Movement simulation already recorded the pending adjustment.
                // The collision reconciliation above can change a correction to
                // an acceptance. Keep the final decision for this component.
                if let Some(ReconcileOutcome::Accepted { adjustment, .. }) = move_outcome
                    && let Some(p) = self.gameplay.players.get_mut(&connection_id)
                {
                    if on_mounted_dino {
                        if let Some(state) = &mut p.mounted_state {
                            state.prediction.pending_adjustment = Some(adjustment);
                        }
                    } else {
                        p.prediction.pending_adjustment = Some(adjustment);
                    }
                }
            }
            PendingRpc::ServerChat {
                connection_id,
                message,
                send_mode,
            } => {
                if is_arkmods_command(&message)
                    && let Some(p) = self.gameplay.players.get_mut(&connection_id)
                {
                    p.arkmods_capable = true;
                }
                let (sender, tribe_name, steam_id, team_id) = self
                    .gameplay
                    .players
                    .get(&connection_id)
                    .map(|p| {
                        (
                            p.player_name.clone(),
                            p.tribe_name.clone(),
                            p.steam_id,
                            p.targeting_team,
                        )
                    })
                    .unwrap_or_else(|| (format!("Conn_{connection_id}"), String::new(), 0, 50_000));
                net.udp.net.chat_log.push(format!("{sender}: {message}"));
                let now_world = self.world.clock().world_time_seconds();
                let targets: Vec<(u32, ark_server_net::netguid::NetworkGuid)> = net
                    .player_guids
                    .iter()
                    .map(|(&cid, g)| (cid, g.player_controller))
                    .collect();
                for (cid, pc_guid) in targets {
                    let _ = net.udp.net.send_client_chat_message(
                        cid,
                        pc_guid,
                        &sender,
                        &sender,
                        &tribe_name,
                        connection_id,
                        &message,
                        team_id,
                        now_world,
                        send_mode,
                        &steam_id.to_string(),
                    );
                }
            }
            PendingRpc::ServerRequestRespawn { connection_id, spawn_point } => {
                self.respawn_survivor(connection_id, spawn_point, sim_now)?;
            }
            PendingRpc::ServerRequestActorItems {
                connection_id,
                inventory_guid,
                inventory_items,
                is_first_spawn,
            } => {
                let _ = net;
                self.send_full_inventory_snapshot(connection_id, inventory_guid, !inventory_items, is_first_spawn);
            }
            PendingRpc::ServerEquipPawnItem {
                connection_id,
                item_id1,
                item_id2,
            } => {
                let item_id = combine_item_id(item_id1, item_id2);
                let equipped = self
                    .gameplay
                    .players
                    .get_mut(&connection_id)
                    .is_some_and(|p| {
                        if p.inventory.items.iter().any(|it| it.id == item_id) {
                            p.equipped_item_id = Some(item_id);
                            true
                        } else {
                            false
                        }
                    });
                let item_clone = self
                    .gameplay
                    .players
                    .get(&connection_id)
                    .and_then(|p| p.inventory.items.iter().find(|it| it.id == item_id).cloned());
                // Stage 88.54: echo the equip back to the client (stock
                // `NetAddItemToSlot` equipment confirmation, slot 0 like
                // `live_world_sync`'s `EquipmentChanged` emission).
                if equipped
                    && let Some(g) = net.player_guids.get(&connection_id).copied()
                {
                    let _ = net.udp.net.send_net_add_item_to_slot(
                        connection_id,
                        g.character,
                        g.inventory_component,
                        item_id1,
                        item_id2,
                        0,
                        true,
                    );
                }
                // Stage 147C: weapons also spawn the real `AShooterWeapon` actor and
                // set `CurrentWeapon` (handle 90) on the pawn.
                if equipped && let Some(item) = item_clone {
                    let reserve = self
                        .gameplay
                        .reserve_ammo_for_weapon(connection_id, &item.class_name);
                    let world_time = self.world.clock().world_time_seconds();
                    let _ = net.equip_player_weapon_with_ammo(
                        connection_id,
                        &item,
                        reserve,
                        world_time,
                    );
                    sync_contract_loaded_on_equip(net, &self.gameplay, connection_id, &item.class_name);
                }
            }
            PendingRpc::ServerAddItemToSlot {
                connection_id,
                item_id1,
                item_id2,
                slot_index,
            } => {
                let item_id = combine_item_id(item_id1, item_id2);
                // Stock ServerAddItemToSlot -> UPrimalItem::AddToSlot gates on
                // AllowSlotting (bCanSlot && MyItemType != Equipment || blueprint).
                // Enforced only when cooked CDO facts resolve for the item class.
                let slotting_blocked = {
                    let item_class = self
                        .gameplay
                        .players
                        .get(&connection_id)
                        .and_then(|p| p.inventory.items.iter().find(|it| it.id == item_id))
                        .map(|it| it.class_name.clone());
                    match item_class.and_then(|c| self.gameplay.item_cdos.item_cdo_facts(&c)) {
                        Some(f) => !crate::mount_rules::allow_slotting(
                            &crate::mount_rules::EquipItemFacts {
                                present: true,
                                my_item_type: f.item_type,
                                b_can_slot: f.b_can_slot,
                                b_is_blueprint: f.b_is_blueprint,
                                ..Default::default()
                            },
                        ),
                        None => false,
                    }
                };
                if slotting_blocked {
                    // Stock AddToSlot returns silently; no slot echo.
                } else if let Some(p) = self.gameplay.players.get_mut(&connection_id)
                    && p.inventory.items.iter().any(|it| it.id == item_id)
                {
                    if (0..10).contains(&slot_index) {
                        p.hotbar_slots.insert(item_id, slot_index as u8);
                    } else {
                        p.hotbar_slots.remove(&item_id);
                    }
                    if let Some(g) = net.player_guids.get(&connection_id).copied() {
                        let _ = net.udp.net.send_net_add_item_to_slot(
                            connection_id,
                            g.character,
                            g.inventory_component,
                            item_id1,
                            item_id2,
                            slot_index,
                            true,
                        );
                    }
                }
            }
            PendingRpc::ServerRemoveItemFromSlot {
                connection_id,
                item_id1,
                item_id2,
            } => {
                let item_id = combine_item_id(item_id1, item_id2);
                let removed_slot = self
                    .gameplay
                    .players
                    .get_mut(&connection_id)
                    .and_then(|p| p.hotbar_slots.remove(&item_id));
                // Stage 88.54: echo the slot removal back to the client.
                if removed_slot.is_some()
                    && let Some(g) = net.player_guids.get(&connection_id).copied()
                {
                    let _ = net.udp.net.send_net_add_item_to_slot(
                        connection_id,
                        g.character,
                        g.inventory_component,
                        item_id1,
                        item_id2,
                        -1,
                        true,
                    );
                }
            }
            PendingRpc::ServerCraftItem {
                connection_id,
                inventory_guid,
                item_id1,
                item_id2,
            } => {
                let item_id = combine_item_id(item_id1, item_id2);
                let player_inv_guid = net
                    .player_guids
                    .get(&connection_id)
                    .map(|g| g.inventory_component);
                let remote_target = if player_inv_guid.is_some_and(|pg| pg != inventory_guid)
                    && inventory_guid.is_valid()
                {
                    net.resolve_remote_inventory_world_id(inventory_guid)
                        .and_then(|rw_id| {
                            resolve_live_container_oid(&self.world, &net.live, rw_id)
                                .map(|c_oid| (rw_id, c_oid))
                        })
                } else {
                    None
                };

                if let Some((rw_id, c_oid)) = remote_target {
                    let remote_snapshot = net
                        .live
                        .container_inventories
                        .get(&c_oid)
                        .map(|f| f.inv.items.clone())
                        .unwrap_or_default();
                    let Some(target_class) = resolve_craft_target_class(
                        &self.gameplay,
                        connection_id,
                        item_id,
                        Some(&remote_snapshot),
                    ) else {
                        return Ok(());
                    };
                    let crafted = net
                        .live
                        .container_inventories
                        .get_mut(&c_oid)
                        .and_then(|full| {
                            self.gameplay
                                .craft_item_in_inventory(connection_id, &mut full.inv, &target_class)
                        });
                    if crafted.is_some() {
                        let after = net
                            .live
                            .container_inventories
                            .get(&c_oid)
                            .map(|f| f.inv.items.clone())
                            .unwrap_or_default();
                        let world_time = self.world.clock().world_time_seconds();
                        send_remote_inventory_ui_delta(
                            net,
                            connection_id,
                            inventory_guid,
                            &remote_snapshot,
                            &after,
                            world_time,
                        );
                        sync_container_item_count_on_wire(
                            &self.world,
                            net,
                            rw_id,
                            c_oid,
                            connection_id,
                            world_time,
                        );
                        sync_player_state_to_net(net, &mut self.gameplay, connection_id, None);
                    }
                    return Ok(());
                }

                // Stage 88.54: unknown/missing blueprint and un-unlocked engram IDs
                // reject cleanly - never silently craft a Stone Pick. Stage 152-B:
                // accept physical blueprints, saved engram item IDs, and synthetic
                // unlocked engram IDs.
                let Some(target_class) =
                    resolve_craft_target_class(&self.gameplay, connection_id, item_id, None)
                else {
                    return Ok(());
                };
                let before = snapshot_inventory_items(&self.gameplay, connection_id);
                let xp_before = self
                    .gameplay
                    .players
                    .get(&connection_id)
                    .map(|p| p.status.experience_points)
                    .unwrap_or(0.0);
                if self
                    .gameplay
                    .craft_item_by_class(connection_id, &target_class)
                    .is_some()
                {
                    // `craft_item_by_class` already grants its crafting XP; only add
                    // through the ramped path if a future path didn't.
                    let xp_after = self
                        .gameplay
                        .players
                        .get(&connection_id)
                        .map(|p| p.status.experience_points)
                        .unwrap_or(0.0);
                    if xp_after <= xp_before {
                        let multiplier = self.gameplay.rules.xp_multiplier;
                        if let Some(p) = self.gameplay.players.get_mut(&connection_id) {
                            let ramp = ark_gameplay::status::XpRamp::stock_player(
                                p.status.character_level().max(1) as usize,
                            );
                            let _ = p.status.add_experience(2.0 * multiplier, &ramp);
                        }
                    }
                    let world_time = self.world.clock().world_time_seconds();
                    send_inventory_ui_delta(
                        net,
                        &self.gameplay,
                        connection_id,
                        &before,
                        world_time,
                    );
                    sync_player_inventory_hud(net, &self.gameplay, connection_id);
                    sync_player_state_to_net(net, &mut self.gameplay, connection_id, None);
                    if let Some(g) = net.player_guids.get(&connection_id).copied() {
                        let _ = net.udp.net.replicate_actor_for_client(
                            connection_id,
                            g.player_state,
                            sim_now,
                        );
                    }
                }
            }
            PendingRpc::ServerRequestApplyEngramPoints {
                connection_id,
                engram_class_guid,
            } => {
                // Stage 88.54: unknown engram GUID rejects cleanly — never
                // silently unlock a Stone Hatchet.
                let Some(class_name) = net
                    .udp
                    .net
                    .guid_cache
                    .full_path(engram_class_guid)
                    .filter(|c| !c.trim().is_empty())
                else {
                    return Ok(());
                };
                // The wire arg is an `EngramEntry_*` class; store+replicate the item
                // Blueprint class it unlocks (`EngramItemBlueprints` is a PrimalItem array).
                let item_class = crate::gameplay_world::engram_entry_to_item_class(&class_name);
                if self.gameplay.unlock_engram(connection_id, &item_class)
                    && let Some(g) = net.player_guids.get(&connection_id).copied()
                {
                    let _ = net.udp.net.send_client_notify_unlocked_engram(
                        connection_id,
                        g.player_controller,
                        engram_class_guid,
                        false,
                    );
                    // Stage 149-D: immediately replicate updated EngramItemBlueprints +
                    // engram-point totals; persisted to `.arkprofile` on save/disconnect.
                    sync_player_state_to_net(net, &mut self.gameplay, connection_id, None);
                    let _ = net.udp.net.replicate_actor_for_client(
                        connection_id,
                        g.player_state,
                        sim_now,
                    );
                }
            }
            PendingRpc::ServerRequestInventoryUseItem {
                connection_id,
                item_id1,
                item_id2,
                ..
            } => {
                let item_id = combine_item_id(item_id1, item_id2);
                // Stage 147C: hotbar slot presses arrive as `ServerRequestInventoryUseItem`
                // (not `ServerEquipPawnItem`). A weapon item toggles equip: pressing the
                // slot of the already-equipped weapon unequips it (clearing `CurrentWeapon`
                // handle 90); otherwise the real `AShooterWeapon` actor is spawned.
                // Only non-weapons fall through to the consumable eat/drink path below.
                let item_clone = self
                    .gameplay
                    .players
                    .get(&connection_id)
                    .and_then(|p| p.inventory.items.iter().find(|it| it.id == item_id).cloned());
                let is_weapon = item_clone
                    .as_ref()
                    .is_some_and(|it| net.resolve_weapon_template(&it.class_name).is_some());
                if is_weapon {
                    let active = self.gameplay.players.get(&connection_id)
                        .is_some_and(|p| p.equipped_item_id == Some(item_id));
                    let recently_closed = net.last_inv_close_time.get(&connection_id)
                        .is_some_and(|&t| sim_now - t < 2.0);
                    // Closing inventory can re-send the currently selected slot.
                    if !active || !recently_closed {
                        weapon_switch::start(net, &mut self.gameplay, connection_id, (!active).then_some(item_id),
                            sim_now, self.world.clock().world_time_seconds());
                    }
                } else if let Some(item) = item_clone {
                    let class_name = item.class_name.clone();
                    let cooked_effect =
                        self.gameplay.resolve_consumable_deltas(&class_name).map(|d| ConsumableEffect {
                            health_delta: d[0],
                            stamina_delta: d[1],
                            torpor_delta: d[2],
                            food_delta: d[4],
                            water_delta: d[5],
                        });
                    if item_class_is_structure(&class_name) {
                        // Placement preview only: structure items are consumed by
                        // `ServerRequestPlaceStructure`, never by UseItem and never equipped.
                    } else if let Some(effect) = cooked_effect.or_else(|| consumable_effect_for_class(&class_name)) {
                        let before = snapshot_inventory_items(&self.gameplay, connection_id);
                        let world_time = self.world.clock().world_time_seconds();
                        let mut consumed = false;
                        if let Some(p) = self.gameplay.players.get_mut(&connection_id)
                            && let Some(pos) =
                                p.inventory.items.iter().position(|it| it.id == item_id)
                        {
                            let _ = p.status.modify_stat(
                                ark_gameplay::status::Stat::Torpidity,
                                effect.torpor_delta,
                                world_time,
                            );
                            let _ = p.status.modify_stat(
                                ark_gameplay::status::Stat::Health,
                                effect.health_delta,
                                world_time,
                            );
                            let _ = p.status.modify_stat(
                                ark_gameplay::status::Stat::Water,
                                effect.water_delta,
                                world_time,
                            );
                            let _ = p.status.modify_stat(
                                ark_gameplay::status::Stat::Food,
                                effect.food_delta,
                                world_time,
                            );
                            let _ = p.status.modify_stat(
                                ark_gameplay::status::Stat::Stamina,
                                effect.stamina_delta,
                                world_time,
                            );
                            if p.inventory.items[pos].quantity > 1 {
                                p.inventory.items[pos].quantity -= 1;
                            } else {
                                p.inventory.items.remove(pos);
                                p.hotbar_slots.remove(&item_id);
                                if p.equipped_item_id == Some(item_id) {
                                    p.equipped_item_id = None;
                                }
                            }
                            consumed = true;
                        }
                        if consumed {
                            send_inventory_ui_delta(
                                net,
                                &self.gameplay,
                                connection_id,
                                &before,
                                world_time,
                            );
                            sync_player_inventory_hud(net, &self.gameplay, connection_id);
                        }
                    } else if let Some(p) = self.gameplay.players.get_mut(&connection_id) {
                        p.equipped_item_id = Some(item_id);
                    }
                }
            }
            PendingRpc::ServerRequestLevelUp {
                connection_id,
                stat_index,
                ..
            } => {
                let mut leveled_up = false;
                if let Some(p) = self.gameplay.players.get_mut(&connection_id)
                    && let Some(&stat) = ark_gameplay::status::Stat::ALL.get(stat_index as usize)
                {
                    // Stage 88.54: the player's actual level drives the XP ramp.
                    let ramp = ark_gameplay::status::XpRamp::stock_player(
                        p.status.character_level().max(1) as usize,
                    );
                    if p.status
                        .apply_level_up(stat, &ramp, &self.gameplay.rules.stat_multipliers)
                    {
                        let new_level = p.status.character_level();
                        p.engram_points_remaining +=
                            crate::gameplay_world::engram_points_gain_for_level(new_level);
                        net.sync_player_status(connection_id, &p.status, p.inventory.total_weight());
                        leveled_up = true;
                    }
                }
                if leveled_up {
                    sync_player_state_to_net(net, &mut self.gameplay, connection_id, None);
                }
            }
            PendingRpc::ServerMultiUse {
                connection_id,
                target_guid,
                use_index,
            } => {
                // Stage 147: Pressing `F` (`TryAccessInventory`) on a container or tamed dino
                // sends `ServerMultiUse(ForObject = UPrimalInventoryComponent*, UseIndex = 0)`.
                // Handle inventory subobject targets directly: reply `ClientDoMultiUse(inv_guid, use_index)`
                // (which calls `UPrimalInventoryComponent::ClientMultiUse -> AShooterHUD::ShowInventory`)
                // and stream the hydrated remote inventory snapshot.
                if let Some(&inv_owner_world) = net.inv_guid_to_world.get(&target_guid) {
                    // A snapshot may be unsolicited (nearby tame). Record the
                    // actual access target using its persistent actor identity.
                    if let Some(trace) = &net.udp.net.trace
                        && let Some(parent) = self.world.objects().outer_of(inv_owner_world)
                        && let Some(key) = crate::live_world_sync::saved_inventory_actor_key(&self.world, parent)
                    {
                        use ark_server_net::trace::{NetTraceRecord, TraceDir};
                        trace.record(&NetTraceRecord::new(sim_now, TraceDir::Event, "remote_inventory")
                            .with_conn(connection_id)
                            .with_detail(format!("structure={key} inventory={}", target_guid.0)));
                    }
                    eprintln!(
                        "net: ServerMultiUse cid={connection_id} inv_guid={target_guid:?} owner_oid={} use_index={use_index} -> OpenRemoteInventory",
                        inv_owner_world.index
                    );
                    let inv_oid = crate::net_bridge::find_actor_inventory_subobject(
                        &self.world,
                        inv_owner_world,
                    )
                    .map(|(oid, _, _)| oid)
                    .unwrap_or(inv_owner_world);
                    net.live.open_remote_inventories.insert(connection_id, inv_oid);
                    if let Some(g) = net.player_guids.get(&connection_id).copied() {
                        let _ = net.send_stock_client_rpc(
                            connection_id,
                            g.player_controller,
                            "ShooterPlayerController",
                            "ClientDoMultiUse",
                            &[PropValue::Object(target_guid), PropValue::Int32(use_index)],
                        );
                    }
                    self.send_full_inventory_snapshot(connection_id, target_guid, false, false);
                    self.send_full_inventory_snapshot(connection_id, target_guid, true, false);
                    return Ok(());
                }
                // Stage 88.54: honor the exact `use_index`. Blueprint/mod targets
                // run `BPTryMultiUse` first through `BpRpcBridge`; native actions
                // (open inventory, ride, toggle, pickup) execute on the outcome.
                // Unknown/disabled indexes are dropped — never a melee swing.
                let Some(target_world) = net.net_guid_to_world.get(&target_guid).copied() else {
                    // Stage 150-A: `E` ground/bush gather — no structure/dino
                    // target in reach, so the press harvests the nearest cooked
                    // foliage node (berries/fiber/stone + XP + stamina + weight),
                    // replicating each granted item like a melee harvest.
                    let before_inv = snapshot_inventory_items(&self.gameplay, connection_id);
                    let outcome = self.gameplay.gather_foliage(&self.world, connection_id);
                    if let MeleeHarvestOutcome::Harvested { .. } = outcome {
                        let world_time = self.world.clock().world_time_seconds();
                        if let Some(p) = self.gameplay.players.get(&connection_id) {
                            net.sync_player_status(
                                connection_id,
                                &p.status,
                                p.inventory.total_weight(),
                            );
                        }
                        send_inventory_ui_delta(
                            net,
                            &self.gameplay,
                            connection_id,
                            &before_inv,
                            world_time,
                        );
                    }
                    return Ok(());
                };
                let Some(player_world) = self
                    .gameplay
                    .players
                    .get(&connection_id)
                    .map(|p| p.world_pawn_id)
                else {
                    return Ok(());
                };
                let result = net.live.bp.execute_multi_use(
                    &self.world,
                    &mut self.gameplay.bp_host,
                    player_world,
                    target_world,
                    use_index,
                );
                eprintln!(
                    "net: ServerMultiUse cid={connection_id} actor_guid={target_guid:?} oid={} use_index={use_index} -> {:?}",
                    target_world.index,
                    result.outcome
                );
                for note in &result.notifications {
                    net.live.outbound.push_back((
                        connection_id,
                        crate::live_world_sync::OutboundClientEvent::BpNotification(note.clone()),
                    ));
                }
                let mut deferred_open_inv: Option<NetworkGuid> = None;
                if let crate::bp_rpc_bridge::MultiUseOutcome::NativeHandled { action, .. } =
                    &result.outcome
                {
                    match action.as_str() {
                            "OpenInventory" => {
                                // Deferred: the snapshot helper reborrows
                                // `self.network`, so it runs after `net` is done.
                                deferred_open_inv = net.world_to_inv_guid.get(&target_world).copied();
                                let inv_oid = crate::net_bridge::find_actor_inventory_subobject(
                                    &self.world,
                                    target_world,
                                )
                                .map(|(oid, _, _)| oid)
                                .unwrap_or(target_world);
                                net.live.open_remote_inventories.insert(connection_id, inv_oid);
                            }
                            "RideDino" => {
                                if self
                                    .gameplay
                                    .dino_stubs
                                    .get(&target_world)
                                    .is_some_and(|d| d.is_tamed)
                                    && self.gameplay.mount_dino(
                                        &mut self.world,
                                        connection_id,
                                        target_world,
                                        target_guid,
                                    )
                                {
                                    net.apply_dino_mount(connection_id, target_guid, sim_now);
                                    net.sync_nearby_world_actors(&self.world, &self.gameplay);
                                }
                            }
                            "ToggleActivate" if use_index == 500 || net.udp.net.actors.get(&target_guid)
                                .is_some_and(|a| a.class_name == "PrimalStructureDoor") => {
                                if use_index == 500 {
                                    doors::toggle(
                                        net, &mut self.world, &self.gameplay, connection_id,
                                        target_guid, target_world, sim_now,
                                    );
                                }
                            }
                            "ToggleActivate" | "Pickup" => {
                                if let Some((sid, _)) = net
                                    .live
                                    .structure_world_ids
                                    .iter()
                                    .find(|(_, wid)| **wid == target_world)
                                {
                                    let sid = *sid;
                                    let pid = u64::from(connection_id.max(1));
                                    let events = {
                                        let (structures, tribes, world) = (
                                            &mut net.live.structures,
                                            &net.live.tribes,
                                            &mut net.live.structure_world,
                                        );
                                        if action == "ToggleActivate" {
                                            let current = structures.activated.get(&sid).copied().unwrap_or(false);
                                            structures.handle(
                                                crate::rpc_structures::StructureServerRpc::ToggleActivation {
                                                    player_id: pid,
                                                    structure_id: sid,
                                                    active: !current,
                                                },
                                                tribes,
                                                world,
                                                sim_now,
                                            )
                                        } else {
                                            structures.handle(
                                                crate::rpc_structures::StructureServerRpc::Pickup {
                                                    player_id: pid,
                                                    structure_id: sid,
                                                    at_time: sim_now,
                                                },
                                                tribes,
                                                world,
                                                sim_now,
                                            )
                                        }
                                    };
                                    let mut new_active: Option<bool> = None;
                                    for e in events {
                                        if let crate::rpc_structures::StructureClientEvent::ActivationToggled {
                                            active,
                                            ..
                                        } = &e
                                        {
                                            new_active = Some(*active);
                                        }
                                        net.live.outbound.push_back((
                                            connection_id,
                                            crate::live_world_sync::OutboundClientEvent::Structure(e),
                                        ));
                                    }
                                    if let Some(active) = new_active {
                                        net.udp.net.set_actor_property(
                                            target_guid,
                                            "bContainerActivated",
                                            PropValue::Bool(active),
                                        );
                                        let time_prop = if active {
                                            "LastActivatedTime"
                                        } else {
                                            "LastDeactivatedTime"
                                        };
                                        net.udp.net.set_actor_property(
                                            target_guid,
                                            time_prop,
                                            PropValue::Double(sim_now),
                                        );
                                        let _ = net.udp.net.replicate_actor_for_client(
                                            connection_id,
                                            target_guid,
                                            sim_now,
                                        );
                                    }
                                }
                            }
                            _ => {}
                    }
                }
                crate::live_world_sync::emit_queued_client_events(net, connection_id, sim_now);
                if let Some(inv_guid) = deferred_open_inv {
                    if let Some(g) = self
                        .network
                        .as_ref()
                        .and_then(|n| n.player_guids.get(&connection_id).copied())
                        && let Some(ref mut net) = self.network
                    {
                        let _ = net.send_stock_client_rpc(
                            connection_id,
                            g.player_controller,
                            "ShooterPlayerController",
                            "ClientDoMultiUse",
                            &[PropValue::Object(inv_guid), PropValue::Int32(0)],
                        );
                    }
                    self.send_full_inventory_snapshot(connection_id, inv_guid, false, false);
                    self.send_full_inventory_snapshot(connection_id, inv_guid, true, false);
                }
            }
            PendingRpc::ServerStartWeaponFire { .. }
            | PendingRpc::WeaponFire { .. }
            | PendingRpc::WeaponStopFire { .. }
            | PendingRpc::WeaponReload { .. }
            | PendingRpc::WeaponSecondaryAction { .. }
            | PendingRpc::WeaponSecondaryStop { .. } => {
                return self.handle_weapon_rpc(rpc, sim_now);
            }
            PendingRpc::ServerRequestPlaceStructure {
                connection_id,
                build_location,
                build_rotation,
                item_id1,
                item_id2,
                snapped,
                ..
            } => {
                let item_id = combine_item_id(item_id1, item_id2);
                handle_place_structure_rpc(
                    net,
                    &mut self.gameplay,
                    &mut self.world,
                    &self.physics,
                    connection_id,
                    build_location,
                    build_rotation,
                    item_id,
                    snapped,
                );
            }
            PendingRpc::ServerCheatCommand {
                connection_id,
                command,
            } => {
                let save_needed = rpc_cheat::handle_cheat_command(
                    net,
                    &mut self.gameplay,
                    &mut self.world,
                    &self.physics,
                    &self.launch,
                    connection_id,
                    &command,
                    sim_now,
                );
                if save_needed
                    && let Err(error) = self.save_progress(None)
                    && let Some(net) = &mut self.network
                {
                    eprintln!("console SaveWorld failed: {error}");
                    net.live.outbound.push_back((
                        connection_id,
                        crate::live_world_sync::OutboundClientEvent::BpNotification(
                            "ClientMessage:SaveWorld failed".into(),
                        ),
                    ));
                    crate::live_world_sync::emit_queued_client_events(net, connection_id, sim_now);
                }
            }
            PendingRpc::ServerCreateNewTribe {
                connection_id,
                tribe_name,
            } => {
                if let Some((tid, final_name)) = self.gameplay.create_tribe(
                    &mut self.world,
                    connection_id,
                    &tribe_name,
                    &self.launch.map_name,
                ) {
                    net.sync_player_tribe(connection_id, tid, &final_name, connection_id);
                    net.sync_nearby_world_actors(&self.world, &self.gameplay);
                }
            }
            PendingRpc::ServerLeaveTribe { connection_id } => {
                if let Some(team) = self.gameplay.leave_tribe(&mut self.world, connection_id) {
                    net.sync_player_tribe(connection_id, team, "", 0);
                }
            }
            PendingRpc::ServerTransferToRemoteInventory { .. }
            | PendingRpc::ServerTransferFromRemoteInventory { .. }
            | PendingRpc::ServerTransferAllToRemoteInventory { .. }
            | PendingRpc::ServerTransferAllFromRemoteInventory { .. } => {
                return self.handle_transfer_rpc(rpc);
            }
            PendingRpc::ServerClearRider { connection_id, .. } => {
                if let Some((_, dguid, dismount_pos)) =
                    self.gameplay.dismount_dino(&mut self.world, &self.physics, connection_id)
                {
                    eprintln!(
                        "net: ServerClearRider cid={connection_id} dino_guid={dguid:?} dismount_pos={dismount_pos:?}"
                    );
                    net.apply_dino_dismount(connection_id, dguid);
                    if let Some(g) = net.player_guids.get(&connection_id).copied() {
                        let _ = net.udp.net.send_subobject_client_rpc(
                            connection_id,
                            g.character,
                            g.movement_component,
                            "ClientAdjustPosition",
                            &[
                                PropValue::Float(sim_now as f32),
                                PropValue::Vector(NetVec3::new(
                                    dismount_pos[0],
                                    dismount_pos[1],
                                    dismount_pos[2],
                                )),
                                PropValue::Vector(NetVec3::ZERO),
                                PropValue::Object(NetworkGuid::INVALID),
                                PropValue::Name(NetName::Hardcoded(0)),
                                PropValue::Bool(false),
                                PropValue::Bool(false),
                                PropValue::Byte(1),
                            ],
                        );
                    }
                }
            }
            PendingRpc::ServerNotifyLoadedWorld {
                connection_id,
                world_package: _,
            } => {
                // Stage 147B+C: the client finished loading the final map `UWorld`.
                // Fire `reassert_world_singletons_and_hud` ONCE per connection so
                // `ClientSetHUDAndInitUIScenes` runs after map load + viewport layout.
                if !net.hud_initialized.insert(connection_id) {
                    return Ok(());
                }
                let ws = net.world_singletons;
                if let Some(g) = net.player_guids.get(&connection_id).copied() {
                    let hud_class = net.class_shooter_hud;
                    eprintln!("net: post-load HUD+singleton assert cid={connection_id}");
                    if let Err(e) = net.udp.net.reassert_world_singletons_and_hud(
                        connection_id,
                        g.player_controller,
                        g.character,
                        hud_class,
                        &ws,
                    ) {
                        eprintln!("net: reassert_world_singletons_and_hud cid={connection_id} failed: {e}");
                    }
                    let _ = net
                        .udp
                        .net
                        .replicate_actor_for_client(connection_id, g.character, sim_now);
                } else {
                    net.hud_initialized.remove(&connection_id);
                    let _ = net
                        .udp
                        .net
                        .replicate_actor_for_client(connection_id, ws.world_settings, sim_now);
                    if net.udp.net.actors.get(&ws.day_cycle_manager).is_some_and(|a| a.meta.always_relevant) {
                        let _ = net
                            .udp
                            .net
                            .replicate_actor_for_client(connection_id, ws.day_cycle_manager, sim_now);
                    }
                    let _ = net
                        .udp
                        .net
                        .replicate_actor_for_client(connection_id, ws.game_state, sim_now);
                }
            }
            PendingRpc::StockServerRpc {
                connection_id,
                class_name: _,
                rpc_name,
                args,
            } => {
                return rpc_stock::handle_stock_server_rpc(
                    net,
                    &mut self.gameplay,
                    &mut self.world,
                    &self.physics,
                    connection_id,
                    rpc_name,
                    args,
                    sim_now,
                );
            }
        }
        Ok(())
    }
}

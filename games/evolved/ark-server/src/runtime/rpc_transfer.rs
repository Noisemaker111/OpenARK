use super::*;

impl BootedServer {
    /// Handles remote-inventory transfer RPCs.
    pub(super) fn handle_transfer_rpc(&mut self, rpc: PendingRpc) -> Result<(), String> {
        let Some(ref mut net) = self.network else {
            return Ok(());
        };
        match rpc {
            PendingRpc::ServerTransferToRemoteInventory {
                connection_id,
                inventory_guid,
                item_id1,
                item_id2,
                also_equip,
                requested_quantity,
            } => {
                let item_id = combine_item_id(item_id1, item_id2);
                if let Some(rw_id) = net.resolve_remote_inventory_world_id(inventory_guid) {
                    let inv_oid = resolve_live_container_oid(&self.world, &net.live, rw_id);
                    let transfer = if let Some(c_oid) = inv_oid {
                        transfer_live_stack(
                            &mut self.gameplay,
                            &mut net.live,
                            connection_id,
                            c_oid,
                            TransferDirection::Deposit,
                            item_id,
                            requested_quantity,
                        )
                    } else {
                        self.gameplay.transfer_to_remote_inventory(
                            connection_id,
                            rw_id,
                            item_id,
                            requested_quantity,
                        )
                    };
                    if let Some(out) = transfer
                        && let Some(g) = net.player_guids.get(&connection_id).copied()
                    {
                        let world_time = self.world.clock().world_time_seconds();
                        sync_player_inventory_hud(net, &self.gameplay, connection_id);
                        // Resolve owning actor `ObjectId` (in case `rw_id` is the inventory subobject).
                        let owner_actor_oid = if self.gameplay.dino_stubs.contains_key(&rw_id) {
                            Some(rw_id)
                        } else {
                            self.world
                                .objects()
                                .outer_of(rw_id)
                                .filter(|o| self.gameplay.dino_stubs.contains_key(o))
                        };
                        if let Some(dino_oid) = owner_actor_oid
                            && self
                                .gameplay
                                .dino_stubs
                                .get(&dino_oid)
                                .is_some_and(|s| !s.is_tamed)
                        {
                            self.gameplay
                                .taming_progress
                                .entry(dino_oid)
                                .and_modify(|e| e.1 = connection_id)
                                .or_insert((0.0, connection_id));
                        }
                        // Stock equip gate: ServerTransferToRemoteInventory(also_equip)
                        // -> ServerEquipToRemoteInventory -> ServerEquipItem ->
                        // CanEquipItem (mount_rules::can_equip_item, whole port).
                        // Saddle-specific guards from the same stock functions:
                        // (a) replacing a bCanBuildStructures saddle while structures
                        //     sit on the platform sends ClientFailedRemoveSaddle and
                        //     aborts the equip;
                        // (b) wrong-species / baby / wild saddles stay unequipped in
                        //     the dino's inventory (no SaddleArmor, no equip echo).
                        let mut saddle_equip_blocked = false;
                        let mut saddle_armor: Option<f32> = None;
                        if also_equip
                            && let Some(dino_oid) = owner_actor_oid
                            && crate::cdo_compiler::name_has_token(
                                &out.moved_item.class_name,
                                "saddle",
                            )
                        {
                            let item_facts = self
                                .gameplay
                                .item_cdos
                                .item_cdo_facts(&out.moved_item.class_name);
                            let species_class = self
                                .world
                                .objects()
                                .class_of(dino_oid)
                                .map(|c| self.world.names().resolve(c))
                                .unwrap_or_default();
                            let species = self.gameplay.world_cdos.species(&species_class);
                            let stub_team = self
                                .gameplay
                                .dino_stubs
                                .get(&dino_oid)
                                .map(|s| match s.team {
                                    ark_ai::perception::TargetingTeam::Tribe(n) => n as i32,
                                    ark_ai::perception::TargetingTeam::Wild(_) => 1,
                                })
                                .unwrap_or(1);
                            let targeting_team = self
                                .world
                                .objects()
                                .get_i32(dino_oid, self.world.names(), "TargetingTeam")
                                .unwrap_or(stub_team);
                            let is_baby = self
                                .world
                                .objects()
                                .get_f32(dino_oid, self.world.names(), "BabyAge")
                                .is_some_and(|age| age < 1.0);
                            let (owner_classes, owner_tags) = match &item_facts {
                                Some(f) => (
                                    f.equip_requires_owner_classes
                                        .as_ref()
                                        .map(|v| {
                                            v.iter().map(|(_, c)| c.clone()).collect::<Vec<_>>()
                                        }),
                                    f.equip_requires_owner_tags.clone(),
                                ),
                                // No cooked content: requirement arrays unknown —
                                // treat as unset (documented fallback; with content
                                // mounted the exact CDO arrays gate the equip).
                                None => (None, None),
                            };
                            let eq_type = item_facts
                                .as_ref()
                                .and_then(|f| f.my_equipment_type)
                                .unwrap_or(crate::mount_rules::EQUIP_DINO_SADDLE);
                            let item = crate::mount_rules::EquipItemFacts {
                                present: true,
                                actual_equipment_type: Some(eq_type),
                                my_equipment_type: Some(eq_type),
                                my_item_type: Some(
                                    item_facts
                                        .as_ref()
                                        .and_then(|f| f.item_type)
                                        .unwrap_or(crate::mount_rules::ITEM_TYPE_EQUIPMENT),
                                ),
                                b_allow_equpping_item: item_facts
                                    .as_ref()
                                    .map(|f| f.b_allow_equpping_item)
                                    .unwrap_or(true),
                                b_can_slot: item_facts.as_ref().map(|f| f.b_can_slot).unwrap_or(true),
                                b_is_blueprint: item_facts.as_ref().map(|f| f.b_is_blueprint).unwrap_or(false),
                                b_only_equip_when_unconscious: item_facts
                                    .as_ref()
                                    .map(|f| f.b_only_equip_when_unconscious)
                                    .unwrap_or(false),
                                has_weapon_template: item_facts
                                    .as_ref()
                                    .is_some_and(|f| f.weapon_template.is_some()),
                                weapon_as_equipment_allowed: false,
                                equipping_requires_engrams: item_facts
                                    .as_ref()
                                    .map(|f| f.equipping_requires_engrams)
                                    .unwrap_or(0),
                                equip_requires_owner_classes: owner_classes,
                                equip_requires_owner_tags: owner_tags,
                                ..Default::default()
                            };
                            let owner = crate::mount_rules::EquipOwnerFacts {
                                owner_present: true,
                                owner_targeting_team: targeting_team,
                                owner_b_allow_wild_dino_equipment: species
                                    .as_ref()
                                    .map(|s| s.b_allow_wild_dino_equipment)
                                    .unwrap_or(false),
                                owner_is_baby: is_baby,
                                owner_class_chain: vec![
                                    species_class.clone(),
                                    "APrimalDinoCharacter".to_string(),
                                    "APrimalCharacter".to_string(),
                                ],
                                owner_custom_tag: species
                                    .as_ref()
                                    .map(|s| s.custom_tag.clone())
                                    .unwrap_or_default(),
                                ..Default::default()
                            };
                            let inv = crate::mount_rules::InventoryEquipFacts {
                                can_equip_items: true,
                                equippable_item_types_contains: true,
                                ..Default::default()
                            };
                            // Content-less fallback: with no cooked CDO facts the
                            // requirement arrays are UNKNOWN (None in our fact
                            // model), not stock-empty. The port treats None as
                            // empty and would refuse every saddle, so the gate
                            // only binds when the merged CDO actually resolved
                            // requirement arrays. (With content mounted, the
                            // exact CDO arrays gate the equip — live-proven path.)
                            let reqs_unknown = item_facts.is_none()
                                || (item.equip_requires_owner_classes.is_none()
                                    && item.equip_requires_owner_tags.is_none());
                            let allowed = reqs_unknown
                                || crate::mount_rules::can_equip_item(
                                    &inv,
                                    &owner,
                                    &item,
                                    true,
                                    true,
                                );
                            // Failed-remove-saddle guard (stock transfer + equip fns).
                            let existing_platform_saddle = inv_oid.and_then(|c_oid| {
                                net.live.container_inventories.get(&c_oid).and_then(|full| {
                                    full.inv.equipped.iter().find(|it| {
                                        crate::cdo_compiler::name_has_token(
                                            &it.class_name,
                                            "saddle",
                                        ) && crate::cdo_compiler::name_has_token(
                                            &it.class_name,
                                            "platform",
                                        )
                                    })
                                })
                            });
                            if existing_platform_saddle.is_some()
                                && self.gameplay.platform_basing.based_count(dino_oid) > 0
                            {
                                let _ = net.udp.net.send_client_rpc(
                                    connection_id,
                                    g.player_controller,
                                    "ClientFailedRemoveSaddle",
                                    &[],
                                );
                                saddle_equip_blocked = true;
                            } else if !allowed {
                                saddle_equip_blocked = true;
                            } else {
                                let raw_stat = out.moved_item.stat_values
                                    [ark_gameplay::inventory::ItemStat::Armor.index()];
                                saddle_armor = Some(match &item_facts {
                                    Some(f) => crate::mount_rules::saddle_armor_value(f, raw_stat),
                                    // Measured generic-saddle chain (PrimalItem_Base
                                    // slot1 {0.2, 0.001} under SaddleGeneric {25}):
                                    // primitive = 25.0 exactly.
                                    None => crate::item_cdo::ItemStatScaling {
                                        initial_value_constant: Some(25.0),
                                        randomizer_range_multiplier: Some(0.2),
                                        state_modifier_scale: Some(0.001),
                                        ..Default::default()
                                    }
                                    .get_modifier(raw_stat),
                                });
                            }
                        }
                        let mut equipped_on_dino = false;
                        if also_equip
                            && !saddle_equip_blocked
                            && let Some(c_oid) = inv_oid
                            && (owner_actor_oid.is_some()
                                || crate::cdo_compiler::name_has_token(
                                    &out.moved_item.class_name,
                                    "saddle",
                                ))
                            && let Some(full) = net.live.container_inventories.get_mut(&c_oid)
                            && let Some(pos) = full
                                .inv
                                .items
                                .iter()
                                .position(|it| it.id == out.moved_item.id && it.quantity == 1)
                        {
                            let mut saddle = full.inv.items.remove(pos);
                            saddle.quantity = 1;
                            full.inv.equipped.push(saddle);
                            equipped_on_dino = true;
                            if let Some(dino_oid) = owner_actor_oid {
                                let armor = saddle_armor.unwrap_or(25.0f32);
                                self.gameplay
                                    .dino_saddles
                                    .insert(dino_oid, out.moved_item.class_name.clone());
                                let pname = self.world.names_mut().intern("SaddleArmor");
                                let pty = self.world.names_mut().intern("FloatProperty");
                                self.world.objects_mut().set_property(
                                    dino_oid,
                                    ue_archive::tagged::Property {
                                        name: pname,
                                        ty: pty,
                                        size: 4,
                                        index: 0,
                                        tag: ue_archive::tagged::Tag::None,
                                        value: armor.to_le_bytes().to_vec(),
                                    },
                                );
                                if let Some((&did, _)) = net
                                    .live
                                    .dino_world_ids
                                    .iter()
                                    .find(|(_, wid)| **wid == dino_oid)
                                    && let Some(cs) = net.live.combat.players.get_mut(
                                        &(crate::live_world_sync::DINO_COMBATANT_ID_OFFSET + did),
                                    )
                                {
                                    cs.combatant.saddle_armor = armor;
                                }
                            }
                        }
                        if let Some(c_oid) = inv_oid {
                            sync_container_item_count_on_wire(
                                &self.world,
                                net,
                                rw_id,
                                c_oid,
                                connection_id,
                                world_time,
                            );
                        }
                        send_transfer_delta(
                            net, connection_id, inventory_guid,
                            TransferDirection::Deposit, &out, equipped_on_dino, world_time,
                        );
                        // Stage 88.54: honor `also_equip` — echo the destination-side
                        // equip confirmation for the moved item (slot 0). Stock sends
                        // no confirmation when the equip was refused (CanEquipItem
                        // failed / ClientFailedRemoveSaddle above).
                        if also_equip && !saddle_equip_blocked {
                            let moved_id = out.moved_item.id;
                            let (m1, m2) = split_item_id(moved_id);
                            let _ = net.udp.net.send_net_add_item_to_slot(
                                connection_id,
                                g.character,
                                inventory_guid,
                                m1,
                                m2,
                                0,
                                true,
                            );
                        }
                    }
                }
            }
            PendingRpc::ServerTransferFromRemoteInventory {
                connection_id,
                inventory_guid,
                item_id1,
                item_id2,
                requested_quantity,
                to_slot_index,
                equip_item,
            } => {
                let item_id = combine_item_id(item_id1, item_id2);
                if let Some(rw_id) = net.resolve_remote_inventory_world_id(inventory_guid) {
                    let inv_oid = resolve_live_container_oid(&self.world, &net.live, rw_id);
                    let transfer = if let Some(c_oid) = inv_oid {
                        transfer_live_stack(
                            &mut self.gameplay,
                            &mut net.live,
                            connection_id,
                            c_oid,
                            TransferDirection::Withdraw,
                            item_id,
                            requested_quantity,
                        )
                    } else {
                        self.gameplay.transfer_from_remote_inventory(
                            connection_id,
                            rw_id,
                            item_id,
                            requested_quantity,
                        )
                    };
                    if let Some(out) = transfer
                        && let Some(g) = net.player_guids.get(&connection_id).copied()
                    {
                        let world_time = self.world.clock().world_time_seconds();
                        if let Some(c_oid) = inv_oid {
                            sync_container_item_count_on_wire(
                                &self.world,
                                net,
                                rw_id,
                                c_oid,
                                connection_id,
                                world_time,
                            );
                        }
                        send_transfer_delta(
                            net, connection_id, inventory_guid,
                            TransferDirection::Withdraw, &out, false, world_time,
                        );
                        // Stage 88.54: honor `to_slot_index` / `equip_item` — place
                        // the moved item in the requested hotbar slot and/or equip
                        // it, echoing the slot assignment back to the client.
                        let moved_id = out.moved_item.id;
                        let mut echo_slot: Option<i32> = None;
                        if let Some(p) = self.gameplay.players.get_mut(&connection_id) {
                            if (0..10).contains(&to_slot_index) {
                                p.hotbar_slots.insert(moved_id, to_slot_index as u8);
                                echo_slot = Some(to_slot_index);
                            }
                            if equip_item {
                                p.equipped_item_id = Some(moved_id);
                                echo_slot = echo_slot.or(Some(0));
                            }
                        }
                        sync_player_inventory_hud(net, &self.gameplay, connection_id);
                        if let Some(slot) = echo_slot {
                            let (m1, m2) = split_item_id(moved_id);
                            let _ = net.udp.net.send_net_add_item_to_slot(
                                connection_id,
                                g.character,
                                g.inventory_component,
                                m1,
                                m2,
                                slot,
                                true,
                            );
                        }
                    }
                }
            }
            PendingRpc::ServerTransferAllToRemoteInventory {
                connection_id,
                inventory_guid,
            } => {
                if let Some(rw_id) = net.resolve_remote_inventory_world_id(inventory_guid) {
                    let inv_oid = resolve_live_container_oid(&self.world, &net.live, rw_id);
                    let ids: Vec<u64> = self
                        .gameplay
                        .players
                        .get(&connection_id)
                        .map(|p| {
                            p.inventory
                                .items
                                .iter()
                                .filter(|it| !p.hotbar_slots.contains_key(&it.id))
                                .map(|it| it.id)
                                .collect()
                        })
                        .unwrap_or_default();
                    for iid in ids {
                        if let Some(c_oid) = inv_oid {
                            let _ = transfer_live_stack(
                                &mut self.gameplay,
                                &mut net.live,
                                connection_id,
                                c_oid,
                                TransferDirection::Deposit,
                                iid,
                                -1,
                            );
                        } else {
                            let _ = self
                                .gameplay
                                .transfer_to_remote_inventory(connection_id, rw_id, iid, -1);
                        }
                    }
                    if let Some(c_oid) = inv_oid {
                        let world_time = self.world.clock().world_time_seconds();
                        sync_container_item_count_on_wire(
                            &self.world,
                            net,
                            rw_id,
                            c_oid,
                            connection_id,
                            world_time,
                        );
                    }
                    sync_player_inventory_hud(net, &self.gameplay, connection_id);
                    self.send_full_inventory_snapshot(connection_id, NetworkGuid::INVALID, false, false);
                    self.send_full_inventory_snapshot(connection_id, inventory_guid, false, false);
                }
            }
            PendingRpc::ServerTransferAllFromRemoteInventory {
                connection_id,
                inventory_guid,
            } => {
                if let Some(rw_id) = net.resolve_remote_inventory_world_id(inventory_guid) {
                    let inv_oid = resolve_live_container_oid(&self.world, &net.live, rw_id);
                    let ids: Vec<u64> = if let Some(c_oid) = inv_oid {
                        net.live
                            .container_inventories
                            .get(&c_oid)
                            .map(|full| full.inv.items.iter().map(|it| it.id).collect())
                            .unwrap_or_default()
                    } else {
                        self.gameplay
                            .inventories
                            .get(&rw_id)
                            .map(|inv| inv.items.iter().map(|it| it.id).collect())
                            .unwrap_or_default()
                    };
                    for iid in ids {
                        if let Some(c_oid) = inv_oid {
                            let _ = transfer_live_stack(
                                &mut self.gameplay,
                                &mut net.live,
                                connection_id,
                                c_oid,
                                TransferDirection::Withdraw,
                                iid,
                                -1,
                            );
                        } else {
                            let _ = self
                                .gameplay
                                .transfer_from_remote_inventory(connection_id, rw_id, iid, -1);
                        }
                    }
                    if let Some(c_oid) = inv_oid {
                        let world_time = self.world.clock().world_time_seconds();
                        sync_container_item_count_on_wire(
                            &self.world,
                            net,
                            rw_id,
                            c_oid,
                            connection_id,
                            world_time,
                        );
                    }
                    sync_player_inventory_hud(net, &self.gameplay, connection_id);
                    self.send_full_inventory_snapshot(connection_id, NetworkGuid::INVALID, false, false);
                    self.send_full_inventory_snapshot(connection_id, inventory_guid, false, false);
                }
            }
            _ => unreachable!("non-transfer RPC routed to handle_transfer_rpc"),
        }
        Ok(())
    }
}

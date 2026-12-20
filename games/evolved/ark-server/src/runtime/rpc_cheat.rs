use super::*;

/// Handles `ServerCheatCommand`. Returns `true` when the caller must run `save_progress(None)`.
#[allow(clippy::too_many_arguments)]
pub(super) fn handle_cheat_command(
    net: &mut NetworkRuntime,
    gameplay: &mut crate::gameplay_world::GameplayWorld,
    world: &mut World,
    physics: &PhysicsWorld,
    launch: &crate::cli::LaunchConfig,
    connection_id: u32,
    command: &str,
    sim_now: f64,
) -> bool {
                // Console drivers may send the verbatim `cheat <cmd>` string;
                // stock clients strip the prefix before ServerCheat.
                let command = {
                    let t = command.trim();
                    if t.len() > 6 && t[..6].eq_ignore_ascii_case("cheat ") {
                        t[6..].trim_start()
                    } else {
                        t
                    }
                };
                let mut parts = command.split_whitespace();
                let verb = parts.next().unwrap_or("").to_ascii_lowercase();
                match verb.as_str() {
                    // OpenARK payload capability probe (`arkmods hello|cap|have ...`):
                    // accept cleanly and remember the client for handover reconnects.
                    "arkmods" => {
                        if let Some(p) = gameplay.players.get_mut(&connection_id) {
                            p.arkmods_capable = true;
                        }
                    }
                    "saveworld" => {
                        let _ = net;
                        return true;
                    }
                    "openarkaction" => {
                        let sub = parts.next().unwrap_or("").to_ascii_lowercase();
                        let arg = parts.next().unwrap_or("");
                        match sub.as_str() {
                            "harvest" | "attack" => {
                                let outcome = gameplay
                                    .perform_melee_or_harvest(world, connection_id);
                                let world_time = world.clock().world_time_seconds();
                                if let Some(g) = net.player_guids.get(&connection_id).copied() {
                                    match outcome {
                                        MeleeHarvestOutcome::HitDino { loot_added, .. } => {
                                            for it in loot_added {
                                                if let Some(info) = net.build_item_net_info(&it, None, world_time) {
                                                    let _ = net.udp.net.send_client_add_actor_item(
                                                        connection_id,
                                                        g.player_controller,
                                                        g.inventory_component,
                                                        info,
                                                        false,
                                                        true,
                                                    );
                                                }
                                            }
                                            net.sync_nearby_world_actors(world, gameplay);
                                        }
                                        MeleeHarvestOutcome::Harvested { items_added } => {
                                            for it in items_added {
                                                if let Some(info) = net.build_item_net_info(&it, None, world_time) {
                                                    let _ = net.udp.net.send_client_add_actor_item(
                                                        connection_id,
                                                        g.player_controller,
                                                        g.inventory_component,
                                                        info,
                                                        false,
                                                        true,
                                                    );
                                                }
                                            }
                                        }
                                        MeleeHarvestOutcome::NoEffect => {}
                                    }
                                }
                            }
                            "craft" => {
                                let cls = if arg.is_empty() {
                                    "PrimalItem_WeaponStoneHatchet_C"
                                } else {
                                    arg
                                };
                                let world_time = world.clock().world_time_seconds();
                                if let Some(outcome) =
 gameplay.craft_item_by_class(connection_id, cls)
                                    && let Some(g) = net.player_guids.get(&connection_id).copied()
                                {
                                    for (uid, new_qty) in outcome.consumed_updates {
                                        let (u1, u2) = split_item_id(uid);
                                        let _ = net.udp.net.send_client_update_item_quantity(
                                            connection_id,
                                            g.player_controller,
                                            g.inventory_component,
                                            u1,
                                            u2,
                                            new_qty as i32,
                                        );
                                    }
                                    if let Some(info) =
                                        net.build_item_net_info(&outcome.crafted_item, None, world_time)
                                    {
                                        let _ = net.udp.net.send_client_add_actor_item(
                                            connection_id,
                                            g.player_controller,
                                            g.inventory_component,
                                            info,
                                            false,
                                            true,
                                        );
                                    }
                                }
                            }
                            "feed" => {
                                // Rig stands in for the inventory drag a scripted
                                // client cannot perform: move up to <qty> food
                                // (same herbivore/carnivore classifier as the
                                // unconscious-feeding tick) from the caller's bag
                                // into the KO'd dino they knocked out. The feeding
                                // and taming tick itself is the real code path.
                                let want: u32 = arg.parse().unwrap_or(30);
                                let world_time = world.clock().world_time_seconds();
                                let target_oid = gameplay
                                    .taming_progress
                                    .iter()
                                    .find(|(_, (_, tamer))| *tamer == connection_id)
                                    .map(|(&oid, _)| oid)
                                    .or_else(|| {
 gameplay.taming_progress.keys().next().copied()
                                    });
                                if let Some(oid) = target_oid {
                                    let cls_name = world
                                        .objects()
                                        .class_of(oid)
                                        .map(|r| world.names().resolve(r))
                                        .unwrap_or_default();
                                    let carnivore = gameplay
                                        .cdos
                                        .compile_species(&cls_name)
                                        .is_some_and(|c| c.b_is_carnivore);
                                    let is_food = |c: &str| {
                                        crate::cdo_compiler::name_has_token(c, "kibble")
                                            || if carnivore {
                                                crate::cdo_compiler::name_has_any_token(
                                                    c,
                                                    &["meat", "fish", "mutton"],
                                                )
                                            } else {
                                                crate::cdo_compiler::name_has_any_token(
                                                    c,
                                                    &[
                                                        "berry", "berries", "veggie", "crop", "savoroot",
                                                        "longrass", "rockarrot", "citronal",
                                                    ],
                                                )
                                            }
                                    };
                                    let c_oid = resolve_live_container_oid(world, &net.live, oid);
                                    let has_container = c_oid
                                        .is_some_and(|c| net.live.container_inventories.contains_key(&c));
                                    if has_container {
                                        let before = snapshot_inventory_items(gameplay, connection_id);
                                        let mut moved: Vec<ark_gameplay::inventory::PrimalItem> = Vec::new();
                                        let mut remaining = want;
                                        if let Some(p) = gameplay.players.get_mut(&connection_id) {
                                            let mut i = 0;
                                            while i < p.inventory.items.len() && remaining > 0 {
                                                if is_food(&p.inventory.items[i].class_name)
                                                    && p.inventory.items[i].quantity > 0
                                                {
                                                    let take = remaining.min(p.inventory.items[i].quantity);
                                                    let mut stack = p.inventory.items[i].clone();
                                                    stack.quantity = take;
                                                    moved.push(stack);
                                                    remaining -= take;
                                                    p.inventory.items[i].quantity -= take;
                                                    if p.inventory.items[i].quantity == 0 {
                                                        let gone = p.inventory.items.remove(i);
                                                        p.hotbar_slots.remove(&gone.id);
                                                        continue;
                                                    }
                                                }
                                                i += 1;
                                            }
                                        }
                                        let moved_total: u32 = moved.iter().map(|m| m.quantity).sum();
                                        if moved_total > 0 {
                                            if let Some(c_oid) = c_oid
                                                && let Some(full) =
                                                    net.live.container_inventories.get_mut(&c_oid)
                                            {
                                                for stack in &moved {
                                                    if let Some(existing) = full
                                                        .inv
                                                        .items
                                                        .iter_mut()
                                                        .find(|it| it.id == stack.id)
                                                    {
                                                        existing.quantity += stack.quantity;
                                                    } else {
                                                        full.inv.items.push(stack.clone());
                                                    }
                                                }
                                            }
                                            send_inventory_ui_delta(
                                                net,
                                                gameplay,
                                                connection_id,
                                                &before,
                                                world_time,
                                            );
                                            sync_player_inventory_hud(net, gameplay, connection_id);
                                            if let Some(g) = net.player_guids.get(&connection_id).copied()
                                                && let Some(&inv_guid) = net.world_to_inv_guid.get(&oid)
                                            {
                                                for stack in &moved {
                                                    if let Some(info) =
                                                        net.build_item_net_info(stack, None, world_time)
                                                    {
                                                        let _ = net.udp.net.send_client_add_actor_item(
                                                            connection_id,
                                                            g.player_controller,
                                                            inv_guid,
                                                            info,
                                                            false,
                                                            false,
                                                        );
                                                    }
                                                }
                                            }
                                            eprintln!(
                                                "combat: feed cid={connection_id} dino={oid:?} class={cls_name} carnivore={carnivore} moved={moved_total}"
                                            );
                                        } else {
                                            eprintln!(
                                                "combat: feed cid={connection_id} no matching food in bag (carnivore={carnivore})"
                                            );
                                        }
                                    } else {
                                        eprintln!("combat: feed cid={connection_id} dino {oid:?} has no live container");
                                    }
                                } else {
                                    eprintln!("combat: feed cid={connection_id} no KO'd dino being tamed");
                                }
                            }
                            "engram" => {
                                let cls = if arg.is_empty() {
                                    "PrimalItem_WeaponStoneHatchet_C"
                                } else {
                                    arg
                                };
                                if gameplay.unlock_engram(connection_id, cls)
                                    && let Some(g) = net.player_guids.get(&connection_id).copied()
                                    && let Some(cls_guid) = net.resolve_blueprint_class_guid(cls)
                                {
                                    let _ = net.udp.net.send_client_notify_unlocked_engram(
                                        connection_id,
                                        g.player_controller,
                                        cls_guid,
                                        false,
                                    );
                                    sync_player_state_to_net(
                                        net,
 gameplay,
                                        connection_id,
                                        None,
                                    );
                                    let _ = net.udp.net.replicate_actor_for_client(
                                        connection_id,
                                        g.player_state,
                                        sim_now,
                                    );
                                }
                            }
                            "build" => {
                                let cls = if arg.is_empty() {
                                    "Campfire_C"
                                } else {
                                    arg
                                };
                                if  gameplay
                                    .place_structure(
 world,
 physics,
                                        connection_id,
                                        cls,
                                        [0.0; 3],
                                        [0.0; 3],
                                        None,
                                        false,
                                    )
                                    .is_some()
                                {
                                    net.sync_nearby_world_actors(world, gameplay);
                                }
                            }
                            "tribe" => {
                                let sub2 = arg.to_ascii_lowercase();
                                let rest: String = parts.collect::<Vec<_>>().join(" ");
                                match sub2.as_str() {
                                    "create" => {
                                        let tname = if rest.is_empty() { "OpenARK" } else { rest.as_str() };
                                        if let Some((tid, final_name)) = gameplay.create_tribe(
 world,
                                            connection_id,
                                            tname,
                                            &launch.map_name,
                                        ) {
                                            net.sync_player_tribe(connection_id, tid, &final_name, connection_id);
                                            net.sync_nearby_world_actors(world, gameplay);
                                        }
                                    }
                                    "join" => {
                                        let tid_opt = if rest.is_empty() {
 gameplay.tribes.tribes.keys().next().copied()
                                        } else {
 gameplay.find_tribe_by_name(&rest)
                                        };
                                        if let Some(tid) = tid_opt
                                            && let Some((tid, final_name)) =
 gameplay.join_tribe(world, connection_id, tid)
                                        {
                                            let owner_id = gameplay
                                                .tribe_files
                                                .get(&tid)
                                                .and_then(|tf| tf.owner_player_data_id())
                                                .unwrap_or(1);
                                            net.sync_player_tribe(connection_id, tid, &final_name, owner_id);
                                            net.sync_nearby_world_actors(world, gameplay);
                                        }
                                    }
                                    "leave" => {
                                        if let Some(team) = gameplay.leave_tribe(world, connection_id) {
                                            net.sync_player_tribe(connection_id, team, "", 0);
                                        }
                                    }
                                    _ => {}
                                }
                            }
                            "tame" => {
                                let name_opt = (!arg.is_empty()).then_some(arg);
                                if  gameplay
                                    .tame_dino(world, physics, connection_id, None, name_opt)
                                    .is_some()
                                {
                                    net.sync_nearby_world_actors(world, gameplay);
                                }
                            }
                            "ride" => {
                                let team = gameplay
                                    .players
                                    .get(&connection_id)
                                    .map(|p| p.targeting_team)
                                    .unwrap_or(0);
                                let tamed_id = gameplay
                                    .dino_stubs
                                    .iter()
                                    .find(|(_, d)| {
                                        d.is_tamed
                                            && d.team
                                                == ark_ai::perception::TargetingTeam::Tribe(
                                                    team as u32,
                                                )
                                    })
                                    .map(|(&id, _)| id);
                                if let Some(did) = tamed_id {
                                    net.sync_nearby_world_actors(world, gameplay);
                                    if let Some(&dguid) = net.world_to_net_guid.get(&did)
                                        && gameplay.mount_dino(world, connection_id, did, dguid)
                                    {
                                        net.apply_dino_mount(connection_id, dguid, sim_now);
                                    }
                                }
                            }
                            "ridestep" => {
                                let dist = arg.parse::<f32>().unwrap_or(250.0);
                                if let Some((did, loc, rot)) =
 gameplay.ride_step(world, physics, connection_id, dist)
                                    && let Some(&dguid) = net.world_to_net_guid.get(&did)
                                {
                                    net.sync_actor_transform(dguid, loc, [0.0; 3], rot);
                                    // The possessed client's CMC is locally
                                    // authoritative for its pawn: force the
                                    // step onto it (transform replication
                                    // alone is smoothed back to the old spot).
                                    if let Some(&mguid) = net.world_to_move_guid.get(&did) {
                                        let _ = net.udp.net.send_subobject_client_rpc(
                                            connection_id,
                                            dguid,
                                            mguid,
                                            "ClientAdjustPosition",
                                            &[
                                                PropValue::Float(sim_now as f32),
                                                PropValue::Vector(NetVec3::new(
                                                    loc[0], loc[1], loc[2],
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
                            "dismount" => {
                                if let Some((_, dguid, dismount_pos)) =
 gameplay.dismount_dino(world, physics, connection_id)
                                {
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
                            "transfer_to" | "transfer_from" => {
                                let target_kind = arg.to_ascii_lowercase();
                                let world_id_opt = if target_kind == "dino" {
                                    let team = gameplay
                                        .players
                                        .get(&connection_id)
                                        .map(|p| p.targeting_team)
                                        .unwrap_or(0);
 gameplay
                                        .dino_stubs
                                        .iter()
                                        .find(|(_, d)| {
                                            d.is_tamed
                                                && d.team
                                                    == ark_ai::perception::TargetingTeam::Tribe(
                                                        team as u32,
                                                    )
                                        })
                                        .map(|(&id, _)| id)
                                } else {
 gameplay.structures.keys().next().copied()
                                };
                                if let Some(rw_id) = world_id_opt {
                                    net.sync_nearby_world_actors(world, gameplay);
                                    let remote_inv_guid = net
                                        .world_to_inv_guid
                                        .get(&rw_id)
                                        .copied()
                                        .unwrap_or(NetworkGuid::INVALID);
                                    let world_time = world.clock().world_time_seconds();
                                    if sub == "transfer_to" {
                                        let item_id_opt = gameplay
                                            .players
                                            .get(&connection_id)
                                            .and_then(|p| {
                                                p.inventory
                                                    .items
                                                    .iter()
                                                    .find(|it| !p.hotbar_slots.contains_key(&it.id))
                                                    .or_else(|| p.inventory.items.first())
                                                    .map(|it| it.id)
                                            });
                                        if let Some(iid) = item_id_opt
                                            && let Some(out) = gameplay
                                                .transfer_to_remote_inventory(connection_id, rw_id, iid, 2)
                                        {
                                            send_transfer_delta(
                                                net, connection_id, remote_inv_guid,
                                                TransferDirection::Deposit, &out, false, world_time,
                                            );
                                        }
                                    } else {
                                        let item_id_opt = gameplay
                                            .inventories
                                            .get(&rw_id)
                                            .and_then(|inv| inv.items.first().map(|it| it.id));
                                        if let Some(iid) = item_id_opt
                                            && let Some(out) = gameplay
                                                .transfer_from_remote_inventory(connection_id, rw_id, iid, 1)
                                        {
                                            send_transfer_delta(
                                                net, connection_id, remote_inv_guid,
                                                TransferDirection::Withdraw, &out, false, world_time,
                                            );
                                        }
                                    }
                                }
                            }
                            "say" => {
                                let mut words = Vec::new();
                                if !arg.is_empty() {
                                    words.push(arg);
                                }
                                words.extend(parts);
                                let message = words.join(" ");
                                if !message.is_empty() {
                                    let (sender, tribe_name, steam_id, team_id) = gameplay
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
                                        .unwrap_or_else(|| {
                                            (format!("Conn_{connection_id}"), String::new(), 0, 50_000)
                                        });
                                    net.udp.net.chat_log.push(format!("{sender}: {message}"));
                                    let now_world = world.clock().world_time_seconds();
                                    let targets: Vec<(u32, ark_server_net::netguid::NetworkGuid)> =
                                        net.player_guids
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
                                            0,
                                            &steam_id.to_string(),
                                        );
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                    "forcetame" | "dotame"
                        if  gameplay
                            .tame_dino(world, physics, connection_id, None, None)
                            .is_some() =>
                    {
                        net.sync_nearby_world_actors(world, gameplay);
                    }
                    // `cheat SpawnDino <BlueprintPath> <Level>` /
                    // `cheat Summon <BlueprintPath>`: spawn a wild dino in
                    // front of the player and replicate it.
                    "spawndino" | "summon" => {
                        let path = parts.next().unwrap_or("").to_string();
                        let level: i32 = parts
                            .next()
                            .and_then(|a| a.parse::<f32>().ok())
                            .map(|f| f as i32)
                            .unwrap_or(1)
                            .max(1);
                        if !path.is_empty()
                            && gameplay
                                .cheat_spawn_dino(
 world,
 physics,
                                    connection_id,
                                    &path,
                                    level,
                                )
                                .is_some()
                        {
                            net.sync_nearby_world_actors(world, gameplay);
                        }
                    }
                    // `cheat GiveItem <BlueprintPath> <Quantity> <Quality>
                    // <BlueprintFlag>`: add a fresh item to the player's
                    // inventory and replicate it.
                    "giveitem" => {
                        let path = parts.next().unwrap_or("").to_string();
                        let qty: u32 = parts
                            .next()
                            .and_then(|a| a.parse::<f32>().ok())
                            .map(|f| f.max(1.0) as u32)
                            .unwrap_or(1);
                        if !path.is_empty()
                            && let Some(item) =
 gameplay.cheat_give_item(connection_id, &path, qty)
                            && let Some(g) = net.player_guids.get(&connection_id).copied()
                        {
                            let world_time = world.clock().world_time_seconds();
                            if let Some(info) = net.build_item_net_info(&item, None, world_time)
                            {
                                let _ = net.udp.net.send_client_add_actor_item(
                                    connection_id,
                                    g.player_controller,
                                    g.inventory_component,
                                    info,
                                    false,
                                    true,
                                );
                            }
                        }
                    }
                    _ => {}
                }
    false
}

use super::*;

/// Handles generic `PendingRpc::StockServerRpc` routes.
#[allow(clippy::too_many_arguments)]
pub(super) fn handle_stock_server_rpc(
    net: &mut NetworkRuntime,
    gameplay: &mut crate::gameplay_world::GameplayWorld,
    world: &mut World,
    physics: &PhysicsWorld,
    connection_id: u32,
    rpc_name: String,
    mut args: Vec<PropValue>,
    sim_now: f64,
) -> Result<(), String> {
                // Stage 152-B: exact PDB layout
                // `[StructureIndex Int, BuildLocation Vector, BuildRotation Rotator,
                //   PlayerViewRotation Rotator, AttachToPawn Obj, DinoCharacter Obj,
                //   ParentStructure Obj, BoneName Name, PlaceUsingItemID Struct,
                //   bSnapped Bool, bIsCheat Bool, bIsFlipped Bool, SnapPointCycle Int]`
                // if a server class routes it through the generic stock table.
                if rpc_name == "ServerRequestPlaceStructure" {
                    let build_location = rpc_vec3_arg(&args, 1).unwrap_or([0.0; 3]);
                    let build_rotation = rpc_rotator_arg(&args, 2).unwrap_or([0.0; 3]);
                    let item_id = rpc_item_id_arg(&args, 8).unwrap_or(0);
                    let snapped = matches!(args.get(9), Some(PropValue::Bool(true)));
                    handle_place_structure_rpc(
                        net,
 gameplay,
 world,
 physics,
                        connection_id,
                        build_location,
                        build_rotation,
                        item_id,
                        snapped,
                    );
                    return Ok(());
                }
                let world_time = world.clock().world_time_seconds();
                if handle_player_inventory_stock_rpc(
                    net,
 gameplay,
                    connection_id,
                    &rpc_name,
                    &args,
                    world_time,
                ) {
                    return Ok(());
                }
                // Stage 149-D: Character Creation finalize. A fresh join was shown
                // `ClientShowCharacterCreationUI` and tracked in
                // `pending_character_creation`; the real client answers with
                // `ServerRequestCreateNewPlayer` (chosen name/colors/spawn region in
                // the config struct). Apply the chosen name, guarantee the Specimen
                // Implant, then send the stock first-spawn sequence.
                if rpc_name == "ServerRequestCreateNewPlayer" {
                    if net.pending_character_creation.remove(&connection_id) {
                        let chosen_name = args.iter().find_map(find_character_config_name);
                        if let Some(p) = gameplay.players.get_mut(&connection_id)
                            && let Some(name) = chosen_name
                        {
                            p.player_name = name;
                        }
                        if let Some(pawn_id) = gameplay
                            .players
                            .get(&connection_id)
                            .map(|p| (p.world_pawn_id, p.player_name.clone()))
                        {
                            let _ = world.set_prop_str(pawn_id.0, "PlayerName", &pawn_id.1);
                        }
                        let has_implant = gameplay.players.get(&connection_id).is_some_and(|p| {
                            p.inventory
                                .items
                                .iter()
                                .any(|i| i.class_name.eq_ignore_ascii_case(crate::gameplay_world::FRESH_SURVIVOR_ITEM_CLASS))
                        });
                        if !has_implant {
 gameplay.seed_fresh_survivor_inventory(connection_id);
                        }
                        if let Some(g) = net.player_guids.get(&connection_id).copied() {
                            let _ = net.send_stock_client_rpc(
                                connection_id,
                                g.player_controller,
                                "ShooterPlayerController",
                                "ClientNotifyRespawned",
                                &[PropValue::Object(g.character), PropValue::Bool(true)],
                            );
                            let _ = net.send_stock_client_rpc(
                                connection_id,
                                g.player_controller,
                                "ShooterPlayerController",
                                "ClientCapBandwidth",
                                &[PropValue::Int32(1_000_000)],
                            );
                            let _ = net.send_stock_client_rpc(
                                connection_id,
                                g.player_controller,
                                "ShooterPlayerController",
                                "ClientSendFolderData",
                                &[PropValue::Object(g.inventory_component), PropValue::Array(vec![])],
                            );
                            // Fresh survivor has no populated dino order groups: `send_client_rpc`
                            // expands one `ClientRefreshDinoOrderGroup` call into stock's 10 clean
                            // empty groups 0..=9 (stock only has 10 slots; >=10 crashes client).
                            let group_data = PropValue::Struct(vec![
                                PropValue::Str(String::new()),
                                PropValue::Array(Vec::new()),
                                PropValue::Array(Vec::new()),
                            ]);
                            let _ = net.send_stock_client_rpc(
                                connection_id,
                                g.player_state,
                                "ShooterPlayerState",
                                "ClientRefreshDinoOrderGroup",
                                &[
                                    PropValue::Int32(0),
                                    group_data,
                                    PropValue::Int32(0),
                                ],
                            );
                            net.udp
                                .net
                                .set_actor_property(g.character, "bPlaySpawnAnim", PropValue::Bool(true));
                            let _ = net
                                .udp
                                .net
                                .replicate_actor_for_client(connection_id, g.character, sim_now);
                        }
                        // Fresh inventory (Specimen Implant) is streamed exactly once when the
                        // client asks via `ServerRequestActorItems`; sync status XP/health too.
                        if let Some(p) = gameplay.players.get(&connection_id) {
                            let carried = p.inventory.total_weight();
                            net.sync_player_status(connection_id, &p.status, carried);
                        }
                        sync_player_state_to_net(
                            net,
 gameplay,
                            connection_id,
                            Some(sim_now),
                        );
                    }
                    return Ok(());
                }
                // Convert-Once Wave 2 Track C: the remaining 72 distinct
                // stock world-tools RPC names (75 class rows) dispatch
                // through `rpc_world_tools` with real outbound client RPCs
                // before the Blueprint/category fallbacks below.
                if handle_world_tools_rpc(net, connection_id, &rpc_name, &args) {
                    return Ok(());
                }
                if rpc_name == "ServerCheckDrinkingWater" {
                    // Stock `ShooterCharacter::ServerCheckDrinkingWater_Implementation`:
                    // refill Water to 100% when in/near water and ratio <= 0.97; on dry land
                    // route the `E` press to gathering a nearby foliage node.
                    let before_inv = snapshot_inventory_items(gameplay, connection_id);
                    match gameplay.check_drinking_water(world, connection_id) {
                        DrinkingWaterOutcome::Refilled { .. } => {
                            if let Some(p) = gameplay.players.get(&connection_id) {
                                net.sync_player_status(
                                    connection_id,
                                    &p.status,
                                    p.inventory.total_weight(),
                                );
                            }
                        }
                        DrinkingWaterOutcome::Harvested { .. } => {
                            let world_time = world.clock().world_time_seconds();
                            if let Some(p) = gameplay.players.get(&connection_id) {
                                net.sync_player_status(
                                    connection_id,
                                    &p.status,
                                    p.inventory.total_weight(),
                                );
                            }
                            if let Some(g) = net.player_guids.get(&connection_id).copied() {
                                let _ = net.udp.net.send_client_rpc(
                                    connection_id,
                                    g.character,
                                    "ClientPlayHarvestAnim",
                                    &[],
                                );
                            }
                            send_inventory_ui_delta(
                                net,
                                gameplay,
                                connection_id,
                                &before_inv,
                                world_time,
                            );
                        }
                        DrinkingWaterOutcome::NoEffect => {}
                    }
                    return Ok(());
                }
                // Stage 153 Track 3: broad Blueprint/mod Server* RPC fallback. Any
                // Server* RPC targeting a Blueprint-backed actor that compiles a Kismet
                // function with this RPC's name is invoked through `ark-bpvm` before
                // falling back to the native contract dispatcher.
                if rpc_name != "ServerMultiUse"
                    && rpc_name != "ServerProcessNetExecCommand"
                    && try_dispatch_blueprint_server_rpc(
                        net,
 gameplay,
                        world,
                        connection_id,
                        None,
                        &rpc_name,
                        &args,
                    )
                {
                    return Ok(());
                }
                // Stage 88.46 full wiring: every remaining stock `Server*` RPC lands
                // here (dedicated typed routes above keep their hot paths). Bp names
                // go through `BpRpcBridge` with live world/bp_host; the rest through
                // the category dispatchers on `NetworkRuntime::live`. Never errors.
                match classify_server_rpc(&rpc_name) {
                    ServerRpcCategory::Bp => {
                        *net.live.handled_counts.entry(rpc_name.clone()).or_default() += 1;
                        let player_id = gameplay
                            .players
                            .get(&connection_id)
                            .map(|p| p.world_pawn_id);
                        let target_id = args
                            .iter()
                            .find_map(|a| match a {
                                PropValue::Object(g) => net.net_guid_to_world.get(g).copied(),
                                _ => None,
                            })
                            .or(player_id);
                        if let (Some(pid), Some(tid)) = (player_id, target_id) {
                            if rpc_name == "ServerMultiUse" {
                                let use_index = args
                                    .iter()
                                    .find_map(|a| match a {
                                        PropValue::Int32(v) => Some(*v),
                                        _ => None,
                                    })
                                    .unwrap_or(0);
                                let result = net.live.bp.execute_multi_use(
                                    world,
                                    &mut gameplay.bp_host,
                                    pid,
                                    tid,
                                    use_index,
                                );
                                for note in result.notifications {
                                    net.live.outbound.push_back((connection_id, crate::live_world_sync::OutboundClientEvent::BpNotification(note)));
                                }
                            } else {
                                // Stage 88.54: decode all 10 `FBPNetExecParams`
                                // fields (ints, floats, objects, string) verbatim
                                // instead of passing a zeroed default — S+ pull
                                // menus and teleporters carry their payload here.
                                let decoded = {
                                    let bp_host = &mut gameplay.bp_host;
                                    let world = &*world;
                                    let mut resolve_obj = |g: NetworkGuid| -> Option<ark_bpvm::ObjectId> {
                                        let wid = net.net_guid_to_world.get(&g).copied()?;
                                        if let Some(&vm) = bp_host.world_to_vm.get(&wid) {
                                            return Some(vm);
                                        }
                                        let class = world
                                            .objects()
                                            .class_of(wid)
                                            .map(|c| world.names().resolve(c))
                                            .unwrap_or_else(|| "Actor".to_string());
                                        let short = class.rsplit(['.', '/']).next().unwrap_or("Actor");
                                        let cls = if short.trim().is_empty() { "Actor" } else { short.trim_end_matches('_') };
                                        let vm = bp_host.memory.spawn_object(
                                            format!("{cls}_{}", wid.index),
                                            cls.to_string(),
                                        );
                                        bp_host.vm_to_world.insert(vm, wid);
                                        bp_host.world_to_vm.insert(wid, vm);
                                        Some(vm)
                                    };
                                    decode_net_exec_command(&args, &mut resolve_obj)
                                };
                                let exec_target = decoded
                                    .target_guid
                                    .and_then(|g| net.net_guid_to_world.get(&g).copied())
                                    .unwrap_or(tid);
                                let _ = net.live.bp.handle_net_exec_command(
                                    world,
                                    &mut gameplay.bp_host,
                                    pid,
                                    exec_target,
                                    &decoded.command_name,
                                    &decoded.params,
                                );
                            }
                            crate::live_world_sync::emit_queued_client_events(net, connection_id, sim_now);
                        }
                    }
                    _ => {
                        if rpc_name == "ServerGiveDefaultWeapon" {
                            // Opening Inventory (`I`) sends `ServerGiveDefaultWeapon` to holster the
                            // active weapon to `DefaultWeapon` (`WeapFists_C`); UE 4.5's
                            // `UCharacterViewPanelWidget::RefreshPreviewWidget` (`0x0017bbb0`) gates
                            // the 3D survivor preview on `CurrentWeapon->Class == DefaultWeapon`.
                            weapon_switch::start(net, gameplay, connection_id, None, sim_now, world.clock().world_time_seconds());
                        }
                        if rpc_name == "ServerSetViewingInventory" {
                            let viewing = matches!(args.first(), Some(PropValue::Bool(true)));
                            if !viewing {
                                net.last_inv_close_time.insert(connection_id, sim_now);
                            }
                            if let Some(g) = net.player_guids.get(&connection_id).copied() {
                                net.udp.net.set_actor_property(
                                    g.character,
                                    "bIsViewingInventory",
                                    PropValue::Bool(viewing),
                                );
                            }
                        }
                        net.live.sync_net_guid_map(&net.net_guid_to_world);
                        for (&ig, &oid) in &net.inv_guid_to_world {
                            net.live.net_guid_to_world.insert(ig, oid);
                        }
                        // --- Weapon ammo parity intercepts (stock transfers) ---
                        // Ammo dragged onto the weapon item arrives as
                        // ServerRequestInventoryUseItemWithItem(inv, ammoID,
                        // weaponID, 0) (`LocalUseItemOntoItem`); stock server
                        // `ServerUseItemWithItem` -> ammo.UseItemOntoItem(weapon)
                        // swaps the weapon's loaded template. It must never fall
                        // through to the generic UseItem path (which would eat
                        // the ammo stack).
                        let weapon_state_pre = live_weapon_state(net, gameplay, connection_id);
                        let is_projectile_fire =
                            rpc_name == "ServerFireProjectile" || rpc_name == "ServerFireProjectileEx";
                        if net.weapon_switches.contains_key(&connection_id)
                            && (is_projectile_fire || matches!(rpc_name.as_str(), "ServerStartReload" | "ServerReloadWeapon" | "ServerSwitchAmmoType"))
                        {
                            return Ok(());
                        }
                        let mut weapon_handled = false;
                        if rpc_name == "ServerRequestInventoryUseItemWithItem" {
                            weapon_handled = true;
                            let ammo_id = rpc_item_id_arg(&args, 1);
                            let onto_id = rpc_item_id_arg(&args, 2);
                            let resolved = ammo_id.and_then(|a| {
                                onto_id.and_then(|o| {
 gameplay.players.get(&connection_id).and_then(|p| {
                                        let ammo = p.inventory.items.iter().find(|i| i.id == a)?;
                                        let onto = p.inventory.items.iter().find(|i| i.id == o)?;
                                        Some((ammo.class_name.clone(), onto.class_name.clone(), o))
                                    })
                                })
                            });
                            if let Some((ammo_class, weapon_class, onto_item_id)) = resolved
                                && crate::combat_ammo::ammo_class_matches_family(
                                    crate::combat_ammo::ammo_family_for_weapon(&weapon_class),
                                    &ammo_class,
                                )
                            {
                                let pid = u64::from(connection_id.max(1));
                                net.live.combat.weapon_contracts.entry(pid).or_default().loaded_ammo_class =
                                    Some(ammo_class.clone());
                                eprintln!(
                                    "combat: ammo loaded cid={connection_id} weapon={weapon_class} loaded={ammo_class}"
                                );
                                let equipped_this = gameplay
                                    .players
                                    .get(&connection_id)
                                    .and_then(|p| p.equipped_item_id)
                                    == Some(onto_item_id);
                                if equipped_this {
                                    let loc = gameplay
                                        .players
                                        .get(&connection_id)
                                        .map(|p| p.movement.location)
                                        .unwrap_or_else(|| ark_movement::math::Vec3::ZERO);
                                    let origin = ark_gameplay::Vec3::new(loc.x, loc.y, loc.z + 100.0);
                                    let _ = prepare_live_weapon_combatant(net, gameplay, connection_id, origin);
                                    if let Some(s) = net.live.combat.players.get_mut(&pid) {
                                        s.weapon.loaded_ammo = 0;
                                        s.weapon.reload_ready_at = None;
                                    }
                                    if let Some(st) = live_weapon_state(net, gameplay, connection_id) {
                                        apply_equip_load(net, gameplay, connection_id, &st, world_time);
                                        let clip = net
                                            .live
                                            .combat
                                            .players
                                            .get(&pid)
                                            .map(|s| s.weapon.loaded_ammo as i32)
                                            .unwrap_or(0);
                                        let reserve = crate::combat_ammo::quantity_of_ammo_class(
                                            &gameplay
                                                .players
                                                .get(&connection_id)
                                                .map(|p| p.inventory.items.clone())
                                                .unwrap_or_default(),
                                            &ammo_class,
                                        ) as i32;
                                        remember_clip(net, gameplay, connection_id, clip);
                                        set_weapon_ammo_props(net, connection_id, None, clip, reserve, Some(false));
                                    }
                                }
                            }
                        } else if (rpc_name == "ServerStartReload" || rpc_name == "ServerReloadWeapon")
                            && weapon_state_pre.is_some()
                        {
                            weapon_handled = true;
                            let loc = gameplay
                                .players
                                .get(&connection_id)
                                .map(|p| p.movement.location)
                                .unwrap_or_else(|| ark_movement::math::Vec3::ZERO);
                            let origin = ark_gameplay::Vec3::new(loc.x, loc.y, loc.z + 100.0);
                            let _ = prepare_live_weapon_combatant(net, gameplay, connection_id, origin);
                            let _started = start_tracked_reload(net, gameplay, connection_id, sim_now);
                        } else if rpc_name == "ServerSwitchAmmoType"
                            && weapon_state_pre
                                .as_ref()
                                .is_some_and(|st| {
                                    crate::combat_ammo::ammo_family_for_weapon(&st.weapon_class)
                                        != crate::combat_ammo::AmmoFamily::None
                                })
                        {
                            weapon_handled = true;
                            let st = weapon_state_pre.clone().unwrap();
                            let present = gameplay
                                .players
                                .get(&connection_id)
                                .map(|p| {
                                    crate::combat_ammo::eligible_ammo_classes_present(
                                        &p.inventory.items,
                                        &st.weapon_class,
                                    )
                                })
                                .unwrap_or_default();
                            if present.len() > 1 {
                                let pos = gameplay.players[&connection_id].movement.location;
                                let origin = ark_gameplay::Vec3::new(pos.x, pos.y, pos.z);
                                prepare_live_weapon_combatant(net, gameplay, connection_id, origin);
                                let cur = st.loaded_class.clone();
                                let idx = cur
                                    .as_ref()
                                    .and_then(|c| present.iter().position(|x| crate::combat_ammo::same_item_class(x, c)))
                                    .unwrap_or(usize::MAX);
                                let next = if idx == usize::MAX {
                                    present[0].clone()
                                } else {
                                    present[(idx + 1) % present.len()].clone()
                                };
                                let pid = u64::from(connection_id.max(1));
                                net.live.combat.weapon_contracts.entry(pid).or_default().loaded_ammo_class =
                                    Some(next.clone());
                                if let Some(s) = net.live.combat.players.get_mut(&pid) {
                                    s.weapon.loaded_ammo = 0;
                                    s.weapon.reload_ready_at = None;
                                }
                                if let Some(nst) = live_weapon_state(net, gameplay, connection_id) {
                                    let clip = apply_equip_load(net, gameplay, connection_id, &nst, world_time);
                                    remember_clip(net, gameplay, connection_id, clip);
                                }
                                eprintln!("combat: ammo switch cid={connection_id} loaded={next}");
                            }
                        }
                        // ServerFireProjectile(_Ex): prepare the REAL weapon
                        // (def + loaded damage type + loaded reserve), clamp the
                        // client origin/shoot-dir to the camera cache exactly as
                        // stock (origin vs muzzle*1.5, angle vs adjusted aim*1.25;
                        // camera stands in for the muzzle center here), dispatch
                        // once, then consume-on-fire from the real stack.
                        let mut fire_reconcile: Option<(i32, crate::combat_ammo::AmmoConsumeMode, Option<String>, String)> =
                            None;
                        if is_projectile_fire
                            && let (Some(origin_arr), Some(st_pre)) =
                                (rpc_vec3_arg(&args, 0), weapon_state_pre.clone())
                        {
                            let origin = ark_gameplay::Vec3::new(origin_arr[0], origin_arr[1], origin_arr[2]);
                            let pid = u64::from(connection_id.max(1));
                            let weapon_changed = st_pre.needs_binding;
                            let _ = prepare_live_weapon_combatant(net, gameplay, connection_id, origin);
                            if weapon_changed
                                && let Some(st) = live_weapon_state(net, gameplay, connection_id)
                            {
                                apply_equip_load(net, gameplay, connection_id, &st, world_time);
                            }
                            if let Some(st) = live_weapon_state(net, gameplay, connection_id) {
                                // Camera-cache clamps (stock bounds from the
                                // weapon CDO; skipped when CDO facts absent).
                                if let (Some(facts), Some(cam)) = (
 gameplay.weapon_ammo_facts_for(&st.weapon_class),
                                    net.connection_rpc_state(connection_id),
                                ) {
                                    if facts.server_max_projectile_origin_error > 0.0
                                        && let Some(cloc) = cam.camera_location
                                    {
                                        let center = ark_gameplay::Vec3::new(cloc.x, cloc.y, cloc.z);
                                        let clamped = crate::combat_ammo::clamp_projectile_origin(
                                            origin,
                                            center,
                                            facts.server_max_projectile_origin_error * 1.5,
                                        );
                                        if let Some(PropValue::Vector(v)) = args.get_mut(0) {
                                            v.x = clamped.x;
                                            v.y = clamped.y;
                                            v.z = clamped.z;
                                        }
                                    }
                                    if facts.server_max_projectile_angle_error > 0.0
                                        && cam.camera_pitch_and_yaw != 0
                                        && let Some(dir_arr) = rpc_vec3_arg(&args, 1)
                                    {
                                        let (pitch, yaw) =
                                            crate::combat_ammo::decode_camera_pitch_yaw(cam.camera_pitch_and_yaw);
                                        let clamped_dir = crate::combat_ammo::clamp_shoot_dir(
                                            ark_gameplay::Vec3::new(dir_arr[0], dir_arr[1], dir_arr[2]),
                                            pitch,
                                            yaw,
                                            facts.server_max_projectile_angle_error * 1.25,
                                        );
                                        if let Some(PropValue::Vector(v)) = args.get_mut(1) {
                                            v.x = clamped_dir.x;
                                            v.y = clamped_dir.y;
                                            v.z = clamped_dir.z;
                                        }
                                    }
                                }
                                let clip_now = net
                                    .live
                                    .combat
                                    .players
                                    .get(&pid)
                                    .map(|s| s.weapon.loaded_ammo as i32)
                                    .unwrap_or(0);
                                fire_reconcile = Some((
                                    clip_now,
                                    st.mode,
                                    st.loaded_class.clone(),
                                    st.weapon_class.clone(),
                                ));
                            }
                        }
                        if !weapon_handled {
                            let now = if rpc_name == "ServerRequestFastTravelToPoint" || rpc_name == "ServerRequestMySpawnPoints" {
                                let now = world.clock().world_time_seconds();
                                net.live.structures.bed_world_time = now;
                                now
                            } else {
                                sim_now
                            };
                            net.live.handle_stock_rpc(connection_id, &rpc_name, &args, now);
                        }
                        if let Some((clip_before, mode, loaded_class, _wclass)) = fire_reconcile {
                            let pid = u64::from(connection_id.max(1));
                            let clip_after = net
                                .live
                                .combat
                                .players
                                .get(&pid)
                                .map(|s| s.weapon.loaded_ammo as i32)
                                .unwrap_or(clip_before);
                            let spent = (clip_before - clip_after).max(0) as u32;
                            if spent > 0
                                && mode.consume_item_on_shot()
                                && let Some(class) = loaded_class.as_deref()
                            {
                                consume_gameplay_ammo(net, gameplay, connection_id, class, spent, world_time);
                            }
                            let reserve = loaded_class
                                .as_deref()
                                .map(|c| {
 gameplay
                                        .players
                                        .get(&connection_id)
                                        .map(|p| crate::combat_ammo::quantity_of_ammo_class(&p.inventory.items, c) as i32)
                                        .unwrap_or(0)
                                })
                                .unwrap_or(0);
                            if let Some(s) = net.live.combat.players.get_mut(&pid) {
                                s.reserve_ammo = reserve.max(0) as u32;
                            }
                            remember_clip(net, gameplay, connection_id, clip_after);
                            set_weapon_ammo_props(net, connection_id, None, clip_after, reserve, None);
                            // Only an accepted shot can acknowledge a clip change. Echo
                            // the server-validated vectors to existing weapon channels.
                            if spent > 0 && rpc_name == "ServerFireProjectile"
                                && let Some(guid) = net.projectile_weapon(connection_id)
                            {
                                let server = &mut net.udp.net;
                                let _ = server.send_client_rpc(connection_id, guid, "ClientSetClipAmmo",
                                    &[PropValue::Int32(clip_after), PropValue::Bool(true)]);
                                let viewers: Vec<_> = server.clients.iter()
                                    .filter_map(|(&id, c)| c.actor_channels.contains_key(&guid).then_some(id))
                                    .collect();
                                for id in viewers {
                                    let _ = server.send_client_rpc(id, guid, "ClientsFireProjectile", &args);
                                }
                            }
                            eprintln!(
                                "combat: projectile-fire cid={connection_id} spent={spent} clip={clip_after} reserve={reserve} loaded={loaded_class:?}"
                            );
                        }
                        crate::live_world_sync::emit_queued_client_events(net, connection_id, sim_now);
                    }
                }
    Ok(())
}

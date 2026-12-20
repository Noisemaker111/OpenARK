use super::*;

impl BootedServer {
    /// Handles weapon fire/stop/reload/secondary-action RPCs.
    pub(super) fn handle_weapon_rpc(&mut self, rpc: PendingRpc, sim_now: f64) -> Result<(), String> {
        let Some(ref mut net) = self.network else {
            return Ok(());
        };
        match rpc {
            PendingRpc::ServerStartWeaponFire {
                connection_id,
                weapon_guid,
                alt_fire,
            }
            | PendingRpc::WeaponFire {
                connection_id,
                weapon_guid,
                alt_fire,
            } => {
                if net.weapon_switches.contains_key(&connection_id)
                    || (weapon_guid != NetworkGuid::INVALID && net.player_weapon_guids.get(&connection_id) != Some(&weapon_guid))
                {
                    return Ok(());
                }
                // Stage 88.54: route by the player's actually equipped weapon.
                // Melee tools keep the authoritative harvest swing; ranged,
                // projectile, bola, grapple, thrown, explosive and C4 weapons
                // dispatch through `CombatRpcDispatcher` and queue their
                // multicast/projectile events for nearby players.
                let (equipped_class, player_loc, player_rot, status_clone, player_name) = self
                    .gameplay
                    .players
                    .get(&connection_id)
                    .map(|p| {
                        let class = p
                            .equipped_item_id
                            .and_then(|id| p.inventory.items.iter().find(|it| it.id == id))
                            .map(|it| it.class_name.clone());
                        (
                            class,
                            p.movement.location,
                            p.movement.rotation,
                            p.status.clone(),
                            p.player_name.clone(),
                        )
                    })
                    .unwrap_or_else(|| {
                        (
                            None,
                            ark_movement::math::Vec3::ZERO,
                            ark_movement::math::Rotator::default(),
                            ark_gameplay::status::CharacterStatus::new(
                                ark_gameplay::status::StatusSpeciesDefaults::human_player(),
                                [0; ark_gameplay::status::STAT_COUNT],
                                false,
                                &ark_gameplay::status::StatMultipliers::official_defaults(),
                            ),
                            String::new(),
                        )
                    });
                let route = weapon_fire_route(equipped_class.as_deref(), alt_fire);
                if route == WeaponFireRoute::Melee {
                    let before_inv = snapshot_inventory_items(&self.gameplay, connection_id);
                    let outcome = self
                        .gameplay
                        .perform_melee_or_harvest(&mut self.world, connection_id);
                    let world_time = self.world.clock().world_time_seconds();
                    if let Some(p) = self.gameplay.players.get(&connection_id) {
                        net.sync_player_status(connection_id, &p.status, p.inventory.total_weight());
                    }
                    if let Some(g) = net.player_guids.get(&connection_id).copied() {
                        match outcome {
                            MeleeHarvestOutcome::HitDino { .. } => {
                                send_inventory_ui_delta(
                                    net,
                                    &self.gameplay,
                                    connection_id,
                                    &before_inv,
                                    world_time,
                                );
                                net.sync_nearby_world_actors(&self.world, &self.gameplay);
                            }
                            MeleeHarvestOutcome::Harvested { .. } => {
                                let _ = net.udp.net.send_client_rpc(
                                    connection_id,
                                    g.character,
                                    "ClientPlayHarvestAnim",
                                    &[],
                                );
                                send_inventory_ui_delta(
                                    net,
                                    &self.gameplay,
                                    connection_id,
                                    &before_inv,
                                    world_time,
                                );
                            }
                            MeleeHarvestOutcome::NoEffect => {}
                        }
                    }
                } else if equipped_class.as_deref().and_then(weapon_def_for_class).is_some() {
                    use crate::rpc_combat::CombatServerRpc;
                    // Stock fire split (decompile): `ServerStartFire`/`ServerStartWeaponFire`
                    // only STARTS firing (`StartFire` -> `HandleFiring`); projectile
                    // weapons spawn the authoritative shot in
                    // `ServerFireProjectile_Implementation` from the client's real
                    // origin/shoot-dir (clamped to the camera cache fed by
                    // `ServerUpdateCamera`). So here we register/refresh the real
                    // weapon + loaded-template damage type (tranq ONLY when the
                    // loaded class is tranq — never "any tranq in the bag") and
                    // reserve = quantity of the loaded class; projectile routes
                    // dispatch NO shot here (the ServerFireProjectile path does,
                    // exactly once). Aim for the legacy spawn fallbacks below
                    // comes from the camera cache, not movement rotation.
                    let pid = u64::from(connection_id.max(1));
                    let cam_state = net.connection_rpc_state(connection_id);
                    let (origin, direction) = match cam_state {
                        Some(st) if st.camera_location.is_some() || st.camera_pitch_and_yaw != 0 => {
                            let loc = st.camera_location.unwrap_or(NetVec3::ZERO);
                            let (pitch, yaw) = crate::combat_ammo::decode_camera_pitch_yaw(st.camera_pitch_and_yaw);
                            let dir = crate::combat_ammo::rotator_vector(
                                crate::combat_ammo::normalize_pitch_deg(pitch),
                                yaw,
                            );
                            (
                                ark_gameplay::Vec3::new(loc.x, loc.y, loc.z),
                                dir,
                            )
                        }
                        _ => {
                            let yaw = player_rot.yaw.to_radians();
                            let pitch = player_rot.pitch.to_radians();
                            (
                                ark_gameplay::Vec3::new(player_loc.x, player_loc.y, player_loc.z + 100.0),
                                ark_gameplay::Vec3::new(pitch.cos() * yaw.cos(), pitch.cos() * yaw.sin(), pitch.sin()),
                            )
                        }
                    };
                    let _ = (status_clone, player_name);
                    let pre_state = live_weapon_state(net, &self.gameplay, connection_id);
                    let weapon_changed = pre_state.as_ref().is_some_and(|s| s.needs_binding);
                    let clip_before = pre_state.as_ref().map(|s| s.clip).unwrap_or(0);
                    let prepared = prepare_live_weapon_combatant(net, &self.gameplay, connection_id, origin);
                    let world_time = self.world.clock().world_time_seconds();
                    if let Some(state) = prepared.as_ref()
                        && weapon_changed
                    {
                        apply_equip_load(net, &mut self.gameplay, connection_id, state, world_time);
                    }
                    let loaded_class = prepared.as_ref().and_then(|s| s.loaded_class.clone());
                    let mode = prepared.as_ref().map(|s| s.mode).unwrap_or_default();
                    let battles_clip_before = net
                        .live
                        .combat
                        .players
                        .get(&pid)
                        .map(|s| s.weapon.loaded_ammo as i32)
                        .unwrap_or(clip_before);
                    let events = match route {
                        WeaponFireRoute::Hitscan => net
                            .live
                            .combat
                            .dispatch(CombatServerRpc::StartFire { player: pid }, sim_now),
                        WeaponFireRoute::Bola => {
                            let target = net.live.combat.players.iter()
                                .filter(|(id, s)| **id != pid && !s.combatant.dead)
                                .min_by_key(|(_, s)| {
                                    let d = s.combatant.position.dist(origin);
                                    d.to_bits()
                                })
                                .filter(|(_, s)| s.combatant.position.dist(origin) <= 3000.0)
                                .map(|(id, _)| *id);
                            match target {
                                Some(t) => net
                                    .live
                                    .combat
                                    .dispatch(CombatServerRpc::ThrowBola { attacker: pid, target: t }, sim_now),
                                None => net.live.combat.dispatch(
                                    CombatServerRpc::FireProjectile { player: pid, origin, direction },
                                    sim_now,
                                ),
                            }
                        }
                        WeaponFireRoute::Grapple => net.live.combat.dispatch(
                            CombatServerRpc::GrappleFire {
                                player: pid,
                                anchor: ark_gameplay::Vec3::new(origin.x + direction.x * 2000.0, origin.y + direction.y * 2000.0, origin.z + direction.z * 2000.0),
                            },
                            sim_now,
                        ),
                        WeaponFireRoute::PlaceC4 if alt_fire => {
                            match net.live.combat.charges.iter().filter(|c| c.owner == pid).map(|c| c.id).min() {
                                Some(charge_id) => net.live.combat.dispatch(
                                    CombatServerRpc::DetonateC4 { player: pid, charge_id },
                                    sim_now,
                                ),
                                None => {
                                    let charge_id = (sim_now * 1_000_000.0) as u64 ^ u64::from(connection_id);
                                    let pos = ark_gameplay::Vec3::new(origin.x + direction.x * 200.0, origin.y + direction.y * 200.0, origin.z + direction.z * 200.0);
                                    net.live.combat.dispatch(
                                        CombatServerRpc::PlaceC4 { player: pid, charge_id, pos },
                                        sim_now,
                                    )
                                }
                            }
                        }
                        WeaponFireRoute::PlaceC4 => {
                            let charge_id = (sim_now * 1_000_000.0) as u64 ^ u64::from(connection_id);
                            let pos = ark_gameplay::Vec3::new(origin.x + direction.x * 200.0, origin.y + direction.y * 200.0, origin.z + direction.z * 200.0);
                            net.live.combat.dispatch(
                                CombatServerRpc::PlaceC4 { player: pid, charge_id, pos },
                                sim_now,
                            )
                        }
                        // Projectile/thrown/explosive: stock spawns the shot only in
                        // ServerFireProjectile(_Ex) with the client's real aim —
                        // dispatching here too would double-fire and double-consume.
                        _ => {
                            if let Some(s) = net.live.combat.players.get_mut(&pid) {
                                s.firing = true;
                            }
                            eprintln!(
                                "combat: start-fire cid={connection_id} weapon={} clip={battles_clip_before} loaded={loaded_class:?} (shot via ServerFireProjectile)",
                                prepared.as_ref().map(|s| s.weapon_class.as_str()).unwrap_or("?")
                            );
                            Vec::new()
                        }
                    };
                    // Inventory consume for the routes dispatched HERE (stock
                    // `UseAmmo` -> `ConsumeAmmoItem` when `bConsumeAmmoOnUseAmmo`):
                    // the real stack of the loaded class shrinks by the clip spent.
                    // Consume-on-reload weapons shrink at reload completion instead
                    // (see `reconcile_finished_reloads`).
                    {
                        let clip_after = net
                            .live
                            .combat
                            .players
                            .get(&pid)
                            .map(|s| s.weapon.loaded_ammo as i32)
                            .unwrap_or(battles_clip_before);
                        let spent = (battles_clip_before - clip_after).max(0) as u32;
                        if route == WeaponFireRoute::Hitscan
                            && spent > 0
                            && mode.consume_item_on_shot()
                            && let Some(class) = loaded_class.as_deref()
                        {
                            consume_gameplay_ammo(net, &mut self.gameplay, connection_id, class, spent, world_time);
                        } else if route == WeaponFireRoute::Bola
                            && events.iter().any(|e| matches!(
                                e,
                                crate::rpc_combat::CombatClientEvent::BuffApplied { .. }
                                    | crate::rpc_combat::CombatClientEvent::ProjectileSpawned { .. }
                            ))
                            && let Some(wclass) = prepared.as_ref().map(|s| s.weapon_class.clone())
                        {
                            // A thrown bola IS the ammo: stock consumes the bola item.
                            consume_gameplay_ammo(net, &mut self.gameplay, connection_id, &wclass, 1, world_time);
                        } else if route == WeaponFireRoute::Grapple
                            && spent > 0
                            && mode.consume_item_on_shot()
                            && let Some(class) = loaded_class.as_deref()
                        {
                            consume_gameplay_ammo(net, &mut self.gameplay, connection_id, class, spent, world_time);
                        }
                        if spent > 0 {
                            eprintln!(
                                "combat: fire cid={connection_id} route={route:?} spent={spent} clip={clip_after} loaded={loaded_class:?}"
                            );
                        }
                    }
                    for e in events {
                        net.live.outbound.push_back((
                            connection_id,
                            crate::live_world_sync::OutboundClientEvent::Combat(e),
                        ));
                    }
                    crate::live_world_sync::emit_queued_client_events(net, connection_id, sim_now);
                }
                // Stage 150-A + ammo parity: replicate the weapon's real ammo
                // state — `CurrentAmmo` is the RESERVE (inventory quantity of
                // the loaded template class, `RefreshAmmoItemQuantity`),
                // `CurrentAmmoInClip` is the clip. Writing the clip into both
                // desyncs the client's HUD reserve and its reload logic.
                {
                    let (clip, reserve) = live_weapon_state(net, &self.gameplay, connection_id)
                        .filter(|_| route != WeaponFireRoute::Melee)
                        .map_or((0, 0), |st| (st.clip, st.reserve_qty as i32));
                    if route != WeaponFireRoute::Melee {
                        remember_clip(net, &mut self.gameplay, connection_id, clip);
                    }
                    set_weapon_ammo_props(
                        net,
                        connection_id,
                        Some(weapon_guid),
                        clip,
                        reserve,
                        Some(route != WeaponFireRoute::Melee),
                    );
                }
            }
            PendingRpc::WeaponStopFire {
                connection_id,
                weapon_guid,
                alt_fire: _,
            } => {
                // A release already in flight for a retired weapon must never
                // cancel firing on its replacement.
                if weapon_guid != NetworkGuid::INVALID && net.player_weapon_guids.get(&connection_id)
                    .is_some_and(|current| *current != weapon_guid) {
                    return Ok(());
                }
                // Stage 150-A: release held fire — stop the combat dispatcher's
                // firing state (ranged) and clear loop-simulation on the weapon.
                let pid = u64::from(connection_id.max(1));
                if net.live.combat.players.contains_key(&pid) {
                    let events = net
                        .live
                        .combat
                        .dispatch(crate::rpc_combat::CombatServerRpc::StopFire { player: pid }, sim_now);
                    for e in events {
                        net.live.outbound.push_back((
                            connection_id,
                            crate::live_world_sync::OutboundClientEvent::Combat(e),
                        ));
                    }
                    crate::live_world_sync::emit_queued_client_events(net, connection_id, sim_now);
                }
                let (clip, reserve) = live_weapon_state(net, &self.gameplay, connection_id)
                    .map_or((0, 0), |st| (st.clip, st.reserve_qty as i32));
                set_weapon_ammo_props(net, connection_id, Some(weapon_guid), clip, reserve, Some(false));
            }
            PendingRpc::WeaponReload {
                connection_id,
                weapon_guid,
            } => {
                if net.weapon_switches.contains_key(&connection_id) {
                    return Ok(());
                }
                if weapon_guid != NetworkGuid::INVALID
                    && net.player_weapon_guids.get(&connection_id) != Some(&weapon_guid)
                {
                    return Ok(());
                }
                // Reload can be the first request after selecting this item.
                let Some(player) = self.gameplay.players.get(&connection_id) else { return Ok(()) };
                let loc = player.movement.location;
                let origin = ark_gameplay::Vec3::new(loc.x, loc.y, loc.z);
                if let Some(st) = prepare_live_weapon_combatant(net, &self.gameplay, connection_id, origin) {
                    start_tracked_reload(net, &self.gameplay, connection_id, sim_now);
                    set_weapon_ammo_props(net, connection_id, Some(weapon_guid), st.clip, st.reserve_qty as i32, Some(false));
                }
            }
            PendingRpc::WeaponSecondaryAction {
                connection_id,
                weapon_guid,
            }
            | PendingRpc::WeaponSecondaryStop {
                connection_id,
                weapon_guid,
            } => {
                // Stock AShooterWeapon::ServerStartSecondaryAction_Implementation
                // calls StartSecondaryAction() and the Stop twin calls
                // StopSecondaryAction() (base: event only) — never alt-fire
                // (that was the old misroute through WeaponFire/WeaponStopFire).
                // Mounted dino attacks go through ServerRequestAttack, already
                // wired elsewhere; a mounted player's secondary action is the
                // weapon's own virtual, logged but not alt-fired here.
                // (`bSecondaryActionStopsFire` -> StopFire is not fact-wired yet.)
                // Start and Stop share the issuer check; both are base no-ops.
                let expected = net.player_weapon_guids.get(&connection_id).copied();
                let issuer_ok = match expected {
                    Some(exp) => weapon_guid == NetworkGuid::INVALID || weapon_guid == exp,
                    None => true,
                };
                let mounted = self
                    .gameplay
                    .players
                    .get(&connection_id)
                    .is_some_and(|p| p.mounted_dino.is_some());
                if !issuer_ok {
                    eprintln!(
                        "net: dropping weapon secondary action cid={connection_id} \
                         weapon_guid={weapon_guid:?} != equipped {expected:?} (issuer check)"
                    );
                } else if mounted {
                    eprintln!(
                        "net: weapon secondary action cid={connection_id} while mounted \
                         (stock StartSecondaryAction semantics; no alt-fire, dino \
                         attacks use ServerRequestAttack)"
                    );
                }
                // Issuer-valid, unmounted: stock base semantics are event/no-op.
            }
            _ => unreachable!("non-weapon RPC routed to handle_weapon_rpc"),
        }
        Ok(())
    }
}

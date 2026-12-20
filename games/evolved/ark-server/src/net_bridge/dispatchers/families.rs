use super::*;

impl LiveDispatchers {
    pub(super) fn push_combat_family_events(
        &mut self,
        connection_id: u32,
        evs: Vec<crate::rpc_combat::CombatClientEvent>,
    ) -> u64 {
        let n = evs.len() as u64;
        for e in evs {
            self.outbound
                .push_back((connection_id, crate::live_world_sync::OutboundClientEvent::Combat(e)));
        }
        n
    }

    pub(super) fn push_structure_family_events(
        &mut self,
        connection_id: u32,
        evs: Vec<crate::rpc_structures::StructureClientEvent>,
    ) -> u64 {
        let n = evs.len() as u64;
        for e in evs {
            self.outbound
                .push_back((connection_id, crate::live_world_sync::OutboundClientEvent::Structure(e)));
        }
        n
    }

    pub(super) fn push_dino_family_events(
        &mut self,
        connection_id: u32,
        evs: Vec<crate::rpc_dinos_cluster::DinoClusterClientEvent>,
    ) -> u64 {
        let n = evs.len() as u64;
        for e in evs {
            self.outbound
                .push_back((connection_id, crate::live_world_sync::OutboundClientEvent::DinoCluster(e)));
        }
        n
    }

    /// Family 1 (`rpc_combat.rs`): exact-name dispatch for the weapon/projectile/
    /// reload/accessory/shoot-FX contract surface. Every branch extracts positional
    /// wire args, mutates `CombatRpcDispatcher` state and queues typed outbound events.
    pub(super) fn handle_combat_family_rpc(
        &mut self,
        connection_id: u32,
        rpc_name: &str,
        args: &[PropValue],
        now: f64,
    ) -> u64 {
        use crate::rpc_combat::CombatServerRpc as R;
        self.ensure_combatant(connection_id);
        let player = u64::from(connection_id.max(1));
        let mut reject: Option<String> = None;
        let rpc: Option<R> = if rpc_name == "ServerFireProjectile" {
            match (arg_vec3_at(args, 0), arg_vec3_at(args, 1)) {
                (Some(o), Some(d)) => Some(R::FireProjectile {
                    player,
                    origin: ark_gameplay::Vec3::new(o[0], o[1], o[2]),
                    direction: ark_gameplay::Vec3::new(d[0], d[1], d[2]),
                }),
                _ => {
                    reject = Some("FireProjectile missing Origin/ShootDir vectors".into());
                    None
                }
            }
        } else if rpc_name == "ServerFireProjectileEx" {
            match (
                arg_vec3_at(args, 0),
                arg_vec3_at(args, 1),
                arg_f32_at(args, 2),
                arg_i32_at(args, 3),
            ) {
                (Some(o), Some(d), Some(speed), Some(seed)) => Some(R::FireProjectileEx {
                    player,
                    origin: ark_gameplay::Vec3::new(o[0], o[1], o[2]),
                    direction: ark_gameplay::Vec3::new(d[0], d[1], d[2]),
                    speed,
                    random_seed: seed,
                }),
                (Some(o), Some(d), Some(speed), None) => Some(R::FireProjectileEx {
                    player,
                    origin: ark_gameplay::Vec3::new(o[0], o[1], o[2]),
                    direction: ark_gameplay::Vec3::new(d[0], d[1], d[2]),
                    speed,
                    random_seed: 0,
                }),
                _ => {
                    reject = Some("FireProjectileEx missing Origin/ShootDir/Speed".into());
                    None
                }
            }
        } else if rpc_name == "ServerHit" {
            Some(R::Hit { player })
        } else if rpc_name == "ServerPreFire" {
            match (arg_vec3_at(args, 0), arg_vec3_at(args, 1)) {
                (Some(s), Some(e)) => Some(R::PreFire {
                    player,
                    start: ark_gameplay::Vec3::new(s[0], s[1], s[2]),
                    end: ark_gameplay::Vec3::new(e[0], e[1], e[2]),
                }),
                _ => {
                    reject = Some("PreFire missing StartLocation/EndLocation vectors".into());
                    None
                }
            }
        } else if rpc_name == "ServerNotifyShotOrigin" {
            match (arg_vec3_at(args, 0), arg_array_len_at(args, 1), arg_array_len_at(args, 2)) {
                (Some(o), Some(impacts), Some(dirs)) => Some(R::NotifyShotOrigin {
                    player,
                    origin: ark_gameplay::Vec3::new(o[0], o[1], o[2]),
                    impacts: impacts as u32,
                    shoot_dirs: dirs as u32,
                }),
                _ => {
                    reject = Some("NotifyShotOrigin missing Origin/Impacts/ShootDirs".into());
                    None
                }
            }
        } else if rpc_name == "ServerStopWeaponFire" {
            Some(R::StopWeaponFire { player, alt: false })
        } else if rpc_name == "ServerStopWeaponAltFire" {
            Some(R::StopWeaponFire { player, alt: true })
        } else if rpc_name == "ServerToggleAccessory" {
            Some(R::ToggleAccessory { player })
        } else if rpc_name == "ServerActivateWeapon" {
            match (arg_bool_at(args, 0), arg_i32_at(args, 1)) {
                (Some(activate), Some(activation_id)) => {
                    Some(R::ActivateWeapon { player, activate, activation_id })
                }
                _ => {
                    reject = Some("ActivateWeapon missing bActivate/ActivationID".into());
                    None
                }
            }
        } else if rpc_name == "ServerCancelActivation" {
            Some(R::CancelActivation { player })
        } else if rpc_name == "ServerSwitchAmmoType" {
            Some(R::SwitchAmmoType { player })
        } else if rpc_name == "ServerSetTargeting" {
            match arg_bool_at(args, 0) {
                Some(targeting) => Some(R::SetTargeting { player, targeting }),
                None => {
                    reject = Some("SetTargeting missing bNewTargeting".into());
                    None
                }
            }
        } else if rpc_name == "ServerSetPullString" {
            match arg_bool_at(args, 0) {
                Some(pulling) => Some(R::SetPullString { player, pulling }),
                None => {
                    reject = Some("SetPullString missing bIsPulling".into());
                    None
                }
            }
        } else if rpc_name == "ServerSetCharging" {
            match arg_f64_at(args, 0) {
                Some(start_time) => Some(R::SetCharging { player, start_time }),
                None => {
                    reject = Some("SetCharging missing StartTime".into());
                    None
                }
            }
        } else if rpc_name == "ServerDetonateExplosives" {
            Some(R::DetonateExplosives { player })
        } else if rpc_name == "ServerRequestToggleWeapon" {
            Some(R::RequestToggleWeapon { player })
        } else if rpc_name == "ServerGiveDefaultWeapon" {
            Some(R::GiveDefaultWeapon { player })
        } else if rpc_name == "ServerClearSwitchingWeapon" {
            Some(R::ClearSwitchingWeapon {
                player,
                only_if_default: arg_bool_at(args, 0).unwrap_or(false),
                client_request_next: arg_bool_at(args, 1).unwrap_or(false),
            })
        } else if rpc_name == "ServerBeginShootFX" {
            Some(R::BeginShootFX { player })
        } else if rpc_name == "ServerTickShootFX" {
            Some(R::TickShootFX { player })
        } else if rpc_name == "ServerStopShootFX" {
            Some(R::StopShootFX { player })
        } else if rpc_name == "ServerStartReload" {
            let reserve = self
                .loaded_class_reserve(connection_id, player)
                .or_else(|| {
                    self.inventories
                        .get(&connection_id)
                        .map(|inv| {
                            inv.inv
                                .items
                                .iter()
                                .filter(|i| {
                                    crate::cdo_compiler::name_has_exact_token(&i.class_name, "ammo")
                                        || crate::cdo_compiler::name_has_exact_token(&i.class_name, "primalitemammo")
                                })
                                .map(|i| i.quantity)
                                .sum::<u32>()
                        })
                        .filter(|q| *q > 0)
                })
                .or_else(|| self.combat.players.get(&player).map(|s| s.reserve_ammo))
                .unwrap_or(0);
            Some(R::Reload { player, reserve_ammo: reserve })
        } else if rpc_name == "ServerNotifyShot" {
            match (arg_array_len_at(args, 0), arg_array_len_at(args, 1)) {
                (Some(impacts), Some(dirs)) => Some(R::NotifyShot {
                    player,
                    impacts: impacts as u32,
                    shoot_dirs: dirs as u32,
                }),
                _ => {
                    reject = Some("NotifyShot missing Impacts/ShootDirs".into());
                    None
                }
            }
        } else {
            None
        };
        if let Some(reason) = reject {
            self.note_rejection(connection_id, rpc_name, &reason);
            let evs = vec![crate::rpc_combat::CombatClientEvent::FireRejected {
                player,
                reason,
            }];
            return self.push_combat_family_events(connection_id, evs);
        }
        let Some(r) = rpc else {
            return self.reject_family_rpc(connection_id, rpc_name, "no combat family op for this RPC");
        };
        let evs = self.combat.dispatch(r, now);
        self.push_combat_family_events(connection_id, evs)
    }

    /// Family 2 (`rpc_dinos_cluster.rs`): mounted dino combat/flight/attack/taming.
    pub(super) fn handle_dino_family_rpc(
        &mut self,
        connection_id: u32,
        rpc_name: &str,
        args: &[PropValue],
        now: f64,
    ) -> u64 {
        use crate::rpc_dinos_cluster::DinoClusterRequest as R;
        let player_id = u64::from(connection_id.max(1));
        let tribe_id = self.tribe_id_of(player_id);
        let family_dino = self.dino_for_player(connection_id);
        let mut reject: Option<String> = None;
        let req: Option<R> = if rpc_name == "ServerRequestAttack" {
            match (arg_i32_at(args, 0), family_dino) {
                (Some(attack_index), Some(dino_id)) => {
                    Some(R::DinoAttack { player_id, dino_id, attack_index })
                }
                (None, _) => {
                    reject = Some("RequestAttack missing AttackIndex".into());
                    None
                }
                (_, None) => {
                    reject = Some("RequestAttack: no mounted/owned dino".into());
                    None
                }
            }
        } else if rpc_name == "ServerToClientsPlayAttackAnimation" {
            match (
                arg_byte_at(args, 0),
                arg_byte_at(args, 1),
                arg_f32_at(args, 2),
                family_dino,
            ) {
                (Some(info), Some(anim), Some(rate), Some(dino_id)) => Some(R::PlayAttackAnimation {
                    player_id,
                    dino_id,
                    attack_info_index: info,
                    animation_index: anim,
                    play_rate: rate,
                }),
                _ => {
                    reject = Some("ToClientsPlayAttackAnimation missing indices/rate or dino".into());
                    None
                }
            }
        } else if rpc_name == "ServerUpdateAttackTargets" {
            let target_id = self
                .dino_id_of_guid_at(args, 0)
                .or_else(|| self.combat_target_id_of_guid_at(args, 0));
            let location = if args.len() > 1 {
                match arg_vec3_at(args, 1) {
                    Some(v) => Some(v),
                    None => {
                        reject = Some("UpdateAttackTargets invalid AttackLocation".into());
                        None
                    }
                }
            } else {
                None
            };
            if reject.is_some() {
                None
            } else {
                match family_dino {
                    Some(dino_id) => Some(R::UpdateAttackTargets {
                        player_id,
                        dino_id,
                        target_id,
                        location,
                    }),
                    None => {
                        reject = Some("UpdateAttackTargets: no mounted/owned dino".into());
                        None
                    }
                }
            }
        } else if rpc_name == "ServerDinoOrder" {
            let dino_id = self.dino_id_of_guid_at(args, 0).or(family_dino);
            let target_id = self
                .dino_id_of_guid_at(args, 2)
                .or_else(|| self.combat_target_id_of_guid_at(args, 2));
            match (dino_id, arg_byte_at(args, 1)) {
                (Some(dino_id), Some(order_type)) => Some(R::DinoOrder {
                    player_id,
                    tribe_id,
                    dino_id,
                    order_type,
                    target_id,
                }),
                (None, _) => {
                    reject = Some("DinoOrder aDino guid unresolved".into());
                    None
                }
                (_, None) => {
                    reject = Some("DinoOrder missing OrderType Byte".into());
                    None
                }
            }
        } else if rpc_name == "ServerRequestToggleFlight" {
            family_dino.map(|dino_id| R::ToggleFlight { player_id, dino_id })
        } else if rpc_name == "ServerInterruptLanding" {
            family_dino.map(|dino_id| R::InterruptLanding { player_id, dino_id })
        } else if rpc_name == "ServerFinishedLanding" {
            family_dino.map(|dino_id| R::FinishedLanding { player_id, dino_id })
        } else if rpc_name == "ServerRequestWaterSurfaceJump" {
            family_dino.map(|dino_id| R::WaterSurfaceJump { player_id, dino_id })
        } else if rpc_name == "ServerTryPoop" {
            family_dino.map(|dino_id| R::TryPoop { player_id, dino_id, now })
        } else if rpc_name == "ServerToggleCharging" {
            family_dino.map(|dino_id| R::ToggleDinoCharging { player_id, dino_id })
        } else if rpc_name == "ServerRequestBraking" {
            match (arg_bool_at(args, 0), family_dino) {
                (Some(wants_to_brake), Some(dino_id)) => {
                    Some(R::RequestBraking { player_id, dino_id, wants_to_brake })
                }
                _ => {
                    reject = Some("RequestBraking missing bWantsToBrake or dino".into());
                    None
                }
            }
        } else if rpc_name == "ServerLaunchMountedDino" {
            family_dino.map(|dino_id| R::LaunchMountedDino { player_id, dino_id })
        } else if rpc_name == "ServerPrepareMountedDinoForLaunch" {
            match (arg_vec3_at(args, 0), arg_vec3_at(args, 1), family_dino) {
                (Some(view_loc), Some(view_dir), Some(dino_id)) => {
                    Some(R::PrepareMountedDinoForLaunch {
                        player_id,
                        dino_id,
                        view_loc,
                        view_dir,
                    })
                }
                _ => {
                    reject = Some("PrepareMountedDinoForLaunch missing view vectors or dino".into());
                    None
                }
            }
        } else if rpc_name == "ServerRemovePassenger" {
            family_dino.map(|dino_id| R::RemovePassenger { player_id, dino_id })
        } else if rpc_name == "ServerSetRiderMountedWeaponRotation" {
            match (arg_vec3_at(args, 0), family_dino) {
                (Some(rotation), Some(dino_id)) => {
                    Some(R::SetRiderMountedWeaponRotation { player_id, dino_id, rotation })
                }
                _ => {
                    reject = Some("SetRiderMountedWeaponRotation missing InVal Rotator or dino".into());
                    None
                }
            }
        } else if rpc_name == "ServerRequestDinoCharStats" {
            let dino_id = self.dino_id_of_guid_at(args, 0).or(family_dino);
            match dino_id {
                Some(dino_id) => Some(R::RequestDinoCharStats { player_id, dino_id }),
                None => {
                    reject = Some("RequestDinoCharStats theDinoChar guid unresolved".into());
                    None
                }
            }
        } else if rpc_name == "ServerRequestDinoAncestors" {
            let dino_id = self.dino_id_of_guid_at(args, 0).or(family_dino);
            match dino_id {
                Some(dino_id) => Some(R::RequestDinoAncestors { player_id, dino_id }),
                None => {
                    reject = Some("RequestDinoAncestors ForDino guid unresolved".into());
                    None
                }
            }
        } else if rpc_name == "ServerRequestTamingInfoList" {
            Some(R::RequestTamingInfoList { player_id })
        } else if rpc_name == "ServerRequestRemoveDinoFromTamingListByID" {
            match (arg_u32_at(args, 0), arg_i32_at(args, 1)) {
                (Some(id1), Some(id2)) if id2 >= 0 => Some(R::RemoveDinoFromTamingListByID {
                    player_id,
                    id1,
                    id2: id2 as u32,
                }),
                _ => {
                    reject = Some("RequestRemoveDinoFromTamingListByID missing InID1/InID2".into());
                    None
                }
            }
        } else if rpc_name == "ServerCaptureDermis" {
            match self.dino_id_of_guid_at(args, 0) {
                Some(dino_id) => Some(R::CaptureDermis { player_id, dino_id }),
                None => {
                    reject = Some("CaptureDermis Target guid unresolved to live dino".into());
                    None
                }
            }
        } else if rpc_name == "ServerRequestDrag" {
            family_dino.map(|dino_id| R::RequestDrag { player_id, dino_id })
        } else if rpc_name == "ServerClearRider" {
            match family_dino {
                Some(dino_id) => Some(R::ClearRider {
                    player_id,
                    dino_id,
                    override_unboard_dir: arg_i32_at(args, 0).unwrap_or(0),
                }),
                None => {
                    reject = Some("ClearRider: no mounted/owned dino".into());
                    None
                }
            }
        } else {
            None
        };
        if let Some(reason) = reject {
            self.note_rejection(connection_id, rpc_name, &reason);
            let evs = vec![crate::rpc_dinos_cluster::DinoClusterClientEvent::Rejected { reason }];
            return self.push_dino_family_events(connection_id, evs);
        }
        let Some(req) = req else {
            return self.reject_family_rpc(connection_id, rpc_name, "no dino family op for this RPC");
        };
        let evs = self.dinos.handle(req);
        let mut n = self.push_dino_family_events(connection_id, evs);
        if matches!(
            rpc_name,
            "ServerRequestDinoCharStats"
                | "ServerRequestDinoAncestors"
                | "ServerRequestTamingInfoList"
                | "ServerRequestRemoveDinoFromTamingListByID"
        ) {
            let text = format!(
                "ClientMessage:{rpc_name}:taming_list={:?}",
                self.dinos.taming_list
            );
            self.outbound.push_back((
                connection_id,
                crate::live_world_sync::OutboundClientEvent::BpNotification(text),
            ));
            n += 1;
        }
        n
    }

    /// Family 3 (`rpc_inventory.rs`): exact-name inventory/gear/fuel/container
    /// contract dispatch. Remote-container ops require a resolvable live container.
    pub(super) fn handle_inventory_family_rpc(
        &mut self,
        connection_id: u32,
        rpc_name: &str,
        args: &[PropValue],
        _now: f64,
    ) -> u64 {
        use crate::rpc_inventory::InventoryServerRpc as R;
        let player = u64::from(connection_id.max(1));
        let mut reject: Option<String> = None;
        let mut need_remote = false;
        let rpc: Option<R> = if rpc_name == "ServerRequestInventorySwapItems" {
            need_remote = true;
            match (arg_item_id_at(args, 1), arg_item_id_at(args, 2)) {
                (Some(item1), Some(item2)) => Some(R::SwapItems { item1, item2 }),
                _ => {
                    reject = Some("RequestInventorySwapItems missing ItemID1/ItemID2".into());
                    None
                }
            }
        } else if rpc_name == "ServerRequestRemoveWeaponAccessoryOnly" {
            need_remote = true;
            match arg_item_id_at(args, 1) {
                Some(item_id) => Some(R::RemoveWeaponAccessoryOnly { item_id }),
                None => {
                    reject = Some("RequestRemoveWeaponAccessoryOnly missing ItemId".into());
                    None
                }
            }
        } else if rpc_name == "ServerRequestRemoveWeaponClipAmmo" {
            need_remote = true;
            match arg_item_id_at(args, 1) {
                Some(item_id) => Some(R::RemoveWeaponClipAmmo { item_id }),
                None => {
                    reject = Some("RequestRemoveWeaponClipAmmo missing ItemId".into());
                    None
                }
            }
        } else if rpc_name == "ServerRequestForceInventoryRefresh" {
            Some(R::ForceInventoryRefresh)
        } else if rpc_name == "ServerRequestConsumeFuel" {
            Some(R::ConsumeFuel { give_item: arg_bool_at(args, 0).unwrap_or(false) })
        } else if rpc_name == "ServerSelectedCustomItemAction" {
            need_remote = true;
            match (arg_item_id_at(args, 1), arg_str_at(args, 2)) {
                (Some(item_id), Some(option)) => Some(R::SelectedCustomItemAction {
                    player,
                    item_id,
                    option,
                }),
                _ => {
                    reject = Some("SelectedCustomItemAction missing ItemId/SelectedOption".into());
                    None
                }
            }
        } else if rpc_name == "ServerSetDefaultItemSlotClass" {
            match (
                arg_i32_at(args, 0),
                arg_class_name_at(args, 1),
                arg_bool_at(args, 2),
            ) {
                (Some(slot), Some(class_name), Some(is_engram)) => {
                    Some(R::SetDefaultItemSlotClass { player, slot, class_name, is_engram })
                }
                _ => {
                    reject = Some("SetDefaultItemSlotClass missing slotNum/ItemClass/bIsEngram".into());
                    None
                }
            }
        } else if rpc_name == "ServerSetColorizeRegion" {
            match (arg_i32_at(args, 0), arg_bool_at(args, 1)) {
                (Some(region_index), Some(enabled)) => Some(R::SetColorizeRegion {
                    player,
                    region_index,
                    enabled,
                }),
                _ => {
                    reject = Some("SetColorizeRegion missing RegionIndex/bEnabled".into());
                    None
                }
            }
        } else if rpc_name == "ServerSetItemBalloonLocation" {
            let loc = args.get(1).and_then(|v| match v {
                PropValue::Struct(fields) if fields.len() >= 3 => {
                    let n = |x: &PropValue| match x {
                        PropValue::Float(f) => Some(*f),
                        PropValue::Double(f) => Some(*f as f32),
                        _ => None,
                    };
                    Some([n(&fields[0])?, n(&fields[1])?, n(&fields[2])?])
                }
                _ => arg_vec3_at(args, 1),
            });
            Some(R::SetItemBalloonLocation {
                player,
                location: loc,
                marker: arg_str_at(args, 0).unwrap_or_default(),
            })
        } else if rpc_name == "ServerAddItemFromArkInventory" {
            need_remote = true;
            match (arg_item_id_at(args, 1), arg_i32_at(args, 2)) {
                (Some(item_id), Some(quantity)) => {
                    Some(R::AddItemFromArkInventory { item_id, quantity })
                }
                _ => {
                    reject = Some("AddItemFromArkInventory missing ItemId/RequestedQuantity".into());
                    None
                }
            }
        } else if rpc_name == "ServerAddItemToArkInventory" {
            need_remote = true;
            match (arg_item_id_at(args, 1), arg_i32_at(args, 2)) {
                (Some(item_id), Some(quantity)) => {
                    Some(R::AddItemToArkInventory { item_id, quantity })
                }
                _ => {
                    reject = Some("AddItemToArkInventory missing ItemId/RequestedQuantity".into());
                    None
                }
            }
        } else if rpc_name == "ServerLoadArkInventoryItems"
            || rpc_name == "ServerAsyncLoadArkInventoryItems"
        {
            match arg_array_len_at(args, 0) {
                Some(count) => {
                    let final_batch = arg_bool_at(args, 1).unwrap_or(true);
                    Some(if rpc_name == "ServerLoadArkInventoryItems" {
                        R::LoadArkInventoryItems { count, final_batch }
                    } else {
                        R::AsyncLoadArkInventoryItems { count, final_batch }
                    })
                }
                None => {
                    reject = Some(format!("{rpc_name} missing ArkInventoryItems array"));
                    None
                }
            }
        } else if rpc_name == "ServerRemovePawnItem" {
            match arg_item_id_at(args, 0) {
                Some(item_id) => Some(R::UnequipItem { item_id }),
                None => {
                    reject = Some("RemovePawnItem missing ItemId".into());
                    None
                }
            }
        } else if rpc_name == "ServerCheckDrinkingWater" {
            self.inventory.record_water_check();
            self.outbound.push_back((
                connection_id,
                crate::live_world_sync::OutboundClientEvent::BpNotification(format!(
                    "ClientMessage:ServerCheckDrinkingWater:checks={}",
                    self.inventory.water_checks
                )),
            ));
            return 1;
        } else {
            None
        };
        if let Some(reason) = reject {
            return self.reject_family_rpc(connection_id, rpc_name, &reason);
        }
        let Some(r) = rpc else {
            return self.reject_family_rpc(connection_id, rpc_name, "no inventory family op for this RPC");
        };
        let remote_oid = if need_remote {
            match self.remote_oid_at(connection_id, args, 0) {
                Some(oid) => Some(oid),
                None => {
                    return self.reject_family_rpc(
                        connection_id,
                        rpc_name,
                        "no resolvable live remote container inventory",
                    );
                }
            }
        } else {
            None
        };
        let result = {
            let LiveDispatchers { inventory, inventories, container_inventories, .. } = self;
            let inv = inventories.entry(connection_id).or_insert_with(|| {
                ark_gameplay::inventory_ops::FullInventory::new(
                    120,
                    300.0,
                    ark_gameplay::inventory::ContainerSpoilPreset::PlayerOrGround,
                )
            });
            let remote = remote_oid.and_then(|oid| container_inventories.get_mut(&oid));
            inventory.dispatch(inv, remote, &r)
        };
        match result {
            Ok(evs) => {
                let n = evs.len() as u64;
                for e in evs {
                    self.outbound.push_back((
                        connection_id,
                        crate::live_world_sync::OutboundClientEvent::Inventory(e),
                    ));
                }
                if n == 0 {
                    self.outbound.push_back((
                        connection_id,
                        crate::live_world_sync::OutboundClientEvent::BpNotification(format!(
                            "ClientMessage:{rpc_name}:ok"
                        )),
                    ));
                    1
                } else {
                    n
                }
            }
            Err(e) => self.reject_family_rpc(connection_id, rpc_name, &format!("{e:?}")),
        }
    }

    /// Family 4 (`rpc_structures.rs`): placement verification, floor lists, bed
    /// fast-travel, sign edit text, seating, ladders and place-structure requests.
    pub(super) fn handle_structure_family_rpc(
        &mut self,
        connection_id: u32,
        rpc_name: &str,
        args: &[PropValue],
        now: f64,
    ) -> u64 {
        use crate::rpc_structures::StructureServerRpc as R;
        let pid = u64::from(connection_id.max(1)) as ark_gameplay::structures::PlayerId;
        let mut reject: Option<String> = None;
        let r: Option<R> = if rpc_name == "ServerVerifyStructurePlacementItemData" {
            match arg_item_id_at(args, 0) {
                Some(item_id) => Some(R::VerifyStructurePlacementItemData { player_id: pid, item_id }),
                None => {
                    reject = Some("VerifyStructurePlacementItemData missing PlaceUsingItemID".into());
                    None
                }
            }
        } else if rpc_name == "ServerRequestStructuresPlacedOnFloor" {
            let requested_count = arg_array_len_at(args, 0).unwrap_or(0) as u32;
            Some(R::RequestStructuresPlacedOnFloor { player_id: pid, requested_count })
        } else if rpc_name == "ServerRequestFastTravelToPoint" {
            let pid = self.survivor_ids.get(&connection_id).copied().unwrap_or(pid);
            match (arg_i32_at(args, 0), arg_i32_at(args, 1)) {
                (Some(from), Some(to)) if from >= 0 && to >= 0 => {
                    let player_team = self
                        .tribes
                        .tribe_of(pid)
                        .map(|t| t.max(0))
                        .unwrap_or(0);
                    Some(R::RequestFastTravelToPoint {
                        player_id: pid,
                        player_team,
                        from_spawn_point: from,
                        to_spawn_point: to,
                        at_time: now,
                    })
                }
                _ => {
                    reject = Some("RequestFastTravelToPoint missing fromSpawnPointID/SpawnPointID".into());
                    None
                }
            }
        } else if rpc_name == "ServerNotifyEditText" {
            let text = arg_str_at(args, 0);
            let extra1 = arg_u32_at(args, 3).unwrap_or(0);
            let extra2 = arg_u32_at(args, 4).unwrap_or(0);
            let structure_id = self.structure_id_of_guid_at(args, 5).or_else(|| {
                let raw = extra1;
                self.structure_world
                    .structures
                    .contains_key(&raw)
                    .then_some(raw)
            });
            match text {
                Some(text) => Some(R::NotifyEditText {
                    player_id: pid,
                    structure_id,
                    extra_id1: extra1,
                    extra_id2: extra2,
                    text,
                }),
                None => {
                    reject = Some("NotifyEditText missing TextToUse Str".into());
                    None
                }
            }
        } else if rpc_name == "ServerSeatingStructureAction" {
            match arg_byte_at(args, 0) {
                Some(action) => Some(R::SeatingStructureAction { player_id: pid, action }),
                None => {
                    reject = Some("SeatingStructureAction missing ActionNumber".into());
                    None
                }
            }
        } else if rpc_name == "ServerReleaseSeatingStructure" {
            Some(R::ReleaseSeatingStructure { player_id: pid })
        } else if rpc_name == "ServerNetEndClimbingLadder" {
            match (arg_vec3_at(args, 1), arg_f32_at(args, 2)) {
                (Some(loc), Some(right_dir)) => Some(R::NetEndClimbingLadder {
                    player_id: pid,
                    climb_over: arg_bool_at(args, 0).unwrap_or(false),
                    climb_over_loc: loc,
                    right_dir,
                }),
                _ => {
                    reject = Some("NetEndClimbingLadder missing ClimbOverLoc/RightDir".into());
                    None
                }
            }
        } else if rpc_name == "ServerReleaseClimbingAnchor" {
            match arg_vec3_at(args, 1) {
                Some(anchor_normal) => Some(R::ReleaseClimbingAnchor {
                    player_id: pid,
                    is_climbing: arg_bool_at(args, 0).unwrap_or(false),
                    anchor_normal,
                    immediate: arg_bool_at(args, 2).unwrap_or(false),
                }),
                None => {
                    reject = Some("ReleaseClimbingAnchor missing AnchorNormal".into());
                    None
                }
            }
        } else if rpc_name == "ServerRequestClimbMove" {
            match (arg_byte_at(args, 0), arg_vec3_at(args, 1)) {
                (Some(climbing_mode), Some(move_location)) => Some(R::RequestClimbMove {
                    player_id: pid,
                    climbing_mode,
                    move_location,
                    immediate: arg_bool_at(args, 2).unwrap_or(false),
                }),
                _ => {
                    reject = Some("RequestClimbMove missing ClimbingMode/MoveLocation".into());
                    None
                }
            }
        } else if rpc_name == "ServerPerformTurn" {
            match arg_bool_at(args, 0) {
                Some(turn_left) => Some(R::PerformTurn { player_id: pid, turn_left }),
                None => {
                    reject = Some("PerformTurn missing bTurnLeft".into());
                    None
                }
            }
        } else if rpc_name == "ServerSetClimbingLeftArm" {
            match arg_bool_at(args, 0) {
                Some(left_arm) => Some(R::SetClimbingLeftArm { player_id: pid, left_arm }),
                None => {
                    reject = Some("SetClimbingLeftArm missing bLeftArm".into());
                    None
                }
            }
        } else if rpc_name == "ServerRequestPlaceStructure" {
            match (
                arg_vec3_at(args, 1),
                arg_vec3_at(args, 2),
                arg_item_id_at(args, 8),
            ) {
                (Some(loc), Some(rot), Some(item_id)) => Some(R::RequestPlaceStructure {
                    player_id: pid,
                    structure_index: arg_i32_at(args, 0).unwrap_or(0),
                    build_location: loc,
                    build_rotation: rot,
                    item_id,
                    snapped: arg_bool_at(args, 9).unwrap_or(false),
                }),
                _ => {
                    reject = Some("RequestPlaceStructure missing BuildLocation/Rotation/PlaceUsingItemID".into());
                    None
                }
            }
        } else {
            None
        };
        if let Some(reason) = reject {
            return self.reject_family_rpc(connection_id, rpc_name, &reason);
        }
        let Some(r) = r else {
            return self.reject_family_rpc(connection_id, rpc_name, "no structure family op for this RPC");
        };
        let evs = self.structures.handle(r, &self.tribes, &mut self.structure_world, now);
        let mut n = self.push_structure_family_events(connection_id, evs);
        if n == 0 {
            self.outbound.push_back((
                connection_id,
                crate::live_world_sync::OutboundClientEvent::BpNotification(format!(
                    "ClientMessage:{rpc_name}:ok"
                )),
            ));
            n = 1;
        }
        n
    }

    /// Family 5 Other-category RPCs: player core, admin, spectator, vehicle/ping/voice.
    pub(super) fn handle_social_other_rpc(
        &mut self,
        connection_id: u32,
        rpc_name: &str,
        args: &[PropValue],
        _now: f64,
    ) -> u64 {
        use crate::rpc_tribe_social::TribeSocialRequest as R;
        let player = u64::from(connection_id.max(1));
        let mut reject: Option<String> = None;
        let req: Option<R> = if rpc_name == "ServerRestartPlayer" {
            Some(R::RestartPlayer { player })
        } else if rpc_name == "ServerChangeName" {
            match arg_str_at(args, 0) {
                Some(name) => Some(R::ChangeName { player, name }),
                None => {
                    reject = Some("ChangeName missing S Str".into());
                    None
                }
            }
        } else if rpc_name == "ServerCheckUnfreeze" {
            Some(R::CheckUnfreeze { player })
        } else if rpc_name == "ServerJumpOutOfWater" {
            match (arg_vec3_at(args, 0), arg_byte_at(args, 1)) {
                (Some(location), Some(movement_mode)) => {
                    Some(R::JumpOutOfWater { player, location, movement_mode })
                }
                _ => {
                    reject = Some("JumpOutOfWater missing InLocation/InMovementMode".into());
                    None
                }
            }
        } else if rpc_name == "ServerGetOriginalHairColor" {
            Some(R::GetOriginalHairColor { player })
        } else if rpc_name == "ServerUnlockPerMapExplorerNote" {
            match arg_i32_at(args, 0) {
                Some(explorer_note_index) => Some(R::UnlockPerMapExplorerNote {
                    player,
                    explorer_note_index,
                    avoid_buff: arg_bool_at(args, 1).unwrap_or(false),
                }),
                None => {
                    reject = Some("UnlockPerMapExplorerNote missing ExplorerNoteIndex".into());
                    None
                }
            }
        } else if rpc_name == "ServerSendDirectMessage" {
            match (arg_str_at(args, 0), arg_str_at(args, 1)) {
                (Some(target_steam_id), Some(message)) => {
                    Some(R::SendDirectMessage { player, target_steam_id, message })
                }
                _ => {
                    reject = Some("SendDirectMessage missing PlayerSteamID/Message".into());
                    None
                }
            }
        } else if rpc_name == "ServerListPlayers" {
            Some(R::ListPlayers { player })
        } else if rpc_name == "ServerKickPlayer" {
            match (arg_str_at(args, 0), arg_str_at(args, 1)) {
                (Some(steam_name), Some(steam_id)) => {
                    Some(R::KickPlayer { player, steam_name, steam_id })
                }
                _ => {
                    reject = Some("KickPlayer missing PlayerSteamName/PlayerSteamID".into());
                    None
                }
            }
        } else if rpc_name == "ServerBanPlayer" {
            match (arg_str_at(args, 0), arg_str_at(args, 1)) {
                (Some(steam_name), Some(steam_id)) => {
                    Some(R::BanPlayer { player, steam_name, steam_id })
                }
                _ => {
                    reject = Some("BanPlayer missing PlayerSteamName/PlayerSteamID".into());
                    None
                }
            }
        } else if rpc_name == "ServerUnbanPlayer" {
            match (arg_str_at(args, 0), arg_str_at(args, 1)) {
                (Some(steam_name), Some(steam_id)) => {
                    Some(R::UnbanPlayer { player, steam_name, steam_id })
                }
                _ => {
                    reject = Some("UnbanPlayer missing PlayerSteamName/PlayerSteamID".into());
                    None
                }
            }
        } else if rpc_name == "ServerAllowPlayerToJoinNoCheck" {
            match arg_str_at(args, 0) {
                Some(player_id) => Some(R::AllowPlayerToJoinNoCheck { player, player_id }),
                None => {
                    reject = Some("AllowPlayerToJoinNoCheck missing PlayerId".into());
                    None
                }
            }
        } else if rpc_name == "ServerDisallowPlayerToJoinNoCheck" {
            match arg_str_at(args, 0) {
                Some(player_id) => Some(R::DisallowPlayerToJoinNoCheck { player, player_id }),
                None => {
                    reject = Some("DisallowPlayerToJoinNoCheck missing PlayerId".into());
                    None
                }
            }
        } else if rpc_name == "ServerGetAllPlayerNamesAndLocations" {
            Some(R::GetAllPlayerNamesAndLocations { player })
        } else if rpc_name == "ServerGetAlivePlayerConnectedData" {
            Some(R::GetAlivePlayerConnectedData { player })
        } else if rpc_name == "ServerGetPlayerConnectedData" {
            Some(R::GetPlayerConnectedData { player })
        } else if rpc_name == "ServerGetServerOptions" {
            Some(R::GetServerOptions { player })
        } else if rpc_name == "ServerGetPlayerBannedData" {
            Some(R::GetPlayerBannedData { player })
        } else if rpc_name == "ServerGetPlayerWhiteListedData" {
            Some(R::GetPlayerWhiteListedData { player })
        } else if rpc_name == "ServerStopSpectating" {
            Some(R::StopSpectating { player })
        } else if rpc_name == "ServerCycleSpectator" {
            match arg_bool_at(args, 0) {
                Some(next) => Some(R::CycleSpectator { player, next }),
                None => {
                    reject = Some("CycleSpectator missing bNext".into());
                    None
                }
            }
        } else if rpc_name == "ServerSpectateToPlayerByID" {
            match arg_u64_at(args, 0) {
                Some(target_player_id) => {
                    Some(R::SpectateToPlayerByID { player, target_player_id })
                }
                None => {
                    reject = Some("SpectateToPlayerByID missing PlayerId".into());
                    None
                }
            }
        } else if rpc_name == "ServerSetSpectatorLocation" {
            match arg_vec3_at(args, 0) {
                Some(new_loc) => Some(R::SetSpectatorLocation { player, new_loc }),
                None => {
                    reject = Some("SetSpectatorLocation missing NewLoc vector".into());
                    None
                }
            }
        } else if rpc_name == "ServerRecieveSpectatorLocationAndRotation" {
            match (arg_vec3_at(args, 0), arg_vec3_at(args, 1)) {
                (Some(location), Some(rotation)) => {
                    Some(R::ReceiveSpectatorLocationAndRotation { player, location, rotation })
                }
                _ => {
                    reject = Some("RecieveSpectatorLocationAndRotation missing location/rotation".into());
                    None
                }
            }
        } else if rpc_name == "ServerViewNextPlayer" {
            Some(R::ViewNextPlayer { player })
        } else if rpc_name == "ServerViewPrevPlayer" {
            Some(R::ViewPrevPlayer { player })
        } else if rpc_name == "ServerViewSelf" {
            Some(R::ViewSelf { player })
        } else if rpc_name == "ServerCamera" {
            match arg_str_at(args, 0) {
                Some(mode) => Some(R::SetCamera { player, mode }),
                None => {
                    reject = Some("ServerCamera missing NewMode Name".into());
                    None
                }
            }
        } else if rpc_name == "ServerVerifyViewTarget" {
            Some(R::VerifyViewTarget { player })
        } else if rpc_name == "ServerCheckClientPossession" {
            Some(R::CheckClientPossession { player })
        } else if rpc_name == "ServerUpdateState" {
            match (
                arg_f32_at(args, 0),
                arg_f32_at(args, 1),
                arg_f32_at(args, 2),
                arg_f32_at(args, 3),
                arg_i32_at(args, 4),
            ) {
                (Some(steering), Some(throttle), Some(brake), Some(handbrake), Some(gear)) => {
                    Some(R::UpdateVehicleState { player, steering, throttle, brake, handbrake, gear })
                }
                _ => {
                    reject = Some("UpdateState missing steering/throttle/brake/handbrake/gear".into());
                    None
                }
            }
        } else if rpc_name == "ServerUpdateLevelVisibility" {
            match (arg_str_at(args, 0), arg_bool_at(args, 1)) {
                (Some(package_name), Some(is_visible)) => {
                    Some(R::UpdateLevelVisibility { player, package_name, is_visible })
                }
                _ => {
                    reject = Some("UpdateLevelVisibility missing PackageName/bIsVisible".into());
                    None
                }
            }
        } else if rpc_name == "ServerPause" {
            Some(R::Pause { player })
        } else if rpc_name == "Server_Ping" {
            match arg_summary_at(args, 0) {
                Some(ping_data) => Some(R::Ping { player, ping_data }),
                None => {
                    reject = Some("Server_Ping missing WithPingData struct".into());
                    None
                }
            }
        } else if rpc_name == "Server_RespondToPing" {
            match arg_summary_at(args, 0) {
                Some(ping_data) => Some(R::RespondToPing { player, ping_data }),
                None => {
                    reject = Some("Server_RespondToPing missing RespondToPingData struct".into());
                    None
                }
            }
        } else if rpc_name == "ServerMutePlayer" {
            match arg_netid_string_at(args, 0) {
                Some(target_id) => Some(R::MutePlayer { player, target_id }),
                None => {
                    reject = Some("MutePlayer missing PlayerId struct".into());
                    None
                }
            }
        } else if rpc_name == "ServerUnmutePlayer" {
            match arg_netid_string_at(args, 0) {
                Some(target_id) => Some(R::UnmutePlayer { player, target_id }),
                None => {
                    reject = Some("UnmutePlayer missing PlayerId struct".into());
                    None
                }
            }
        } else if rpc_name == "ServerSetIsVoiceActive" {
            match arg_bool_at(args, 0) {
                Some(is_active) => Some(R::SetIsVoiceActive { player, is_active }),
                None => {
                    reject = Some("SetIsVoiceActive missing IsActive Bool".into());
                    None
                }
            }
        } else if rpc_name == "ServerUpdateCurrentVoiceModeAsUInt32" {
            match arg_u32_at(args, 0) {
                Some(new_value) => Some(R::UpdateCurrentVoiceMode { player, new_value }),
                None => {
                    reject = Some("UpdateCurrentVoiceModeAsUInt32 missing newValue".into());
                    None
                }
            }
        } else {
            None
        };
        if let Some(reason) = reject {
            return self.reject_family_rpc(connection_id, rpc_name, &reason);
        }
        let Some(req) = req else {
            return self.reject_family_rpc(connection_id, rpc_name, "no social family op for this RPC");
        };
        self.dispatch_tribe_social_request(connection_id, player, req, None, _now)
    }

    pub(super) fn dispatch_tribe_social_request(
        &mut self,
        connection_id: u32,
        _player: u64,
        req: crate::rpc_tribe_social::TribeSocialRequest,
        reject: Option<String>,
        _now: f64,
    ) -> u64 {
        if let Some(reason) = reject {
            self.note_rejection(connection_id, "tribe_social", &reason);
            self.outbound.push_back((
                connection_id,
                crate::live_world_sync::OutboundClientEvent::BpNotification(format!(
                    "ClientMessage:{reason}"
                )),
            ));
            self.events_emitted += 1;
            return 1;
        }
        let evs = self.tribe_social.handle(req, &mut self.tribes);
        self.queue_tribe_social_events(connection_id, evs)
    }

    pub(super) fn queue_tribe_social_events(
        &mut self,
        connection_id: u32,
        evs: Vec<crate::rpc_tribe_social::TribeSocialClientEvent>,
    ) -> u64 {
        use crate::rpc_tribe_social::TribeSocialClientEvent as E;
        let n = evs.len() as u64;
        for e in &evs {
            let text = match e {
                E::TribeLogLine { tribe_id, line } => format!("ClientReceiveTribeLog:tribe={tribe_id}:{line}"),
                E::TribeLogStarted { tribe_id } => format!("ClientStartReceivingTribeLog:tribe={tribe_id}"),
                E::TribeLogEnded { tribe_id } => format!("ClientEndReceivingTribeLog:tribe={tribe_id}"),
                E::TribeOnlineList { tribe_id, player_ids } => format!("ClientReceiveMyTribeOnlineList:tribe={tribe_id}:count={}:{player_ids:?}", player_ids.len()),
                E::Motd { message } => format!("ClientGetMessageOfTheDay:{message}"),
                E::AdminAuthenticated { player: p } => format!("ClientMessage:AdminAuthenticated:player={p}"),
                E::AdminPasswordRejected { player: p } => format!("ClientMessage:AdminPasswordRejected:player={p}"),
                E::ServerExecExecuted { command, output, .. } => format!("ClientMessage:ServerExec:{command} -> {output}"),
                E::AllianceInvite { alliance_id, name, from, to } => format!("ClientInviteToAlliance:alliance={alliance_id}:name={name}:from={from}:to={to}"),
                // Stock UE4 `ServerUpdateLevelVisibility` updates server streaming visibility
                // silently without sending a `ClientMessage` back to the client.
                E::LevelVisibilityUpdated { package_name, visible, .. } => {
                    self.outbound.push_back((connection_id, crate::live_world_sync::OutboundClientEvent::LevelVisibility {
                        package: package_name.clone(),
                        visible: *visible,
                    }));
                    continue;
                }
                other => format!("{}:{other:?}", other.client_rpc_name()),
            };
            self.outbound.push_back((connection_id, crate::live_world_sync::OutboundClientEvent::BpNotification(text)));
            if let E::MemberInvited { invitee, .. } = e {
                self.outbound.push_back((*invitee as u32, crate::live_world_sync::OutboundClientEvent::BpNotification(format!("SendTribeInviteData:{e:?}"))));
            }
        }
        self.events_emitted += n;
        n
    }
}

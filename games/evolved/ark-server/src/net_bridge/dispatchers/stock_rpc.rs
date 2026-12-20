use super::*;

impl LiveDispatchers {
    /// Routes one generic stock server RPC into its category dispatcher.
    /// Returns the number of typed client events produced (0 when the dispatcher
    /// legitimately rejects against empty live state — still *handled*, never
    /// an unknown-RPC fallthrough).
    ///
    /// Stage 88.53: every argument is extracted positionally from the
    /// `gen_layouts.rs` param order for the named RPC (cited per branch);
    /// missing/unresolvable args become logged rejections
    /// ([`LiveDispatchers::rejection_log`]) instead of invented zeros, and
    /// remote-inventory ops receive the real resolved `Some(remote)`.
    pub fn handle_stock_rpc(
        &mut self,
        connection_id: u32,
        rpc_name: &str,
        args: &[PropValue],
        now: f64,
    ) -> u64 {
        *self.handled_counts.entry(rpc_name.to_string()).or_default() += 1;
        let player = u64::from(connection_id.max(1));

        // `ServerRequestMySpawnPoints` (ShooterPlayerState: IgnoreBedID Int @0,
        // FilterClass Class @1) classifies as Other; handle it cleanly here:
        // collect the real owned/tribe beds from the live bed table and queue
        // the spawn-point list for this connection.
        if rpc_name == "ServerRequestMySpawnPoints" {
            let player = self.survivor_ids.get(&connection_id).copied().unwrap_or(player);
            let tribe = self.tribes.tribe_of(player as ark_gameplay::structures::PlayerId);
            let ignore = arg_i32_at(args, 0);
            let mut beds: Vec<ark_gameplay::structures::StructureId> = self
                .structures
                .beds
                .iter()
                .filter(|(_, bed)| {
                    bed.owner == player as ark_gameplay::structures::PlayerId
                        || (tribe.is_some() && tribe == Some(bed.team))
                })
                .filter(|(sid, _)| self.structures.spawn_point_id(**sid).is_some_and(|point| {
                    Some(point) != ignore && self.structures.bed_for_spawn_point(point) == Some(**sid)
                }))
                .map(|(sid, _)| *sid)
                .collect();
            beds.sort_unstable();
            self.pending_spawn_point_lists.insert(connection_id, beds.clone());
            self.outbound.push_back((
                connection_id,
                crate::live_world_sync::OutboundClientEvent::BpNotification(format!(
                    "ClientReceiveSpawnPoints:{beds:?}"
                )),
            ));
            self.events_emitted += 1;
            return 1;
        }

        // Stage 88.58/151-A: `ServerRequestDinoOrderGroups` (no wire params) reaches the live
        // dispatchers. One `OrderGroupSet` event triggers `ClientRefreshDinoOrderGroup`,
        // which `DedicatedNetServer::send_client_rpc` expands into stock's 10-group
        // refresh burst (`groupIndex=0..=9`, clean empty data).
        if rpc_name == "ServerRequestDinoOrderGroups" {
            self.outbound.push_back((
                connection_id,
                crate::live_world_sync::OutboundClientEvent::DinoCluster(
                    crate::rpc_dinos_cluster::DinoClusterClientEvent::OrderGroupSet { dino_id: 0, group: 0 },
                ),
            ));
            self.events_emitted += 1;
            return 1;
        }

        // Exact-name pre-dispatch for the ported contract families whose stock
        // names classify into the generic `Other` bucket (never substring-guessed).
        if rpc_name == "ServerFireProjectile"
            || rpc_name == "ServerFireProjectileEx"
            || rpc_name == "ServerHit"
            || rpc_name == "ServerPreFire"
            || rpc_name == "ServerNotifyShotOrigin"
            || rpc_name == "ServerToggleAccessory"
            || rpc_name == "ServerCancelActivation"
            || rpc_name == "ServerSwitchAmmoType"
            || rpc_name == "ServerSetTargeting"
            || rpc_name == "ServerSetPullString"
            || rpc_name == "ServerDetonateExplosives"
            || rpc_name == "ServerBeginShootFX"
            || rpc_name == "ServerTickShootFX"
            || rpc_name == "ServerStopShootFX"
            || rpc_name == "ServerStartReload"
            || rpc_name == "ServerNotifyShot"
        {
            let n = self.handle_combat_family_rpc(connection_id, rpc_name, args, now);
            self.events_emitted += n;
            return n;
        }
        if rpc_name == "ServerToClientsPlayAttackAnimation"
            || rpc_name == "ServerUpdateAttackTargets"
            || rpc_name == "ServerRequestToggleFlight"
            || rpc_name == "ServerInterruptLanding"
            || rpc_name == "ServerFinishedLanding"
            || rpc_name == "ServerRequestWaterSurfaceJump"
            || rpc_name == "ServerTryPoop"
            || rpc_name == "ServerRequestBraking"
            || rpc_name == "ServerCaptureDermis"
            || rpc_name == "ServerRequestDrag"
            || rpc_name == "ServerClearRider"
        {
            let n = self.handle_dino_family_rpc(connection_id, rpc_name, args, now);
            self.events_emitted += n;
            return n;
        }
        if rpc_name == "ServerRemovePawnItem"
            || rpc_name == "ServerRequestConsumeFuel"
            || rpc_name == "ServerSetColorizeRegion"
            || rpc_name == "ServerSetItemBalloonLocation"
            || rpc_name == "ServerCheckDrinkingWater"
        {
            let n = self.handle_inventory_family_rpc(connection_id, rpc_name, args, now);
            self.events_emitted += n;
            return n;
        }
        if rpc_name == "ServerNotifyEditText"
            || rpc_name == "ServerNetEndClimbingLadder"
            || rpc_name == "ServerReleaseClimbingAnchor"
            || rpc_name == "ServerRequestClimbMove"
            || rpc_name == "ServerPerformTurn"
            || rpc_name == "ServerSetClimbingLeftArm"
        {
            let n = self.handle_structure_family_rpc(connection_id, rpc_name, args, now);
            self.events_emitted += n;
            return n;
        }
        if rpc_name == "ServerRestartPlayer"
            || rpc_name == "ServerChangeName"
            || rpc_name == "ServerCheckUnfreeze"
            || rpc_name == "ServerJumpOutOfWater"
            || rpc_name == "ServerGetOriginalHairColor"
            || rpc_name == "ServerUnlockPerMapExplorerNote"
            || rpc_name == "ServerSendDirectMessage"
            || rpc_name == "ServerListPlayers"
            || rpc_name == "ServerKickPlayer"
            || rpc_name == "ServerBanPlayer"
            || rpc_name == "ServerUnbanPlayer"
            || rpc_name == "ServerAllowPlayerToJoinNoCheck"
            || rpc_name == "ServerDisallowPlayerToJoinNoCheck"
            || rpc_name == "ServerGetAllPlayerNamesAndLocations"
            || rpc_name == "ServerGetAlivePlayerConnectedData"
            || rpc_name == "ServerGetPlayerConnectedData"
            || rpc_name == "ServerGetServerOptions"
            || rpc_name == "ServerGetPlayerBannedData"
            || rpc_name == "ServerGetPlayerWhiteListedData"
            || rpc_name == "ServerStopSpectating"
            || rpc_name == "ServerCycleSpectator"
            || rpc_name == "ServerSpectateToPlayerByID"
            || rpc_name == "ServerSetSpectatorLocation"
            || rpc_name == "ServerRecieveSpectatorLocationAndRotation"
            || rpc_name == "ServerViewNextPlayer"
            || rpc_name == "ServerViewPrevPlayer"
            || rpc_name == "ServerViewSelf"
            || rpc_name == "ServerCamera"
            || rpc_name == "ServerVerifyViewTarget"
            || rpc_name == "ServerCheckClientPossession"
            || rpc_name == "ServerUpdateState"
            || rpc_name == "ServerUpdateLevelVisibility"
            || rpc_name == "ServerPause"
            || rpc_name == "Server_Ping"
            || rpc_name == "Server_RespondToPing"
            || rpc_name == "ServerMutePlayer"
            || rpc_name == "ServerUnmutePlayer"
            || rpc_name == "ServerSetIsVoiceActive"
            || rpc_name == "ServerUpdateCurrentVoiceModeAsUInt32"
        {
            return self.handle_social_other_rpc(connection_id, rpc_name, args, now);
        }

        let events = match classify_server_rpc(rpc_name) {
            ServerRpcCategory::Bp => {
                // Runtime resolves Bp category through `BpRpcBridge` with live
                // world/bp_host borrows; here we only account the route.
                0
            }
            ServerRpcCategory::Inventory => {
                if rpc_name == "ServerRequestInventorySwapItems"
                    || rpc_name == "ServerRequestRemoveWeaponAccessoryOnly"
                    || rpc_name == "ServerRequestRemoveWeaponClipAmmo"
                    || rpc_name == "ServerRequestForceInventoryRefresh"
                    || rpc_name == "ServerSelectedCustomItemAction"
                    || rpc_name == "ServerSetDefaultItemSlotClass"
                    || rpc_name == "ServerAddItemFromArkInventory"
                    || rpc_name == "ServerAddItemToArkInventory"
                    || rpc_name == "ServerLoadArkInventoryItems"
                    || rpc_name == "ServerAsyncLoadArkInventoryItems"
                {
                    let n = self.handle_inventory_family_rpc(connection_id, rpc_name, args, now);
                    self.events_emitted += n;
                    return n;
                }
                use crate::rpc_inventory::InventoryServerRpc as R;
                let mut reject: Option<String> = None;
                let mut need_remote = false;
                let mut is_view_remote = false;
                let mut is_close_remote = false;
                // Positional wire layouts (`gen_layouts` param order):
                // Split(ItemId U32 @0, Amount Int @1); ForceMerge(Item1 U32 @0,
                // Item2 U32 @1); Merge(ItemId U32 @0); AddItemToSlot(ItemId
                // Struct @0, SlotIndex Int @1); RemoveItemFromSlot(ItemId
                // Struct @0); CraftItem(InventoryComp Obj @0, ItemId Struct
                // @1); RepairItem(InventoryComp Obj @0, ItemId U32 @1);
                // UseInventoryItem(InvComp Obj @0, ItemId Struct @1);
                // GrindItemInRemote(InvComp Obj @0, ItemId U32 @1);
                // EquipToRemote(InvComp Obj @0, ItemId U32 @1);
                // EquipPawnItem(ItemId Struct @0); RemovePawnItem(ItemId U32
                // @0, Bool @1); TransferTo(InvComp Obj @0, ItemId Struct @1,
                // Bool @2, Quantity Int @3); TransferFrom(InvComp Obj @0,
                // ItemId U32 @1, Quantity Int @2, ToSlot Int @3, Bool @4);
                // TransferAll(InvComp Obj @0, QuickMove Bool @1) — the stock
                // wire carries no include/exclude filters, so the dispatcher
                // filters stay empty (= move all, its documented semantics);
                // DropFromRemote(InvComp Obj @0, ItemId U32 @1);
                // RequestDropAll(Filter Str @0, NameFilter Str @1);
                // RequestRemoteDropAll(InvComp Obj @0, Filter Str @1,
                // NameFilter Str @2); Add/DeleteFolder variants carry the
                // folder Str @1 and ItemId U32 @3 (delete-folder: Str @1);
                // View/CloseRemote(InvComp Obj @0); RemoveItemSkin(InvComp
                // Obj @0, ItemId U32 @1).
                let item_class = |id: u64| {
                    self.inventories
                        .get(&connection_id)
                        .and_then(|inv| inv.find_item(id))
                        .map(|i| i.class_name.clone())
                };
                let rpc = if rpc_name == "ServerForceMergeItemStack" {
                    match (arg_item_id_at(args, 0), arg_item_id_at(args, 1)) {
                        (Some(src), Some(dst)) => Some(R::ForceMergeItemStack { src, dst }),
                        _ => { reject = Some("ForceMerge missing Item1ID/Item2ID".into()); None }
                    }
                } else if rpc_name == "ServerSplitItemStack" {
                    match arg_item_id_at(args, 0) {
                        // Amount @1; absent AmountToSplit is stock 0 (= split half).
                        Some(item_id) => Some(R::SplitItemStack { item_id, amount: arg_i32_at(args, 1).unwrap_or(0) }),
                        None => { reject = Some("Split missing ItemId".into()); None }
                    }
                } else if rpc_name == "ServerMergeItemStack" {
                    match arg_item_id_at(args, 0) {
                        Some(item_id) => Some(R::MergeItemStack { item_id }),
                        None => { reject = Some("Merge missing ItemId".into()); None }
                    }
                } else if rpc_name == "ServerEquipToRemoteInventory" || rpc_name == "ServerEquipPawnItem" {
                    need_remote = rpc_name == "ServerEquipToRemoteInventory";
                    match arg_item_id_at(args, if need_remote { 1 } else { 0 }) {
                        Some(item_id) => Some(R::EquipItem { item_id }),
                        None => { reject = Some("Equip missing ItemId".into()); None }
                    }
                } else if rpc_name == "ServerRemovePawnItem" {
                    match arg_item_id_at(args, 0) {
                        Some(item_id) => Some(R::UnequipItem { item_id }),
                        None => { reject = Some("RemovePawnItem missing ItemId".into()); None }
                    }
                } else if rpc_name == "ServerAddItemToSlot" {
                    match (arg_item_id_at(args, 0), arg_i32_at(args, 1)) {
                        (Some(item_id), Some(slot)) if slot >= 0 => Some(R::SetHotbarSlot { slot: slot as usize, item_id }),
                        _ => { reject = Some("AddItemToSlot missing ItemId/SlotIndex".into()); None }
                    }
                } else if rpc_name == "ServerRemoveItemFromSlot" {
                    match arg_item_id_at(args, 0) {
                        Some(item_id) => {
                            // Wire carries only the item; the slot is the live
                            // hotbar slot currently holding it (real lookup).
                            let slot = self.inventories.get(&connection_id).and_then(|inv| {
                                inv.hotbar.iter().position(|s| *s == Some(item_id))
                            });
                            match slot {
                                Some(slot) => Some(R::ClearHotbarSlot { slot }),
                                None => { reject = Some(format!("RemoveItemFromSlot item {item_id} not in hotbar")); None }
                            }
                        }
                        None => { reject = Some("RemoveItemFromSlot missing ItemId".into()); None }
                    }
                } else if rpc_name == "ServerCraftItem" {
                    need_remote = true;
                    match arg_item_id_at(args, 1) {
                        Some(item_id) => {
                            // Stock wire has no recipe index/count: the recipe
                            // is the registered recipe producing the crafted
                            // item's class; count is one per click.
                            let idx = item_class(item_id).and_then(|class| {
                                self.inventory.recipes.iter().position(|r| r.recipe.output_class == class)
                            });
                            match idx {
                                Some(recipe_index) => Some(R::CraftItem { recipe_index, count: 1 }),
                                None => { reject = Some(format!("CraftItem item {item_id} has no registered recipe")); None }
                            }
                        }
                        None => { reject = Some("CraftItem missing ItemId".into()); None }
                    }
                } else if rpc_name == "ServerMakeRecipeItem" {
                    reject = Some("MakeRecipeItem (custom recipe) has no dispatcher op".into());
                    None
                } else if rpc_name == "ServerInventoryClearCraftQueue" {
                    Some(R::ClearCraftQueue)
                } else if rpc_name == "ServerRepairItem" {
                    match arg_item_id_at(args, 1) {
                        Some(item_id) => {
                            // Stock derives repair requirements from the item's
                            // crafting recipe (scaled 0.5x by the engine), never
                            // an empty requirement list (free repair).
                            let reqs = item_class(item_id).and_then(|class| {
                                self.inventory.recipes.iter()
                                    .find(|r| r.recipe.output_class == class)
                                    .map(|r| r.recipe.requirements.clone())
                            });
                            match reqs {
                                Some(requirements) => Some(R::RepairItem { item_id, requirements }),
                                None => { reject = Some(format!("RepairItem item {item_id} has no recipe requirements")); None }
                            }
                        }
                        None => { reject = Some("RepairItem missing ItemId".into()); None }
                    }
                } else if rpc_name == "ServerGrindItemInRemoteInventory" {
                    need_remote = true;
                    match arg_item_id_at(args, 1) {
                        Some(item_id) => Some(R::GrindItem { item_id }),
                        None => { reject = Some("GrindItem missing ItemId".into()); None }
                    }
                } else if rpc_name == "ServerTransferAllToRemoteInventory" {
                    need_remote = true;
                    Some(R::TransferAllToRemote { include: Vec::new(), exclude: Vec::new() })
                } else if rpc_name == "ServerTransferAllFromRemoteInventory" {
                    need_remote = true;
                    Some(R::TransferAllFromRemote { include: Vec::new(), exclude: Vec::new() })
                } else if rpc_name == "ServerTransferToRemoteInventory" {
                    need_remote = true;
                    match (arg_item_id_at(args, 1), arg_i32_at(args, 3)) {
                        (Some(item_id), Some(q)) => Some(R::TransferToRemote { item_id, quantity: q.max(0) as u32 }),
                        _ => { reject = Some("TransferToRemote missing itemID/requestedQuantity".into()); None }
                    }
                } else if rpc_name == "ServerTransferFromRemoteInventory" {
                    need_remote = true;
                    match (arg_item_id_at(args, 1), arg_i32_at(args, 2)) {
                        (Some(item_id), Some(q)) => Some(R::TransferFromRemote { item_id, quantity: q.max(0) as u32 }),
                        _ => { reject = Some("TransferFromRemote missing ItemId/RequestedQuantity".into()); None }
                    }
                } else if rpc_name == "ServerRequestRemoteDropAllItems"
                    || rpc_name == "ServerDropFromRemoteInventory"
                {
                    need_remote = true;
                    let filter = arg_str_at(args, 1).filter(|s| !s.is_empty());
                    Some(R::DropAll { filter, remote: true })
                } else if rpc_name == "ServerRequestDropAllItems"
                    || rpc_name == "ServerDropAllNotReadyForUploadItems"
                {
                    let filter = arg_str_at(args, 0).filter(|s| !s.is_empty());
                    Some(R::DropAll { filter, remote: false })
                } else if rpc_name == "ServerRequestInventoryUseItem"
                    || rpc_name == "ServerRequestInventoryUseItemWithActor"
                    || rpc_name == "ServerRequestInventoryUseItemWithItem"
                    || rpc_name == "ServerRequestInventoryUseItemWithTransform"
                {
                    match arg_item_id_at(args, 1).or_else(|| arg_item_id_at(args, 0)) {
                        Some(item_id) => Some(R::UseItem { item_id }),
                        None => { reject = Some("UseItem missing ItemId".into()); None }
                    }
                } else if rpc_name == "ServerDropAllNotReadyForUploadItems"
                    || rpc_name == "ServerDropFromRemoteInventory"
                    || rpc_name == "ServerRequestDropAllItems"
                    || rpc_name == "ServerRequestRemoteDropAllItems"
                {
                    match arg_item_id_at(args, 1).or_else(|| arg_item_id_at(args, 0)) {
                        Some(item_id) => Some(R::DropItem { item_id }),
                        None => { reject = Some("Drop missing ItemId".into()); None }
                    }
                } else if rpc_name == "ServerAddItemToCustomFolder" {
                    match (arg_item_id_at(args, 3), arg_str_at(args, 1)) {
                        (Some(item_id), Some(folder)) => Some(R::AssignFolder { item_id, folder }),
                        _ => { reject = Some("AddItemToCustomFolder missing CFolderName/ItemId".into()); None }
                    }
                } else if rpc_name == "ServerDeleteItemFromCustomFolder" {
                    match arg_item_id_at(args, 3) {
                        Some(item_id) => Some(R::RemoveFromFolder { item_id }),
                        None => { reject = Some("DeleteItemFromCustomFolder missing ItemId".into()); None }
                    }
                } else if rpc_name == "ServerDeleteCustomFolder" {
                    match arg_str_at(args, 1) {
                        Some(name) => Some(R::DeleteFolder { name }),
                        None => { reject = Some("DeleteCustomFolder missing CFolderName".into()); None }
                    }
                } else if rpc_name == "ServerSetViewingInventory" {
                    // Player toggled their own inventory UI (`I`): not a remote container open.
                    if matches!(args.first(), Some(PropValue::Bool(false))) {
                        self.open_remote_inventories.remove(&connection_id);
                    }
                    None
                } else if rpc_name == "ServerActorViewRemoteInventory" {
                    need_remote = true;
                    is_view_remote = true;
                    Some(R::ViewRemoteInventory)
                } else if rpc_name == "ServerActorCloseRemoteInventory" {
                    is_close_remote = true;
                    Some(R::CloseRemoteInventory)
                } else if rpc_name == "ServerRequestRemoveItemSkin"
                    || rpc_name == "ServerRequestRemoveItemSkinOnly"
                {
                    match arg_item_id_at(args, 1) {
                        Some(item_id) => Some(R::RemoveSkin { item_id }),
                        None => { reject = Some("RemoveItemSkin missing ItemId".into()); None }
                    }
                } else {
                    reject = Some("no inventory dispatcher op for this RPC".into());
                    None
                };
                if let Some(reason) = reject {
                    self.note_rejection(connection_id, rpc_name, &reason);
                    0
                } else {
                    match rpc {
                        Some(r) => {
                            // Real remote resolution: wire InventoryComp guid
                            // -> tracked container, else the connection's open
                            // remote inventory. Only remote ops receive it.
                            let remote_oid = if need_remote {
                                self.remote_oid_at(connection_id, args, 0)
                            } else {
                                None
                            };
                            if is_view_remote {
                                if let Some(oid) = remote_oid {
                                    self.open_remote_inventories.insert(connection_id, oid);
                                } else {
                                    self.note_rejection(connection_id, rpc_name, "ViewRemoteInventory: no resolvable remote inventory");
                                    return 0;
                                }
                            }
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
                                    if is_close_remote {
                                        self.open_remote_inventories.remove(&connection_id);
                                    }
                                    let n = evs.len() as u64;
                                    for e in evs {
                                        self.outbound.push_back((connection_id, crate::live_world_sync::OutboundClientEvent::Inventory(e)));
                                    }
                                    n
                                }
                                Err(e) => {
                                    self.note_rejection(connection_id, rpc_name, &format!("{e:?}"));
                                    0
                                }
                            }
                        }
                        None => 0,
                    }
                }
            }
            ServerRpcCategory::Structure => {
                if rpc_name == "ServerVerifyStructurePlacementItemData"
                    || rpc_name == "ServerRequestStructuresPlacedOnFloor"
                    || rpc_name == "ServerRequestFastTravelToPoint"
                    || rpc_name == "ServerSeatingStructureAction"
                    || rpc_name == "ServerReleaseSeatingStructure"
                    || rpc_name == "ServerRequestPlaceStructure"
                {
                    let n = self.handle_structure_family_rpc(connection_id, rpc_name, args, now);
                    self.events_emitted += n;
                    return n;
                }
                use crate::rpc_structures::StructureServerRpc as R;
                if rpc_name == "ServerFireBallistaProjectile" {
                    // ServerFireBallistaProjectile(Origin Vector @0, ShootDir
                    // Vector @1) on ShooterCharacter: a real projectile launch.
                    self.ensure_combatant(connection_id);
                    match (arg_vec3_at(args, 0), arg_vec3_at(args, 1)) {
                        (Some(origin), Some(dir)) => {
                            let evs = self.combat.dispatch(
                                crate::rpc_combat::CombatServerRpc::FireProjectile {
                                    player,
                                    origin: ark_gameplay::Vec3::new(origin[0], origin[1], origin[2]),
                                    direction: ark_gameplay::Vec3::new(dir[0], dir[1], dir[2]),
                                },
                                now,
                            );
                            let n = evs.len() as u64;
                            for e in evs {
                                self.outbound.push_back((connection_id, crate::live_world_sync::OutboundClientEvent::Combat(e)));
                            }
                            n
                        }
                        _ => {
                            self.note_rejection(connection_id, rpc_name, "FireBallistaProjectile missing Origin/ShootDir vectors");
                            0
                        }
                    }
                } else {
                    let pid = player as ark_gameplay::structures::PlayerId;
                    let mut reject: Option<String> = None;
                    // Positional layouts: ServerRequestSetPin(forTarget Obj @0,
                    // PinValue Int @1, bIsSetting Bool @2, CustomIndex Int @3);
                    // EnterPin-shaped calls (Obj @0, pin Int/Str @1);
                    // TurretTargeting(Obj @0, mode Int/Byte @1) with the
                    // live_world_sync wire table 0=All,1=PlayersAndTamed,
                    // 2=PlayersOnly,3=PlayersAndMounted,4=WildOnly;
                    // TurretRange(Obj @0, range Float cm @1 or Int enum
                    // 0=Low/1=Medium/2=High @1); TurretWarning(Obj @0, secs
                    // Float @1); ServerSetBallistaTargeting(StartTargeting
                    // Bool @0, no object); ServerSetBallistaNewRotation
                    // (Pitch Float @0, Yaw Float @1, no object).
                    let rpc = if rpc_name == "ServerRequestSetPin" {
                        match self.structure_id_of_guid_at(args, 0) {
                            Some(sid) => {
                                let setting = arg_bool_at(args, 2).unwrap_or(true);
                                let pin = if setting {
                                    arg_i32_at(args, 1)
                                        .or_else(|| arg_str_at(args, 1).and_then(|s| s.parse::<i32>().ok()))
                                } else {
                                    None
                                };
                                Some(R::SetPin { player_id: pid, structure_id: sid, pin })
                            }
                            None => { reject = Some("SetPin: forTarget guid does not resolve to a live structure".into()); None }
                        }
                    } else if rpc_name == "ServerRequestEnterPIN" {
                        match self.structure_id_of_guid_at(args, 0) {
                            Some(sid) => {
                                match arg_i32_at(args, 1).or_else(|| arg_str_at(args, 1).and_then(|s| s.parse::<i32>().ok())) {
                                    Some(pin) => Some(R::EnterPin { player_id: pid, structure_id: sid, pin }),
                                    None => { reject = Some("EnterPin missing pin value".into()); None }
                                }
                            }
                            None => { reject = Some("EnterPin: target guid does not resolve to a live structure".into()); None }
                        }
                    } else if rpc_name == "ServerSetBallistaNewRotation" {
                        // Rotation (Pitch/Yaw floats) is aiming, never a turret
                        // range: no dispatcher op models it, so reject loudly
                        // instead of the old hardcoded SetTurretRange::Medium.
                        reject = Some("ballista rotation is not a turret range".into());
                        None
                    } else if rpc_name == "ServerNotifyBallistaShot"
                        || rpc_name == "ServerPlayFireBallistaAnimation"
                        || rpc_name == "ServerStopFireBallista"
                        || rpc_name == "ServerSwitchBallistaAmmo"
                        || rpc_name == "ServerToClientsPlayFireBallistaAnimation"
                    {
                        // Client-side ballista presentation RPCs have no server dispatcher op.
                        None
                    } else if rpc_name == "ServerSetBallistaTargeting" {
                        match (arg_bool_at(args, 0), self.structure_id_of_guid_at(args, 0)) {
                            (Some(start), Some(sid)) => Some(R::SetTurretTargeting {
                                player_id: pid,
                                structure_id: sid,
                                targeting: if start {
                                    ark_gameplay::structures_full::TurretTargeting::All
                                } else {
                                    ark_gameplay::structures_full::TurretTargeting::PlayersOnly
                                },
                            }),
                            _ => { reject = Some("BallistaTargeting: no resolvable structure object arg".into()); None }
                        }
                    } else if name_has_token(rpc_name, "turret") && name_has_token(rpc_name, "targeting") {
                        match self.structure_id_of_guid_at(args, 0) {
                            Some(sid) => {
                                let mode = arg_i32_at(args, 1).unwrap_or(0);
                                let targeting = match mode {
                                    1 => ark_gameplay::structures_full::TurretTargeting::PlayersAndTamed,
                                    2 => ark_gameplay::structures_full::TurretTargeting::PlayersOnly,
                                    3 => ark_gameplay::structures_full::TurretTargeting::PlayersAndMounted,
                                    4 => ark_gameplay::structures_full::TurretTargeting::WildOnly,
                                    _ => ark_gameplay::structures_full::TurretTargeting::All,
                                };
                                Some(R::SetTurretTargeting { player_id: pid, structure_id: sid, targeting })
                            }
                            None => { reject = Some("TurretTargeting: target guid unresolved".into()); None }
                        }
                    } else if name_has_token(rpc_name, "turret") && name_has_token(rpc_name, "range") {
                        match self.structure_id_of_guid_at(args, 0) {
                            Some(sid) => {
                                let cm_range = match args.get(1) {
                                    Some(PropValue::Float(cm)) => Some(*cm),
                                    Some(PropValue::Double(cm)) => Some(*cm as f32),
                                    _ => None,
                                };
                                let range = match cm_range {
                                    Some(cm) => {
                                        if cm <= 2100.0 {
                                            ark_gameplay::structures_full::TurretRange::Low
                                        } else if cm <= 4200.0 {
                                            ark_gameplay::structures_full::TurretRange::Medium
                                        } else {
                                            ark_gameplay::structures_full::TurretRange::High
                                        }
                                    }
                                    _ => match arg_i32_at(args, 1).unwrap_or(1) {
                                        0 => ark_gameplay::structures_full::TurretRange::Low,
                                        2 => ark_gameplay::structures_full::TurretRange::High,
                                        _ => ark_gameplay::structures_full::TurretRange::Medium,
                                    },
                                };
                                Some(R::SetTurretRange { player_id: pid, structure_id: sid, range })
                            }
                            None => { reject = Some("TurretRange: target guid unresolved".into()); None }
                        }
                    } else if name_has_token(rpc_name, "turret") && name_has_token(rpc_name, "warning") {
                        match (self.structure_id_of_guid_at(args, 0), arg_f32_at(args, 1)) {
                            (Some(sid), Some(warning_secs)) => Some(R::SetTurretWarning { player_id: pid, structure_id: sid, warning_secs }),
                            _ => { reject = Some("TurretWarning missing structure/warning secs".into()); None }
                        }
                    } else {
                        // Placement/demolish/pickup/bed/fast-travel stock names keep their
                        // dedicated typed routes in runtime; record-only here.
                        None
                    };
                    if let Some(reason) = reject {
                        self.note_rejection(connection_id, rpc_name, &reason);
                        0
                    } else {
                        match rpc {
                            Some(r) => {
                                let evs = self.structures.handle(r, &self.tribes, &mut self.structure_world, now);
                                let n = evs.len() as u64;
                                for e in evs {
                                    if let crate::rpc_structures::StructureClientEvent::LockToggled { structure_id, locked } = &e {
                                        self.structure_locked.insert(*structure_id, *locked);
                                    }
                                    self.outbound.push_back((connection_id, crate::live_world_sync::OutboundClientEvent::Structure(e)));
                                }
                                n
                            }
                            None => 0,
                        }
                    }
                }
            }
            ServerRpcCategory::Combat => {
                if rpc_name == "ServerRequestAttack"
                    || rpc_name == "ServerToggleCharging"
                    || rpc_name == "ServerSetRiderMountedWeaponRotation"
                {
                    let n = self.handle_dino_family_rpc(connection_id, rpc_name, args, now);
                    self.events_emitted += n;
                    return n;
                }
                if rpc_name == "ServerStopWeaponFire"
                    || rpc_name == "ServerStopWeaponAltFire"
                    || rpc_name == "ServerActivateWeapon"
                    || rpc_name == "ServerSetCharging"
                    || rpc_name == "ServerRequestToggleWeapon"
                    || rpc_name == "ServerGiveDefaultWeapon"
                    || rpc_name == "ServerClearSwitchingWeapon"
                {
                    let n = self.handle_combat_family_rpc(connection_id, rpc_name, args, now);
                    self.events_emitted += n;
                    return n;
                }
                use crate::rpc_combat::CombatServerRpc as R;
                self.ensure_combatant(connection_id);
                let mut reject: Option<String> = None;
                // Positional layouts: ServerRequestLevelUp(forStatusComp Obj
                // @0, ValueType Byte enum @1); ServerStartWeaponFire/
                // AltFire(weapon Obj @0); grapple-detach shapes carry Bool/
                // Float args only (anchor, when a sender provides one, is the
                // first Vector arg).
                let rpc = if rpc_name == "ServerSuicide" {
                    Some(R::Suicide { player })
                } else if rpc_name == "ServerRequestRespawnAtPoint" {
                    // Preserve the real bed/spawn-point choice (Int @0/@1)
                    // for the respawn consumer; PendingRpc shape unchanged.
                    if let Some(id) = arg_i32_at(args, 0) {
                        self.last_requested_spawn_point_id.insert(connection_id, id);
                    }
                    if let Some(region) = arg_i32_at(args, 1) {
                        self.last_requested_spawn_region_index.insert(connection_id, region);
                    }
                    Some(R::RequestRespawn { player })
                } else if rpc_name == "ServerRequestRespawn" {
                    Some(R::RequestRespawn { player })
                } else if rpc_name == "ServerRequestLevelUp" {
                    match arg_byte_at(args, 1).or_else(|| arg_i32_at(args, 1).and_then(|v| u8::try_from(v).ok())) {
                        Some(idx) => match ark_gameplay::status::Stat::from_index(usize::from(idx)) {
                            Some(stat) => Some(R::LevelUpStat { player, stat }),
                            None => { reject = Some(format!("LevelUp stat index {idx} out of range")); None }
                        },
                        None => { reject = Some("LevelUp missing ValueType byte".into()); None }
                    }
                } else if rpc_name == "ServerDetachGrapHookCable" || rpc_name == "ServerReleaseGrapHookCable" {
                    Some(R::GrappleDetach { player })
                } else if rpc_name == "Server_SetGrappleState" {
                    match arg_first_vec3(args) {
                        Some(a) => Some(R::GrappleFire { player, anchor: ark_gameplay::Vec3::new(a[0], a[1], a[2]) }),
                        None => { reject = Some("Grapple fire without an anchor vector arg".into()); None }
                    }
                } else if rpc_name == "ServerStartWeaponFire"
                    || rpc_name == "ServerStartWeaponAltFire"
                    || rpc_name == "ServerStartAltFire"
                    || rpc_name == "ServerStartSecondaryAction"
                    || rpc_name == "ServerStartFire"
                {
                    Some(R::StartFire { player })
                } else if rpc_name == "ServerStopWeaponFire"
                    || rpc_name == "ServerStopWeaponAltFire"
                    || rpc_name == "ServerStopAltFire"
                    || rpc_name == "ServerStopSecondaryAction"
                    || rpc_name == "ServerStopFire"
                    || rpc_name == "ServerStopFireAnim"
                    || rpc_name == "ServerStopFireBallista"
                {
                    Some(R::StopFire { player })
                } else if rpc_name == "ServerReloadWeapon"
                    || rpc_name == "ServerStartReload"
                    || rpc_name == "ServerRequestRemoveWeaponClipAmmo"
                {
                    // Real reserve: quantity of the LOADED template class in
                    // the player's live inventory (`RefreshAmmoItemQuantity`),
                    // else the dispatcher's tracked reserve.
                    let reserve = self.loaded_class_reserve(connection_id, player)
                        .or_else(|| self.inventories.get(&connection_id)
                        .map(|inv| {
                            inv.inv.items.iter()
                                .filter(|i| {
                            crate::cdo_compiler::name_has_exact_token(&i.class_name, "ammo")
                                || crate::cdo_compiler::name_has_exact_token(&i.class_name, "primalitemammo")
                        })
                                .map(|i| i.quantity)
                                .sum::<u32>()
                        })
                        .filter(|q| *q > 0))
                        .or_else(|| self.combat.players.get(&player).map(|s| s.reserve_ammo))
                        .unwrap_or(0);
                    Some(R::Reload { player, reserve_ammo: reserve })
                } else if name_has_token(rpc_name, "melee") {
                    match self.combat_target_id_of_guid_at(args, 0) {
                        Some(target) => {
                            let yaw = arg_f32_at(args, 1).unwrap_or_else(|| {
                                let from = self.combat.players.get(&player).map(|s| s.combatant.position);
                                let to = self.combat.players.get(&target).map(|s| s.combatant.position);
                                match (from, to) {
                                    (Some(a), Some(b)) => (b.y - a.y).atan2(b.x - a.x).to_degrees(),
                                    _ => 0.0,
                                }
                            });
                            Some(R::MeleeAttack { attacker: player, target, attacker_yaw_deg: yaw, bone: ark_gameplay::combat_full::HitBone::Body })
                        }
                        None => { reject = Some("Melee target guid unresolved".into()); None }
                    }
                } else if rpc_name == "ServerFireProjectile"
                    || rpc_name == "ServerFireProjectileEx"
                    || rpc_name == "ServerFireBallistaProjectile"
                {
                    match (arg_vec3_at(args, 0), arg_vec3_at(args, 1)) {
                        (Some(o), Some(d)) => Some(R::FireProjectile {
                            player,
                            origin: ark_gameplay::Vec3::new(o[0], o[1], o[2]),
                            direction: ark_gameplay::Vec3::new(d[0], d[1], d[2]),
                        }),
                        _ => { reject = Some("Projectile missing origin/direction vectors".into()); None }
                    }
                } else if name_has_token(rpc_name, "bola") {
                    match self.combat_target_id_of_guid_at(args, 0) {
                        Some(target) => Some(R::ThrowBola { attacker: player, target }),
                        None => { reject = Some("Bola target guid unresolved".into()); None }
                    }
                } else if name_has_token(rpc_name, "c4") && name_has_token(rpc_name, "detonate") {
                    match arg_item_id_at(args, 0).or_else(|| arg_u32_at(args, 0).map(u64::from)) {
                        Some(charge_id) => Some(R::DetonateC4 { player, charge_id }),
                        None => { reject = Some("DetonateC4 missing charge id".into()); None }
                    }
                } else if name_has_token(rpc_name, "c4") {
                    match arg_first_vec3(args) {
                        Some(p) => Some(R::PlaceC4 {
                            player,
                            charge_id: arg_item_id_at(args, 0).unwrap_or(player),
                            pos: ark_gameplay::Vec3::new(p[0], p[1], p[2]),
                        }),
                        None => { reject = Some("PlaceC4 missing position vector".into()); None }
                    }
                } else if name_has_token(rpc_name, "consum") {
                    let kind = if name_has_token(rpc_name, "narcoberry") {
                        Some(ark_gameplay::combat_full::Consumable::Narcoberry)
                    } else if name_has_token(rpc_name, "stimberry") {
                        Some(ark_gameplay::combat_full::Consumable::Stimberry)
                    } else if name_has_token(rpc_name, "narcotic") {
                        Some(ark_gameplay::combat_full::Consumable::Narcotic)
                    } else {
                        None
                    };
                    match kind {
                        Some(kind) => Some(R::UseConsumable { player, kind }),
                        None => { reject = Some("Consumable kind not named on the wire".into()); None }
                    }
                } else {
                    None
                };
                if let Some(reason) = reject {
                    self.note_rejection(connection_id, rpc_name, &reason);
                    0
                } else {
                    match rpc {
                        Some(r) => {
                            let evs = self.combat.dispatch(r, now);
                            let n = evs.len() as u64;
                            for e in evs {
                                self.outbound.push_back((connection_id, crate::live_world_sync::OutboundClientEvent::Combat(e)));
                            }
                            n
                        }
                        None => 0,
                    }
                }
            }
            ServerRpcCategory::DinoCluster => {
                if rpc_name == "ServerDinoOrder"
                    || rpc_name == "ServerLaunchMountedDino"
                    || rpc_name == "ServerPrepareMountedDinoForLaunch"
                    || rpc_name == "ServerRemovePassenger"
                    || rpc_name == "ServerRequestDinoCharStats"
                    || rpc_name == "ServerRequestDinoAncestors"
                    || rpc_name == "ServerRequestTamingInfoList"
                    || rpc_name == "ServerRequestRemoveDinoFromTamingListByID"
                {
                    let n = self.handle_dino_family_rpc(connection_id, rpc_name, args, now);
                    self.events_emitted += n;
                    return n;
                }
                use ark_gameplay::dinos_breeding_cluster::Whistle;
                use crate::rpc_dinos_cluster::DinoClusterRequest as R;
                let mut reject: Option<String> = None;
                let tribe_id = self.tribe_id_of(player);
                let group = self.selected_order_groups.get(&connection_id).copied();
                // Positional layouts (PrimalCharacter/PlayerController/State):
                // Call*One(ForDinoChar Obj @0); CallMoveTo(MoveToLoc Vector
                // @0); CallAttackTarget(TheTarget Obj @0); group Call* carry
                // no args (tribe/group come from live registry/selection);
                // DinoOrderGroup_AddOrRemoveDinoCharacter(groupIndex Int @0,
                // DinoCharacter Obj @1, bAdd Bool @2); SetSelectedDinoOrder-
                // Group(newGroup Int @0); UploadDino(DownloadedDino Obj @0 —
                // no key string on the wire); RequestDownloadDino(
                // DownloadedDino Int @0 = listing index); DownloadTransferred-
                // Player(SpawnPointID Int @0, region Int @1).
                let req = if rpc_name == "ServerSetSelectedDinoOrderGroup" {
                    match arg_i32_at(args, 0) {
                        Some(g) if (0..=255).contains(&g) => {
                            self.selected_order_groups.insert(connection_id, g as u8);
                            None
                        }
                        _ => { reject = Some("SetSelectedDinoOrderGroup missing newGroup".into()); None }
                    }
                } else if rpc_name.starts_with("ServerCall") {
                    let single = |live: &LiveDispatchers| live.dino_id_of_guid_at(args, 0);
                    let (whistle, single_target): (Option<Whistle>, Option<u64>) = if rpc_name == "ServerCallMoveTo" {
                        match arg_vec3_at(args, 0) {
                            Some(v) => (Some(Whistle::MoveTo { x: v[0], y: v[1], z: v[2] }), None),
                            None => { reject = Some("CallMoveTo missing MoveToLoc vector".into()); (None, None) }
                        }
                    } else if rpc_name == "ServerCallAttackTarget" {
                        match self.combat_target_id_of_guid_at(args, 0) {
                            Some(target_id) => (Some(Whistle::AttackMyTarget { target_id }), None),
                            None => { reject = Some("CallAttackTarget: TheTarget guid unresolved".into()); (None, None) }
                        }
                    } else if rpc_name == "ServerCallFollowDistanceCycleOne" {
                        match single(self) {
                            Some(id) => (Some(Whistle::CycleFollowDistance), Some(id)),
                            None => { reject = Some("CallFollowDistanceCycleOne: ForDinoChar guid unresolved".into()); (None, None) }
                        }
                    } else if rpc_name == "ServerCallFollowOne" {
                        match single(self) {
                            Some(id) => (Some(Whistle::FollowOne), Some(id)),
                            None => { reject = Some("CallFollowOne: ForDinoChar guid unresolved".into()); (None, None) }
                        }
                    } else if rpc_name == "ServerCallStayOne" {
                        match single(self) {
                            Some(id) => (Some(Whistle::StopOne), Some(id)),
                            None => { reject = Some("CallStayOne: ForDinoChar guid unresolved".into()); (None, None) }
                        }
                    } else if rpc_name == "ServerCallLandFlyerOne" {
                        match single(self) {
                            Some(id) => (Some(Whistle::LandFlyer), Some(id)),
                            None => { reject = Some("CallLandFlyerOne: ForDinoChar guid unresolved".into()); (None, None) }
                        }
                    } else if rpc_name == "ServerCallPassiveFlee" {
                        (Some(Whistle::PassiveFlee), None)
                    } else if rpc_name == "ServerCallPassive" {
                        (Some(Whistle::Passive), None)
                    } else if rpc_name == "ServerCallAggressive" || rpc_name == "ServerCallSetAggressive" {
                        (Some(Whistle::Aggressive), None)
                    } else if rpc_name == "ServerCallNeutral" {
                        (Some(Whistle::Neutral), None)
                    } else if rpc_name == "ServerCallFollow" {
                        (Some(Whistle::FollowAll), None)
                    } else if rpc_name == "ServerCallStay" {
                        (Some(Whistle::StopAll), None)
                    } else {
                        reject = Some("unknown ServerCall whistle (no StopAll default)".into());
                        (None, None)
                    };
                    whistle.map(|whistle| R::Whistle { commander: player, tribe_id, group: if single_target.is_some() { None } else { group }, whistle, single_target })
                } else if rpc_name == "ServerDinoOrderGroup_AddOrRemoveDinoCharacter"
                    || rpc_name == "ServerDinoOrderGroup_AddOrRemoveDinoClass"
                {
                    match (arg_i32_at(args, 0), self.dino_id_of_guid_at(args, 1), arg_bool_at(args, 2)) {
                        (Some(g), Some(dino_id), Some(true)) if (0..=255).contains(&g) => {
                            Some(R::SetOrderGroup { dino_id, group: g as u8 })
                        }
                        (Some(_), Some(_), Some(false)) => {
                            reject = Some("DinoOrderGroup remove (bAdd=false) has no dispatcher op".into());
                            None
                        }
                        _ => { reject = Some("DinoOrderGroup_AddOrRemove missing groupIndex/DinoCharacter/bAdd".into()); None }
                    }
                } else if rpc_name == "ServerDinoOrderGroup_Clear"
                    || rpc_name == "ServerDinoOrderGroup_RemoveEntryByIndex"
                    || rpc_name == "ServerSetDinoGroupName"
                    || rpc_name == "ServerRequestDinoOrderGroups"
                {
                    reject = Some("order-group clear/remove/name has no dispatcher op".into());
                    None
                } else if rpc_name == "ServerUploadDino" {
                    match self.dino_id_of_guid_at(args, 0) {
                        Some(dino_id) => {
                            // Stock wire carries only the dino object; the
                            // cluster key is derived from the live record.
                            let key = self.dinos.dino(dino_id).map_or_else(
                                || format!("dino#{dino_id}"),
                                |d| {
                                    let base = if d.name.is_empty() { d.species.clone() } else { d.name.clone() };
                                    format!("{base}#{dino_id}")
                                },
                            );
                            Some(R::UploadDino { key, dino_id, now })
                        }
                        None => { reject = Some("UploadDino: DownloadedDino guid unresolved".into()); None }
                    }
                } else if rpc_name == "ServerRequestDownloadDino" {
                    let key = arg_str_at(args, 0).filter(|s| !s.is_empty()).filter(|s| s.parse::<i32>().is_err())
                        .or_else(|| {
                            arg_i32_at(args, 0).and_then(|idx| {
                                let mut keys: Vec<&String> = self.dinos.cluster.store.dinos.keys().collect();
                                keys.sort();
                                keys.get(idx.max(0) as usize).map(|k| (*k).clone())
                            })
                        });
                    match key {
                        Some(key) => Some(R::DownloadDino { key, now }),
                        None => { reject = Some("DownloadDino: no uploaded dino at the wire index".into()); None }
                    }
                } else if rpc_name == "ServerLoadUploadedDinos" {
                    Some(R::LoadUploadedDinos)
                } else if rpc_name == "ServerLoadUploadedCharacters" {
                    Some(R::LoadUploadedCharacters)
                } else if rpc_name == "ServerUploadCurrentCharacterAndItems"
                    || rpc_name == "ServerUploadCharaterDataToArk"
                    || rpc_name == "ServerCharacterUploadWithItems_CharaterPayload"
                    || rpc_name == "ServerCharacterUploadWithItems_FinishAndCreateCharacter"
                    || rpc_name == "ServerCharacterUploadWithItems_Start"
                    || rpc_name == "ServerCharacterUploadWithItems_UploadItem"
                {
                    // Wire carries only InventoryComp (@0); the stored profile
                    // is built from the player's real live inventory classes.
                    let profile = self.inventories.get(&connection_id)
                        .map(|inv| inv.inv.items.iter().map(|i| i.class_name.clone()).collect::<Vec<_>>().join("\n").into_bytes())
                        .unwrap_or_default();
                    Some(R::UploadSurvivor { player_id: player, profile, now })
                } else if rpc_name == "ServerDownloadTransferredPlayer"
                    || rpc_name == "ServerRequestDownloadPlayerCharacter"
                {
                    if let Some(id) = arg_i32_at(args, 0) {
                        self.last_requested_spawn_point_id.insert(connection_id, id);
                    }
                    if let Some(region) = arg_i32_at(args, 1) {
                        self.last_requested_spawn_region_index.insert(connection_id, region);
                    }
                    Some(R::DownloadTransferredPlayer { player_id: player, now })
                } else if name_has_token(rpc_name, "renamedino") {
                    let dino_id = self.dino_id_of_guid_at(args, 0).or_else(|| arg_item_id_at(args, 0));
                    let name = arg_str_at(args, 1).or_else(|| arg_str_at(args, 0));
                    match (dino_id, name) {
                        (Some(dino_id), Some(name)) => Some(R::Rename { dino_id, name }),
                        _ => { reject = Some("RenameDino missing dino/name".into()); None }
                    }
                } else {
                    None
                };
                if let Some(reason) = reject {
                    self.note_rejection(connection_id, rpc_name, &reason);
                    0
                } else {
                    match req {
                        Some(r) => {
                            let evs = self.dinos.handle(r);
                            let n = evs.len() as u64;
                            // Stage 88.56: real obelisk listing/tribute payloads
                            // beside the typed events (stock sends the listing
                            // structs + `ClientSetArkTributeLimits` on open).
                            let payloads: Vec<String> = if rpc_name == "ServerLoadUploadedDinos" {
                                vec![self.uploaded_dinos_listing_payload(), self.ark_tribute_limits_payload()]
                            } else if rpc_name == "ServerLoadUploadedCharacters" {
                                vec![self.uploaded_characters_listing_payload(), self.ark_tribute_limits_payload()]
                            } else if rpc_name == "ServerUploadDino" {
                                vec!["ClientOnArkTributeItemsAdded:dinos".to_string(), self.uploaded_dinos_listing_payload()]
                            } else if rpc_name == "ServerRequestDownloadDino" {
                                vec!["ClientDownloadDinoRequestFinished:success=true".to_string(), self.uploaded_dinos_listing_payload()]
                            } else if rpc_name == "ServerUploadCurrentCharacterAndItems"
                                || rpc_name == "ServerUploadCharaterDataToArk"
                            {
                                vec!["ClientOnArkTributeItemsAdded:character+items".to_string(), self.ark_tribute_limits_payload()]
                            } else if name_has_token(rpc_name, "arktribute") {
                                vec![self.ark_tribute_limits_payload()]
                            } else {
                                Vec::new()
                            };
                            for e in evs {
                                self.outbound.push_back((connection_id, crate::live_world_sync::OutboundClientEvent::DinoCluster(e)));
                            }
                            for p in payloads {
                                self.outbound.push_back((connection_id, crate::live_world_sync::OutboundClientEvent::BpNotification(p)));
                            }
                            n
                        }
                        None => 0,
                    }
                }
            }
            ServerRpcCategory::TribeSocial => self.handle_tribe_social_rpc(connection_id, player, rpc_name, args, now),
            ServerRpcCategory::Other => 0,
        };
        self.events_emitted += events;
        events
    }
}

use super::*;

/// Incoming gameplay RPC captured by `RpcRouter` callbacks and processed synchronously in the tick loop.
#[derive(Clone, Debug)]
pub enum PendingRpc {
    MountedBlueprint {
        connection_id: u32,
        actor_guid: NetworkGuid,
        rpc_name: &'static str,
        args: Vec<PropValue>,
    },
    ServerMove {
        connection_id: u32,
        actor_guid: NetworkGuid,
        input: ServerMoveInput,
        /// `ClientMovementBase` as received; the dispatcher resolves it to the
        /// component (`input.client_movement_base`) the way the package map does.
        client_base: NetworkGuid,
    },
    ServerMoveOld {
        connection_id: u32,
        actor_guid: NetworkGuid,
        input: ark_movement::ServerMoveOldInput,
    },
    ServerSetRunning {
        connection_id: u32,
        /// Actor the RPC arrived on (survivor pawn vs ridden dino while mounted).
        actor_guid: NetworkGuid,
        running: bool,
    },
    /// Stock rotation-only CMC move (`ServerMoveOnlyRotation` semantics):
    /// apply the packed-view rotation to the possessed pawn and ack the
    /// timestamp on its CMC channel (see `mounted_movement`).
    ServerMoveOnlyRotation {
        connection_id: u32,
        actor_guid: NetworkGuid,
        timestamp: f32,
        client_roll: u8,
        view: u32,
    },
    ServerChat {
        connection_id: u32,
        message: String,
        send_mode: u8,
    },
    ServerRequestRespawn {
        connection_id: u32,
        spawn_point: Option<i32>,
    },
    ServerRequestActorItems {
        connection_id: u32,
        inventory_guid: NetworkGuid,
        inventory_items: bool,
        is_first_spawn: bool,
    },
    ServerEquipPawnItem {
        connection_id: u32,
        item_id1: u32,
        item_id2: u32,
    },
    ServerCraftItem {
        connection_id: u32,
        inventory_guid: NetworkGuid,
        item_id1: u32,
        item_id2: u32,
    },
    ServerRequestLevelUp {
        connection_id: u32,
        status_comp_guid: NetworkGuid,
        stat_index: u8,
    },
    ServerMultiUse {
        connection_id: u32,
        target_guid: NetworkGuid,
        use_index: i32,
    },
    ServerRequestApplyEngramPoints {
        connection_id: u32,
        engram_class_guid: NetworkGuid,
    },
    ServerRequestInventoryUseItem {
        connection_id: u32,
        inventory_guid: NetworkGuid,
        item_id1: u32,
        item_id2: u32,
    },
    ServerRequestPlaceStructure {
        connection_id: u32,
        structure_index: i32,
        build_location: [f32; 3],
        build_rotation: [f32; 3],
        item_id1: u32,
        item_id2: u32,
        snapped: bool,
    },
    ServerStartWeaponFire {
        connection_id: u32,
        weapon_guid: NetworkGuid,
        alt_fire: bool,
    },
    /// `ShooterWeapon::ServerStartFire` / `ServerStartAltFire`
    /// (Stage 150-A): weapon-actor fire routed by
    /// `runtime::weapon_fire_route` exactly like `ServerStartWeaponFire`.
    /// (`ServerStartSecondaryAction` has its own `WeaponSecondaryAction` —
    /// stock routes it to `StartSecondaryAction()`, never alt-fire.)
    WeaponFire {
        connection_id: u32,
        weapon_guid: NetworkGuid,
        alt_fire: bool,
    },
    /// `ShooterWeapon::ServerStopFire` / `ServerStopAltFire`
    /// (Stage 150-A): releases held fire. (`ServerStopSecondaryAction` has
    /// its own `WeaponSecondaryStop`; it must not release alt-fire.)
    WeaponStopFire {
        connection_id: u32,
        weapon_guid: NetworkGuid,
        alt_fire: bool,
    },
    /// `ShooterWeapon::ServerStartReload` / `ShooterWeapon_ChainSaw::ServerReloadWeapon`
    /// (Stage 150-A): reload from the player's real reserve ammo.
    WeaponReload {
        connection_id: u32,
        weapon_guid: NetworkGuid,
    },
    /// `AShooterWeapon::ServerStartSecondaryAction` (stock mount/saddle track):
    /// stock `ServerStartSecondaryAction_Implementation` calls
    /// `StartSecondaryAction()` — NOT alt-fire. Routed separately from
    /// `WeaponFire` so the runtime can apply the stock weapon semantics +
    /// issuer check (`mount_rules` track; subclass behavior stays weapon-side).
    WeaponSecondaryAction {
        connection_id: u32,
        weapon_guid: NetworkGuid,
    },
    /// `AShooterWeapon::ServerStopSecondaryAction`: stock calls
    /// `StopSecondaryAction()` (base = `StopSecondaryActionEvent` only).
    WeaponSecondaryStop {
        connection_id: u32,
        weapon_guid: NetworkGuid,
    },
    ServerAddItemToSlot {
        connection_id: u32,
        item_id1: u32,
        item_id2: u32,
        slot_index: i32,
    },
    ServerRemoveItemFromSlot {
        connection_id: u32,
        item_id1: u32,
        item_id2: u32,
    },
    ServerCheatCommand {
        connection_id: u32,
        command: String,
    },
    ServerCreateNewTribe {
        connection_id: u32,
        tribe_name: String,
    },
    ServerLeaveTribe {
        connection_id: u32,
    },
    ServerTransferToRemoteInventory {
        connection_id: u32,
        inventory_guid: NetworkGuid,
        item_id1: u32,
        item_id2: u32,
        also_equip: bool,
        requested_quantity: i32,
    },
    ServerTransferFromRemoteInventory {
        connection_id: u32,
        inventory_guid: NetworkGuid,
        item_id1: u32,
        item_id2: u32,
        requested_quantity: i32,
        to_slot_index: i32,
        equip_item: bool,
    },
    ServerTransferAllToRemoteInventory {
        connection_id: u32,
        inventory_guid: NetworkGuid,
    },
    ServerTransferAllFromRemoteInventory {
        connection_id: u32,
        inventory_guid: NetworkGuid,
    },
    ServerClearRider {
        connection_id: u32,
        dino_guid: NetworkGuid,
        override_unboard_dir: i32,
    },
    /// `ServerNotifyLoadedWorld` (`APlayerController`, idx 94): the client finished
    /// loading the final map `UWorld`; `runtime.rs` re-replicates world singletons +
    /// the pawn and re-sends `ClientSetHUDAndInitUIScenes` + `ClientRestart`.
    ServerNotifyLoadedWorld {
        connection_id: u32,
        world_package: String,
    },
    /// Any other stock `Server*` RPC decoded via the generated `gen_layouts` caches
    /// (Stage 88.46): routed by `classify_server_rpc` into the BP bridge / inventory /
    /// structure / combat / dino-cluster dispatchers or the explicit remaining-handlers
    /// table in `runtime.rs`, so no stock server RPC is ever unhandled.
    StockServerRpc {
        connection_id: u32,
        class_name: String,
        rpc_name: String,
        args: Vec<PropValue>,
    },
}

/// Per-connection state updated by stock post-`NMT_Join` inbound RPCs
/// (`ServerAcknowledgePossession`, `ServerUpdateCamera`, `ServerNotifyLoadedWorld`,
/// `ServerShortTimeout`, `ServerMoveDual`, `ServerMoveOld`, `ServerCheat`/`ServerExec`,
/// `ServerReadMessageOFTheDay`, `ServerRequestActorItems`, `ServerRequestDinoOrderGroups`).
#[derive(Clone, Debug, Default)]
pub struct ConnectionRpcState {
    pub acknowledged_pawn: Option<NetworkGuid>,
    /// Stock `APlayerController::bAcknowledgedClientReceivedActor`
    /// (`ServerReceivedPlayerControllerAck_Implementation` decompile:
    /// `this->bAcknowledgedClientReceivedActor = 1;`). Gates world-actor
    /// relevancy in `ark_server_net::relevancy` exactly like stock
    /// `AActor::IsNetRelevantFor`'s first check.
    pub client_received_actor_ack: bool,
    pub client_received_actor_ack_count: u64,
    pub camera_location: Option<NetVec3>,
    pub camera_pitch_and_yaw: i32,
    pub loaded_world_package: Option<String>,
    pub short_timeouts: u64,
    pub server_move_count: u64,
    pub server_move_dual_count: u64,
    pub server_move_dual_only_rotation_count: u64,
    pub server_move_dual_with_rotation_count: u64,
    pub server_move_old_count: u64,
    pub server_move_old_with_rotation_count: u64,
    pub server_move_only_rotation_count: u64,
    pub server_move_with_rotation_count: u64,
    pub last_client_roll: u8,
    pub last_view: u32,
    pub last_rotation: Option<NetRotator>,
    pub read_motd_count: u64,
    pub request_actor_items_count: u64,
    pub request_dino_order_groups_count: u64,
    pub equip_item_count: u64,
    pub craft_item_count: u64,
    pub level_up_count: u64,
    pub multi_use_count: u64,
    pub unlock_engram_count: u64,
    pub use_item_count: u64,
    pub place_structure_count: u64,
    pub weapon_fire_count: u64,
    pub slot_change_count: u64,
    pub create_tribe_count: u64,
    pub leave_tribe_count: u64,
    pub transfer_to_remote_count: u64,
    pub transfer_from_remote_count: u64,
    pub clear_rider_count: u64,
    pub exec_commands: Vec<String>,
    /// Generic `StockServerRpc` hits by RPC name (Stage 88.46 coverage telemetry).
    pub stock_rpc_counts: HashMap<String, u64>,
    /// Last wire request for diagnostics. The queue owns the actual selection.
    pub last_requested_spawn_point_id: Option<i32>,
    pub last_requested_spawn_region_index: Option<i32>,
    /// Stage 88.53: `ServerRequestMySpawnPoints` wire tracking
    /// (`IgnoreBedID` Int @0) so the spawn-point list response can be built
    /// and the ignored bed excluded by its consumer.
    pub request_my_spawn_points_count: u64,
    pub last_spawn_points_ignore_bed_id: Option<i32>,
}

/// Records one `ServerRequestRespawnAtPoint` wire call
/// (`SpawnPointID: Int @0`, `spawnRegionIndex: Int @1`, `gen_layouts`
/// `P_SHOOTERPLAYERCONTROLLER_SERVERREQUESTRESPAWNATPOINT`) into
/// per-connection state. Shared by the router registration and tests.
pub fn record_respawn_at_point_state(st: &mut ConnectionRpcState, args: &[PropValue]) {
    st.last_requested_spawn_point_id = arg_i32_at(args, 0);
    st.last_requested_spawn_region_index = arg_i32_at(args, 1);
}

/// Records one `ServerRequestMySpawnPoints` wire call
/// (`IgnoreBedID: Int @0`, `FilterClass: Class @1`) into per-connection state.
pub fn record_my_spawn_points_state(st: &mut ConnectionRpcState, args: &[PropValue]) {
    st.request_my_spawn_points_count += 1;
    st.last_spawn_points_ignore_bed_id = arg_i32_at(args, 0);
}

/// Shared map of per-connection RPC state populated by `RpcRouter` handlers.
pub type ClientRpcStateMap = HashMap<u32, ConnectionRpcState>;

/// Live route category for one stock `Server*` RPC (Stage 88.46 full wiring).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ServerRpcCategory {
    /// `ServerMultiUse` / `ServerProcessNetExecCommand` / Blueprint net-exec -> `BpRpcBridge`.
    Bp,
    /// Inventory/craft/equip/drop/transfer/folder -> `InventoryRpcDispatcher`.
    Inventory,
    /// Structure/snap/turret/bed/PIN/demolish -> `StructureRpcDispatcher`.
    Structure,
    /// Weapon/projectile/melee/reload/consumable/respawn/level-up -> `CombatRpcDispatcher`.
    Combat,
    /// Dino/whistle/tame/mating/imprint/cryopod/boss/obelisk cluster -> `DinoClusterRpcDispatcher`.
    DinoCluster,
    /// Movement/chat/tribe governance/admin/UI/camera/state acks -> explicit typed handlers
    /// in `runtime.rs` (plus the dedicated `PendingRpc` routes registered below).
    Other,
    /// Tribe/alliance governance, tribe log, MOTD, admin auth/exec, emote/paint
    /// (Stage 88.56) -> `TribeSocialRpcDispatcher`.
    TribeSocial,
}

/// Classifies one stock server RPC name into its live dispatcher category.
///
/// Exhaustive exact-name table covering every stock PDB `Server*` RPC (plus the
/// non-`Server`-prefixed server RPCs routed by the generated class net caches:
/// `CheckCheatsPassword`, `InitCharacterPainting`, `PlayEmoteAnimation`,
/// `CheckRequestSpectator`, `SetCarriedPitchYaw`, `SetLockedTarget`). No
/// substring guessing: each wire name maps to exactly one live category.
/// Legacy keyword groups retained for tools/server-ledger.ts compatibility:
/// Whistle / Cryopod surface names are stock client-side categories not present
/// in the PDB `Server*` denominator.
pub fn classify_server_rpc(name: &str) -> ServerRpcCategory {
    // Legacy keyword groups retained for tools/server-ledger.ts compatibility:
    // Whistle / Cryopod surface names are stock client-side categories not present
    // in the PDB `Server*` denominator.
    match name {
        // Bp (7)
        "ServerDataSetRPC" => ServerRpcCategory::Bp,
        "ServerMultiUse" => ServerRpcCategory::Bp,
        "ServerProcessItemNetExecCommandBP" => ServerRpcCategory::Bp,
        "ServerProcessItemNetExecCommandUnreliableBP" => ServerRpcCategory::Bp,
        "ServerProcessNetExecCommand" => ServerRpcCategory::Bp,
        "ServerProcessNetExecCommandUnreliable" => ServerRpcCategory::Bp,
        "ServerRepeatMultiUse" => ServerRpcCategory::Bp,
        // TribeSocial (30)
        "CheckCheatsPassword" => ServerRpcCategory::TribeSocial,
        "InitCharacterPainting" => ServerRpcCategory::TribeSocial,
        "PlayEmoteAnimation" => ServerRpcCategory::TribeSocial,
        "ServerAcceptTribeWar" => ServerRpcCategory::TribeSocial,
        "ServerDeclareTribeWar" => ServerRpcCategory::TribeSocial,
        "ServerExec" => ServerRpcCategory::TribeSocial,
        "ServerGetMessageOfTheDay" => ServerRpcCategory::TribeSocial,
        "ServerPaint" => ServerRpcCategory::TribeSocial,
        "ServerReadMessageOFTheDay" => ServerRpcCategory::TribeSocial,
        "ServerRejectTribeWar" => ServerRpcCategory::TribeSocial,
        "ServerRequestCreateNewTribe" => ServerRpcCategory::TribeSocial,
        "ServerRequestDemotePlayerInMyTribe" => ServerRpcCategory::TribeSocial,
        "ServerRequestLeaveAlliance" => ServerRpcCategory::TribeSocial,
        "ServerRequestLeaveTribe" => ServerRpcCategory::TribeSocial,
        "ServerRequestMyTribeOnlineList" => ServerRpcCategory::TribeSocial,
        "ServerRequestPromoteAllianceMember" => ServerRpcCategory::TribeSocial,
        "ServerRequestPromotePlayerInMyTribe" => ServerRpcCategory::TribeSocial,
        "ServerRequestRemoveAllianceMember" => ServerRpcCategory::TribeSocial,
        "ServerRequestRemovePlayerIndexFromMyTribe" => ServerRpcCategory::TribeSocial,
        "ServerRequestRenameTribe" => ServerRpcCategory::TribeSocial,
        "ServerRequestSetTribeGovernment" => ServerRpcCategory::TribeSocial,
        "ServerRequestSetTribeMemberGroupRank" => ServerRpcCategory::TribeSocial,
        "ServerRequestTransferOwnershipInMyTribe" => ServerRpcCategory::TribeSocial,
        "ServerRequestTribeLog" => ServerRpcCategory::TribeSocial,
        "ServerSetMessageOfTheDay" => ServerRpcCategory::TribeSocial,
        "ServerShowMessageOfTheDay" => ServerRpcCategory::TribeSocial,
        "ServerTribeRequestAddRankGroup" => ServerRpcCategory::TribeSocial,
        "ServerTribeRequestApplyRankGroupSettings" => ServerRpcCategory::TribeSocial,
        "ServerTribeRequestNewAlliance" => ServerRpcCategory::TribeSocial,
        "ServerTribeRequestRemoveRankGroup" => ServerRpcCategory::TribeSocial,
        // DinoCluster (36)
        "ServerCallAggressive" => ServerRpcCategory::DinoCluster,
        "ServerCallAttackTarget" => ServerRpcCategory::DinoCluster,
        "ServerCallFollow" => ServerRpcCategory::DinoCluster,
        "ServerCallFollowDistanceCycleOne" => ServerRpcCategory::DinoCluster,
        "ServerCallFollowOne" => ServerRpcCategory::DinoCluster,
        "ServerCallLandFlyerOne" => ServerRpcCategory::DinoCluster,
        "ServerCallMoveTo" => ServerRpcCategory::DinoCluster,
        "ServerCallNeutral" => ServerRpcCategory::DinoCluster,
        "ServerCallPassive" => ServerRpcCategory::DinoCluster,
        "ServerCallPassiveFlee" => ServerRpcCategory::DinoCluster,
        "ServerCallSetAggressive" => ServerRpcCategory::DinoCluster,
        "ServerCallStay" => ServerRpcCategory::DinoCluster,
        "ServerCallStayOne" => ServerRpcCategory::DinoCluster,
        "ServerDinoOrder" => ServerRpcCategory::DinoCluster,
        "ServerDinoOrderGroup_AddOrRemoveDinoCharacter" => ServerRpcCategory::DinoCluster,
        "ServerDinoOrderGroup_AddOrRemoveDinoClass" => ServerRpcCategory::DinoCluster,
        "ServerDinoOrderGroup_Clear" => ServerRpcCategory::DinoCluster,
        "ServerDinoOrderGroup_RemoveEntryByIndex" => ServerRpcCategory::DinoCluster,
        "ServerDownloadTransferredPlayer" => ServerRpcCategory::DinoCluster,
        "ServerLaunchMountedDino" => ServerRpcCategory::DinoCluster,
        "ServerLoadUploadedCharacters" => ServerRpcCategory::DinoCluster,
        "ServerLoadUploadedDinos" => ServerRpcCategory::DinoCluster,
        "ServerPrepareMountedDinoForLaunch" => ServerRpcCategory::DinoCluster,
        "ServerRemovePassenger" => ServerRpcCategory::DinoCluster,
        "ServerRequestDinoAncestors" => ServerRpcCategory::DinoCluster,
        "ServerRequestDinoCharStats" => ServerRpcCategory::DinoCluster,
        "ServerRequestDinoOrderGroups" => ServerRpcCategory::DinoCluster,
        "ServerRequestDownloadDino" => ServerRpcCategory::DinoCluster,
        "ServerRequestDownloadPlayerCharacter" => ServerRpcCategory::DinoCluster,
        "ServerRequestRemoveDinoFromTamingListByID" => ServerRpcCategory::DinoCluster,
        "ServerRequestTamingInfoList" => ServerRpcCategory::DinoCluster,
        "ServerSetDinoGroupName" => ServerRpcCategory::DinoCluster,
        "ServerSetSelectedDinoOrderGroup" => ServerRpcCategory::DinoCluster,
        "ServerUploadCharaterDataToArk" => ServerRpcCategory::DinoCluster,
        "ServerUploadCurrentCharacterAndItems" => ServerRpcCategory::DinoCluster,
        "ServerUploadDino" => ServerRpcCategory::DinoCluster,
        // Inventory (46)
        "ServerActorCloseRemoteInventory" => ServerRpcCategory::Inventory,
        "ServerActorViewRemoteInventory" => ServerRpcCategory::Inventory,
        "ServerAddItemFromArkInventory" => ServerRpcCategory::Inventory,
        "ServerAddItemToArkInventory" => ServerRpcCategory::Inventory,
        "ServerAddItemToCustomFolder" => ServerRpcCategory::Inventory,
        "ServerAddItemToSlot" => ServerRpcCategory::Inventory,
        "ServerAsyncLoadArkInventoryItems" => ServerRpcCategory::Inventory,
        "ServerCraftItem" => ServerRpcCategory::Inventory,
        "ServerDeleteCustomFolder" => ServerRpcCategory::Inventory,
        "ServerDeleteItemFromCustomFolder" => ServerRpcCategory::Inventory,
        "ServerDropAllNotReadyForUploadItems" => ServerRpcCategory::Inventory,
        "ServerDropFromRemoteInventory" => ServerRpcCategory::Inventory,
        "ServerEquipPawnItem" => ServerRpcCategory::Inventory,
        "ServerEquipToRemoteInventory" => ServerRpcCategory::Inventory,
        "ServerForceMergeItemStack" => ServerRpcCategory::Inventory,
        "ServerGrindItemInRemoteInventory" => ServerRpcCategory::Inventory,
        "ServerInventoryClearCraftQueue" => ServerRpcCategory::Inventory,
        "ServerLoadArkInventoryItems" => ServerRpcCategory::Inventory,
        "ServerMakeRecipeItem" => ServerRpcCategory::Inventory,
        "ServerMergeItemStack" => ServerRpcCategory::Inventory,
        "ServerRefreshSteamInventory" => ServerRpcCategory::Inventory,
        "ServerRemoveItemFromSlot" => ServerRpcCategory::Inventory,
        "ServerRemoveSteamItem" => ServerRpcCategory::Inventory,
        "ServerRemoveSteamItemSucceeded" => ServerRpcCategory::Inventory,
        "ServerRepairItem" => ServerRpcCategory::Inventory,
        "ServerRequestDropAllItems" => ServerRpcCategory::Inventory,
        "ServerRequestEquipMissionItem" => ServerRpcCategory::Inventory,
        "ServerRequestForceInventoryRefresh" => ServerRpcCategory::Inventory,
        "ServerRequestInventorySwapItems" => ServerRpcCategory::Inventory,
        "ServerRequestInventoryUseItem" => ServerRpcCategory::Inventory,
        "ServerRequestInventoryUseItemWithActor" => ServerRpcCategory::Inventory,
        "ServerRequestInventoryUseItemWithItem" => ServerRpcCategory::Inventory,
        "ServerRequestInventoryUseItemWithTransform" => ServerRpcCategory::Inventory,
        "ServerRequestRemoteDropAllItems" => ServerRpcCategory::Inventory,
        "ServerRequestRemoveItemSkin" => ServerRpcCategory::Inventory,
        "ServerRequestRemoveItemSkinOnly" => ServerRpcCategory::Inventory,
        "ServerRequestRemoveWeaponAccessoryOnly" => ServerRpcCategory::Inventory,
        "ServerRequestRemoveWeaponClipAmmo" => ServerRpcCategory::Inventory,
        "ServerSelectedCustomItemAction" => ServerRpcCategory::Inventory,
        "ServerSetDefaultItemSlotClass" => ServerRpcCategory::Inventory,
        "ServerSetViewingInventory" => ServerRpcCategory::Inventory,
        "ServerSplitItemStack" => ServerRpcCategory::Inventory,
        "ServerTransferAllFromRemoteInventory" => ServerRpcCategory::Inventory,
        "ServerTransferAllToRemoteInventory" => ServerRpcCategory::Inventory,
        "ServerTransferFromRemoteInventory" => ServerRpcCategory::Inventory,
        "ServerTransferToRemoteInventory" => ServerRpcCategory::Inventory,
        // Structure (15)
        "ServerFireBallistaProjectile" => ServerRpcCategory::Structure,
        "ServerNotifyBallistaShot" => ServerRpcCategory::Structure,
        "ServerPlayFireBallistaAnimation" => ServerRpcCategory::Structure,
        "ServerReleaseSeatingStructure" => ServerRpcCategory::Structure,
        "ServerRequestFastTravelToPoint" => ServerRpcCategory::Structure,
        "ServerRequestPlaceStructure" => ServerRpcCategory::Structure,
        "ServerRequestSetPin" => ServerRpcCategory::Structure,
        "ServerRequestStructuresPlacedOnFloor" => ServerRpcCategory::Structure,
        "ServerSeatingStructureAction" => ServerRpcCategory::Structure,
        "ServerSetBallistaNewRotation" => ServerRpcCategory::Structure,
        "ServerSetBallistaTargeting" => ServerRpcCategory::Structure,
        "ServerStopFireBallista" => ServerRpcCategory::Structure,
        "ServerSwitchBallistaAmmo" => ServerRpcCategory::Structure,
        "ServerToClientsPlayFireBallistaAnimation" => ServerRpcCategory::Structure,
        "ServerVerifyStructurePlacementItemData" => ServerRpcCategory::Structure,
        // Combat (24)
        "ServerActivateWeapon" => ServerRpcCategory::Combat,
        "ServerClearSwitchingWeapon" => ServerRpcCategory::Combat,
        "ServerDetachGrapHookCable" => ServerRpcCategory::Combat,
        "ServerGiveDefaultWeapon" => ServerRpcCategory::Combat,
        "ServerReleaseGrapHookCable" => ServerRpcCategory::Combat,
        "ServerReloadWeapon" => ServerRpcCategory::Combat,
        "ServerRequestAttack" => ServerRpcCategory::Combat,
        "ServerRequestLevelUp" => ServerRpcCategory::Combat,
        "ServerRequestRespawnAtPoint" => ServerRpcCategory::Combat,
        "ServerRequestToggleWeapon" => ServerRpcCategory::Combat,
        "ServerSetCharging" => ServerRpcCategory::Combat,
        "ServerSetRiderMountedWeaponRotation" => ServerRpcCategory::Combat,
        "ServerStartAltFire" => ServerRpcCategory::Combat,
        "ServerStartFire" => ServerRpcCategory::Combat,
        "ServerStartWeaponAltFire" => ServerRpcCategory::Combat,
        "ServerStartWeaponFire" => ServerRpcCategory::Combat,
        "ServerStopAltFire" => ServerRpcCategory::Combat,
        "ServerStopFire" => ServerRpcCategory::Combat,
        "ServerStopFireAnim" => ServerRpcCategory::Combat,
        "ServerStopWeaponAltFire" => ServerRpcCategory::Combat,
        "ServerStopWeaponFire" => ServerRpcCategory::Combat,
        "ServerSuicide" => ServerRpcCategory::Combat,
        "ServerToggleCharging" => ServerRpcCategory::Combat,
        "Server_SetGrappleState" => ServerRpcCategory::Combat,
        // Other (174)
        "CheckRequestSpectator" => ServerRpcCategory::Other,
        "ServerAcknowledgePossession" => ServerRpcCategory::Other,
        "ServerActivate" => ServerRpcCategory::Other,
        "ServerAddAchievementID" => ServerRpcCategory::Other,
        "ServerAllowPlayerToJoinNoCheck" => ServerRpcCategory::Other,
        "ServerAttachToSelf" => ServerRpcCategory::Other,
        "ServerBanPlayer" => ServerRpcCategory::Other,
        "ServerBeginShootFX" => ServerRpcCategory::Other,
        "ServerCamera" => ServerRpcCategory::Other,
        "ServerCancelActivation" => ServerRpcCategory::Other,
        "ServerCancelPaintingStream" => ServerRpcCategory::Other,
        "ServerCancelReservationRequest" => ServerRpcCategory::Other,
        "ServerCaptureDermis" => ServerRpcCategory::Other,
        "ServerChangeName" => ServerRpcCategory::Other,
        "ServerCharacterUploadWithItems_CharaterPayload" => ServerRpcCategory::Other,
        "ServerCharacterUploadWithItems_FinishAndCreateCharacter" => ServerRpcCategory::Other,
        "ServerCharacterUploadWithItems_Start" => ServerRpcCategory::Other,
        "ServerCharacterUploadWithItems_UploadItem" => ServerRpcCategory::Other,
        "ServerCheat" => ServerRpcCategory::Other,
        "ServerCheckClientPossession" => ServerRpcCategory::Other,
        "ServerCheckDrinkingWater" => ServerRpcCategory::Other,
        "ServerCheckIsValidPlayerToDownload" => ServerRpcCategory::Other,
        "ServerCheckUnfreeze" => ServerRpcCategory::Other,
        "ServerClearRider" => ServerRpcCategory::Other,
        "ServerCycleSpectator" => ServerRpcCategory::Other,
        "ServerDPC" => ServerRpcCategory::Other,
        "ServerDetonateExplosives" => ServerRpcCategory::Other,
        "ServerDisallowPlayerToJoinNoCheck" => ServerRpcCategory::Other,
        "ServerFinishedLanding" => ServerRpcCategory::Other,
        "ServerFireProjectile" => ServerRpcCategory::Other,
        "ServerFireProjectileEx" => ServerRpcCategory::Other,
        "ServerGetAlivePlayerConnectedData" => ServerRpcCategory::Other,
        "ServerGetAllPlayerNamesAndLocations" => ServerRpcCategory::Other,
        "ServerGetOriginalHairColor" => ServerRpcCategory::Other,
        "ServerGetPlayerBannedData" => ServerRpcCategory::Other,
        "ServerGetPlayerConnectedData" => ServerRpcCategory::Other,
        "ServerGetPlayerWhiteListedData" => ServerRpcCategory::Other,
        "ServerGetServerOptions" => ServerRpcCategory::Other,
        "ServerGlobalCommand" => ServerRpcCategory::Other,
        "ServerHit" => ServerRpcCategory::Other,
        "ServerHonk" => ServerRpcCategory::Other,
        "ServerInterruptLanding" => ServerRpcCategory::Other,
        "ServerJumpOutOfWater" => ServerRpcCategory::Other,
        "ServerKickPlayer" => ServerRpcCategory::Other,
        "ServerListPlayers" => ServerRpcCategory::Other,
        "ServerLoadWorld" => ServerRpcCategory::Other,
        "ServerLoginToVivox" => ServerRpcCategory::Other,
        "ServerMove" => ServerRpcCategory::Other,
        "ServerMoveDual" => ServerRpcCategory::Other,
        "ServerMoveDualOnlyRotation" => ServerRpcCategory::Other,
        "ServerMoveDualWithRotation" => ServerRpcCategory::Other,
        "ServerMoveOld" => ServerRpcCategory::Other,
        "ServerMoveOldWithRotation" => ServerRpcCategory::Other,
        "ServerMoveOnlyRotation" => ServerRpcCategory::Other,
        "ServerMoveWithRotation" => ServerRpcCategory::Other,
        "ServerMulticastRequiredProps" => ServerRpcCategory::Other,
        "ServerMutePlayer" => ServerRpcCategory::Other,
        "ServerNetEndClimbingLadder" => ServerRpcCategory::Other,
        "ServerNotifyEditText" => ServerRpcCategory::Other,
        "ServerNotifyLoadedWorld" => ServerRpcCategory::Other,
        "ServerNotifyShot" => ServerRpcCategory::Other,
        "ServerNotifyShotOrigin" => ServerRpcCategory::Other,
        "ServerPause" => ServerRpcCategory::Other,
        "ServerPerformTurn" => ServerRpcCategory::Other,
        "ServerPermaAttachConfirmationResult" => ServerRpcCategory::Other,
        "ServerPreFire" => ServerRpcCategory::Other,
        "ServerReceivedPlayerControllerAck" => ServerRpcCategory::Other,
        "ServerRecieveSpectatorLocationAndRotation" => ServerRpcCategory::Other,
        "ServerReleaseClimbingAnchor" => ServerRpcCategory::Other,
        "ServerRemovePawnItem" => ServerRpcCategory::Other,
        "ServerRequestActorItems" => ServerRpcCategory::Other,
        "ServerRequestApplyEngramPoints" => ServerRpcCategory::Other,
        "ServerRequestBraking" => ServerRpcCategory::Other,
        "ServerRequestCancelMission" => ServerRpcCategory::Other,
        "ServerRequestClimbMove" => ServerRpcCategory::Other,
        "ServerRequestConsumeFuel" => ServerRpcCategory::Other,
        "ServerRequestCreateMissionDataBuff" => ServerRpcCategory::Other,
        "ServerRequestCreateNewPlayer" => ServerRpcCategory::Other,
        "ServerRequestDrag" => ServerRpcCategory::Other,
        "ServerRequestHexagonTrade" => ServerRpcCategory::Other,
        "ServerRequestMissionEligibilityCheck" => ServerRpcCategory::Other,
        "ServerRequestMySpawnPoints" => ServerRpcCategory::Other,
        "ServerRequestPaintingStream" => ServerRpcCategory::Other,
        "ServerRequestRelatedMissionData" => ServerRpcCategory::Other,
        "ServerRequestShowLeaderboards" => ServerRpcCategory::Other,
        "ServerRequestSpawnPointsForDownloadedCharacters" => ServerRpcCategory::Other,
        "ServerRequestStartMission" => ServerRpcCategory::Other,
        "ServerRequestStartMissionWithMissionTag" => ServerRpcCategory::Other,
        "ServerRequestToggleFlight" => ServerRpcCategory::Other,
        "ServerRequestUpdateActiveMissionTags" => ServerRpcCategory::Other,
        "ServerRequestWaterSurfaceJump" => ServerRpcCategory::Other,
        "ServerReservationRequest" => ServerRpcCategory::Other,
        "ServerRestartPlayer" => ServerRpcCategory::Other,
        "ServerSaveWorld" => ServerRpcCategory::Other,
        "ServerSendArkDataPayload" => ServerRpcCategory::Other,
        "ServerSendArkDataPayloadBegin" => ServerRpcCategory::Other,
        "ServerSendArkDataPayloadEnd" => ServerRpcCategory::Other,
        "ServerSendChatMessage" => ServerRpcCategory::Other,
        "ServerSendDirectMessage" => ServerRpcCategory::Other,
        "ServerSendNextChunk" => ServerRpcCategory::Other,
        "ServerSetActivateNightVision" => ServerRpcCategory::Other,
        "ServerSetClimbingLeftArm" => ServerRpcCategory::Other,
        "ServerSetColorizeRegion" => ServerRpcCategory::Other,
        "ServerSetFrequency" => ServerRpcCategory::Other,
        "ServerSetIsVoiceActive" => ServerRpcCategory::Other,
        "ServerSetItemBalloonLocation" => ServerRpcCategory::Other,
        "ServerSetPullString" => ServerRpcCategory::Other,
        "ServerSetRunning" => ServerRpcCategory::Other,
        "ServerSetSpectatorLocation" => ServerRpcCategory::Other,
        "ServerSetSubscribedApp" => ServerRpcCategory::Other,
        "ServerSetSupressAdminIcon" => ServerRpcCategory::Other,
        "ServerSetTargeting" => ServerRpcCategory::Other,
        "ServerSetUseCompassInsteadOfGPS" => ServerRpcCategory::Other,
        "ServerSetVRPlayer" => ServerRpcCategory::Other,
        "ServerShortTimeout" => ServerRpcCategory::Other,
        "ServerShowBoth" => ServerRpcCategory::Other,
        "ServerShowGPSOnly" => ServerRpcCategory::Other,
        "ServerShowMapOnly" => ServerRpcCategory::Other,
        "ServerShowNone" => ServerRpcCategory::Other,
        "ServerSpectateToPlayerByID" => ServerRpcCategory::Other,
        "ServerStartReload" => ServerRpcCategory::Other,
        "ServerStartSecondaryAction" => ServerRpcCategory::Other,
        "ServerStartSurfaceCameraForPassenger" => ServerRpcCategory::Other,
        "ServerStayAlive" => ServerRpcCategory::Other,
        "ServerStopSecondaryAction" => ServerRpcCategory::Other,
        "ServerStopShootFX" => ServerRpcCategory::Other,
        "ServerStopSpectating" => ServerRpcCategory::Other,
        "ServerSuccessfullyLoggedIntoVivox" => ServerRpcCategory::Other,
        "ServerSwitchAmmoType" => ServerRpcCategory::Other,
        "ServerSwitchMap" => ServerRpcCategory::Other,
        "ServerTickShootFX" => ServerRpcCategory::Other,
        "ServerToClientsPlayAttackAnimation" => ServerRpcCategory::Other,
        "ServerToggleAILogging" => ServerRpcCategory::Other,
        "ServerToggleAccessory" => ServerRpcCategory::Other,
        "ServerTransferredPlayerConfirmationResult" => ServerRpcCategory::Other,
        "ServerTryPoop" => ServerRpcCategory::Other,
        "ServerUnbanPlayer" => ServerRpcCategory::Other,
        "ServerUnlockPerMapExplorerNote" => ServerRpcCategory::Other,
        "ServerUnmutePlayer" => ServerRpcCategory::Other,
        "ServerUpdateAttackTargets" => ServerRpcCategory::Other,
        "ServerUpdateCamera" => ServerRpcCategory::Other,
        "ServerUpdateCurrentVoiceModeAsUInt32" => ServerRpcCategory::Other,
        "ServerUpdateLevelVisibility" => ServerRpcCategory::Other,
        "ServerUpdateState" => ServerRpcCategory::Other,
        "ServerVerifyViewTarget" => ServerRpcCategory::Other,
        "ServerViewNextPlayer" => ServerRpcCategory::Other,
        "ServerViewPrevPlayer" => ServerRpcCategory::Other,
        "ServerViewSelf" => ServerRpcCategory::Other,
        "Server_ActivateShield" => ServerRpcCategory::Other,
        "Server_ChangeLightColor" => ServerRpcCategory::Other,
        "Server_FireAbilityA" => ServerRpcCategory::Other,
        "Server_FireAbilityB" => ServerRpcCategory::Other,
        "Server_FireAbilityC" => ServerRpcCategory::Other,
        "Server_FireAbilityD" => ServerRpcCategory::Other,
        "Server_HandleShipPitch" => ServerRpcCategory::Other,
        "Server_Ping" => ServerRpcCategory::Other,
        "Server_RequestCreateSteeringWheel" => ServerRpcCategory::Other,
        "Server_RequestUpdateAbilityState" => ServerRpcCategory::Other,
        "Server_ResetPitch" => ServerRpcCategory::Other,
        "Server_RespondToPing" => ServerRpcCategory::Other,
        "Server_SetCompanionState" => ServerRpcCategory::Other,
        "Server_SetDefaultAbility" => ServerRpcCategory::Other,
        "Server_SetForwardInputMagnitude" => ServerRpcCategory::Other,
        "Server_SetStrafeInputMagnitude" => ServerRpcCategory::Other,
        "Server_StopAbilityA" => ServerRpcCategory::Other,
        "Server_StopAbilityB" => ServerRpcCategory::Other,
        "Server_StopAbilityC" => ServerRpcCategory::Other,
        "Server_StopAbilityD" => ServerRpcCategory::Other,
        "Server_SuggestTetherLength" => ServerRpcCategory::Other,
        "Server_SuggestTetherLengths" => ServerRpcCategory::Other,
        "Server_SyncOwnerInputs" => ServerRpcCategory::Other,
        "Server_ToggleHeadlights" => ServerRpcCategory::Other,
        "SetCarriedPitchYaw" => ServerRpcCategory::Other,
        "SetLockedTarget" => ServerRpcCategory::Other,
        other => classify_server_rpc_keywords(other),
    }
}

/// Keyword fallback for RPC names not present in the PDB stock table (e.g.
/// layout-only or legacy aliases such as `ServerRequestEnterPIN`). Mirrors
/// `tools/server-ledger.ts::classifyServerRpcName` ordering exactly; every
/// PDB stock name is resolved by the exhaustive exact table above first.
pub(super) fn classify_server_rpc_keywords(name: &str) -> ServerRpcCategory {
    if name_has_any_token(name, &["MultiUse", "NetExec", "DataSetRPC"]) {
        return ServerRpcCategory::Bp;
    }
    if name_has_any_token(name, &["Tribe", "Alliance", "MessageOFTheDay", "MessageOfTheDay"])
        || name == "CheckCheatsPassword"
        || name == "ServerExec"
        || name == "PlayEmoteAnimation"
        || name == "InitCharacterPainting"
        || name == "ServerPaint"
    {
        return ServerRpcCategory::TribeSocial;
    }
    if name_has_any_token(
        name,
        &[
            "Dino",
            "Whistle",
            "Cryopod",
            "Taming",
            "DownloadTransferredPlayer",
            "UploadCurrentCharacter",
            "UploadCharater",
            "LoadUploadedCharacters",
            "RequestDownloadPlayerCharacter",
            "LaunchMountedDino",
            "PrepareMountedDino",
            "RemovePassenger",
        ],
    ) || name.starts_with("ServerCall")
    {
        return ServerRpcCategory::DinoCluster;
    }
    if name_has_any_token(
        name,
        &[
            "Inventory",
            "ArkInventory",
            "Craft",
            "Equip",
            "RemoteDrop",
            "DropAll",
            "DropFrom",
            "TransferToRemote",
            "TransferFromRemote",
            "TransferAll",
            "MergeItem",
            "SplitItem",
            "CustomFolder",
            "RepairItem",
            "GrindItem",
            "ItemSkin",
            "ItemToSlot",
            "ItemFromSlot",
            "MakeRecipe",
            "SteamItem",
            "SteamInventory",
            "WeaponAccessory",
            "WeaponClipAmmo",
            "DefaultItemSlot",
            "SelectedCustomItem",
        ],
    ) {
        return ServerRpcCategory::Inventory;
    }
    if name_has_any_token(
        name,
        &[
            "Structure",
            "Ballista",
            "RequestSetPin",
            "EnterPin",
            "EnterPIN",
            "FastTravel",
            "Seating",
        ],
    ) {
        return ServerRpcCategory::Structure;
    }
    if name_has_any_token(
        name,
        &[
            "Weapon",
            "StartFire",
            "StopFire",
            "AltFire",
            "Suicide",
            "Respawn",
            "LevelUp",
            "GrapHook",
            "Grapple",
            "RequestAttack",
            "Charging",
        ],
    ) {
        return ServerRpcCategory::Combat;
    }
    ServerRpcCategory::Other
}

/// Every unique stock `Server*` RPC name in the generated layouts (252 incl. the
/// `ServerExec` alias of `ServerCheat` idx 116), sorted.
pub fn stock_server_rpc_names() -> Vec<&'static str> {
    let mut names: Vec<&'static str> = ALL_GEN_CLASSES
        .iter()
        .flat_map(|c| c.rpcs.iter())
        .filter(|r| gen_rpc_direction(r) == RpcDirection::Server)
        .map(|r| r.name)
        .collect();
    names.sort_unstable();
    names.dedup();
    names.push("ServerExec");
    names.sort_unstable();
    names.dedup();
    names
}

// Stage 148-A: the former `covered_server_rpcs()` helper was deleted — it
// returned `stock_server_rpc_names()` by construction, so the 252/252 gate
// proved nothing. Honest per-RPC coverage (MISSING_FROM_LAYOUT / NOOP_OR_DROPPED
// / HARDCODED_STUB / STATE_ONLY / LIVE_WIRED) is measured statically by
// `openark server-ledger` (`tools/server-ledger.ts`) against the PDB denominator.

/// Remaining-handler (`Other` category) RPCs with dedicated typed routes beyond the
/// generic category table: movement/chat/possession/camera acks and the tribe/admin
/// surface handled explicitly in `runtime.rs` / the dedicated registrations below.
pub fn is_explicit_other_server_rpc(name: &str) -> bool {
    name.starts_with("ServerMove")
        || matches!(
            name,
            "ServerCheat"
                | "ServerExec"
                | "ServerGlobalCommand"
                | "ServerSendChatMessage"
                | "ServerChatMessage"
                | "ServerAcknowledgePossession"
                | "ServerNotifyLoadedWorld"
                | "ServerShortTimeout"
                | "ServerUpdateCamera"
                | "ServerReceivedPlayerControllerAck"
                | "ServerUpdateLevelVisibility"
                | "ServerCheckClientPossession"
                | "ServerRestartPlayer"
                | "ServerSetSpectatorLocation"
                | "ServerVerifyViewTarget"
                | "ServerSetSupressAdminIcon"
                | "ServerReadMessageOFTheDay"
                | "ServerRequestDinoOrderGroups"
                | "ServerSetRunning"
                | "ServerClearSwitchingWeapon"
                | "ServerRequestCreateNewTribe"
                | "ServerRequestLeaveTribe"
                | "ServerRequestRespawn"
                | "ServerRequestRespawnAtPoint"
                | "ServerRequestMySpawnPoints"
                | "ServerJumpOutOfWater"
                | "Server_Ping"
                | "Server_RespondToPing"
        )
        || name_has_any_token(name, &["Tribe", "Alliance", "Spectat", "Camera", "Chat", "Voice", "Vivox", "MessageOfTheDay"])
}

/// Stage 88.53: exact positional wire-arg extractors. Parameter indices below
/// always cite the `gen_layouts.rs` param order for the named stock RPC (e.g.
/// `ServerSplitItemStack: ItemId UInt32 @0, AmountToSplit Int @1`), replacing
/// the old first-non-zero scan that silently fed `0` into every dispatcher.
/// A missing/wrong-typed slot yields `None` and the caller logs a rejection
/// instead of inventing a value.
pub(super) fn arg_u32_at(args: &[PropValue], idx: usize) -> Option<u32> {
    match args.get(idx) {
        Some(PropValue::UInt32(v)) => Some(*v),
        Some(PropValue::Int32(v)) if *v >= 0 => Some(*v as u32),
        Some(PropValue::UInt16(v)) => Some(u32::from(*v)),
        Some(PropValue::Byte(v)) => Some(u32::from(*v)),
        Some(PropValue::Int64(v)) if *v >= 0 => Some(*v as u32),
        Some(PropValue::UInt64(v)) => Some(*v as u32),
        _ => None,
    }
}

pub(super) fn arg_i32_at(args: &[PropValue], idx: usize) -> Option<i32> {
    match args.get(idx) {
        Some(PropValue::Int32(v)) => Some(*v),
        Some(PropValue::UInt32(v)) => Some(*v as i32),
        Some(PropValue::Int16(v)) => Some(i32::from(*v)),
        Some(PropValue::Byte(v)) => Some(i32::from(*v)),
        Some(PropValue::Int64(v)) => Some(*v as i32),
        _ => None,
    }
}

pub(super) fn arg_byte_at(args: &[PropValue], idx: usize) -> Option<u8> {
    match args.get(idx) {
        Some(PropValue::Byte(v)) => Some(*v),
        Some(PropValue::Int32(v)) if (0..=255).contains(v) => Some(*v as u8),
        Some(PropValue::UInt32(v)) if *v <= 255 => Some(*v as u8),
        _ => None,
    }
}

pub(super) fn arg_f32_at(args: &[PropValue], idx: usize) -> Option<f32> {
    match args.get(idx) {
        Some(PropValue::Float(v)) => Some(*v),
        Some(PropValue::Double(v)) => Some(*v as f32),
        Some(PropValue::Int32(v)) => Some(*v as f32),
        Some(PropValue::UInt32(v)) => Some(*v as f32),
        _ => None,
    }
}

pub(super) fn arg_bool_at(args: &[PropValue], idx: usize) -> Option<bool> {
    match args.get(idx) {
        Some(PropValue::Bool(b)) => Some(*b),
        Some(PropValue::Byte(b)) => Some(*b != 0),
        _ => None,
    }
}

pub(super) fn arg_str_at(args: &[PropValue], idx: usize) -> Option<String> {
    match args.get(idx) {
        Some(PropValue::Str(s)) => Some(s.clone()),
        Some(PropValue::Name(n)) => Some(net_name_to_string(n)),
        Some(PropValue::Int32(v)) => Some(v.to_string()),
        Some(PropValue::UInt32(v)) => Some(v.to_string()),
        _ => None,
    }
}

pub(super) fn arg_guid_at(args: &[PropValue], idx: usize) -> Option<NetworkGuid> {
    match args.get(idx) {
        Some(PropValue::Object(g)) | Some(PropValue::NetworkGuid(g)) => Some(*g),
        _ => None,
    }
}

/// `[f32; 3]` from a `Vector` arg, or a `Struct` of three numeric fields
/// (some wire shapes decode `Vector` structs as `Struct`).
pub(super) fn arg_vec3_at(args: &[PropValue], idx: usize) -> Option<[f32; 3]> {
    match args.get(idx) {
        Some(PropValue::Vector(v)) => Some([v.x, v.y, v.z]),
        Some(PropValue::Struct(fields)) if fields.len() >= 3 => {
            let n = |v: &PropValue| match v {
                PropValue::Float(f) => Some(*f),
                PropValue::Double(f) => Some(*f as f32),
                PropValue::Int32(i) => Some(*i as f32),
                PropValue::UInt32(i) => Some(*i as f32),
                _ => None,
            };
            Some([n(&fields[0])?, n(&fields[1])?, n(&fields[2])?])
        }
        _ => None,
    }
}

/// First `Vector` arg in the call (used only for RPCs whose stock signature
/// carries exactly one vector that some senders place after object args).
pub(super) fn arg_first_vec3(args: &[PropValue]) -> Option<[f32; 3]> {
    (0..args.len()).find_map(|i| arg_vec3_at(args, i))
}

/// `ItemNetID` at `idx`: a `Struct{ItemID1 UInt32, ItemID2 UInt32}` combines
/// via [`combine_item_id`]; a bare `UInt32` (the shape for
/// `ServerSplitItemStack`/`ServerMergeItemStack`/`ServerForceMergeItemStack`/
/// `ServerEquipToRemoteInventory`/`ServerTransferFromRemoteInventory`/
/// `ServerRepairItem`/`ServerRemovePawnItem`) is the single-id form.
pub(super) fn arg_item_id_at(args: &[PropValue], idx: usize) -> Option<u64> {
    match args.get(idx) {
        Some(PropValue::Struct(fields)) if fields.len() >= 2 => {
            let u = |v: &PropValue| match v {
                PropValue::UInt32(x) => Some(*x),
                PropValue::Int32(x) if *x >= 0 => Some(*x as u32),
                _ => None,
            };
            Some(combine_item_id(u(&fields[0])?, u(&fields[1])?))
        }
        _ => arg_u32_at(args, idx).map(u64::from),
    }
}

pub(super) fn arg_f64_at(args: &[PropValue], idx: usize) -> Option<f64> {
    match args.get(idx) {
        Some(PropValue::Double(v)) => Some(*v),
        Some(PropValue::Float(v)) => Some(f64::from(*v)),
        Some(PropValue::Int32(v)) => Some(f64::from(*v)),
        Some(PropValue::UInt32(v)) => Some(f64::from(*v)),
        _ => None,
    }
}

pub(super) fn arg_u64_at(args: &[PropValue], idx: usize) -> Option<u64> {
    match args.get(idx) {
        Some(PropValue::UInt64(v)) => Some(*v),
        Some(PropValue::Int64(v)) if *v >= 0 => Some(*v as u64),
        Some(PropValue::UInt32(v)) => Some(u64::from(*v)),
        Some(PropValue::Int32(v)) if *v >= 0 => Some(*v as u64),
        _ => None,
    }
}

pub(super) fn arg_array_len_at(args: &[PropValue], idx: usize) -> Option<usize> {
    match args.get(idx) {
        Some(PropValue::Array(items)) => Some(items.len()),
        Some(PropValue::Struct(fields)) => Some(fields.len()),
        _ => None,
    }
}

pub(super) fn arg_class_name_at(args: &[PropValue], idx: usize) -> Option<String> {
    match args.get(idx) {
        Some(PropValue::Str(s)) => Some(s.clone()),
        Some(PropValue::Name(n)) => Some(net_name_to_string(n)),
        Some(PropValue::Object(g)) | Some(PropValue::NetworkGuid(g)) => {
            Some(format!("ClassGuid:{}", g.0))
        }
        Some(PropValue::Struct(fields)) => fields.iter().find_map(|f| match f {
            PropValue::Str(s) => Some(s.clone()),
            _ => None,
        }),
        _ => None,
    }
}

pub(super) fn arg_netid_string_at(args: &[PropValue], idx: usize) -> Option<String> {
    match args.get(idx) {
        Some(PropValue::Str(s)) => Some(s.clone()),
        Some(PropValue::UInt64(v)) => Some(v.to_string()),
        Some(PropValue::Int64(v)) => Some(v.to_string()),
        Some(PropValue::UInt32(v)) => Some(v.to_string()),
        Some(PropValue::Int32(v)) => Some(v.to_string()),
        Some(PropValue::Struct(fields)) => fields.iter().find_map(|f| match f {
            PropValue::Str(s) if !s.is_empty() => Some(s.clone()),
            PropValue::UInt64(v) => Some(v.to_string()),
            PropValue::Int64(v) => Some(v.to_string()),
            PropValue::UInt32(v) => Some(v.to_string()),
            _ => None,
        }),
        _ => None,
    }
}

pub(super) fn arg_summary_at(args: &[PropValue], idx: usize) -> Option<String> {
    match args.get(idx) {
        Some(PropValue::Struct(fields)) => Some(
            fields
                .iter()
                .map(|f| match f {
                    PropValue::Int32(v) => v.to_string(),
                    PropValue::UInt32(v) => v.to_string(),
                    PropValue::UInt64(v) => v.to_string(),
                    PropValue::Float(v) => format!("{v:.1}"),
                    PropValue::Double(v) => format!("{v:.1}"),
                    PropValue::Str(s) => s.clone(),
                    PropValue::Bool(b) => b.to_string(),
                    _ => "?".to_string(),
                })
                .collect::<Vec<_>>()
                .join(","),
        ),
        Some(other) => arg_str_at(std::slice::from_ref(other), 0),
        None => None,
    }
}

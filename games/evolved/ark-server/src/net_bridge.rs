//! Live network bridge wiring `ark-server-net` (`UdpGameServer`, `A2sUdpServer`, `RconServer`,
//! verified stock v361.7 `FRepLayout` / `FClassNetCache`, and `RpcRouter`) to the authoritative
//! server runtime.

#[cfg(test)]
mod dino_tests;
mod inventory;
mod item_data;
pub(crate) use inventory::order_snapshot;
mod movement;
mod package_index;
mod survivor_status;
pub use package_index::visit_package_index;

use ark_mods_runtime::vfs::MountedMod;
use ark_movement::math::Vec3 as MoveVec3;
use ark_movement::server_move::ServerMoveInput;
use ark_server_net::a2s::{A2sState, A2sUdpServer, ARK_A2S_BUILD_VERSION};
use ark_server_net::bitstream::{Guid, NetName, RepMovement, Rotator as NetRotator, UniqueNetIdRepl, Vec3 as NetVec3};
use ark_server_net::control::HandshakeConfig;
use ark_server_net::gen_layouts::{ALL_GEN_CLASSES, EXTRA_GEN_CLASSES, gen_rpc_direction};
use ark_server_net::netguid::NetworkGuid;
use ark_server_net::rcon::RconServer;
use ark_server_net::replayout::{
    ClassNetCache, ItemNetInfo, LifetimeCondition, PropType, PropValue, RepLayout, RpcDirection, RpcFunctionDef,
    func_flags,
};
use ark_server_net::server::{
    PostJoinPlayerAppearance, PostJoinPlayerConfig, PostJoinPlayerGuids, ServerEvent,
    UdpGameServer, WorldSingletonGuids,
};
use ark_server_net::steam_master::SteamMasterHandle;
use ark_server_net::stock_layouts::{
    PRIMAL_DINO_CHARACTER, PRIMAL_STRUCTURE, SHOOTER_CHARACTER, SHOOTER_GAME_STATE, SHOOTER_PLAYER_CONTROLLER,
    SHOOTER_WEAPON, StockClassSpec, StockNetGuidRegistry, stock_handles, stock_rpc_indices,
};
use ark_server_net::trace::NetTraceWriter;
use ark_world::World;
use ark_world::store::{ObjectId, ObjectKind, SavedObjRef};
use crate::cdo_compiler::{name_has_any_token, name_has_token};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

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
fn classify_server_rpc_keywords(name: &str) -> ServerRpcCategory {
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
fn arg_u32_at(args: &[PropValue], idx: usize) -> Option<u32> {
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

fn arg_i32_at(args: &[PropValue], idx: usize) -> Option<i32> {
    match args.get(idx) {
        Some(PropValue::Int32(v)) => Some(*v),
        Some(PropValue::UInt32(v)) => Some(*v as i32),
        Some(PropValue::Int16(v)) => Some(i32::from(*v)),
        Some(PropValue::Byte(v)) => Some(i32::from(*v)),
        Some(PropValue::Int64(v)) => Some(*v as i32),
        _ => None,
    }
}

fn arg_byte_at(args: &[PropValue], idx: usize) -> Option<u8> {
    match args.get(idx) {
        Some(PropValue::Byte(v)) => Some(*v),
        Some(PropValue::Int32(v)) if (0..=255).contains(v) => Some(*v as u8),
        Some(PropValue::UInt32(v)) if *v <= 255 => Some(*v as u8),
        _ => None,
    }
}

fn arg_f32_at(args: &[PropValue], idx: usize) -> Option<f32> {
    match args.get(idx) {
        Some(PropValue::Float(v)) => Some(*v),
        Some(PropValue::Double(v)) => Some(*v as f32),
        Some(PropValue::Int32(v)) => Some(*v as f32),
        Some(PropValue::UInt32(v)) => Some(*v as f32),
        _ => None,
    }
}

fn arg_bool_at(args: &[PropValue], idx: usize) -> Option<bool> {
    match args.get(idx) {
        Some(PropValue::Bool(b)) => Some(*b),
        Some(PropValue::Byte(b)) => Some(*b != 0),
        _ => None,
    }
}

fn arg_str_at(args: &[PropValue], idx: usize) -> Option<String> {
    match args.get(idx) {
        Some(PropValue::Str(s)) => Some(s.clone()),
        Some(PropValue::Name(n)) => Some(net_name_to_string(n)),
        Some(PropValue::Int32(v)) => Some(v.to_string()),
        Some(PropValue::UInt32(v)) => Some(v.to_string()),
        _ => None,
    }
}

fn arg_guid_at(args: &[PropValue], idx: usize) -> Option<NetworkGuid> {
    match args.get(idx) {
        Some(PropValue::Object(g)) | Some(PropValue::NetworkGuid(g)) => Some(*g),
        _ => None,
    }
}

/// `[f32; 3]` from a `Vector` arg, or a `Struct` of three numeric fields
/// (some wire shapes decode `Vector` structs as `Struct`).
fn arg_vec3_at(args: &[PropValue], idx: usize) -> Option<[f32; 3]> {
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
fn arg_first_vec3(args: &[PropValue]) -> Option<[f32; 3]> {
    (0..args.len()).find_map(|i| arg_vec3_at(args, i))
}

/// `ItemNetID` at `idx`: a `Struct{ItemID1 UInt32, ItemID2 UInt32}` combines
/// via [`combine_item_id`]; a bare `UInt32` (the shape for
/// `ServerSplitItemStack`/`ServerMergeItemStack`/`ServerForceMergeItemStack`/
/// `ServerEquipToRemoteInventory`/`ServerTransferFromRemoteInventory`/
/// `ServerRepairItem`/`ServerRemovePawnItem`) is the single-id form.
fn arg_item_id_at(args: &[PropValue], idx: usize) -> Option<u64> {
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

fn arg_f64_at(args: &[PropValue], idx: usize) -> Option<f64> {
    match args.get(idx) {
        Some(PropValue::Double(v)) => Some(*v),
        Some(PropValue::Float(v)) => Some(f64::from(*v)),
        Some(PropValue::Int32(v)) => Some(f64::from(*v)),
        Some(PropValue::UInt32(v)) => Some(f64::from(*v)),
        _ => None,
    }
}

fn arg_u64_at(args: &[PropValue], idx: usize) -> Option<u64> {
    match args.get(idx) {
        Some(PropValue::UInt64(v)) => Some(*v),
        Some(PropValue::Int64(v)) if *v >= 0 => Some(*v as u64),
        Some(PropValue::UInt32(v)) => Some(u64::from(*v)),
        Some(PropValue::Int32(v)) if *v >= 0 => Some(*v as u64),
        _ => None,
    }
}

fn arg_array_len_at(args: &[PropValue], idx: usize) -> Option<usize> {
    match args.get(idx) {
        Some(PropValue::Array(items)) => Some(items.len()),
        Some(PropValue::Struct(fields)) => Some(fields.len()),
        _ => None,
    }
}

fn arg_class_name_at(args: &[PropValue], idx: usize) -> Option<String> {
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

fn arg_netid_string_at(args: &[PropValue], idx: usize) -> Option<String> {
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

fn arg_summary_at(args: &[PropValue], idx: usize) -> Option<String> {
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

/// Live subsystem dispatchers mounted on `NetworkRuntime` (Stage 88.46): the four
/// typed gameplay RPC dispatchers plus per-connection inventories, structure world,
/// and the `BpRpcBridge`. `runtime.rs` ticks them every frame and routes every
/// generic `StockServerRpc` through here; the dedicated typed `PendingRpc` routes
/// (move/chat/craft/place/transfer/...) keep their existing authoritative paths.
pub struct LiveDispatchers {
    pub inventory: crate::rpc_inventory::InventoryRpcDispatcher,
    pub inventories: HashMap<u32, ark_gameplay::inventory_ops::FullInventory>,
    pub structures: crate::rpc_structures::StructureRpcDispatcher,
    pub structure_world: ark_gameplay::structures::StructureWorld,
    pub tribes: ark_gameplay::structures::TribeRegistry,
    pub combat: crate::rpc_combat::CombatRpcDispatcher,
    pub dinos: crate::rpc_dinos_cluster::DinoClusterRpcDispatcher,
    /// Stage 88.56 tribe/alliance governance, tribe log, MOTD, admin auth/exec,
    /// emote/paint. Shares `tribes` (above) as the membership store.
    pub tribe_social: crate::rpc_tribe_social::TribeSocialRpcDispatcher,
    pub bp: crate::bp_rpc_bridge::BpRpcBridge,
    /// RPCs dispatched per name (all categories).
    pub handled_counts: HashMap<String, u64>,
    /// Typed client events produced by the dispatchers (counts only; the dedicated
    /// typed routes emit their own wire events through `gameplay_world`).
    pub events_emitted: u64,
    /// Stage 88.47: typed client events queued for outbound wire emission
    /// (`live_world_sync::emit_queued_client_events` drains this every tick).
    pub outbound: VecDeque<(u32, crate::live_world_sync::OutboundClientEvent)>,
    /// Stage 88.47 world-sync maps: dispatcher id -> `.ark` `ObjectId`.
    pub structure_world_ids: HashMap<ark_gameplay::structures::StructureId, ObjectId>,
    pub dino_world_ids: HashMap<u64, ObjectId>,
    pub inventory_world_ids: HashMap<u32, ObjectId>,
    pub item_world_ids: HashMap<u64, ObjectId>,
    /// Boot-hydrated container inventories keyed by their `.ark` inventory `ObjectId`
    /// (player containers move into `inventories` on join via `hydrate_player_into_live`).
    pub container_inventories: HashMap<ObjectId, ark_gameplay::inventory_ops::FullInventory>,
    /// Lock state per structure (`ToggleLock` mutates no `Structure` field, so the sync
    /// layer owns it and flushes `bIsLocked` from here).
    pub structure_locked: HashMap<ark_gameplay::structures::StructureId, bool>,
    /// Hydration baselines: flush diffs live state against these snapshots.
    pub baseline_structures: HashMap<ark_gameplay::structures::StructureId, ark_gameplay::structures::Structure>,
    pub baseline_turrets: HashMap<ark_gameplay::structures::StructureId, ark_gameplay::structures_full::Turret>,
    pub baseline_beds: HashMap<ark_gameplay::structures::StructureId, ark_gameplay::structures_full::Bed>,
    pub baseline_activated: HashMap<ark_gameplay::structures::StructureId, bool>,
    pub baseline_locked: HashMap<ark_gameplay::structures::StructureId, bool>,
    pub baseline_dinos: HashMap<u64, ark_gameplay::dinos_breeding_cluster::DinoRecord>,
    pub baseline_inventories: HashMap<u32, crate::live_world_sync::InventoryBaseline>,
    pub baseline_containers: HashMap<ObjectId, crate::live_world_sync::InventoryBaseline>,
    /// Owners whose death bag was already flushed into `World` (spawn-once guard).
    pub spawned_death_bags: HashSet<u64>,
    /// Owners with a `DeathBagSpawned` event seen but not yet flushed.
    pub spawned_death_bag_events: HashSet<u64>,
    /// Stage 88.48: per-player spawn transform used to resolve a cryopod
    /// release whose wire call omitted impact coords — `player_id ->
    /// (location [x,y,z], yaw degrees)`. `live_world_sync` turns a missing
    /// release point into the grounded 250 cm player-forward fallback via
    /// [`crate::live_world_sync::cryo_release_fallback`]; producers without
    /// a player transform leave it unset and the snapshot transform wins.
    pub cryo_release_spawns: HashMap<u64, ([f32; 3], f32)>,
    /// Stage 88.53: wire `NetworkGuid -> .ark ObjectId` mirror of
    /// `NetworkRuntime::net_guid_to_world`, synced via
    /// [`LiveDispatchers::sync_net_guid_map`] so generic RPC dispatch can
    /// resolve structure/dino/remote-inventory `Object` args to live ids
    /// without the frozen `handle_stock_rpc` signature changing. Empty until
    /// the runtime syncs it; resolution then fails closed (logged rejection).
    pub net_guid_to_world: HashMap<NetworkGuid, ObjectId>,
    /// Stage 88.53: per-connection currently-open remote inventory
    /// (`ServerActorViewRemoteInventory` object arg), cleared on close.
    /// Remote ops whose wire call omits the inventory object resolve here.
    pub open_remote_inventories: HashMap<u32, ObjectId>,
    /// Stage 88.53: per-connection selected dino order group
    /// (`ServerSetSelectedDinoOrderGroup` `newGroup` Int), applied to group
    /// whistles instead of inventing `None`/`0`.
    pub selected_order_groups: HashMap<u32, u8>,
    /// Stage 88.53: last `ServerRequestRespawnAtPoint` spawn-point id/region
    /// per connection (wire Int @0/@1), preserved for the respawn consumer.
    pub last_requested_spawn_point_id: HashMap<u32, i32>,
    /// Saved survivor identity for structure ownership, independent of temporary connection IDs.
    pub survivor_ids: HashMap<u32, u64>,
    pub last_requested_spawn_region_index: HashMap<u32, i32>,
    /// Stage 88.53: queued `ServerRequestMySpawnPoints` responses: connection
    /// -> real owned/tribe bed structure ids collected from the live beds.
    pub pending_spawn_point_lists: HashMap<u32, Vec<ark_gameplay::structures::StructureId>>,
    /// Stage 88.53: bounded log of dispatcher rejections (rpc name + reason).
    /// Replaces the old silent `.unwrap_or_default()` swallow: every rejected
    /// generic RPC is `eprintln!`ed here and counted in `handled_counts`.
    pub rejection_log: VecDeque<String>,
    /// Stage 88.58: save directory for the `.arktribe` flush
    /// ([`crate::live_world_sync::flush_tribes_to_dir`]); set by save paths
    /// that own a directory, flushed alongside
    /// [`crate::live_world_sync::flush_live_mutations_to_world`] when set.
    pub tribe_save_dir: Option<std::path::PathBuf>,
}

impl Default for LiveDispatchers {
    fn default() -> Self {
        Self::new()
    }
}

impl LiveDispatchers {
    pub fn new() -> Self {
        Self {
            inventory: crate::rpc_inventory::InventoryRpcDispatcher::new(),
            inventories: HashMap::new(),
            structures: crate::rpc_structures::StructureRpcDispatcher::new(true),
            structure_world: ark_gameplay::structures::StructureWorld::new(),
            tribes: ark_gameplay::structures::TribeRegistry::new(),
            combat: crate::rpc_combat::CombatRpcDispatcher::new(),
            dinos: crate::rpc_dinos_cluster::DinoClusterRpcDispatcher::new(
                ark_gameplay::dinos_breeding_cluster::ClusterTransferService::default(),
            ),
            tribe_social: crate::rpc_tribe_social::TribeSocialRpcDispatcher::new(None),
            bp: crate::bp_rpc_bridge::BpRpcBridge::new(),
            handled_counts: HashMap::new(),
            events_emitted: 0,
            outbound: VecDeque::new(),
            structure_world_ids: HashMap::new(),
            dino_world_ids: HashMap::new(),
            inventory_world_ids: HashMap::new(),
            item_world_ids: HashMap::new(),
            container_inventories: HashMap::new(),
            structure_locked: HashMap::new(),
            baseline_structures: HashMap::new(),
            baseline_turrets: HashMap::new(),
            baseline_beds: HashMap::new(),
            baseline_activated: HashMap::new(),
            baseline_locked: HashMap::new(),
            baseline_dinos: HashMap::new(),
            baseline_inventories: HashMap::new(),
            baseline_containers: HashMap::new(),
            spawned_death_bags: HashSet::new(),
            spawned_death_bag_events: HashSet::new(),
            cryo_release_spawns: HashMap::new(),
            net_guid_to_world: HashMap::new(),
            open_remote_inventories: HashMap::new(),
            selected_order_groups: HashMap::new(),
            last_requested_spawn_point_id: HashMap::new(),
            survivor_ids: HashMap::new(),
            last_requested_spawn_region_index: HashMap::new(),
            pending_spawn_point_lists: HashMap::new(),
            rejection_log: VecDeque::new(),
            tribe_save_dir: None,
        }
    }

    /// Stage 88.53: mirrors `NetworkRuntime::net_guid_to_world` into this
    /// dispatcher so positional `Object` wire args resolve to live
    /// structures/dinos/container inventories. Callers on the runtime side
    /// sync it whenever the net-guid map changes (backwards-compatible:
    /// existing callers that never sync simply get logged rejections for
    /// guid-typed args instead of silently-wrong id `0`).
    pub fn sync_net_guid_map(&mut self, map: &HashMap<NetworkGuid, ObjectId>) {
        self.net_guid_to_world.clone_from(map);
    }

    fn note_rejection(&mut self, connection_id: u32, rpc_name: &str, reason: &str) {
        let line = format!("conn {connection_id} {rpc_name}: {reason}");
        eprintln!("net_bridge: rejected {line}");
        if self.rejection_log.len() >= 64 {
            self.rejection_log.pop_front();
        }
        self.rejection_log.push_back(line);
    }

    fn world_id_of_guid(&self, guid: NetworkGuid) -> Option<ObjectId> {
        self.net_guid_to_world.get(&guid).copied()
    }

    /// Structure id for a wire `Object` guid: guid -> world `ObjectId` ->
    /// reverse `structure_world_ids`. Legacy plain-`UInt32` structure ids at
    /// the same arg slot are accepted only when a live structure with that
    /// id exists (never a blind `0`).
    fn structure_id_of_guid_at(
        &self,
        args: &[PropValue],
        idx: usize,
    ) -> Option<ark_gameplay::structures::StructureId> {
        if let Some(guid) = arg_guid_at(args, idx)
            && guid.is_valid()
            && let Some(oid) = self.world_id_of_guid(guid)
            && let Some((sid, _)) = self.structure_world_ids.iter().find(|(_, o)| **o == oid)
        {
            return Some(*sid);
        }
        let raw = arg_u32_at(args, idx)?;
        self.structure_world.structures.contains_key(&raw).then_some(raw)
    }

    /// Live dino id for a wire `Object` guid: guid -> world `ObjectId` ->
    /// reverse `dino_world_ids`, falling back to the hydration convention
    /// (`id = oid.index + 1`, `live_world_sync`) only when that dino record
    /// actually exists in the live cluster.
    fn dino_id_of_guid_at(&self, args: &[PropValue], idx: usize) -> Option<u64> {
        let guid = arg_guid_at(args, idx)?;
        if !guid.is_valid() {
            return None;
        }
        let oid = self.world_id_of_guid(guid)?;
        if let Some((did, _)) = self.dino_world_ids.iter().find(|(_, o)| **o == oid) {
            return Some(*did);
        }
        let hydrated = u64::from(oid.index.saturating_add(1)).max(1);
        self.dinos.dinos.iter().any(|d| d.id == hydrated).then_some(hydrated)
    }

    /// Combatant/dino target id for a wire `Object` guid (attack-target and
    /// melee-style args): dino resolution first, then the hydration
    /// `oid.index + 1` combatant id when such a live combatant exists.
    fn combat_target_id_of_guid_at(&self, args: &[PropValue], idx: usize) -> Option<u64> {
        if let Some(did) = self.dino_id_of_guid_at(args, idx) {
            return Some(did);
        }
        let guid = arg_guid_at(args, idx)?;
        let oid = self.world_id_of_guid(guid)?;
        let hydrated = u64::from(oid.index.saturating_add(1)).max(1);
        self.combat.players.contains_key(&hydrated).then_some(hydrated)
    }

    /// Remote container `ObjectId` for an inventory RPC: the wire inventory
    /// `Object` arg at `idx` resolved through the guid map (must be a tracked
    /// container inventory), else the connection's currently-open remote
    /// inventory. `None` means the caller must not fabricate a remote.
    fn remote_oid_at(&self, connection_id: u32, args: &[PropValue], idx: usize) -> Option<ObjectId> {
        if let Some(guid) = arg_guid_at(args, idx)
            && guid.is_valid()
            && let Some(oid) = self.world_id_of_guid(guid)
            && self.container_inventories.contains_key(&oid)
        {
            return Some(oid);
        }
        self.open_remote_inventories.get(&connection_id).copied()
    }

    /// Real tribe id of a connection's player (`0` = no tribe / personal
    /// ownership, which `can_receive_whistle` matches via the commander id).
    fn tribe_id_of(&self, player: u64) -> u64 {
        self.tribes
            .tribe_of(player as ark_gameplay::structures::PlayerId)
            .unwrap_or(0)
            .max(0) as u64
    }

    /// Stage 88.56: real `ClientSetArkTributeLimits` payload (stock params
    /// `LimitItems,LimitDinos,LimitCharacters,MaxItems,MaxDinos,MaxCharacters`)
    /// derived from the live cluster config: `NoTributeDownloads` zeroes all
    /// maxima, otherwise the stock 50-slot caps apply.
    pub fn ark_tribute_limits_payload(&self) -> String {
        let blocked = self.dinos.cluster.config.no_tribute_downloads;
        let element_blocked = !self.dinos.cluster.config.allow_element_transfer;
        let max_items = if blocked { 0 } else { ark_gameplay::dinos_breeding_cluster::CLUSTER_MAX_ITEM_SLOTS_PER_PLAYER as i32 };
        let max_dinos = if blocked { 0 } else { 50 };
        let max_chars = if blocked { 0 } else { 50 };
        format!(
            "ClientSetArkTributeLimits:limitItems={blocked},limitDinos={blocked},limitCharacters={blocked},maxItems={max_items},maxDinos={max_dinos},maxCharacters={max_chars},allowElementTransfer={}",
            !element_blocked
        )
    }

    /// Uploaded-dino listing payload (`ClientUploadedDinosLoaded` data):
    /// sorted `key|species|level|dragWeight|expiry` entries from the live
    /// cluster store (never an empty placeholder when uploads exist).
    pub fn uploaded_dinos_listing_payload(&self) -> String {
        let mut entries: Vec<(&String, &ark_gameplay::dinos_breeding_cluster::DinoUpload)> =
            self.dinos.cluster.store.dinos.iter().collect();
        entries.sort_by(|a, b| a.0.cmp(b.0));
        let body = entries
            .iter()
            .map(|(k, u)| format!("{}|{}|{}|{}|{}", k, u.snapshot.dino.species, u.snapshot.dino.level.max(1), u.snapshot.dino.drag_weight, u.uploaded_at))
            .collect::<Vec<_>>()
            .join(";");
        format!("ClientUploadedDinosLoaded:count={};{body}", entries.len())
    }

    pub fn uploaded_characters_listing_payload(&self) -> String {
        let mut ids: Vec<u64> = self.dinos.cluster.store.survivors.keys().copied().collect();
        ids.sort_unstable();
        let body = ids.iter().map(|i| i.to_string()).collect::<Vec<_>>().join(";");
        format!("ClientUploadedCharactersLoaded:count={};{body}", ids.len())
    }

    /// Stage 88.56 boss-teleport gate (obelisk terminal `ServerMultiUse` path):
    /// builds the candidate from live state — tribe members in `combat.players`
    /// plus the tribe's tamed dinos with their real `drag_weight` — validates
    /// 10 players / 20 dinos / `DragWeight <= 560` via
    /// `ark_gameplay::validate_boss_entry`, and only then starts the arena
    /// teleport countdown. Returns the typed events (also queued outbound).
    pub fn handle_boss_teleport(&mut self, connection_id: u32, now: f64) -> Vec<crate::rpc_dinos_cluster::DinoClusterClientEvent> {
        use crate::rpc_dinos_cluster::DinoClusterClientEvent as E;
        let player = u64::from(connection_id.max(1));
        let tribe = self.tribes.tribe_of(player as ark_gameplay::structures::PlayerId);
        let mut player_ids: Vec<u64> = self
            .combat
            .players
            .keys()
            .copied()
            .filter(|id| tribe.is_some_and(|t| self.tribes.tribe_of(*id as ark_gameplay::structures::PlayerId) == Some(t)))
            .collect();
        if player_ids.is_empty() {
            player_ids.push(player);
        }
        player_ids.sort_unstable();
        let dinos: Vec<(u64, f32)> = self
            .dinos
            .dinos
            .iter()
            .filter(|d| d.tamed && tribe.is_some_and(|t| t.max(0) as u64 == d.tribe_id))
            .map(|d| (d.id, d.drag_weight))
            .collect();
        let candidate = ark_gameplay::dinos_breeding_cluster::BossEntryCandidate { player_ids, dinos };
        if let Err(e) = ark_gameplay::dinos_breeding_cluster::validate_boss_entry(&candidate) {
            let reason = format!("{e:?}");
            self.outbound.push_back((connection_id, crate::live_world_sync::OutboundClientEvent::BpNotification(format!("ClientMessage:BossTeleportRejected:{reason}"))));
            return vec![E::Rejected { reason }];
        }
        let evs = self.dinos.handle(crate::rpc_dinos_cluster::DinoClusterRequest::BossTeleport { now });
        for e in &evs {
            self.outbound.push_back((connection_id, crate::live_world_sync::OutboundClientEvent::DinoCluster(e.clone())));
        }
        self.outbound.push_back((connection_id, crate::live_world_sync::OutboundClientEvent::BpNotification(format!(
            "BossTeleportStarted:players={},dinos={},maxDragWeight<={}",
            candidate.player_ids.len(),
            candidate.dinos.len(),
            ark_gameplay::dinos_breeding_cluster::BOSS_MAX_DRAG_WEIGHT_PER_DINO
        ))));
        evs
    }

    /// Stage 88.56: positional wire-arg translation for the tribe/social/admin
    /// surface into [`crate::rpc_tribe_social::TribeSocialRpcDispatcher`].
    /// Param indices cite `gen_layouts.rs` order per RPC (see module docs in
    /// `rpc_tribe_social.rs`); missing args are logged rejections, never zeros.
    fn handle_tribe_social_rpc(&mut self, connection_id: u32, player: u64, rpc_name: &str, args: &[PropValue], now: f64) -> u64 {
        use crate::rpc_tribe_social::{TribeGovernmentState, TribeSocialRequest as R};
        self.tribe_social.note_online(player);
        let gov_from_arg0 = |args: &[PropValue]| -> Option<TribeGovernmentState> {
            match args.first() {
                Some(PropValue::Struct(fields)) if fields.len() >= 5 => {
                    let n = |i: usize| match fields.get(i) {
                        Some(PropValue::Int32(v)) => Some(*v),
                        Some(PropValue::UInt32(v)) => Some(*v as i32),
                        _ => None,
                    };
                    Some(TribeGovernmentState {
                        pin_code_mode: n(0)?,
                        dino_ownership_mode: n(1)?,
                        structure_ownership_mode: n(2)?,
                        dino_taming_mode: n(3)?,
                        dino_unclaim_admin_only: n(4)?,
                    })
                }
                Some(PropValue::Int32(v)) => {
                    // Int form (`ServerRequestSetTribeGovernment`): bitmask
                    // bit0=PIN, bit1=DinoOwnership, bit2=StructureOwnership,
                    // bit3=DinoTaming, bit4=DinoUnclaimAdminOnly.
                    let bit = |b: i32| (v >> b) & 1;
                    Some(TribeGovernmentState {
                        pin_code_mode: bit(0),
                        dino_ownership_mode: bit(1),
                        structure_ownership_mode: bit(2),
                        dino_taming_mode: bit(3),
                        dino_unclaim_admin_only: bit(4),
                    })
                }
                _ => None,
            }
        };
        let mut reject: Option<String> = None;
        let req: Option<R> = if rpc_name == "ServerRequestPromotePlayerInMyTribe" {
            match arg_i32_at(args, 0) { Some(i) => Some(R::PromoteByIndex { caller: player, player_index: i }), None => { reject = Some("PromotePlayerInMyTribe missing PlayerIndexInTribe Int@0".into()); None } }
        } else if rpc_name == "ServerRequestDemotePlayerInMyTribe" {
            match arg_i32_at(args, 0) { Some(i) => Some(R::DemoteByIndex { caller: player, player_index: i }), None => { reject = Some("DemotePlayerInMyTribe missing PlayerIndexInTribe Int@0".into()); None } }
        } else if rpc_name == "ServerRequestRemovePlayerIndexFromMyTribe" {
            match arg_i32_at(args, 0) { Some(i) => Some(R::KickByIndex { caller: player, player_index: i }), None => { reject = Some("RemovePlayerIndexFromMyTribe missing PlayerIndexInTribe Int@0".into()); None } }
        } else if rpc_name == "ServerRequestTransferOwnershipInMyTribe" {
            match arg_i32_at(args, 0) { Some(i) => Some(R::TransferOwnershipByIndex { caller: player, player_index: i }), None => { reject = Some("TransferOwnership missing PlayerIndexInTribe Int@0".into()); None } }
        } else if rpc_name == "ServerRequestRenameTribe" {
            match arg_str_at(args, 0) { Some(s) => Some(R::RenameTribe { caller: player, new_name: s }), None => { reject = Some("RenameTribe missing name Str@0".into()); None } }
        } else if rpc_name == "ServerRequestSetTribeGovernment" {
            match gov_from_arg0(args) { Some(g) => Some(R::SetGovernment { caller: player, government: g }), None => { reject = Some("SetTribeGovernment missing TribeGovernment Struct/Int@0".into()); None } }
        } else if rpc_name == "ServerRequestSetTribeMemberGroupRank" {
            match (arg_i32_at(args, 0), arg_i32_at(args, 1)) {
                (Some(i), Some(g)) => Some(R::SetMemberGroupRank { caller: player, player_index: i, rank_group_index: g }),
                _ => { reject = Some("SetTribeMemberGroupRank missing PlayerIndexInTribe@0/RankGroupIndex@1".into()); None }
            }
        } else if rpc_name == "ServerTribeRequestAddRankGroup" {
            match arg_str_at(args, 0) { Some(s) => Some(R::AddRankGroup { caller: player, group_name: s }), None => { reject = Some("AddRankGroup missing GroupName Str@0".into()); None } }
        } else if rpc_name == "ServerTribeRequestApplyRankGroupSettings" {
            let idx = arg_i32_at(args, 0);
            let settings = arg_str_at(args, 1).or_else(|| match args.get(1) {
                Some(PropValue::Struct(fields)) => {
                    let nums: Vec<String> = fields.iter().filter_map(|f| match f { PropValue::Int32(v) => Some(v.to_string()), PropValue::UInt32(v) => Some(v.to_string()), _ => None }).collect();
                    (!nums.is_empty()).then(|| nums.join(","))
                }
                _ => None,
            });
            match (idx, settings) {
                (Some(i), Some(s)) => Some(R::ApplyRankGroupSettings { caller: player, rank_group_index: i, settings: s }),
                _ => { reject = Some("ApplyRankGroupSettings missing RankGroupIndex@0/newGroupSettings@1".into()); None }
            }
        } else if rpc_name == "ServerTribeRequestRemoveRankGroup" {
            match arg_i32_at(args, 0) { Some(i) => Some(R::RemoveRankGroup { caller: player, rank_group_index: i }), None => { reject = Some("RemoveRankGroup missing RankGroupIndex Int@0".into()); None } }
        } else if rpc_name == "ServerTribeRequestNewAlliance" {
            match arg_str_at(args, 0) {
                Some(name) => {
                    let caller_tribe = self.tribes.tribe_of(player as ark_gameplay::structures::PlayerId);
                    let mut others: Vec<ark_gameplay::structures::TribeId> = self.tribes.tribes.keys().copied().filter(|t| Some(*t) != caller_tribe).collect();
                    others.sort_unstable();
                    match others.first().copied() {
                        Some(target) => Some(R::NewAlliance { caller: player, alliance_name: name, target_tribe: target }),
                        None => { reject = Some("NewAlliance: no target tribe exists on the server".into()); None }
                    }
                }
                None => { reject = Some("NewAlliance missing AllianceName Str@0".into()); None }
            }
        } else if rpc_name == "ServerRequestLeaveAlliance" {
            match arg_u32_at(args, 0) { Some(id) => Some(R::LeaveAlliance { caller: player, alliance_id: id }), None => { reject = Some("LeaveAlliance missing AllianceID U32@0".into()); None } }
        } else if rpc_name == "ServerRequestPromoteAllianceMember" {
            match (arg_u32_at(args, 0), arg_u32_at(args, 1)) {
                (Some(a), Some(m)) => Some(R::PromoteAllianceMember { caller: player, alliance_id: a, member_id: m }),
                _ => { reject = Some("PromoteAllianceMember missing AllianceID@0/MemberID@1".into()); None }
            }
        } else if rpc_name == "ServerRequestRemoveAllianceMember" {
            match (arg_u32_at(args, 0), arg_u32_at(args, 1)) {
                (Some(a), Some(m)) => Some(R::RemoveAllianceMember { caller: player, alliance_id: a, member_id: m }),
                _ => { reject = Some("RemoveAllianceMember missing AllianceID@0/MemberID@1".into()); None }
            }
        } else if rpc_name == "ServerRequestCreateNewTribe" {
            match (arg_str_at(args, 0), gov_from_arg0(&args[1.min(args.len())..])) {
                (Some(name), Some(g)) => Some(R::CreateTribe { player, name, government: g }),
                (Some(name), None) if args.len() < 2 => Some(R::CreateTribe { player, name, government: TribeGovernmentState::default() }),
                _ => { reject = Some("CreateNewTribe missing TribeName Str@0/TribeGovernment Struct@1".into()); None }
            }
        } else if rpc_name == "ServerRequestLeaveTribe" {
            Some(R::LeaveTribe { player })
        } else if rpc_name == "ServerRequestTribeLog" {
            Some(R::RequestTribeLog { player, now })
        } else if rpc_name == "ServerRequestMyTribeOnlineList" {
            Some(R::RequestOnlineList { player })
        } else if rpc_name == "ServerDeclareTribeWar" {
            match (
                arg_i32_at(args, 0),
                arg_i32_at(args, 1),
                arg_i32_at(args, 2),
                arg_f32_at(args, 3),
                arg_f32_at(args, 4),
            ) {
                (Some(enemy_team_id), Some(start_day), Some(end_day), Some(start_time), Some(end_time)) => {
                    Some(R::DeclareTribeWar {
                        player,
                        enemy_team_id,
                        start_day,
                        end_day,
                        start_time,
                        end_time,
                    })
                }
                _ => {
                    reject = Some("DeclareTribeWar missing EnemyTeamID/StartDay/EndDay/StartTime/EndTime".into());
                    None
                }
            }
        } else if rpc_name == "ServerAcceptTribeWar" {
            match arg_i32_at(args, 0) {
                Some(enemy_team_id) => Some(R::AcceptTribeWar { player, enemy_team_id }),
                None => { reject = Some("AcceptTribeWar missing EnemyTeamID".into()); None }
            }
        } else if rpc_name == "ServerRejectTribeWar" {
            match arg_i32_at(args, 0) {
                Some(enemy_team_id) => Some(R::RejectTribeWar { player, enemy_team_id }),
                None => { reject = Some("RejectTribeWar missing EnemyTeamID".into()); None }
            }
        } else if rpc_name == "CheckCheatsPassword" {
            match arg_str_at(args, 0) { Some(s) => Some(R::CheckCheatsPassword { player, password: s }), None => { reject = Some("CheckCheatsPassword missing pass Str@0".into()); None } }
        } else if rpc_name == "ServerExec" || rpc_name == "ServerCheat" {
            match arg_str_at(args, 0) { Some(s) => Some(R::ServerExec { player, command: s }), None => { reject = Some("ServerExec missing Msg Str@0".into()); None } }
        } else if rpc_name == "ServerSetMessageOfTheDay" {
            match arg_str_at(args, 0) { Some(s) => Some(R::SetMotd { player, message: s }), None => { reject = Some("SetMessageOfTheDay missing Message Str@0".into()); None } }
        } else if rpc_name == "ServerReadMessageOFTheDay" {
            Some(R::ReadMotd { player })
        } else if rpc_name == "ServerGetMessageOfTheDay" {
            Some(R::GetMotd { player })
        } else if rpc_name == "ServerShowMessageOfTheDay" {
            Some(R::ShowMotd { player })
        } else if rpc_name == "PlayEmoteAnimation" {
            match arg_byte_at(args, 0).or_else(|| arg_i32_at(args, 0).and_then(|v| u8::try_from(v).ok())) {
                Some(i) => Some(R::PlayEmote { player, emote_index: i }),
                None => { reject = Some("PlayEmoteAnimation missing EmoteIndex Byte@0".into()); None }
            }
        } else if rpc_name == "InitCharacterPainting" {
            match arg_guid_at(args, 0) {
                Some(g) => Some(R::InitPainting { player, char_id: u64::from(g.0) }),
                None => { reject = Some("InitCharacterPainting missing Char Object@0".into()); None }
            }
        } else if rpc_name == "ServerPaint" {
            let structure_id = arg_guid_at(args, 0).map(|g| u64::from(g.0));
            let paint_count = match args.get(1) { Some(PropValue::Array(v)) => v.len() as u32, _ => 0 };
            let last_batch = arg_bool_at(args, 2).unwrap_or(false);
            match structure_id {
                Some(sid) => Some(R::Paint { player, structure_id: sid, paint_count, last_batch }),
                None => { reject = Some("ServerPaint missing Structure Object@0".into()); None }
            }
        } else {
            // Other TribeSocial-classified names (tribe war etc.) keep the
            // explicit remaining-handler accounting, not a silent zero.
            self.note_rejection(connection_id, rpc_name, "no tribe/social dispatcher op for this RPC");
            return 0;
        };
        if let Some(reason) = reject {
            self.note_rejection(connection_id, rpc_name, &reason);
            self.outbound.push_back((connection_id, crate::live_world_sync::OutboundClientEvent::BpNotification(format!("ClientMessage:{reason}"))));
            self.events_emitted += 1;
            return 1;
        }
        let Some(req) = req else { return 0 };
        self.dispatch_tribe_social_request(connection_id, player, req, None, now)
    }

    /// Reserve for `ReloadWeapon`: quantity of the LOADED ammo template class
    /// in the mirror inventory (stock `RefreshAmmoItemQuantity`), or `None`
    /// when no template was ever loaded (caller falls back to its legacy sum).
    fn loaded_class_reserve(&self, connection_id: u32, player: u64) -> Option<u32> {
        let loaded = self
            .combat
            .weapon_contracts
            .get(&player)
            .and_then(|c| c.loaded_ammo_class.clone())?;
        Some(
            self.inventories
                .get(&connection_id)
                .map(|inv| crate::combat_ammo::quantity_of_ammo_class(&inv.inv.items, &loaded))
                .unwrap_or(0),
        )
    }

    fn ensure_combatant(&mut self, connection_id: u32) {
        let id = u64::from(connection_id.max(1));
        if !self.combat.players.contains_key(&id) {
            use ark_gameplay::status::{CharacterStatus, STAT_COUNT, StatMultipliers, StatusSpeciesDefaults};
            let status = CharacterStatus::new(
                StatusSpeciesDefaults::human_player(),
                [0; STAT_COUNT],
                false,
                &StatMultipliers::official_defaults(),
            );
            let combatant = ark_gameplay::combat_full::Combatant::new(
                id,
                format!("connection-{connection_id}"),
                "Player",
                status,
            );
            self.combat.register_player(
                combatant,
                ark_gameplay::combat_full::WeaponDef::simple_pistol(),
                24,
                100.0,
            );
        }
    }

    fn reject_family_rpc(&mut self, connection_id: u32, rpc_name: &str, reason: &str) -> u64 {
        self.note_rejection(connection_id, rpc_name, reason);
        self.outbound.push_back((
            connection_id,
            crate::live_world_sync::OutboundClientEvent::BpNotification(format!(
                "ClientMessage:{rpc_name} rejected: {reason}"
            )),
        ));
        self.events_emitted += 1;
        1
    }

    fn dino_for_player(&self, connection_id: u32) -> Option<u64> {
        let player = u64::from(connection_id.max(1));
        let tribe = self.tribes.tribe_of(player as ark_gameplay::structures::PlayerId);
        let owned = |d: &ark_gameplay::dinos_breeding_cluster::DinoRecord| {
            d.tamed
                && (d.owner_player_id == player
                    || (tribe.is_some() && Some(d.tribe_id) == tribe.map(|t| t.max(0) as u64)))
        };
        self.dinos
            .dinos
            .iter()
            .find(|d| owned(d) && d.has_rider)
            .or_else(|| self.dinos.dinos.iter().find(|d| owned(d)))
            .map(|d| d.id)
    }

    fn push_combat_family_events(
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

    fn push_structure_family_events(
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

    fn push_dino_family_events(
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
    fn handle_combat_family_rpc(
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
    fn handle_dino_family_rpc(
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
    fn handle_inventory_family_rpc(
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
    fn handle_structure_family_rpc(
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
    fn handle_social_other_rpc(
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

    fn dispatch_tribe_social_request(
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

    fn queue_tribe_social_events(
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


    /// Per-tick subsystem step (Stage 88.46): crafting queues + spoil lifetimes,
    /// turret fuel/targeting ticks, combat reloads + projectiles, baby maturation
    /// and cryopod charge. All loops are empty at idle, so overhead is ~0.
    pub fn tick_live_subsystems(&mut self, dt: f32, now: f64) -> u64 {
        let mut events: u64 = 0;
        for inv in self.inventories.values_mut() {
            let (completed, _progress) = inv.tick_crafting(dt, self.inventory.crafting_speed_display);
            events += u64::from(completed);
            events += u64::from(inv.tick_spoilage(dt, 1.0));
        }
        // Stage 88.53: real live targets for turrets (was `&[]`, so turrets
        // never acquired/fired). Candidates are every live combatant and dino;
        // each turret's own range/targeting/team filters decide engagement
        // (`targeting_matches` never targets its own team). `LiveDispatchers`
        // has no occlusion query, so line-of-sight is asserted (range and
        // targeting filters still apply exactly); dinos with the unknown
        // `[0,0,0]` hydrated-nowhere location are skipped rather than
        // falsely targeted at the origin.
        if !self.structures.turrets.is_empty() {
            let mut targets: Vec<ark_gameplay::structures_full::TurretTarget> = Vec::new();
            for (id, state) in self.combat.players.iter() {
                if state.combatant.dead {
                    continue;
                }
                let team = self.tribes.tribe_of(*id as ark_gameplay::structures::PlayerId).unwrap_or(0);
                targets.push(ark_gameplay::structures_full::TurretTarget::new(
                    *id,
                    ark_gameplay::structures_full::TargetCategory::PlayerOnFoot,
                    team,
                    state.combatant.position,
                    true,
                ));
            }
            for dino in self.dinos.dinos.iter() {
                if dino.location == [0.0; 3] {
                    continue;
                }
                let (category, team) = if dino.tamed {
                    (
                        ark_gameplay::structures_full::TargetCategory::TamedDino,
                        i32::try_from(dino.tribe_id).unwrap_or(0),
                    )
                } else {
                    (ark_gameplay::structures_full::TargetCategory::WildDino, 0)
                };
                targets.push(ark_gameplay::structures_full::TurretTarget::new(
                    dino.id,
                    category,
                    team,
                    ark_gameplay::Vec3::new(dino.location[0], dino.location[1], dino.location[2]),
                    true,
                ));
            }
            for turret in self.structures.turrets.values_mut() {
                if matches!(
                    turret.tick(dt, &targets),
                    ark_gameplay::structures_full::FireDecision::Fired { .. }
                ) {
                    events += 1;
                }
            }
        }
        for e in self.combat.tick_reloads(now) {
            events += 1;
            self.outbound.push_back((0, crate::live_world_sync::OutboundClientEvent::Combat(e)));
        }
        for e in self.combat.tick_projectiles(dt, now) {
            events += 1;
            self.outbound.push_back((0, crate::live_world_sync::OutboundClientEvent::Combat(e)));
        }
        // Breeding (mating/gestation/incubation/baby age + imprint decay/
        // walk care) and cryopod charge live in the dispatcher tick with
        // per-species CDO rates + ini multipliers — never age babies twice
        // here with hardcoded rates (Stage 150-B divergence).
        for e in self.dinos.tick_breeding(dt, now) {
            events += 1;
            self.outbound.push_back((0, crate::live_world_sync::OutboundClientEvent::DinoCluster(e)));
        }
        self.events_emitted += events;
        events
    }
}

/// RCON request dispatched from `RconServer` worker thread to the authoritative server tick loop.
pub struct RconRequest {
    pub command: String,
    pub reply_tx: mpsc::SyncSender<String>,
}

/// Bound socket addresses for all live network listeners.
#[derive(Clone, Copy, Debug)]
pub struct BoundAddresses {
    pub game_udp: SocketAddr,
    pub query_udp: SocketAddr,
    pub rcon_tcp: Option<SocketAddr>,
}

/// Live UDP Game + UDP A2S + TCP RCON network subsystem.
pub struct NetworkRuntime {
    pub(crate) water_volumes: crate::physics_bridge::water::WaterVolumes,
    pub(crate) swim_profiles: HashMap<String, crate::physics_bridge::water::SwimProfile>,
    pub udp: UdpGameServer,
    pub a2s: A2sUdpServer,
    /// Valve Steam Master registration (`SteamGameServer012`), when started. When present it
    /// owns the query port and `a2s` is an inert state holder on an ephemeral loopback port;
    /// `sync_a2s` forwards every snapshot into it. `None` = pure-Rust A2S responder owns the
    /// query port (offline/rig/CI default).
    pub steam_master: Option<SteamMasterHandle>,
    pub rcon: Option<RconServer>,
    pub bound: BoundAddresses,
    pub rcon_rx: mpsc::Receiver<RconRequest>,
    pub rpc_queue: Arc<Mutex<VecDeque<PendingRpc>>>,
    pub client_rpc_state: Arc<Mutex<ClientRpcStateMap>>,
    /// Per-connection stock post-join NetGUIDs (`AShooterPlayerController`, `AShooterPlayerState`,
    /// `AShooterCharacter`, and attached Status/Inventory/Movement subobjects).
    pub player_guids: HashMap<u32, PostJoinPlayerGuids>,
    /// Per-connection live `AShooterWeapon` actor spawned by
    /// [`Self::equip_player_weapon`] (cleared by [`Self::unequip_player_weapon`]).
    pub player_weapon_guids: HashMap<u32, NetworkGuid>,
    /// Connections whose post-load `ClientSetHUDAndInitUIScenes` has already fired.
    pub hud_initialized: HashSet<u32>,
    /// Sim-time timestamp of the client's most recent `ServerSetViewingInventory(false)`.
    /// Used to distinguish automatic post-inventory-close weapon restore from manual toggle-off.
    pub last_inv_close_time: HashMap<u32, f64>,
    pub(crate) weapon_switches: HashMap<u32, crate::runtime::weapon_switch::PendingSwitch>,
    pub stock_guids: StockNetGuidRegistry,
    pub world_singletons: WorldSingletonGuids,
    pub archetype_player_pawn: NetworkGuid,
    pub archetype_player_controller: NetworkGuid,
    pub class_shooter_hud: NetworkGuid,
    pub archetype_dino: NetworkGuid,
    pub archetype_structure: NetworkGuid,
    pub archetype_game_state: NetworkGuid,
    pub game_state_guid: NetworkGuid,
    /// Set once `sync_game_state_config` has applied the InitGameState mirrors.
    pub game_state_config_done: bool,
    /// Lowercased Blueprint asset stem -> UE package path (e.g. `dodo_character_bp` ->
    /// `/Game/PrimalEarth/Dinos/Dodo/Dodo_Character_BP`), populated from VFS at boot.
    pub class_vpaths: HashMap<String, String>,
    saved_item_fields: item_data::ItemFields,
    /// Cached real cooked Blueprint archetype NetGUIDs keyed by short class name (`Dodo_Character_BP_C`).
    pub blueprint_archetypes: HashMap<String, NetworkGuid>,
    /// Cached real cooked Blueprint `UClass` NetGUIDs keyed by short class name (`PrimalItemResource_Stone_C`).
    pub blueprint_classes: HashMap<String, NetworkGuid>,
    /// Numeric mod id -> cooked folder name (`761535755` -> `UltraStacks`): the package path the
    /// client recognizes is `/Game/Mods/<folder>/...`, never the numeric workshop id directory.
    pub mod_folder_by_id: HashMap<String, String>,
    /// Cooked-CDO `bUseItemStats` cache for `FItemNetInfo` (Stage 140): exact per-class values
    /// from the `.uasset` inheritance chain, replacing the name-substring heuristic.
    pub item_cdos: crate::item_cdo::ItemCdoCache,
    /// Live `ark-world` `ObjectId` -> replicated `DedicatedNetServer` `NetworkGuid` for nearby
    /// wild/tamed dinos and structures.
    pub world_to_net_guid: HashMap<ObjectId, NetworkGuid>,
    saved_refs: crate::schema_sync::SavedActorRefs,
    /// AI controllers have a wire identity while awake, but no actor channel.
    ai_controller_guids: HashMap<ObjectId, NetworkGuid>,
    /// Reverse map from replicated actor `NetworkGuid` -> `ark-world` `ObjectId`.
    pub net_guid_to_world: HashMap<NetworkGuid, ObjectId>,
    /// Live `ark-world` `ObjectId` (dino or container structure) -> replicated `UPrimalInventoryComponent` `NetworkGuid`.
    pub world_to_inv_guid: HashMap<ObjectId, NetworkGuid>,
    /// Reverse map from remote `UPrimalInventoryComponent` `NetworkGuid` -> `ark-world` `ObjectId`.
    pub inv_guid_to_world: HashMap<NetworkGuid, ObjectId>,
    /// Live `ark-world` dino `ObjectId` -> replicated `UCharacterMovementComponent` `NetworkGuid`.
    pub world_to_move_guid: HashMap<ObjectId, NetworkGuid>,
    /// Live `ark-world` dino `ObjectId` -> replicated `UPrimalCharacterStatusComponent`
    /// (`MyCharacterStatusComponent`) `NetworkGuid` (Stage 149-D: attached on every
    /// replicated dino so clients build real level/nameplate/inventory UI state).
    pub world_to_status_guid: HashMap<ObjectId, NetworkGuid>,
    /// Connections that joined fresh (no saved pawn/profile) and have not yet sent
    /// `ServerRequestCreateNewPlayer`: they were shown `ClientShowCharacterCreationUI`
    /// at join and finalize their survivor (name/kit/respawn RPCs) on that RPC.
    pub pending_character_creation: HashSet<u32>,
    pub(crate) inventory_snapshots: HashMap<u32, VecDeque<inventory::Snapshot>>,
    /// Harvested foliage visibility records joined from `.ark` save + cooked `.umap` sublevels.
    pub foliage_visibility_actors: Vec<crate::foliage_visibility::ResolvedFoliageVisibilityActor>,
    /// Static `InstancedFoliageActor` UE path -> spawned stably-named `NetworkGuid`.
    pub foliage_actor_guids: HashMap<String, NetworkGuid>,
    /// Map-wide `bAlwaysRelevant` world objects (e.g. `SupplyCrate_*` loot drops) that must never
    /// be culled by the per-player relevancy distance filter.
    pub always_relevant_world_ids: HashSet<ObjectId>,
    /// Stage 88.46 full-parity subsystem dispatchers (BP/inventory/structure/combat/dino-cluster).
    pub live: LiveDispatchers,
}

/// Alias matching the brief's `NetBridge::covered_server_rpcs()` name.
pub type NetBridge = NetworkRuntime;

/// Live wire-visible state for one replicated wild/tamed dino, resolved from
/// `GameplayWorld` (`active_dinos` / `statuses` / `dino_stubs`) and the `World` actor.
#[derive(Clone, Debug, Default, PartialEq)]
struct DinoWireState {
    current_health: f32,
    max_health: f32,
    current_torpor: f32,
    max_torpor: f32,
    is_dead: bool,
    is_sleeping: bool,
    is_tamed: bool,
    replicate_globals: bool,
    replicate_imprint: bool,
    supports_passenger_seats: bool,
    cheat_force_tame_ride: bool,
    allow_level_ups: bool,
    targeting_team: i32,
    tamer_string: Option<String>,
    tamed_name: Option<String>,
    owning_player_name: Option<String>,
    tribe_name: Option<String>,
    status: Option<ark_gameplay::status::CharacterStatus>,
}

pub(crate) fn targeting_team_i32(team: ark_ai::perception::TargetingTeam) -> i32 {
    match team {
        ark_ai::perception::TargetingTeam::Tribe(t) => t as i32,
        ark_ai::perception::TargetingTeam::Wild(t) => t as i32,
    }
}

/// Pure: derive every live dino wire property from the authoritative gameplay state.
///
/// Health/torpor/level come from the hydrated or runtime `CharacterStatus` (keyed by
/// either the dino `ObjectId` or its status-component `ObjectId`) with live
/// `DinoAIController` torpor/unconsciousness overriding when it is awake. Wild/tamed
/// team and name strings follow the live `StasisedDino` stub,
/// AI controller, status and saved actor properties so knockouts and tame transitions
/// are visible on the next `sync_nearby_world_actors` pass.
fn resolve_dino_wire_state(
    world: &World,
    gameplay: &crate::gameplay_world::GameplayWorld,
    id: ObjectId,
    found_status: Option<&(ObjectId, String, String)>,
) -> DinoWireState {
    let names = world.names();
    let stub = gameplay.dino_stubs.get(&id);
    let ai = gameplay.active_dinos.get(&id);
    let status = gameplay
        .statuses
        .get(&id)
        .or_else(|| found_status.and_then(|(sid, _, _)| gameplay.statuses.get(sid)))
        .cloned();

    let saved_team = world
        .objects()
        .get_i32(id, names, "TargetingTeam")
        .unwrap_or(1);
    let stub_team = stub.map(|s| targeting_team_i32(s.team));
    let raw_team = match (stub, stub_team) {
        (Some(s), Some(st)) => {
            if s.is_tamed {
                if st <= 1 && saved_team >= 50_000 {
                    saved_team
                } else {
                    st
                }
            } else if saved_team >= 50_000 {
                saved_team
            } else {
                st
            }
        }
        _ => saved_team,
    };
    let is_tamed = stub.is_some_and(|s| s.is_tamed)
        || ai.is_some_and(|a| a.is_tamed)
        || status.as_ref().is_some_and(|s| s.is_tamed)
        || saved_team >= 50_000;
    // Tamed dinos always replicate a tribe-band team (>= 50_000) even when the
    // saved/raw team was below the band, so the client's F/E gates see a tame.
    let targeting_team = if is_tamed && raw_team < 50_000 {
        50_000 + raw_team.max(0)
    } else {
        raw_team
    };

    let world_f32 = |prop: &str| {
        world
            .objects()
            .get_f32(id, names, prop)
            .filter(|v| v.is_finite())
    };
    let world_current_health = world_f32("ReplicatedCurrentHealth").or_else(|| world_f32("Health"));
    let world_max_health = world_f32("ReplicatedMaxHealth").or_else(|| world_f32("MaxHealth"));
    let world_current_torpor = world_f32("ReplicatedCurrentTorpor");
    let world_max_torpor = world_f32("ReplicatedMaxTorpor");
    let world_sleeping = world
        .objects()
        .get_bool(id, names, "bIsSleeping")
        .unwrap_or(false);

    let (current_health, max_health) = match (&status, ai) {
        (Some(st), _) => (
            st.current_values[0].max(0.0),
            st.max_values[0].max(1.0),
        ),
        (None, Some(ai)) => (ai.health.max(0.0), ai.config.max_health.max(1.0)),
        (None, None) => (
            world_current_health.unwrap_or(120.0).max(0.0),
            world_max_health.filter(|v| *v > 0.0).unwrap_or(120.0),
        ),
    };

    let status_current_torpor = status.as_ref().map(|st| st.current_values[2].max(0.0));
    let status_max_torpor = status.as_ref().map(|st| st.max_values[2].max(1.0));
    let ai_unconscious = ai.is_some_and(|a| {
        a.is_unconscious() || (a.config.max_torpor > 0.0 && a.torpor >= a.config.max_torpor)
    });
    let current_torpor = match (ai.map(|a| a.torpor.max(0.0)), status_current_torpor) {
        // Awake AI controller torpor is live once it has taken torpor damage; otherwise
        // prefer the hydrated/runtime status value (the AI starts at 0).
        (Some(at), Some(_)) if at > 0.0 || ai_unconscious => at,
        (_, Some(sc)) => sc,
        (Some(at), None) => at,
        (None, None) => world_current_torpor.unwrap_or(0.0).max(0.0),
    };
    let max_torpor = status_max_torpor
        .or_else(|| ai.map(|a| a.config.max_torpor.max(1.0)))
        .or_else(|| world_max_torpor.filter(|v| *v > 0.0))
        .unwrap_or(150.0);
    let torpor_full = max_torpor > 0.0 && current_torpor >= max_torpor;
    let status_unconscious = status.as_ref().is_some_and(|s| s.flags.unconscious);
    let is_sleeping = world_sleeping || status_unconscious || ai_unconscious || torpor_full;

    let species = world.objects().class_of(id)
        .and_then(|class| gameplay.world_cdos.cached_species(&names.resolve(class)));
    let status_flag = |key| found_status.and_then(|(sid, _, _)| world.objects().get_bool(*sid, names, key));
    // APrimalCharacter::GetLifetimeReplicatedProps 004f022e and
    // UPrimalDinoStatusComponent::GetLifetimeReplicatedProps 006f681a.
    // These control visibility, not the animal's simulation or knock-out state.
    let torpid = species.is_none_or(|s| s.can_be_torpid);
    let component = found_status.and_then(|(_, _, class)| gameplay.world_cdos.cached_status(class));
    let prevent = species.is_some_and(|s| s.prevent_tamed_stat_replication)
        || component.is_some_and(|s| s.prevent_tamed_stat_replication);
    let replicate_globals = !prevent && status_flag("bReplicateGlobalStatusValues").unwrap_or(is_tamed);

    DinoWireState {
        current_health,
        max_health,
        current_torpor: if torpid { current_torpor } else { 0.0 },
        max_torpor: if torpid { max_torpor } else { 0.0 },
        is_dead: current_health <= 0.0,
        is_sleeping: torpid && is_sleeping,
        is_tamed,
        replicate_globals,
        replicate_imprint: !prevent,
        supports_passenger_seats: species.is_some_and(|s| s.supports_passenger_seats),
        cheat_force_tame_ride: world.objects().get_bool(id, names, "bCheatForceTameRide")
            .unwrap_or_else(|| species.is_some_and(|s| s.b_cheat_force_tame_ride)),
        allow_level_ups: status_flag("bAllowLevelUps").unwrap_or(is_tamed),
        targeting_team,
        tamer_string: world.objects().get_str(id, names, "TamerString"),
        tamed_name: world.objects().get_str(id, names, "TamedName"),
        owning_player_name: world.objects().get_str(id, names, "OwningPlayerName"),
        tribe_name: world.objects().get_str(id, names, "TribeName"),
        status,
    }
}

impl NetworkRuntime {
    /// Binds real UDP game port, UDP A2S query port, and optional TCP Source RCON port,
    /// registers all 10 verified stock v361.7 UE 4.5 / ARK replicated classes + `CharacterMovementComponent`
    /// and RPC routes, spawns the initial world singletons (`AWorldSettings`, `ADayCycleManager`,
    /// `AShooterGameState`), and publishes A2S rules.
    #[allow(clippy::too_many_arguments)]
    pub fn bind(
        bind_ip: &str,
        game_port: u16,
        query_port: u16,
        rcon_port: u16,
        rcon_enabled: bool,
        rcon_password: String,
        server_name: String,
        map_name: String,
        ue_map_path: String,
        server_password: Option<String>,
        max_players: u32,
        is_pve: bool,
        battleye: bool,
        mounted_mods: &[MountedMod],
    ) -> Result<Self, String> {
        Self::bind_with_steam_master(
            bind_ip,
            game_port,
            query_port,
            rcon_port,
            rcon_enabled,
            rcon_password,
            server_name,
            map_name,
            ue_map_path,
            server_password,
            max_players,
            is_pve,
            battleye,
            // Test/rig bind helper: headless harnesses drive this entry
            // point with Goldberg clients, so the bypass is explicit here.
            // Production boot goes through `bind_with_steam_master` with the
            // launch flag verbatim.
            true,
            mounted_mods,
            None,
        )
    }

    /// Like [`Self::bind`], but when `steam_master` is `Some` and owns the query port, the
    /// pure-Rust A2S responder is *not* bound to `query_port` (it would collide with the
    /// Steam-owned socket); `a2s` becomes an inert state holder on an ephemeral loopback
    /// port and every `sync_a2s` snapshot is forwarded into the Steam master instead.
    #[allow(clippy::too_many_arguments)]
    pub fn bind_with_steam_master(
        bind_ip: &str,
        game_port: u16,
        query_port: u16,
        rcon_port: u16,
        rcon_enabled: bool,
        rcon_password: String,
        server_name: String,
        map_name: String,
        ue_map_path: String,
        server_password: Option<String>,
        max_players: u32,
        is_pve: bool,
        battleye: bool,
        no_steam_auth: bool,
        mounted_mods: &[MountedMod],
        steam_master: Option<SteamMasterHandle>,
    ) -> Result<Self, String> {
        let active_mods: Vec<(u64, Guid)> = mounted_mods
            .iter()
            .map(|m| {
                let g = m.identity.map(|id| Guid(id.guid)).unwrap_or(Guid::ZERO);
                (m.mod_id, g)
            })
            .collect();

        // Stage 140: disk roots for cooked-CDO `bUseItemStats` resolution + numeric-id ->
        // folder-name package paths. A mounted mod root is `<Content>/Mods/<id>`, so its
        // grandparent is the base `Content` root holding stock `/Game/...` packages.
        let mut mod_folder_by_id: HashMap<String, String> = HashMap::new();
        let mut cdo_mod_roots: Vec<PathBuf> = Vec::new();
        let mut cdo_content_roots: Vec<PathBuf> = Vec::new();
        for m in mounted_mods {
            if let Some(folder) = &m.folder_name
                && !folder.is_empty()
            {
                mod_folder_by_id.insert(m.mod_id.to_string(), folder.clone());
            }
            if let Some(root) = &m.root_dir {
                if let Some(content) = root.parent().and_then(|mods| mods.parent()) {
                    let content = content.to_path_buf();
                    if !cdo_content_roots.contains(&content) {
                        cdo_content_roots.push(content);
                    }
                }
                cdo_mod_roots.push(root.clone());
            }
        }
        if let Ok(content) = std::env::var("OPENARK_CONTENT_DIR") {
            let content = PathBuf::from(content);
            if !cdo_content_roots.contains(&content) {
                cdo_content_roots.push(content);
            }
        }

        let mod_names: BTreeMap<u64, String> = mounted_mods
            .iter()
            .filter_map(|m| {
                let name = m
                    .dot_mod
                    .as_ref()
                    .map(|d| d.name.to_string_lossy())
                    .filter(|s| !s.is_empty())
                    .or_else(|| m.folder_name.clone())?;
                Some((m.mod_id, name))
            })
            .collect();

        let handshake_cfg = HandshakeConfig {
            map_name: ue_map_path,
            server_password: server_password.clone().filter(|s| !s.is_empty()),
            max_players: max_players as usize,
            active_mods: active_mods.clone(),
            mod_names,
            battleye_enabled: battleye,
            no_steam_auth,
            require_steam_ticket: !no_steam_auth,
            ticket_verifier: if no_steam_auth {
                None
            } else {
                Some(match &steam_master {
                    Some(handle) => {
                        Arc::new(handle.clone())
                            as Arc<dyn ark_server_net::steam_master::SteamTicketVerifier>
                    }
                    None => {
                        Arc::new(ark_server_net::steam_master::UnavailableSteamTicketVerifier)
                            as Arc<dyn ark_server_net::steam_master::SteamTicketVerifier>
                    }
                })
            },
            active_event: Some("None".into()),
            ..HandshakeConfig::default()
        };

        let game_bind = format!("{bind_ip}:{game_port}");
        let mut udp = UdpGameServer::bind(&game_bind, handshake_cfg)
            .map_err(|e| format!("bind UDP game port {game_bind}: {e}"))?;
        let game_addr = udp
            .local_addr()
            .map_err(|e| format!("game socket local_addr: {e}"))?;

        let session_name_for_gs = server_name.clone();
        let mut a2s_state = A2sState {
            server_name,
            ark_version: Some(ARK_A2S_BUILD_VERSION.into()),
            map_name,
            game_port: game_addr.port(),
            max_players: max_players.min(255) as u8,
            password_protected: server_password.as_deref().is_some_and(|p| !p.is_empty()),
            is_pve,
            battleye,
            raw_sockets: true,
            mods: active_mods,
            ..A2sState::default()
        };
        udp.net.sync_a2s_state(&mut a2s_state);

        let (a2s, query_addr) = if steam_master.as_ref().is_some_and(|h| h.owns_query_port()) {
            // Steam master owns `query_port`: keep `a2s` as an inert state holder (ephemeral
            // loopback) so `state()`/`sync_a2s` keep working for existing callers, and report
            // the intended query address in `bound`.
            let inert = A2sUdpServer::bind("127.0.0.1:0", a2s_state)
                .map_err(|e| format!("bind inert A2S state holder: {e}"))?;
            let ip: std::net::IpAddr = bind_ip
                .parse()
                .unwrap_or(std::net::IpAddr::V4(std::net::Ipv4Addr::UNSPECIFIED));
            (inert, std::net::SocketAddr::new(ip, query_port))
        } else {
            let query_bind = format!("{bind_ip}:{query_port}");
            let a2s = A2sUdpServer::bind(&query_bind, a2s_state)
                .map_err(|e| format!("bind A2S UDP port {query_bind}: {e}"))?;
            let query_addr = a2s.local_addr();
            (a2s, query_addr)
        };

        let (rcon_tx, rcon_rx) = mpsc::channel::<RconRequest>();
        let rcon = if rcon_enabled {
            let effective_pw = if rcon_password.is_empty() {
                "openark-native-rcon".to_string()
            } else {
                rcon_password.clone()
            };
            let rcon_bind = format!("{bind_ip}:{rcon_port}");
            let tx = rcon_tx.clone();
            let srv = RconServer::bind(&rcon_bind, effective_pw, move |cmd| {
                let (reply_tx, reply_rx) = mpsc::sync_channel::<String>(1);
                let req = RconRequest {
                    command: cmd.to_string(),
                    reply_tx,
                };
                if tx.send(req).is_err() {
                    return "Server shutting down".into();
                }
                let reply = reply_rx
                    .recv_timeout(Duration::from_secs(5))
                    .unwrap_or_else(|_| "RCON command timed out".into());
                // Match stock `ShooterGameServer`'s `" \n "` trailer on `SaveWorld` reply.
                if reply == "World Saved" {
                    "World Saved \n ".into()
                } else {
                    reply
                }
            })
            .map_err(|e| format!("bind RCON TCP port {rcon_bind}: {e}"))?;
            Some(srv)
        } else {
            None
        };
        let rcon_addr = rcon.as_ref().map(RconServer::local_addr);

        // Stage 88.56: the configured admin/RCON password is also the
        // `CheckCheatsPassword` secret (`-ServerAdminPassword` flows in here).
        let admin_password_for_tribe_social = (!rcon_password.is_empty()).then(|| rcon_password.clone());
        let rpc_queue = Arc::new(Mutex::new(VecDeque::new()));
        let client_rpc_state = Arc::new(Mutex::new(HashMap::new()));
        let stock_guids = register_core_ark_net_classes(
            &mut udp,
            Arc::clone(&rpc_queue),
            Arc::clone(&client_rpc_state),
        );

        let archetype_player_pawn = udp.net.guid_cache.register_class_and_archetype(
            "/Game/PrimalEarth/CoreBlueprints/PlayerPawnTest_Male",
            "PlayerPawnTest_Male_C",
            Guid::ZERO,
        ).2;
        // Stage 145: real cooked Blueprint `PlayerControllerBlueprint_C` + `ShooterHudBP_C`
        // (matching `TestGameMode.uasset`). Bare C++ `ShooterHUD` leaves `HubWidgetClass = NULL`
        // (crashing `AShooterHUD::GetOrCreateActiveHub+0xbc` the instant the player presses I)
        // and omits hotbar/health/prompts/StructurePlacerBlueprint.
        let archetype_player_controller = udp.net.guid_cache.register_class_and_archetype(
            "/Game/PrimalEarth/CoreBlueprints/PlayerControllerBlueprint",
            "PlayerControllerBlueprint_C",
            Guid::ZERO,
        ).2;
        let class_shooter_hud = udp.net.guid_cache.register_class_and_archetype(
            "/Game/PrimalEarth/CoreBlueprints/ShooterHudBP",
            "ShooterHudBP_C",
            Guid::ZERO,
        ).1;
        let archetype_dino = udp.net.guid_cache.register_class_and_archetype(
            "/Game/PrimalEarth/CoreBlueprints/Dino_Character_BP",
            "Dino_Character_BP_C",
            Guid::ZERO,
        ).2;
        let archetype_structure = stock_guids.primal_structure_archetype;
        let archetype_game_state = stock_guids.shooter_game_state_archetype;

        // Spawn real stock UE 4.5 / ARK world singletons (`AWorldSettings`, `ADayCycleManager`,
        // `AShooterGameState`). `DayTime` is in seconds (`0..86400`; `43_200.0` = sunny noon).
        let world_singletons = udp.net.spawn_world_singletons(
            &stock_guids,
            &session_name_for_gs,
            1,
            43_200.0,
            0.0,
            is_pve,
        )?;
        // Stock `ShooterGameServer` never spawns a dynamic `ADayCycleManager` at `(0,0,0)`:
        // each map already carries its own level-placed `DayCycleManager_<Map>` with real
        // sky/sun/temperature curves. Keep the actor entry for unit tests, but mark it
        // non-relevant so real clients keep the map's own `DayCycleManager`.
        if let Some(dc) = udp.net.actors.get_mut(&world_singletons.day_cycle_manager) {
            dc.meta.always_relevant = false;
            // Negative cull distance ensures `dist_sq <= net_cull_distance_sq` is never true,
            // even when viewer location starts at `(0,0,0)` on initial join.
            dc.meta.net_cull_distance_sq = -1.0;
        }
        let game_state_guid = world_singletons.game_state;

        Ok(Self {
            water_volumes: Default::default(),
            swim_profiles: HashMap::new(),
            udp,
            a2s,
            steam_master,
            rcon,
            bound: BoundAddresses {
                game_udp: game_addr,
                query_udp: query_addr,
                rcon_tcp: rcon_addr,
            },
            rcon_rx,
            rpc_queue,
            client_rpc_state,
            player_guids: HashMap::new(),
            player_weapon_guids: HashMap::new(),
            hud_initialized: HashSet::new(),
            last_inv_close_time: HashMap::new(),
            weapon_switches: HashMap::new(),
            stock_guids,
            world_singletons,
            archetype_player_pawn,
            archetype_player_controller,
            class_shooter_hud,
            archetype_dino,
            archetype_structure,
            archetype_game_state,
            game_state_guid,
            game_state_config_done: false,
            class_vpaths: HashMap::new(),
            saved_item_fields: Default::default(),
            blueprint_archetypes: HashMap::new(),
            blueprint_classes: HashMap::new(),
            mod_folder_by_id,
            item_cdos: {
                let mut c = crate::item_cdo::ItemCdoCache::new();
                c.set_roots(cdo_content_roots, cdo_mod_roots);
                c
            },
            world_to_net_guid: HashMap::new(),
            saved_refs: Default::default(),
            ai_controller_guids: HashMap::new(),
            net_guid_to_world: HashMap::new(),
            world_to_inv_guid: HashMap::new(),
            inv_guid_to_world: HashMap::new(),
            world_to_move_guid: HashMap::new(),
            world_to_status_guid: HashMap::new(),
            pending_character_creation: HashSet::new(),
            inventory_snapshots: HashMap::new(),
            foliage_visibility_actors: Vec::new(),
            foliage_actor_guids: HashMap::new(),
            always_relevant_world_ids: HashSet::new(),
            live: {
                let mut live = LiveDispatchers::new();
                live.tribe_social.server_admin_password = admin_password_for_tribe_social;
                live
            },
        })
    }

    /// Attaches a structured JSONL wire tracer (`--net-trace <jsonl>`) to both the UDP game
    /// server and the UDP A2S query responder.
    pub fn attach_net_trace(&mut self, path: &Path) -> Result<(), String> {
        let writer = NetTraceWriter::create(path)?;
        self.udp.net.set_trace(Some(Arc::clone(&writer)));
        self.a2s.set_trace(Some(writer));
        Ok(())
    }

    /// Configures Goldberg / offline rig Steam-auth bypass on the live handshake config.
    /// `enabled == true` is the explicit `--no-steam-auth` opt-in: ticket
    /// verification is off entirely. `enabled == false` arms the stock
    /// ticket gate (`require_steam_ticket`) backed by the attached Steam
    /// master handle when one is loaded (fail-closed `Unavailable`
    /// otherwise). Steam auth is independent of BattlEye: callers must pass
    /// the launch flag verbatim, never derive it from `no_battleye`.
    pub fn set_no_steam_auth(&mut self, enabled: bool) {
        let cfg = &mut self.udp.net.config;
        cfg.no_steam_auth = enabled;
        cfg.require_steam_ticket = !enabled;
        if !enabled && cfg.ticket_verifier.is_none() {
            if let Some(handle) = &self.steam_master {
                cfg.ticket_verifier =
                    Some(Arc::new(handle.clone()) as Arc<dyn ark_server_net::steam_master::SteamTicketVerifier>);
            } else {
                cfg.ticket_verifier = Some(Arc::new(
                    ark_server_net::steam_master::UnavailableSteamTicketVerifier,
                ));
            }
        }
        if enabled {
            cfg.ticket_verifier = None;
        }
    }

    /// Spawns a joined player's complete stock UE 4.5 / ARK post-`NMT_Join` actor set
    /// (`AShooterPlayerController`, `AShooterPlayerState`, `AShooterCharacter` + attached
    /// `UPrimalCharacterStatusComponent`, `UPrimalInventoryComponent`, `UCharacterMovementComponent`
    /// subobjects) and sends `ClientSetViewTarget` + `ClientRestart` + `ClientGotoState` +
    /// `ClientEnableNetworkVoice`.
    pub fn spawn_stock_post_join_player(
        &mut self,
        cfg: &PostJoinPlayerConfig,
    ) -> Result<PostJoinPlayerGuids, String> {
        let appearance = PostJoinPlayerAppearance::stock_default(&cfg.player_name);
        self.spawn_stock_post_join_player_with_appearance(cfg, &appearance)
    }

    pub fn spawn_stock_post_join_player_staged(
        &mut self,
        cfg: &PostJoinPlayerConfig,
        appearance: &PostJoinPlayerAppearance,
    ) -> Result<PostJoinPlayerGuids, String> {
        let mut reg = self.stock_guids;
        reg.shooter_character_archetype = self.archetype_player_pawn;
        reg.shooter_player_controller_archetype = self.archetype_player_controller;
        reg.shooter_hud_class = self.class_shooter_hud;
        self.udp.net.spawn_post_join_player_staged(
            &reg,
            Some(self.world_singletons),
            cfg,
            appearance,
        )
    }

    pub fn commit_stock_post_join_player(
        &mut self,
        connection_id: u32,
        guids: PostJoinPlayerGuids,
    ) {
        self.udp.net.commit_post_join_player(
            connection_id,
            Some(self.world_singletons),
            guids,
        );
    }

    pub fn spawn_stock_post_join_player_with_appearance(
        &mut self,
        cfg: &PostJoinPlayerConfig,
        appearance: &PostJoinPlayerAppearance,
    ) -> Result<PostJoinPlayerGuids, String> {
        // Use the real Blueprint player pawn archetype (`PlayerPawnTest_Male_C`) rather than
        // bare abstract C++ `Default__ShooterCharacter` (whose empty blueprint arrays trigger
        // `Array.h` assertions inside `AShooterCharacter::Tick` on real `ShooterGame.exe`).
        let mut reg = self.stock_guids;
        reg.shooter_character_archetype = self.archetype_player_pawn;
        reg.shooter_player_controller_archetype = self.archetype_player_controller;
        reg.shooter_hud_class = self.class_shooter_hud;
        self.udp.net.spawn_post_join_player_with_appearance(
            &reg,
            Some(self.world_singletons),
            cfg,
            appearance,
        )
    }

    /// Polls incoming UDP game packets, runs one replication tick, and synchronizes per-connection
    /// camera/possession/loaded-world RPC updates into `DedicatedNetServer::clients`.
    pub fn poll_and_tick(&mut self, dt: f64, now_secs: f64) -> Result<Vec<ServerEvent>, String> {
        let events = self.udp.poll_and_tick(dt, now_secs)?;
        self.sync_client_rpc_state();
        Ok(events)
    }

    /// Propagates inbound `ServerAcknowledgePossession`, `ServerUpdateCamera`, and
    /// `ServerNotifyLoadedWorld` updates into `DedicatedNetServer::clients`.
    pub fn sync_client_rpc_state(&mut self) {
        let guard = self.client_rpc_state.lock().unwrap();
        for (&cid, st) in guard.iter() {
            if let Some(client) = self.udp.net.clients.get_mut(&cid) {
                if let Some(pawn) = st.acknowledged_pawn {
                    client.acknowledged_pawn_guid = Some(pawn);
                }
                if st.client_received_actor_ack {
                    client.client_received_actor_ack = true;
                    client.viewer.client_received_actor_ack = true;
                }
                if let Some(cam_loc) = st.camera_location {
                    client.viewer.location = cam_loc;
                }
                if let Some(ref pkg) = st.loaded_world_package {
                    client.loaded_world_package = Some(pkg.clone());
                }
            }
        }
    }

    /// Returns a snapshot of inbound RPC tracking state for `connection_id`.
    pub fn connection_rpc_state(&self, connection_id: u32) -> Option<ConnectionRpcState> {
        self.client_rpc_state.lock().unwrap().get(&connection_id).cloned()
    }

    /// Stage 88.47: generic outbound stock `Client*`/`NetMulticast*` RPC sender backed by
    /// `gen_layouts`. ANY of the 240 stock client/multicast RPCs encodes cleanly onto the
    /// actor's channel: the function is validated against the generated class spec, empty
    /// `args` are filled with type-correct defaults from the generated param layout, and the
    /// bunch is sent through `DedicatedNetServer::send_client_rpc` (which owns the actor's
    /// `RepLayout`/`ClassNetCache` lookup). Multicast RPCs are sent to this connection's
    /// actor channel (UE net-multicast semantics for a single relevant client).
    pub fn send_stock_client_rpc(
        &mut self,
        connection_id: u32,
        actor_guid: NetworkGuid,
        class_name: &str,
        fn_name: &str,
        args: &[PropValue],
    ) -> Result<(), String> {
        // Stage 88.58: walk the `gen_layouts` parent chain so inherited RPCs
        // resolve (e.g. `PlayerController::ClientMessage` on
        // `ShooterPlayerController`, `ShooterCharacter` RPCs on pawn BPs).
        // Own-class entries win (stock override), then each ancestor in turn.
        let mut spec = ark_server_net::gen_layouts::find_gen_class(class_name)
            .ok_or_else(|| format!("gen_layouts: unknown class {class_name}"))?;
        let mut rpc = spec.rpcs.iter().find(|r| r.name == fn_name);
        let mut hops = 0usize;
        while rpc.is_none() && hops <= 64 {
            hops += 1;
            let Some(parent) = spec.super_class.and_then(ark_server_net::gen_layouts::find_gen_class) else {
                break;
            };
            spec = parent;
            rpc = spec.rpcs.iter().find(|r| r.name == fn_name);
        }
        let rpc = rpc.ok_or_else(|| format!("gen_layouts: {class_name} (incl. ancestors) has no RPC {fn_name}"))?;
        if gen_rpc_direction(rpc) == RpcDirection::Server {
            return Err(format!("gen_layouts: {fn_name} is a Server RPC, not Client/Multicast"));
        }
        // Fail loudly on arity mismatch: never degrade a mismatched call into
        // a zero-arg/default send (the old silent-drop seam, Stage 88.57).
        // An explicitly empty `args` still fills type-correct defaults.
        let owned_args: Vec<PropValue>;
        let args: &[PropValue] = if args.is_empty() {
            owned_args = rpc.params.iter().map(|p| ark_server_net::gen_layouts::gen_param_prop_type(p).default_value()).collect();
            &owned_args
        } else if args.len() != rpc.params.len() {
            return Err(format!(
                "gen_layouts: {class_name}::{fn_name} arity mismatch: expected {} params {:?}, got {} args",
                rpc.params.len(),
                rpc.params.iter().map(|p| p.name).collect::<Vec<_>>(),
                args.len()
            ));
        } else {
            args
        };
        self.udp.net.send_client_rpc(connection_id, actor_guid, fn_name, args)
    }

    /// Drains all RPCs queued by `RpcRouter` during the latest UDP poll.
    pub fn drain_rpcs(&self) -> Vec<PendingRpc> {
        let mut q = self.rpc_queue.lock().unwrap();
        q.drain(..).collect()
    }

    /// Synchronizes live player roster, world day counter, and active mods into `A2sUdpServer`.
    /// When a Steam master handle is attached, the same snapshot is forwarded into it so the
    /// Valve master listing (player count, rules) stays live.
    pub fn sync_a2s(&self, world_time_secs: f64) {
        if let Ok(mut guard) = self.a2s.state().write() {
            self.udp.net.sync_a2s_state(&mut guard);
            // Stock `ShooterGameServer` publishes `DayTime_s` as the integer in-game day number.
            let day_num = (world_time_secs.max(0.0) / 2880.0).floor() as u64;
            guard.day_time = day_num.to_string();
        }
        if let Some(handle) = &self.steam_master
            && let Ok(guard) = self.a2s.state().read() {
                handle.update(&guard);
            }
    }

    /// Updates replicated `AShooterGameState` stock handles (`NetworkTime`, `DayTime`,
    /// `DayNumber`, `NumPlayerConnected`, `NumNPC`, `NumActiveNPC`, `ServerFramerate`,
    /// `TimeUTC`) from live server state every tick (Stage 149-D: all dynamic, none
    /// constant-only).
    #[allow(clippy::too_many_arguments)]
    pub fn update_game_state(
        &mut self,
        world_time_secs: f64,
        day_number: i32,
        day_time_secs: f32,
        num_npc: i32,
        num_active_npc: i32,
        num_tamed_dinos: i32,
        server_framerate: f32,
    ) {
        let day_num = day_number.max(1);
        let day_time = if (0.0..=86_400.0).contains(&day_time_secs) {
            day_time_secs
        } else if day_time_secs.is_finite() {
            day_time_secs.rem_euclid(86_400.0)
        } else {
            43_200.0
        };
        let connected = self.udp.net.joined_player_count() as i32;
        let time_utc = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as u32)
            .unwrap_or(0);
        self.udp
            .net
            .set_actor_property(self.game_state_guid, "NetworkTime", PropValue::Double(world_time_secs));
        self.udp
            .net
            .set_actor_property(self.game_state_guid, "DayNumber", PropValue::Int32(day_num));
        self.udp
            .net
            .set_actor_property(self.game_state_guid, "DayTime", PropValue::Float(day_time));
        self.udp.net.set_actor_property(
            self.game_state_guid,
            "NumPlayerConnected",
            PropValue::Int32(connected),
        );
        self.udp
            .net
            .set_actor_property(self.game_state_guid, "NumNPC", PropValue::Int32(num_npc.max(0)));
        self.udp.net.set_actor_property(
            self.game_state_guid,
            "NumActiveNPC",
            PropValue::Int32(num_active_npc.clamp(0, num_npc.max(0))),
        );
        self.udp.net.set_actor_property(
            self.game_state_guid,
            "ServerFramerate",
            PropValue::Float(server_framerate.max(0.0)),
        );
        self.udp
            .net
            .set_actor_property(self.game_state_guid, "TimeUTC", PropValue::UInt32(time_utc));
        // Stock `AGameState::DefaultTimer` increments `ElapsedTime` once per match
        // second; `NumTamedDinos` is the GameMode tame counter snapshot.
        self.udp.net.set_actor_property(
            self.game_state_guid,
            "ElapsedTime",
            PropValue::Int32(world_time_secs.max(0.0) as i32),
        );
        self.udp.net.set_actor_property(
            self.game_state_guid,
            "NumTamedDinos",
            PropValue::Int32(num_tamed_dinos.max(0)),
        );
    }

    /// Applies the stock `AShooterGameMode::InitGameState` config mirrors onto
    /// `AShooterGameState` once (see `crate::gamestate_config`). Safe to call every
    /// tick: only the first call writes, before any client joins in practice.
    pub fn sync_game_state_config(&mut self, rules: &ark_gameplay::ServerRules) {
        if self.game_state_config_done {
            return;
        }
        self.game_state_config_done = true;
        for (name, value) in crate::gamestate_config::init_game_state_props(rules) {
            self.udp.net.set_actor_property(self.game_state_guid, name, value);
        }
    }

    /// Replicates live `ADayCycleManager::bIsRaining` (seeded weather cycle owned by
    /// `GameplayWorld`) onto the world-singleton actor every tick.
    pub fn sync_day_cycle_rain(&mut self, is_raining: bool) {
        self.udp.net.set_actor_property(
            self.world_singletons.day_cycle_manager,
            "bIsRaining",
            PropValue::Bool(is_raining),
        );
    }

    /// Updates a replicated actor's location & stock `ReplicatedMovement` handle (handle 6).
    pub fn sync_actor_transform(
        &mut self,
        guid: NetworkGuid,
        loc: [f32; 3],
        vel: [f32; 3],
        rot: [f32; 3],
    ) {
        let net_loc = NetVec3::new(loc[0], loc[1], loc[2]);
        let net_rot = NetRotator {
            pitch: rot[0],
            yaw: rot[1],
            roll: rot[2],
        };
        if let Some(actor) = self.udp.net.actors.get_mut(&guid) {
            actor.meta.location = net_loc;
            actor.rotation = net_rot;
        }
        let mut rm = RepMovement {
            location: net_loc,
            rotation: net_rot,
            linear_velocity: NetVec3::new(vel[0], vel[1], vel[2]),
            angular_velocity: NetVec3::ZERO,
            simulated_physic_sleep: false,
            rep_physics: false,
            ..RepMovement::default()
        };
        if let Some(actor) = self.udp.net.actors.get(&guid)
            && actor.class_name == "Dino_Character_BP_C"
            && let Some(PropValue::Byte(packed)) = self.udp.net.layouts[&actor.class_name]
                .get_by_name(&actor.properties, "ReplicatedMovementMode")
        {
            use ark_movement::types::MovementMode;
            let (mode, _) = MovementMode::unpack_network(*packed);
            actor.dino_movement_precision(&mut rm, mode == MovementMode::Flying, mode == MovementMode::Swimming);
        }
        self.udp
            .net
            .set_actor_property(guid, "ReplicatedMovement", PropValue::RepMovement(rm));
    }

    /// MountedMoveState owns velocity and packed mode just as it owns
    /// control rotation. A ridden animal can still have a stale AI controller.
    fn sync_dino_movement(
        &mut self,
        world: &World,
        gameplay: &crate::gameplay_world::GameplayWorld,
        id: ObjectId,
        guid: NetworkGuid,
        loc: [f32; 6],
        riders: &HashMap<ObjectId, Option<&crate::mounted_movement::MountedMoveState>>,
    ) {
        use ark_movement::types::MovementMode;
        let ai = gameplay.active_dinos.get(&id);
        let (velocity, mode, flying, desired) = match riders.get(&id) {
            Some(Some(rider)) => {
                let movement = &rider.movement;
                let v = movement.velocity;
                let r = movement.rotation;
                (
                    [v.x, v.y, v.z],
                    movement.movement_mode.pack_network(movement.custom_movement_mode),
                    rider.is_flyer && movement.movement_mode == MovementMode::Flying,
                    Some(NetRotator { pitch: r.pitch, yaw: r.yaw, roll: r.roll }),
                )
            }
            rider => {
                let flying = world.objects().get_bool(id, world.names(), "bIsFlying").unwrap_or(false);
                let swimming = ai.is_some_and(|a| matches!(a.config.habitat,
                    ark_ai::dino_ai::DinoHabitat::Water { surface_z, .. } if loc[2] < surface_z));
                let mode = if flying {
                    MovementMode::Flying
                } else {
                    let class = world.objects().class_of(id).map(|c| world.names().resolve(c));
                    let species = class.as_deref().and_then(|c| gameplay.world_cdos.cached_species(c));
                    // UpdateSwimmingState (004ebe3f) applies the character's submerged
                    // mode (native Swimming, 004b62ff) even when CharMoveComp defaults
                    // to Walking in water. Preserve aquatic AI and rider authority.
                    if !swimming && rider.is_none()
                        && let Some(s) = species.filter(|s| s.is_amphibious && !s.is_water_dino)
                        && let Some(&profile) = self.swim_profiles.get(&ark_package::item_cdo::class_stem(&s.species_class))
                        && self.water_volumes.submerged([loc[0], loc[1], loc[2]], profile)
                    {
                        MovementMode::Swimming
                    } else {
                        species.map(|s| s.default_movement_mode(swimming))
                            .unwrap_or(if swimming { MovementMode::Swimming } else { MovementMode::Walking })
                    }
                };
                // Do not substitute an AI goal or the actor yaw while rider state initializes.
                let ai = ai.filter(|_| rider.is_none());
                let velocity = ai.map(|a| [a.velocity.x, a.velocity.y, a.velocity.z]).unwrap_or_default();
                let desired = ai.and_then(|a| a.desired_forward).map(|f| NetRotator {
                    pitch: f.z.atan2(f.length_2d()).to_degrees(),
                    yaw: f.y.atan2(f.x).to_degrees(),
                    roll: 0.0,
                });
                (velocity, mode.pack_network(0), flying, desired)
            }
        };
        self.udp.net.set_actor_property(guid, "ReplicatedMovementMode", PropValue::Byte(mode));
        self.sync_actor_transform(guid, [loc[0], loc[1], loc[2]], velocity, [loc[3], loc[4], loc[5]]);
        self.udp.net.set_actor_property(guid, "bIsFlying", PropValue::Bool(flying));
        if let Some(desired) = desired {
            self.udp.net.set_actor_property(
                guid,
                "LastMovementDesiredRotation",
                PropValue::Rotator(desired),
            );
        }
    }

    /// Applies live `DinoWireState` properties to one replicated dino actor and returns the
    /// resolved state so callers can also hydrate its status subobject.
    fn sync_dino_live_props(
        &mut self,
        world: &World,
        gameplay: &crate::gameplay_world::GameplayWorld,
        id: ObjectId,
        guid: NetworkGuid,
        found_status: Option<&(ObjectId, String, String)>,
    ) -> DinoWireState {
        let state = resolve_dino_wire_state(world, gameplay, id, found_status);
        // GetLifetimeReplicatedProps 00622cee gates SaddleItemClass and
        // PassengerPerSeat on bSupportsPassengerSeats, regardless of rider.
        let saddle = if state.supports_passenger_seats {
            gameplay.dino_saddles.get(&id).or_else(|| {
                gameplay.inventories.get(&id)?.equipped.iter()
                    .find(|item| name_has_token(&item.class_name, "saddle"))
                    .map(|item| &item.class_name)
            }).and_then(|class| self.resolve_blueprint_class_guid(class))
        } else {
            None
        };
        let net = &mut self.udp.net;
        // Stock references a controller even though it never opens its own
        // channel. Keep that identity across relevancy changes. Possession
        // owns Controller while mounted, even if the AI is still allocated.
        if net.actors.get(&guid).is_some_and(|a| a.meta.owner_connection.is_none()) {
            let controller = if !state.is_dead && gameplay.active_dinos.contains_key(&id) {
                *self.ai_controller_guids.entry(id)
                    .or_insert_with(|| net.guid_cache.reserve_dynamic_reference())
            } else {
                self.ai_controller_guids.remove(&id);
                NetworkGuid::INVALID
            };
            net.set_actor_property(guid, "Controller", PropValue::Object(controller));
        }
        net.set_actor_property(guid, "SaddleItemClass", PropValue::Object(saddle.unwrap_or(NetworkGuid::INVALID)));
        net.set_actor_property(guid, "bIsSleeping", PropValue::Bool(state.is_sleeping));
        net.set_actor_property(guid, "bIsDead", PropValue::Bool(state.is_dead));
        net.set_actor_property(
            guid,
            "ReplicatedCurrentHealth",
            PropValue::Float(state.current_health),
        );
        net.set_actor_property(
            guid,
            "ReplicatedMaxHealth",
            PropValue::Float(state.max_health),
        );
        net.set_actor_property(
            guid,
            "ReplicatedCurrentTorpor",
            PropValue::Float(state.current_torpor),
        );
        net.set_actor_property(
            guid,
            "ReplicatedMaxTorpor",
            PropValue::Float(state.max_torpor),
        );
        net.set_actor_property(
            guid,
            "TargetingTeam",
            PropValue::Int32(state.targeting_team),
        );
        if state.is_tamed {
            if let Some(ts) = &state.tamer_string {
                net.set_actor_property(guid, "TamerString", PropValue::Str(ts.clone()));
            }
            if let Some(tn) = &state.tamed_name {
                net.set_actor_property(guid, "TamedName", PropValue::Str(tn.clone()));
            }
            if let Some(on) = &state.owning_player_name {
                net.set_actor_property(guid, "OwningPlayerName", PropValue::Str(on.clone()));
            }
            if let Some(tr) = &state.tribe_name {
                net.set_actor_property(guid, "TribeName", PropValue::Str(tr.clone()));
            }
        }
        // An ordinary tame still has to satisfy the saddle requirement.
        net.set_actor_property(
            guid,
            "bCheatForceTameRide",
            PropValue::Bool(state.cheat_force_tame_ride),
        );
        state
    }

    // UPrimalCharacterStatusComponent::UpdateInventoryWeight. Tame inventory
    // blueprints use the owner's stat. A saved override takes precedence.
    fn sync_dino_inventory_weight(
        &mut self,
        world: &World,
        id: ObjectId,
        guid: NetworkGuid,
        found_status: Option<&(ObjectId, String, String)>,
        state: &DinoWireState,
    ) {
        let Some(status) = state.status.as_ref() else { return };
        let Some(&inv) = self.world_to_inv_guid.get(&id) else { return };
        let Some(&owner) = self.inv_guid_to_world.get(&inv) else { return };
        let store = world.objects();
        let names = world.names();
        let use_status = store.get_bool(owner, names, "bMaxInventoryWeightUseCharacterStatus").unwrap_or_else(|| {
            state.is_tamed && store.class_of(owner).is_some_and(|class|
                names.resolve(class).starts_with("DinoTamedInventoryComponent_"))
        });
        if !use_status { return; }
        let weight = if status.infinite_weight {
            999_999.0
        } else {
            let minimum = found_status.and_then(|(sid, _, _)| store.get_f32(*sid, names, "MinInventoryWeight"))
                .unwrap_or(0.5);
            let growth = if store.get_bool(id, names, "bIsBaby") == Some(true) {
                store.get_f32(id, names, "BabyAge").unwrap_or(0.0)
            } else {
                1.0
            };
            (status.max_values[ark_gameplay::status::Stat::Weight.index()] * growth).max(minimum)
        };
        self.udp.net.set_subobject_property(guid, inv, "MaxInventoryWeight", PropValue::Float(weight));
    }

    /// Ensures `guid` carries its `PrimalCharacterStatusComponent` subobject and hydrates
    /// it from the live `CharacterStatus`. Called for every synced dino on spawn and on
    /// every update pass. Wild creatures send their level. Global arrays
    /// are conditional on the status component's replication settings.
    fn sync_dino_status_subobject_for_actor(
        &mut self,
        id: ObjectId,
        guid: NetworkGuid,
        cls_name: &str,
        found_status: Option<&(ObjectId, String, String)>,
        state: &DinoWireState,
    ) {
        let existing = self
            .world_to_status_guid
            .get(&id)
            .copied()
            .filter(|&status_guid| {
                self.udp.net.actors.get(&guid).is_some_and(|actor| {
                    actor
                        .subobjects
                        .iter()
                        .any(|sub| sub.guid == status_guid)
                })
            });
        let status_guid = match existing {
            Some(status_guid) => status_guid,
            None => {
                let (status_name, status_class_guid, stably_named) = match found_status {
                    Some((_, subobj_name, status_cls)) => {
                        let cls_guid = self
                            .resolve_blueprint_class_guid(status_cls)
                            .unwrap_or(self.stock_guids.status_component_class);
                        // Always trust the real `.ark` save's actual status subobject leaf name
                        // first (e.g. `Salmon_Character_BP_C` uses `DinoCharacterStatus_BP_C1`,
                        // NOT `DinoCharacterStatus_BP_Salmon_C1`); only fall back to the static
                        // table when the save name is empty.
                        let name = if !subobj_name.is_empty() {
                            subobj_name.clone()
                        } else {
                            stock_dino_status_subobject_name(cls_name)
                                .unwrap_or("MyCharacterStatusComponent")
                                .to_string()
                        };
                        let stably = is_stably_named_inventory_subobject(&name);
                        (name, cls_guid, stably)
                    }
                    None => {
                        let name = stock_dino_status_subobject_name(cls_name)
                            .map(str::to_string)
                            .unwrap_or_else(|| "MyCharacterStatusComponent".to_string());
                        let stably = is_stably_named_inventory_subobject(&name);
                        (name, self.stock_guids.status_component_class, stably)
                    }
                };
                match self.udp.net.attach_subobject(
                    guid,
                    "PrimalCharacterStatusComponent",
                    status_class_guid,
                    &status_name,
                    stably_named,
                ) {
                    Ok(status_guid) => {
                        self.world_to_status_guid.insert(id, status_guid);
                        status_guid
                    }
                    Err(_) => return,
                }
            }
        };
        if let Some(st) = &state.status {
            sync_dino_status_subobject(&mut self.udp.net, guid, status_guid, st, state);
        } else {
            self.udp.net.set_subobject_property(
                guid, status_guid, "BaseCharacterLevel", PropValue::Int32(1),
            );
        }
    }

    /// Populates the Blueprint asset stem -> UE package path index from VFS for dynamic
    /// `NetGuidCache` archetype registration of real wild dinos and structures.
    pub fn set_class_vpaths(&mut self, stem_to_vpath: HashMap<String, String>) {
        self.saved_item_fields.defaults.clear();
        self.class_vpaths.clear();
        for (stem, vpath) in stem_to_vpath {
            let trimmed = vpath
                .strip_suffix(".uasset")
                .or_else(|| vpath.strip_suffix(".UASSET"))
                .unwrap_or(&vpath);
            self.class_vpaths.insert(stem, trimmed.to_string());
        }
        // Stage 140: share the stem index with the cooked-CDO `bUseItemStats` resolver.
        self.item_cdos
            .set_stem_to_vpath(self.class_vpaths.clone());
    }

    /// Registers the base `ShooterGame/Content` root for cooked-CDO `bUseItemStats` lookups
    /// (mod roots are derived from the mounted mods passed to `bind`).
    pub fn set_item_cdo_content_dir(&mut self, content_dir: PathBuf) {
        self.saved_item_fields.defaults.clear();
        if !self.item_cdos.content_roots.contains(&content_dir) {
            self.item_cdos.content_roots.push(content_dir);
        }
        self.item_cdos.resolved_clear();
    }

    /// Resolves a real cooked Blueprint archetype NetGUID for `class_name` (e.g.,
    /// `Dodo_Character_BP_C` -> `/Game/PrimalEarth/Dinos/Dodo/Dodo_Character_BP.Default__Dodo_Character_BP_C`).
    /// Returns `None` if no real cooked package path is known (never falls back to abstract C++).
    pub fn resolve_blueprint_archetype(&mut self, class_name: &str) -> Option<NetworkGuid> {
        if let Some(&g) = self.blueprint_archetypes.get(class_name) {
            return Some(g);
        }
        let (_, cls_guid, arch_guid) = self.register_blueprint_pair(class_name)?;
        self.blueprint_classes
            .insert(class_name.to_string(), cls_guid);
        self.blueprint_archetypes
            .insert(class_name.to_string(), arch_guid);
        Some(arch_guid)
    }

    /// Resolves the cooked Blueprint `UClass` NetGUID (`TSubclassOf<UPrimalItem>` etc.) for
    /// `class_name` (e.g., `PrimalItemResource_Stone_C`).
    pub fn resolve_blueprint_class_guid(&mut self, raw_class: &str) -> Option<NetworkGuid> {
        let (explicit_pkg, class_name) = parse_blueprint_ref(raw_class)?;
        if let Some(&g) = self.blueprint_classes.get(class_name) {
            return Some(g);
        }
        let (_, cls_guid, arch_guid) = self.register_blueprint_pair_with_pkg(class_name, explicit_pkg)?;
        self.blueprint_classes
            .insert(class_name.to_string(), cls_guid);
        self.blueprint_archetypes
            .insert(class_name.to_string(), arch_guid);
        Some(cls_guid)
    }

    /// Rewrites `/Game/Mods/<numeric-id>/...` to `/Game/Mods/<folder>/...` when the mounted
    /// mod's folder name is known; leaves every other path untouched.
    fn rewrite_numeric_mod_path(&self, pkg_path: &str) -> String {
        let Some(rest) = pkg_path.strip_prefix("/Game/Mods/") else {
            return pkg_path.to_string();
        };
        let Some((head, tail)) = rest.split_once('/') else {
            return pkg_path.to_string();
        };
        if head.chars().all(|c| c.is_ascii_digit())
            && let Some(folder) = self.mod_folder_by_id.get(head)
            && !folder.eq_ignore_ascii_case(head)
        {
            return format!("/Game/Mods/{folder}/{tail}");
        }
        pkg_path.to_string()
    }

    fn register_blueprint_pair(
        &mut self,
        class_name: &str,
    ) -> Option<(NetworkGuid, NetworkGuid, NetworkGuid)> {
        self.register_blueprint_pair_with_pkg(class_name, None)
    }

    fn register_blueprint_pair_with_pkg(
        &mut self,
        class_name: &str,
        explicit_pkg: Option<&str>,
    ) -> Option<(NetworkGuid, NetworkGuid, NetworkGuid)> {
        if !class_name.ends_with("_C") {
            return None;
        }
        let stem_lower = class_name
            .strip_suffix("_C")
            .unwrap_or(class_name)
            .to_ascii_lowercase();
        let pkg_path = explicit_pkg
            .map(str::to_string)
            .or_else(|| self.class_vpaths.get(&stem_lower).cloned())
            .or_else(|| canonical_blueprint_package_path(&stem_lower).map(str::to_string))?;
        // Stage 140: the VFS index may carry the numeric workshop-id directory
        // (`/Game/Mods/761535755/...`); the client only recognizes the mod's folder-name path
        // (`/Game/Mods/UltraStacks/...`), so rewrite numeric segments to the mounted folder.
        let pkg_path = self.rewrite_numeric_mod_path(&pkg_path);
        Some(
            self.udp
                .net
                .guid_cache
                .register_class_and_archetype(&pkg_path, class_name, Guid::ZERO),
        )
    }

    /// Converts an authoritative `ark_gameplay::inventory::PrimalItem` into a wire-exact
    /// `FItemNetInfo` for `ClientAddActorItem`.
    pub fn build_item_net_info(
        &mut self,
        item: &ark_gameplay::inventory::PrimalItem,
        slot_index: Option<u8>,
        world_time: f64,
    ) -> Option<ItemNetInfo> {
        let cls_guid = self.resolve_blueprint_class_guid(&item.class_name)?;
        let (id1, id2) = split_item_id(item.id);
        // Stage 140: exact cooked-CDO `bUseItemStats` (the client gates the eight
        // `ItemStatValues` on it with NO presence bit, so a guess shifts the bunch). The
        // name-substring heuristic survives only as the fallback for classes whose cooked
        // package is unreachable from the mounted roots.
        let use_item_stats = self
            .item_cdos
            .use_item_stats(&item.class_name)
            .unwrap_or_else(|| heuristic_use_item_stats_for_class(&item.class_name));
        Some(ItemNetInfo {
            custom_item_data: self.custom_item_fields(item.id, &item.class_name),
            item_archetype: cls_guid,
            item_id1: id1,
            item_id2: id2,
            // Stage 145: verified in `UPrimalItem::InitFromNetInfo @ 0x008af61a` (`inc eax`):
            // `FItemNetInfo::ItemQuantity` is 0-based on the wire (`0` = 1 item, `N` = N+1 items).
            item_quantity: item.quantity.saturating_sub(1),
            custom_item_id: item.custom_item_id,
            // Stock `FItemNetInfo::SlotIndex` is 1-based on the wire (`1..=10` for hotbar slots
            // `0..=9`, `0` for non-hotbar bag items).
            slot_index: slot_index.map(|s| i32::from(s) + 1).unwrap_or(0),
            // UPrimalItem::GetItemNetInfo (0x7a7507) only writes this for
            // bUsesCreationTime or positive SpoilingTime. FItemNetInfo's
            // constructor (0x1dcbb0) leaves this slot untouched. Preserve
            // the saved value and keep unexplained wire differences visible.
            creation_time: item.creation_time.filter(|v| v.is_finite()).unwrap_or(world_time),
            custom_item_name: item.custom_name.clone(),
            custom_item_description: String::new(),
            is_blueprint: item.is_blueprint,
            is_engram: false,
            // UPrimalItem::GetItemNetInfo (0x7a6e95) copies the instance flag
            // into bit 5. Delta saves omit values equal to the cooked default.
            allow_removal_from_inventory: self.saved_item_fields.removal.get(&item.id).copied()
                .or_else(|| self.item_cdos.item_cdo_facts(&item.class_name).map(|f| f.b_allow_removal_from_inventory))
                .unwrap_or(true),
            hide_from_inventory_display: false,
            durability: if item.uses_durability { item.durability } else { 0.0 },
            // UE 4.5 `FItemNetInfo::NetSerialize` (`0x1408ac424`) packs `ItemDurability` against
            // `DefaultItem->ItemStatInfos[2].InitialValueConstant` (base primitive durability),
            // NOT quality-scaled `max_durability`, so undamaged quality items still send their
            // scaled durability on the wire.
            default_durability: if item.uses_durability {
                self.item_cdos
                    .item_cdo_facts(&item.class_name)
                    .and_then(|f| f.durability_stat_scaling())
                    .and_then(|s| s.initial_value_constant)
                    .filter(|v| v.is_finite() && *v > 0.0)
                    .unwrap_or(item.max_durability)
            } else {
                0.0
            },
            item_rating: item.rating,
            item_quality_index: item.effective_quality_index(),
            use_item_stats,
            item_stat_values: item.stat_values,
        })
    }

    /// Builds a stock craftable engram `FItemNetInfo` (`bIsEngram=true`, `bIsBlueprint=true`,
    /// `bAllowRemovalFromInventory=false`) for `ClientAddActorItem`.
    pub fn build_engram_item_net_info(
        &mut self,
        recipe: &crate::gameplay_world::SavedEngram,
        slot: Option<u8>,
    ) -> Option<ItemNetInfo> {
        let class_name = &recipe.class;
        let cls_guid = self.resolve_blueprint_class_guid(class_name)?;
        let (_, leaf) = parse_blueprint_ref(class_name)?;
        let (id1, id2) = split_item_id(recipe.id);
        // Same fallback contract as `build_item_net_info`: unreachable cooked CDO
        // (sparse Tiny content) guesses from the class name, never blanket `false`
        // (Stone Club engram disconnect, Dec 18 live proof).
        let use_item_stats = self
            .item_cdos
            .use_item_stats(leaf)
            .unwrap_or_else(|| heuristic_use_item_stats_for_class(leaf));
        Some(ItemNetInfo {
            custom_item_data: self.custom_item_fields(recipe.id, class_name),
            item_archetype: cls_guid,
            item_id1: id1,
            item_id2: id2,
            item_quantity: recipe.quantity.saturating_sub(1),
            custom_item_id: recipe.custom_item_id,
            slot_index: slot.map_or(0, |s| i32::from(s) + 1),
            // Saved engrams can have either an explicit timestamp or an omitted zero.
            creation_time: recipe.creation_time,
            custom_item_name: String::new(),
            custom_item_description: String::new(),
            is_blueprint: true,
            is_engram: true,
            allow_removal_from_inventory: self.saved_item_fields.removal.get(&recipe.id).copied().unwrap_or(false),
            hide_from_inventory_display: false,
            durability: recipe.durability,
            default_durability: recipe.base_durability,
            item_rating: 0.0,
            item_quality_index: 0,
            use_item_stats,
            item_stat_values: [0; 8],
        })
    }

    /// Resolves the cooked `WeaponTemplate` (`(package_path, weapon_class)`) for an item
    /// class: exact CDO inheritance walk first, then the canonical core starter
    /// tools/weapons fallback table (offline/unit-test runs with no content roots).
    pub fn resolve_weapon_template(&mut self, class_name: &str) -> Option<(String, String)> {
        self.item_cdos
            .weapon_template(class_name)
            .or_else(|| canonical_weapon_template(class_name))
    }

    pub(crate) fn projectile_weapon(&self, connection_id: u32) -> Option<NetworkGuid> {
        let guid = *self.player_weapon_guids.get(&connection_id)?;
        let actor = self.udp.net.actors.get(&guid)?;
        (actor.class_name == "ShooterWeapon_Projectile"
            && actor.meta.owner_connection == Some(connection_id)).then_some(guid)
    }

    /// Tears down `connection_id`'s live weapon actor (if any): removes it from
    /// `player_weapon_guids` and the replicated actor set, and clears
    /// `AShooterCharacter::CurrentWeapon` (handle 90) to invalid on the pawn.
    pub fn unequip_player_weapon(&mut self, connection_id: u32) {
        self.weapon_switches.remove(&connection_id);
        if let Some(weapon_guid) = self.player_weapon_guids.remove(&connection_id) {
            self.udp.net.retire_weapon(connection_id, weapon_guid);
        }
        if let Some(g) = self.player_guids.get(&connection_id).copied() {
            self.udp
                .net
                .set_actor_property(g.character, "CurrentWeapon", PropValue::Object(NetworkGuid::INVALID));
            let now = self.udp.net.sim_time;
            let _ = self.udp.net.replicate_actor_for_client(connection_id, g.character, now);
        }
    }

    // A replacement publishes one CurrentWeapon transition. Sending the result
    // of unequip first inserts a null between two valid references on the wire.
    fn publish_weapon(&mut self, connection_id: u32, character: NetworkGuid, weapon: NetworkGuid, now: f64) {
        self.weapon_switches.remove(&connection_id);
        let net = &mut self.udp.net;
        // The equipped actor carries the owning pawn's current targeting team.
        if let Some(pawn) = net.actors.get(&character)
            && let Some(layout) = net.layouts.get(&pawn.class_name)
            && let Some(PropValue::Int32(team)) = layout.get_by_name(&pawn.properties, "TargetingTeam")
        {
            net.set_actor_property(weapon, "TargetingTeam", PropValue::Int32(*team));
        }
        let _ = net.replicate_actor_for_client(connection_id, weapon, now);
        net.set_actor_property(character, "CurrentWeapon", PropValue::Object(weapon));
        let _ = net.replicate_actor_for_client(connection_id, character, now);
        if let Some(previous) = self.player_weapon_guids.insert(connection_id, weapon) {
            net.retire_weapon(connection_id, previous);
        }
    }

    /// Equips bare fists (`WeapFists_C`) as `connection_id`'s `CurrentWeapon`: spawns the
    /// stock `AShooterWeapon` fists actor owned by the pawn (no inventory item backs it,
    /// matching stock fresh-survivor spawn) and replicates weapon then pawn.
    pub fn equip_player_fists(&mut self, connection_id: u32, world_time: f64) -> Option<NetworkGuid> {
        let g = self.player_guids.get(&connection_id).copied()?;
        let weap_arch = self
            .udp
            .net
            .guid_cache
            .register_class_and_archetype(
                "/Game/PrimalEarth/CoreBlueprints/Weapons/WeapFists",
                "WeapFists_C",
                Guid::ZERO,
            )
            .2;
        let (char_loc, char_rot) = self
            .udp
            .net
            .actors
            .get(&g.character)
            .map(|a| (a.meta.location, a.rotation))
            .unwrap_or((NetVec3::ZERO, NetRotator::ZERO));
        let weapon_guid = self
            .udp
            .net
            .spawn_actor(
                "ShooterWeapon",
                weap_arch,
                format!("WeapFists_C_{connection_id}"),
                char_loc,
                char_rot,
            )
            .ok()?;
        if let Some(a) = self.udp.net.actors.get_mut(&weapon_guid) {
            a.meta.owner_connection = Some(connection_id);
            a.meta.always_relevant = true;
            a.meta.net_priority = 7.2;
        }
        self.udp.net.set_actor_property(weapon_guid, "bHidden", PropValue::Bool(false));
        self.udp.net.set_actor_property(weapon_guid, "Role", PropValue::Byte(3));
        self.udp.net.set_actor_property(weapon_guid, "RemoteRole", PropValue::Byte(2));
        self.udp.net.set_actor_property(weapon_guid, "Owner", PropValue::Object(g.character));
        self.udp.net.set_actor_property(weapon_guid, "Instigator", PropValue::Object(g.character));
        self.udp.net.set_actor_property(weapon_guid, "MyPawn", PropValue::Object(g.character));
        self.udp.net.set_actor_property(weapon_guid, "bIsAccessoryActive", PropValue::Bool(false));
        self.udp.net.set_actor_property(
            weapon_guid,
            "bNetLoopedSimulatingWeaponFire",
            PropValue::Bool(false),
        );
        self.udp.net.set_actor_property(weapon_guid, "CurrentAmmo", PropValue::Int32(0));
        self.udp.net.set_actor_property(weapon_guid, "CurrentAmmoInClip", PropValue::Int32(0));
        self.publish_weapon(connection_id, g.character, weapon_guid, world_time);
        Some(weapon_guid)
    }

    /// Spawns the real `AShooterWeapon` actor for `item` in `connection_id`'s hands
    /// (matching stock `GivePrimalItemWeapon` + `SetOwningPawn`): registers the weapon
    /// Blueprint archetype, spawns a `"ShooterWeapon"` actor owned by the pawn with
    /// `MyPawn`/`Owner`/`Instigator` = the character and `AssociatedItemNetInfo` set,
    /// replicates it to the owner first, then sets `CurrentWeapon` (handle 90) on the
    /// pawn and replicates the pawn. Non-weapon items return `None` without touching
    /// any currently equipped weapon.
    pub fn equip_player_weapon(
        &mut self,
        connection_id: u32,
        item: &ark_gameplay::inventory::PrimalItem,
        world_time: f64,
    ) -> Option<NetworkGuid> {
        self.equip_player_weapon_with_ammo(connection_id, item, 0, world_time)
    }

    /// Same as [`Self::equip_player_weapon`], initializing `AShooterWeapon::CurrentAmmo` to
    /// `reserve_ammo` (from the survivor's carried ammo stacks) so ranged weapons render
    /// `clip/reserve` accurately and never trigger a spurious `ServerStartReload`.
    pub fn equip_player_weapon_with_ammo(
        &mut self,
        connection_id: u32,
        item: &ark_gameplay::inventory::PrimalItem,
        reserve_ammo: i32,
        world_time: f64,
    ) -> Option<NetworkGuid> {
        let g = self.player_guids.get(&connection_id).copied()?;
        let (pkg_path, weap_cls) = self.resolve_weapon_template(&item.class_name)?;
        let pkg_path = self.rewrite_numeric_mod_path(&pkg_path);
        let weap_arch = self
            .udp
            .net
            .guid_cache
            .register_class_and_archetype(&pkg_path, &weap_cls, Guid::ZERO)
            .2;
        let (char_loc, char_rot) = self
            .udp
            .net
            .actors
            .get(&g.character)
            .map(|a| (a.meta.location, a.rotation))
            .unwrap_or((NetVec3::ZERO, NetRotator::ZERO));
        let weapon_guid = self
            .udp
            .net
            .spawn_actor(
                weapon_network_class(&pkg_path, &weap_cls),
                weap_arch,
                format!("{weap_cls}_{connection_id}_{}", item.id),
                char_loc,
                char_rot,
            )
            .ok()?;
        if let Some(a) = self.udp.net.actors.get_mut(&weapon_guid) {
            a.meta.owner_connection = Some(connection_id);
            a.meta.always_relevant = true;
            a.meta.net_priority = 7.2;
        }
        self.udp
            .net
            .set_actor_property(weapon_guid, "bHidden", PropValue::Bool(false));
        self.udp.net.set_actor_property(weapon_guid, "Role", PropValue::Byte(3));
        // Owner sees AutonomousProxy (2); `replayout` downgrades it to SimulatedProxy (1) for others.
        self.udp
            .net
            .set_actor_property(weapon_guid, "RemoteRole", PropValue::Byte(2));
        self.udp
            .net
            .set_actor_property(weapon_guid, "Owner", PropValue::Object(g.character));
        self.udp
            .net
            .set_actor_property(weapon_guid, "Instigator", PropValue::Object(g.character));
        self.udp
            .net
            .set_actor_property(weapon_guid, "MyPawn", PropValue::Object(g.character));
        self.udp
            .net
            .set_actor_property(weapon_guid, "bIsAccessoryActive", PropValue::Bool(false));
        self.udp
            .net
            .set_actor_property(weapon_guid, "bNetLoopedSimulatingWeaponFire", PropValue::Bool(false));
        self.udp
            .net
            .set_actor_property(weapon_guid, "CurrentAmmo", PropValue::Int32(reserve_ammo.max(0)));
        self.udp
            .net
            .set_actor_property(weapon_guid, "CurrentAmmoInClip", PropValue::Int32(item.weapon_clip_ammo.min(i32::MAX as u32) as i32));
        if let Some(info) = self.build_item_net_info(item, None, world_time) {
            self.udp.net.set_actor_property(
                weapon_guid,
                "AssociatedItemNetInfo",
                PropValue::ItemNetInfo(Box::new(info)),
            );
        }
        self.publish_weapon(connection_id, g.character, weapon_guid, world_time);
        Some(weapon_guid)
    }

    /// Registers resolved harvested foliage visibility records (joined from `.ark` save +
    /// cooked `.umap` sublevels) for stably-named `InstancedFoliageActor` replication.
    pub fn set_foliage_visibility_actors(
        &mut self,
        actors: Vec<crate::foliage_visibility::ResolvedFoliageVisibilityActor>,
    ) {
        self.foliage_visibility_actors = actors;
        self.foliage_actor_guids.clear();
    }

    /// Apply the controller's level visibility to its own connection. Materialize
    /// shared foliage actors when the first viewer streams their cooked package.
    pub(crate) fn update_streamed_level(&mut self, cid: u32, package: &str, visible: bool, now: f64) {
        self.udp.net.set_streamed_level_visibility(cid, package, visible, now);
        if visible {
            self.register_level_foliage(package);
        }
    }

    /// Registers stably-named `InstancedFoliageActor` actors and attaches every saved
    /// `HierarchicalInstancedStaticMeshComponent_*` subobject with its saved `InstancesVisibility`
    /// bitmask so rocks, trees, and bushes harvested in the `.ark` save stay hidden on the client.
    ///
    fn register_level_foliage(&mut self, package: &str) {
        for actor in &self.foliage_visibility_actors {
            if self.foliage_actor_guids.contains_key(&actor.static_actor_path) {
                continue;
            }
            let Some((actor_package, _)) = actor.static_actor_path.split_once('.') else {
                continue;
            };
            if !actor_package.eq_ignore_ascii_case(package) {
                continue;
            }
            let loc = actor
                .centroid
                .map(|c| NetVec3::new(c[0], c[1], c[2]))
                .unwrap_or(NetVec3::ZERO);
            let Ok(actor_guid) = self.udp.net.spawn_stably_named_actor(
                "InstancedFoliageActor",
                &actor.static_actor_path,
                Guid::from_bytes(actor.package_guid),
                loc,
            ) else {
                continue;
            };
            if let Some(a) = self.udp.net.actors.get_mut(&actor_guid) {
                a.meta.streamed_level = Some(actor_package.to_ascii_lowercase().into());
                a.meta.always_relevant = true;
                a.meta.net_priority = 8.0;
            }
            // An all-visible mask is an explicit restoration on a client that streamed back in.
            for (comp_name, words) in actor.components.iter().filter(|(_, words)| !words.is_empty()) {
                if let Ok(sub_guid) = self.udp.net.attach_subobject(
                    actor_guid,
                    "HierarchicalInstancedStaticMeshComponent",
                    NetworkGuid::INVALID,
                    comp_name,
                    true,
                ) {
                    let arr = PropValue::Array(
                        words.iter().copied().map(PropValue::UInt32).collect(),
                    );
                    self.udp.net.set_subobject_property(
                        actor_guid,
                        sub_guid,
                        "InstancesVisibility",
                        arr,
                    );
                }
            }
            self.foliage_actor_guids
                .insert(actor.static_actor_path.clone(), actor_guid);
        }
    }

    /// Replicates every active map-wide sky supply crate (`SupplyCrateBaseBP_C`,
    /// `!ac.instantaneous`) as `bAlwaysRelevant` with `PrimalStructureItemContainer_SupplyCrate`
    /// layout so beacon beams descend across the island identically to Stock C++.
    ///
    /// Instantaneous cave/artifact crates (`ac.instantaneous`, `SupplyCrateBaseBP_Instantaneous_C`)
    /// inherit directly from C++ `APrimalStructureItemContainer_SupplyCrate` without
    /// `SupplyCrateBaseBP_C`'s Blueprint variable `LastMatineeUpdatedActorLocation` (handle 79)
    /// and are not map-wide relevant — they replicate within normal relevancy distance via the
    /// regular structure path using `PrimalStructureItemContainer`.
    fn sync_active_supply_crates(
        &mut self,
        world: &World,
        gameplay: &crate::gameplay_world::GameplayWorld,
    ) -> HashSet<ObjectId> {
        let mut active_ids = HashSet::with_capacity(gameplay.active_crates.len());
        for ac in &gameplay.active_crates {
            if !world.objects().is_active(ac.id) {
                continue;
            }
            let Some(cls_ref) = world.objects().class_of(ac.id) else {
                continue;
            };
            let cls_name = world.names().resolve(cls_ref);
            // Only `SupplyCrate_Level*` sky beacons inherit `SupplyCrateBaseBP_C` (which adds
            // Blueprint replicated property `LastMatineeUpdatedActorLocation` at handle 79 and is
            // map-wide `bAlwaysRelevant`); cave/ocean/artifact crates inherit
            // `SupplyCrateBaseBP_Instantaneous_C` (max handle 78) and stay local-relevancy.
            if !cls_name.starts_with("SupplyCrate_Level") {
                continue;
            }
            let Some(loc) = world.objects().location_of(ac.id) else {
                continue;
            };
            let descending = loc[2] > ac.ground_z + 10.0;
            let vel = if descending {
                [0.0, 0.0, -360.0]
            } else {
                [0.0; 3]
            };
            active_ids.insert(ac.id);
            if let Some(&guid) = self.world_to_net_guid.get(&ac.id) {
                self.sync_actor_transform(guid, [loc[0], loc[1], loc[2]], vel, [loc[3], loc[4], loc[5]]);
                self.udp.net.set_actor_property(
                    guid,
                    "LastMatineeUpdatedActorLocation",
                    PropValue::Vector(NetVec3::new(loc[0], loc[1], loc[2])),
                );
                continue;
            }
            let Some(arch_guid) = self.resolve_blueprint_archetype(&cls_name) else {
                continue;
            };
            let actor_name = format!("{}_{}", cls_name.trim_end_matches("_C"), ac.id.index);
            if let Ok(guid) = self.udp.net.spawn_actor(
                "PrimalStructureItemContainer_SupplyCrate",
                arch_guid,
                actor_name,
                NetVec3::new(loc[0], loc[1], loc[2]),
                NetRotator {
                    pitch: loc[3],
                    yaw: loc[4],
                    roll: loc[5],
                },
            ) {
                if let Some(a) = self.udp.net.actors.get_mut(&guid) {
                    a.meta.always_relevant = true;
                    a.meta.net_priority = 3.5;
                }
                let hp = world
                    .objects()
                    .get_f32(ac.id, world.names(), "Health")
                    .unwrap_or(100.0);
                let max_hp = world
                    .objects()
                    .get_f32(ac.id, world.names(), "MaxHealth")
                    .unwrap_or(100.0);
                let struct_id = world
                    .objects()
                    .get_u32(ac.id, world.names(), "StructureID")
                    .unwrap_or(ac.id.index.wrapping_add(500_000));
                let item_count = world
                    .objects()
                    .get_i32(ac.id, world.names(), "CurrentItemCount")
                    .unwrap_or(0);
                self.udp.net.set_actor_property(guid, "bHidden", PropValue::Bool(false));
                self.udp.net.set_actor_property(guid, "Role", PropValue::Byte(3));
                self.udp.net.set_actor_property(guid, "RemoteRole", PropValue::Byte(1));
                self.udp
                    .net
                    .set_actor_property(guid, "bReplicateMovement", PropValue::Bool(true));
                self.udp
                    .net
                    .set_actor_property(guid, "ReplicatedHealth", PropValue::Float(hp));
                self.udp
                    .net
                    .set_actor_property(guid, "MaxHealth", PropValue::Float(max_hp));
                self.udp
                    .net
                    .set_actor_property(guid, "StructureID", PropValue::UInt32(struct_id));
                self.udp
                    .net
                    .set_actor_property(guid, "CurrentItemCount", PropValue::Int32(item_count));
                self.udp.net.set_actor_property(
                    guid,
                    "LastMatineeUpdatedActorLocation",
                    PropValue::Vector(NetVec3::new(loc[0], loc[1], loc[2])),
                );
                self.sync_actor_transform(guid, [loc[0], loc[1], loc[2]], vel, [loc[3], loc[4], loc[5]]);
                if let Some((inv_obj_id, subobj_name, inv_class_name)) =
                    find_actor_inventory_subobject(world, ac.id)
                {
                    let inv_class_guid = self
                        .resolve_blueprint_class_guid(&inv_class_name)
                        .unwrap_or(self.stock_guids.inventory_component_class);
                    let stably_named = is_stably_named_inventory_subobject(&subobj_name);
                    if let Ok(inv_guid) = self.udp.net.attach_subobject(
                        guid,
                        "PrimalInventoryComponent",
                        inv_class_guid,
                        &subobj_name,
                        stably_named,
                    ) {
                        self.udp.net.set_subobject_property(
                            guid,
                            inv_guid,
                            "bIsActive",
                            PropValue::Bool(true),
                        );
                        self.udp.net.set_subobject_property(
                            guid,
                            inv_guid,
                            "bReplicates",
                            PropValue::Bool(true),
                        );
                        self.world_to_inv_guid.insert(ac.id, inv_guid);
                        self.world_to_inv_guid.insert(inv_obj_id, inv_guid);
                        self.inv_guid_to_world.insert(inv_guid, inv_obj_id);
                    }
                }
                self.always_relevant_world_ids.insert(ac.id);
                self.world_to_net_guid.insert(ac.id, guid);
                self.net_guid_to_world.insert(guid, ac.id);
            }
        }
        active_ids
    }

    /// Synchronizes nearby live wild/tamed dinos and structures within net relevancy distance
    /// of any connected player into `DedicatedNetServer` using their real
    /// cooked Blueprint archetypes and live `ReplicatedMovement` transforms.
    pub fn sync_nearby_world_actors(
        &mut self,
        world: &World,
        gameplay: &crate::gameplay_world::GameplayWorld,
    ) -> usize {
        const RELEVANCY_RADIUS_CM: f32 = 36_000.0;
        const DESPAWN_RADIUS_SQ_CM: f32 = 40_000.0 * 40_000.0;
        const MAX_REPLICATED_DINOS: usize = 256;
        const MAX_REPLICATED_STRUCTURES: usize = 1024;

        if gameplay.players.is_empty() {
            return self.world_to_net_guid.len();
        }
        let mut structure_viewers = Vec::with_capacity(gameplay.players.len());
        let viewer_positions: Vec<[f32; 3]> = gameplay
            .players
            .values()
            .map(|p| {
                let l = p.movement.location;
                let scale = world.objects().get_f32(p.world_pawn_id, world.names(), "StasisConsumerRangeMultiplier")
                    .filter(|v| v.is_finite() && *v > 0.0).unwrap_or(1.0);
                if let Some(client) = self.udp.net.clients.get_mut(&p.connection_id) {
                    client.viewer.stasis_range_scale = scale;
                }
                structure_viewers.push((NetVec3::new(l.x, l.y, l.z), scale));
                [l.x, l.y, l.z]
            })
            .collect();

        // Replicate map-wide `bAlwaysRelevant` supply crates (`SupplyCrate_Level*_C`) so loot
        // beams descend across the sky instead of being culled by 360m ground distance.
        let active_crate_ids = self.sync_active_supply_crates(world, gameplay);

        let connected: HashSet<_> = gameplay.players.values().map(|p| p.world_pawn_id).collect();
        // Collect candidate dinos & structures near any connected player, sorted by distance.
        // Prioritize tamed dinos first, then sort wild dinos purely by distance so nearby coastal
        // fish (Coel) and beach wildlife are never crowded out by distant inland dinos.
        let registered_before = self.world_to_net_guid.len();
        self.ai_controller_guids.retain(|id, _| gameplay.active_dinos.contains_key(id));
        let mut dino_candidates: Vec<(bool, f32, ObjectId)> = Vec::new();
        let mut struct_candidates: Vec<(f32, ObjectId)> = Vec::new();
        let mut seen: HashSet<ObjectId> = HashSet::new();
        // Query known stasis components separately. A corner of the viewer
        // box can be beyond the ordinary radius. Only deduplicate after an
        // actual overlap, so another player's view can still admit the actor.
        let bounds = &gameplay.structure_bounds;
        for &(viewer, scale) in &structure_viewers {
            if bounds.actors.is_empty() { break; }
            let half = ark_server_net::relevancy::StasisBounds::VIEW_HALF_SIZE * scale + bounds.max_extent;
            let center = [viewer.x, viewer.y, viewer.z];
            // Avoid walking a huge mostly-empty grid for oversized mod bounds.
            let candidates = if half > RELEVANCY_RADIUS_CM {
                bounds.actors.keys().copied().collect()
            } else {
                world.objects().query_aabb(center.map(|v| v - half), center.map(|v| v + half))
            };
            for id in candidates {
                let Some(&b) = bounds.actors.get(&id) else { continue };
                if !world.objects().is_active(id) || active_crate_ids.contains(&id) { continue; }
                let Some(loc) = world.objects().location_of(id) else { continue };
                let pos = NetVec3::new(loc[0], loc[1], loc[2]);
                if b.overlaps(pos, viewer, scale) && seen.insert(id) {
                    struct_candidates.push((pos.dist_sq(viewer), id));
                }
            }
        }
        for &vpos in &viewer_positions {
            for id in world.objects().query_radius(vpos, RELEVANCY_RADIUS_CM) {
                if bounds.actors.contains_key(&id) || !seen.insert(id) || !world.objects().is_active(id) {
                    continue;
                }
                if active_crate_ids.contains(&id) {
                    continue;
                }
                let Some(loc) = world.objects().location_of(id) else {
                    continue;
                };
                let dx = loc[0] - vpos[0];
                let dy = loc[1] - vpos[1];
                let dz = loc[2] - vpos[2];
                let d2 = dx * dx + dy * dy + dz * dz;
                let is_dino = world.objects().kind_of(id) == Some(ObjectKind::Dino)
                    || gameplay.dino_stubs.contains_key(&id);
                let is_struct = world.objects().kind_of(id) == Some(ObjectKind::Structure)
                    || gameplay.structures.contains_key(&id);
                if is_dino {
                    let is_tamed = gameplay
                        .dino_stubs
                        .get(&id)
                        .is_some_and(|d| d.is_tamed)
                        || world
                            .objects()
                            .get_i32(id, world.names(), "TargetingTeam")
                            .unwrap_or(0)
                            >= 50_000;
                    dino_candidates.push((!is_tamed, d2, id));
                } else if is_struct {
                    // Don't respawn a duplicate save record with synthetic defaults
                    // or let it consume a nearby structure's replication slot.
                    if !gameplay.structure_aliases.contains_key(&id) {
                        struct_candidates.push((d2, id));
                    }
                } else if !connected.contains(&id) && !self.world_to_net_guid.contains_key(&id)
                    && let Some(cls) = world.objects().class_of(id)
                    && let class = world.names().resolve(cls)
                    && crate::cdo_compiler::is_player_pawn_class_name(&class)
                    && world.objects().get_bool(id, world.names(), "bIsDead") != Some(true)
                    && let Some(arch) = self.resolve_blueprint_archetype(&class)
                {
                    // A stock save can contain multiple pawn rows for the same
                    // survivor pointing at the very same saved inventory.
                    let inventory = find_actor_inventory_subobject(world, id);
                    if let Some((inv, _, _)) = &inventory
                        && (self.inv_guid_to_world.values().any(|other| other == inv)
                            || gameplay.players.values().any(|p| p.world_inventory_id == *inv))
                    {
                        continue;
                    }
                    let location = NetVec3::new(loc[0], loc[1], loc[2]);
                    let rotation = NetRotator { pitch: loc[3], yaw: loc[4], roll: loc[5] };
                    let Ok(guid) = self.udp.net.spawn_actor("ShooterCharacter", arch,
                        format!("{class}_{}", id.index), location, rotation) else { continue };
                    let net = &mut self.udp.net;
                    crate::schema_sync::sync_world_object_to_actor(net, world, id, guid, &self.world_to_net_guid);
                    self.saved_refs.track(net, world, id, guid, &gameplay.structure_aliases);
                    crate::schema_sync::seed_upload_time(net, world, id, guid);
                    net.set_actor_property(guid, "Instigator", PropValue::Object(guid));
                    net.set_actor_property(guid, "bIsConnected", PropValue::Bool(false));
                    net.set_actor_property(guid, "bIsSleeping", PropValue::Bool(true));
                    if let Some(status) = gameplay.statuses.get(&id) {
                        let weight = status.current_values[ark_gameplay::status::Stat::Weight.index()];
                        survivor_status::vitals(net, guid, status, weight);
                        if let Some((sid, name, _)) = find_actor_status_subobject(world, id)
                            && world.objects().get_bool(sid, world.names(), "bReplicateGlobalStatusValues") != Some(false)
                            && let Ok(component) = net.attach_subobject(guid, "PrimalCharacterStatusComponent",
                                self.stock_guids.status_component_class, &name, true)
                        {
                            self.world_to_status_guid.insert(id, component);
                            survivor_status::stats(net, guid, component, status, survivor_status::SurvivorView::Sleeping);
                        }
                    }
                    net.set_actor_property(guid, "Role", PropValue::Byte(3));
                    net.set_actor_property(guid, "RemoteRole", PropValue::Byte(1));
                    net.set_actor_property(guid, "bReplicateMovement", PropValue::Bool(true));
                    net.set_actor_property(guid, "ReplicatedMovement", PropValue::RepMovement(
                        RepMovement { location, rotation, ..RepMovement::default() }));
                    if let Some(actor) = net.actors.get_mut(&guid) {
                        actor.meta.net_priority = 6.0;
                        actor.meta.net_cull_distance_sq = RELEVANCY_RADIUS_CM * RELEVANCY_RADIUS_CM;
                    }
                    if let Some((inventory, name, _)) = inventory
                        && let Ok(component) = net.attach_subobject(guid, "PrimalInventoryComponent",
                            self.stock_guids.inventory_component_class, &name, true)
                    {
                        self.world_to_inv_guid.insert(id, component);
                        self.inv_guid_to_world.insert(component, inventory);
                    }
                    self.world_to_net_guid.insert(id, guid);
                    self.net_guid_to_world.insert(guid, id);
                }
            }
        }
        dino_candidates.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.total_cmp(&b.1)));
        dino_candidates.truncate(MAX_REPLICATED_DINOS);
        struct_candidates.sort_by(|a, b| a.0.total_cmp(&b.0));
        struct_candidates.truncate(MAX_REPLICATED_STRUCTURES);

        // Index riders once per sync, rather than scanning every player per dinosaur.
        let riders: HashMap<_, _> = gameplay.players.values().filter_map(|player| {
            let id = player.mounted_dino?;
            Some((id, player.mounted_state.as_ref()))
        }).collect();
        let mut spawned_dinos_this_pass = 0usize;
        let mut spawned_tamed_this_pass = 0usize;
        let mut unresolved_dino_classes: Vec<String> = Vec::new();
        // Spawn or update nearby dinos with their actual cooked Blueprint archetypes.
        for (is_wild, _, id) in dino_candidates {
            let Some(loc) = world.objects().location_of(id) else {
                continue;
            };
            let cls_name = world
                .objects()
                .class_of(id)
                .map(|r| world.names().resolve(r))
                .unwrap_or_default();
            let found_status = find_actor_status_subobject(world, id);
            if let Some(&guid) = self.world_to_net_guid.get(&id) {
                self.sync_dino_movement(world, gameplay, id, guid, loc, &riders);
                // Live knock-out/torpor/health/team/taming state on every sync pass.
                let state = self.sync_dino_live_props(
                    world,
                    gameplay,
                    id,
                    guid,
                    found_status.as_ref(),
                );
                self.sync_dino_status_subobject_for_actor(
                    id,
                    guid,
                    &cls_name,
                    found_status.as_ref(),
                    &state,
                );
                self.sync_dino_inventory_weight(world, id, guid, found_status.as_ref(), &state);
                continue;
            }
            if cls_name.is_empty() {
                continue;
            }
            let Some(arch_guid) = self.resolve_blueprint_archetype(&cls_name) else {
                if unresolved_dino_classes.len() < 8 && !unresolved_dino_classes.contains(&cls_name) {
                    unresolved_dino_classes.push(cls_name);
                }
                continue;
            };
            let actor_name = format!("{}_{}", cls_name.trim_end_matches("_C"), id.index);
            if let Ok(guid) = self.udp.net.spawn_actor(
                DINO_NETWORK_CLASS,
                arch_guid,
                actor_name,
                NetVec3::new(loc[0], loc[1], loc[2]),
                NetRotator {
                    pitch: loc[3],
                    yaw: loc[4],
                    roll: loc[5],
                },
            ) {
                spawned_dinos_this_pass += 1;
                if !is_wild {
                    spawned_tamed_this_pass += 1;
                }
                let rpc_table = self.udp.net.guid_cache.full_path(arch_guid)
                    .and_then(|path| dino_rpc_table(&path));
                if let Some(a) = self.udp.net.actors.get_mut(&guid) {
                    a.rpc_table = rpc_table;
                    a.meta.net_cull_distance_sq = RELEVANCY_RADIUS_CM * RELEVANCY_RADIUS_CM;
                    // Dinos must out-prioritize 512 static base walls/foundations so wildlife
                    // and tribe mounts replicate immediately on join.
                    a.meta.net_priority = if is_wild { 4.0 } else { 6.0 };
                }
                let dino_id1 = world
                    .objects()
                    .get_u32(id, world.names(), "DinoID1")
                    .unwrap_or(id.index.wrapping_add(10_000));
                let dino_id2 = world.objects().get_u32(id, world.names(), "DinoID2").unwrap_or(1);
                let wild_scale = world
                    .objects()
                    .get_f32(id, world.names(), "WildRandomScale")
                    .filter(|s| s.is_finite() && *s > 0.0)
                    .unwrap_or_default();
                // Convert-Once Wave 2 Track B: hydrate baseline dino RepLayout fields from
                // the authoritative `World` save object first so live/normalized overrides
                // below (`TargetingTeam`, `bIsSleeping`, torpor, health) always take precedence.
                self.udp.net.seed_actor_flags(guid, true, true);
                if let Some(cooked) = gameplay.cdos.compile_species(&cls_name)
                    && let Some(actor) = self.udp.net.actors.get_mut(&guid)
                {
                    actor.seed_taming_eligibility(cooked.b_can_be_tamed);
                }
                let _ = crate::schema_sync::sync_dino_and_status_from_world(
                    &mut self.udp.net,
                    world,
                    id,
                    guid,
                    None,
                    None,
                    &self.world_to_net_guid,
                );
                self.saved_refs.track(&self.udp.net, world, id, guid, &gameplay.structure_aliases);
                crate::schema_sync::seed_upload_time(&mut self.udp.net, world, id, guid);
                self.udp.net.set_actor_property(guid, "bHidden", PropValue::Bool(false));
                self.udp.net.set_actor_property(guid, "bTearOff", PropValue::Bool(false));
                // A spawned pawn instigates its own actions, independently of its controller.
                self.udp.net.set_actor_property(guid, "Instigator", PropValue::Object(guid));
                self.udp.net.set_actor_property(guid, "bBonesHidden", PropValue::Bool(false));
                self.udp.net.set_actor_property(guid, "bNoPhysics", PropValue::Bool(false));
                self.udp.net.set_actor_property(guid, "Role", PropValue::Byte(3));
                self.udp.net.set_actor_property(guid, "RemoteRole", PropValue::Byte(1));
                self.udp
                    .net
                    .set_actor_property(guid, "WildRandomScale", PropValue::Float(wild_scale));
                self.udp
                    .net
                    .set_actor_property(guid, "DinoID1", PropValue::UInt32(dino_id1));
                self.udp
                    .net
                    .set_actor_property(guid, "DinoID2", PropValue::UInt32(dino_id2));
                self.sync_dino_movement(world, gameplay, id, guid, loc, &riders);
                // Shared live knock-out/torpor/health/team/taming state (same path as
                // updates so initial spawn and later refreshes can never diverge).
                let state = self.sync_dino_live_props(
                    world,
                    gameplay,
                    id,
                    guid,
                    found_status.as_ref(),
                );
                // The level is a status component property even on wild creatures.
                self.sync_dino_status_subobject_for_actor(
                    id,
                    guid,
                    &cls_name,
                    found_status.as_ref(),
                    &state,
                );
                // Unridden dinos send actor movement. The first mount attaches the
                // prediction component before any rider movement RPC can target it.
                if let Some((inv_obj_id, subobj_name, inv_class_name)) = find_actor_inventory_subobject(world, id) {
                    let inv_class_guid = self
                        .resolve_blueprint_class_guid(&inv_class_name)
                        .unwrap_or(self.stock_guids.inventory_component_class);
                    let stably_named = is_stably_named_inventory_subobject(&subobj_name);
                    if let Ok(inv_guid) = self.udp.net.attach_subobject(
                        guid,
                        "PrimalInventoryComponent",
                        inv_class_guid,
                        &subobj_name,
                        stably_named,
                    ) {
                        self.udp
                            .net
                            .set_subobject_property(guid, inv_guid, "bIsActive", PropValue::Bool(true));
                        self.udp
                            .net
                            .set_subobject_property(guid, inv_guid, "bReplicates", PropValue::Bool(true));
                        self.world_to_inv_guid.insert(id, inv_guid);
                        self.world_to_inv_guid.insert(inv_obj_id, inv_guid);
                        self.inv_guid_to_world.insert(inv_guid, inv_obj_id);
                        self.sync_dino_inventory_weight(world, id, guid, found_status.as_ref(), &state);
                    }
                }
                self.world_to_net_guid.insert(id, guid);
                self.net_guid_to_world.insert(guid, id);
            }
        }

        // Spawn nearby structures with their actual cooked Blueprint archetypes.
        for (_, id) in struct_candidates {
            if self.world_to_net_guid.contains_key(&id) {
                continue;
            }
            let Some(loc) = world.objects().location_of(id) else {
                continue;
            };
            let Some(cls_ref) = world.objects().class_of(id) else {
                continue;
            };
            let cls_name = world.names().resolve(cls_ref);
            let Some(arch_guid) = self.resolve_blueprint_archetype(&cls_name) else {
                continue;
            };
            let actor_name = format!("{}_{}", cls_name.trim_end_matches("_C"), id.index);
            let found_inv = find_actor_inventory_subobject(world, id);
            // Use the cooked parent, or the verified stock class when the
            // streamed install lacks its package. A frame is not a door.
            let class = gameplay.cdos.compile_structure(&cls_name);
            let layout_class = match class.as_ref().map(|c| c.kind) {
                _ if class.is_some_and(|c| c.plain_native_structure) => "PrimalStructure",
                Some(crate::cdo_compiler::StructureClassKind::Door) => "PrimalStructureDoor",
                Some(crate::cdo_compiler::StructureClassKind::Bed) => "PrimalStructureBed",
                Some(crate::cdo_compiler::StructureClassKind::WaterPipe) => {
                    "PrimalStructureWaterPipe"
                }
                Some(
                    crate::cdo_compiler::StructureClassKind::ItemContainer
                    | crate::cdo_compiler::StructureClassKind::CraftingStation
                    | crate::cdo_compiler::StructureClassKind::ElectricalGenerator
                    | crate::cdo_compiler::StructureClassKind::CropPlot
                    | crate::cdo_compiler::StructureClassKind::Turret,
                ) => "PrimalStructureItemContainer",
                _ if found_inv.is_some() => "PrimalStructureItemContainer",
                _ => ark_server_net::stock_layouts::door_piece_parent(&cls_name).unwrap_or("PrimalStructure"),
            };
            if let Ok(guid) = self.udp.net.spawn_actor(
                layout_class,
                arch_guid,
                actor_name,
                NetVec3::new(loc[0], loc[1], loc[2]),
                NetRotator {
                    pitch: loc[3],
                    yaw: loc[4],
                    roll: loc[5],
                },
            ) {
                if let Some(a) = self.udp.net.actors.get_mut(&guid) {
                    a.meta.net_cull_distance_sq = RELEVANCY_RADIUS_CM * RELEVANCY_RADIUS_CM;
                    a.meta.net_priority = 1.5;
                    a.meta.stasis_bounds = bounds.actors.get(&id).copied();
                }
                let (cur_hp, max_hp, team, struct_id, owner_name, is_foundation) = gameplay
                    .structures
                    .get(&id)
                    .map(|s| {
                        (
                            s.health,
                            s.max_health,
                            s.targeting_team,
                            s.id,
                            s.owner_name.clone(),
                            s.is_foundation,
                        )
                    })
                    .unwrap_or((1000.0, 1000.0, 50_000, id.index, String::new(), false));
                // Convert-Once Track 1 + Wave 2 Track B: overlay cooked structure CDO defaults
                // and raw `World` save properties first so authoritative live overrides below
                // always take precedence.
                self.udp.net.seed_actor_flags(guid, true, false);
                let _ = crate::schema_sync::sync_structure_with_cdo_defaults(
                    &mut self.udp.net,
                    world,
                    &gameplay.cdos,
                    id,
                    guid,
                    &self.world_to_net_guid,
                );
                self.saved_refs.track(&self.udp.net, world, id, guid, &gameplay.structure_aliases);
                self.udp.net.set_actor_property(guid, "bHidden", PropValue::Bool(false));
                self.udp.net.set_actor_property(guid, "Role", PropValue::Byte(3));
                self.udp.net.set_actor_property(guid, "RemoteRole", PropValue::Byte(1));
                self.udp
                    .net
                    .set_actor_property(guid, "bIsFoundation", PropValue::Bool(is_foundation));
                self.udp
                    .net
                    .set_actor_property(guid, "ReplicatedHealth", PropValue::Float(cur_hp));
                self.udp
                    .net
                    .set_actor_property(guid, "MaxHealth", PropValue::Float(max_hp));
                self.udp
                    .net
                    .set_actor_property(guid, "TargetingTeam", PropValue::Int32(team));
                self.udp
                    .net
                    .set_actor_property(guid, "StructureID", PropValue::UInt32(struct_id));
                if let Some(s) = gameplay.structures.get(&id)
                    && !s.linked_structures.is_empty()
                {
                    let ids = s.linked_structures.iter().copied().map(PropValue::UInt32).collect();
                    self.udp.net.set_actor_property(guid, "LinkedStructuresID", PropValue::Array(ids));
                }
                if !owner_name.is_empty() {
                    // NetUpdateTeamAndOwnerName changes the tribe label.
                    // NetUpdateOriginalOwnerNameAndID manages a separate
                    // builder identity, already restored by schema sync.
                    self.udp
                        .net
                        .set_actor_property(guid, "OwnerName", PropValue::Str(owner_name));
                }
                // Stage 145: attach the container structure's stably-named `PrimalInventoryComponent`
                // subobject (`PrimalInventoryBP_AnvilBench_C1`, `PrimalInventoryBP_Forge_C1`, etc.)
                // so `ServerRequestActorItems(inv_guid)` resolves and streams all hydrated chest items.
                if let Some((inv_obj_id, subobj_name, inv_class_name)) = found_inv {
                    if let Some(full_inv) = self.live.container_inventories.get(&inv_obj_id) {
                        self.udp.net.set_actor_property(
                            guid,
                            "CurrentItemCount",
                            PropValue::Int32(full_inv.inv.items.len() as i32),
                        );
                    }
                    let inv_class_guid = self
                        .resolve_blueprint_class_guid(&inv_class_name)
                        .unwrap_or(self.stock_guids.inventory_component_class);
                    let stably_named = is_stably_named_inventory_subobject(&subobj_name);
                    if let Ok(inv_guid) = self.udp.net.attach_subobject(
                        guid,
                        "PrimalInventoryComponent",
                        inv_class_guid,
                        &subobj_name,
                        stably_named,
                    ) {
                        self.udp
                            .net
                            .set_subobject_property(guid, inv_guid, "bIsActive", PropValue::Bool(true));
                        self.udp
                            .net
                            .set_subobject_property(guid, inv_guid, "bReplicates", PropValue::Bool(true));
                        self.world_to_inv_guid.insert(id, inv_guid);
                        self.world_to_inv_guid.insert(inv_obj_id, inv_guid);
                        self.inv_guid_to_world.insert(inv_guid, inv_obj_id);
                    }
                }
                if let Some((&sid, _)) = self
                    .live
                    .structure_world_ids
                    .iter()
                    .find(|(_, wid)| **wid == id)
                    && let Some(&active) = self.live.structures.activated.get(&sid)
                {
                    self.udp
                        .net
                        .set_actor_property(guid, "bContainerActivated", PropValue::Bool(active));
                }
                self.world_to_net_guid.insert(id, guid);
                self.net_guid_to_world.insert(guid, id);
            }
        }

        // Remove replicated world actors that were destroyed or left all players' relevancy bubbles.
        let to_remove: Vec<ObjectId> = self
            .world_to_net_guid
            .keys()
            .copied()
            .filter(|&id| {
                if connected.contains(&id) || !world.objects().is_active(id) {
                    return true;
                }
                if self.always_relevant_world_ids.contains(&id) {
                    return false;
                }
                let Some(loc) = world.objects().location_of(id) else {
                    return true;
                };
                if let Some(b) = bounds.actors.get(&id) {
                    let pos = NetVec3::new(loc[0], loc[1], loc[2]);
                    if structure_viewers.iter().any(|&(v, scale)| b.overlaps(pos, v, scale)) {
                        return false;
                    }
                }
                viewer_positions.iter().all(|v| {
                    let dx = loc[0] - v[0];
                    let dy = loc[1] - v[1];
                    let dz = loc[2] - v[2];
                    dx * dx + dy * dy + dz * dz > DESPAWN_RADIUS_SQ_CM
                })
            })
            .collect();
        let removed = !to_remove.is_empty();
        for id in to_remove {
            self.always_relevant_world_ids.remove(&id);
            if let Some(guid) = self.world_to_net_guid.remove(&id) {
                self.net_guid_to_world.remove(&guid);
                self.udp.net.actors.remove(&guid);
            }
            if let Some(inv_g) = self.world_to_inv_guid.remove(&id) {
                self.inv_guid_to_world.remove(&inv_g);
            }
            self.world_to_move_guid.remove(&id);
        }
        if removed || self.world_to_net_guid.len() != registered_before {
            self.saved_refs.refresh(&mut self.udp.net, &self.world_to_net_guid);
        }
        // The save's double only changes on flush. Keep the live value for
        // both existing structures and the first send on a new dino channel.
        // RepLayout retains the dino's COND_InitialOnly rule per connection.
        for (&id, &guid) in &self.world_to_net_guid {
            if let Some(time) = gameplay.last_in_ally_range_time(id) {
                self.udp.net.set_actor_property(guid, "LastInAllyRangeTime", PropValue::Double(time));
            }
        }
        if spawned_dinos_this_pass > 0 || !unresolved_dino_classes.is_empty() {
            eprintln!(
                "net: world-sync spawned_dinos={spawned_dinos_this_pass} tamed={spawned_tamed_this_pass} total_net_actors={} unresolved_dinos={unresolved_dino_classes:?}",
                self.world_to_net_guid.len()
            );
        }
        self.world_to_net_guid.len()
    }

    /// Resolves a remote `UPrimalInventoryComponent` (or actor) `NetworkGuid` to its backing
    /// `ark-world` `ObjectId` (campfire/container or dino).
    pub fn resolve_remote_inventory_world_id(&self, inv_guid: NetworkGuid) -> Option<ObjectId> {
        if let Some(&id) = self.inv_guid_to_world.get(&inv_guid) {
            return Some(id);
        }
        if let Some(&id) = self.net_guid_to_world.get(&inv_guid) {
            return Some(id);
        }
        if let Some(entry) = self.udp.net.guid_cache.get(inv_guid)
            && let Some(&id) = self.net_guid_to_world.get(&entry.outer)
        {
            return Some(id);
        }
        None
    }

    /// Replicates updated tribe membership (`TargetingTeam`, `TribeName`, `MyTribeData.*`,
    /// `MyPlayerDataStruct.TribeId`) across `PlayerController`, `PlayerState`, and `ShooterCharacter`.
    pub fn sync_player_tribe(
        &mut self,
        connection_id: u32,
        tribe_id: i32,
        tribe_name: &str,
        owner_player_data_id: u32,
    ) {
        let Some(g) = self.player_guids.get(&connection_id).copied() else {
            return;
        };
        self.udp.net.set_actor_property(
            g.player_controller,
            "TargetingTeam",
            PropValue::Int32(tribe_id),
        );
        self.udp.net.set_actor_property(
            g.player_state,
            "TargetingTeam",
            PropValue::Int32(tribe_id),
        );
        self.udp.net.set_actor_property(
            g.player_state,
            "MyPlayerDataStruct.TribeId",
            PropValue::Int32(tribe_id),
        );
        self.udp.net.set_actor_property(
            g.player_state,
            "MyTribeData.TribeName",
            PropValue::Str(tribe_name.to_string()),
        );
        self.udp.net.set_actor_property(
            g.player_state,
            "MyTribeData.TribeId",
            PropValue::Int32(tribe_id),
        );
        self.udp.net.set_actor_property(
            g.player_state,
            "MyTribeData.OwnerPlayerDataID",
            PropValue::UInt32(owner_player_data_id),
        );
        self.udp.net.set_actor_property(
            g.player_state,
            "MyTribeData.bSetGovernment",
            PropValue::Bool(!tribe_name.is_empty()),
        );
        self.udp.net.set_actor_property(
            g.character,
            "TargetingTeam",
            PropValue::Int32(tribe_id),
        );
        self.udp.net.set_actor_property(
            g.character,
            "TribeName",
            PropValue::Str(tribe_name.to_string()),
        );
    }

    /// Replicates mounting `connection_id` onto `dino_guid`: sets `APrimalDinoCharacter::Rider`,
    /// `Owner`, `Controller`, `RemoteRole = AutonomousProxy` (downgraded to `SimulatedProxy` for
    /// non-owners), and `AShooterCharacter::MountedDino` + `AttachmentReplication.AttachParent`.
    pub fn apply_dino_mount(&mut self, connection_id: u32, dino_guid: NetworkGuid, now_secs: f64) {
        let Some(g) = self.player_guids.get(&connection_id).copied() else {
            return;
        };
        if let Some(dino) = self.udp.net.actors.get_mut(&dino_guid) {
            dino.meta.owner_connection = Some(connection_id);
        }
        if let Some(&world_id) = self.net_guid_to_world.get(&dino_guid)
            && !self.world_to_move_guid.contains_key(&world_id)
            && let Ok(move_guid) = self.udp.net.attach_subobject(
                dino_guid,
                "CharacterMovementComponent",
                self.stock_guids.movement_component_class,
                "CharMoveComp",
                true,
            )
        {
            self.udp.net.set_subobject_property(
                dino_guid,
                move_guid,
                "bIsActive",
                PropValue::Bool(true),
            );
            self.udp.net.set_subobject_property(
                dino_guid,
                move_guid,
                "bReplicates",
                PropValue::Bool(true),
            );
            self.world_to_move_guid.insert(world_id, move_guid);
        }
        self.udp
            .net
            .set_actor_property(dino_guid, "Owner", PropValue::Object(g.player_controller));
        self.udp
            .net
            .set_actor_property(dino_guid, "Controller", PropValue::Object(g.player_controller));
        self.udp
            .net
            .set_actor_property(dino_guid, "PlayerState", PropValue::Object(g.player_state));
        self.udp
            .net
            .set_actor_property(dino_guid, "RemoteRole", PropValue::Byte(2));
        self.udp
            .net
            .set_actor_property(dino_guid, "Rider", PropValue::Object(g.character));
        self.udp
            .net
            .set_actor_property(dino_guid, "bHasPlayerController", PropValue::Bool(true));

        self.udp
            .net
            .set_actor_property(g.character, "MountedDino", PropValue::Object(dino_guid));
        self.udp.net.set_actor_property(
            g.character,
            "AttachmentReplication.AttachParent",
            PropValue::Object(dino_guid),
        );
        // Transfer PlayerController possession & view target onto the ridden dino so
        // WASD/jump/attack drive the dino immediately (mirrored by `apply_dino_dismount`).
        self.udp
            .net
            .set_actor_property(g.player_controller, "Pawn", PropValue::Object(dino_guid));
        let default_transition = PropValue::Struct(vec![
            PropValue::Float(0.0),
            PropValue::Byte(0),
            PropValue::Float(0.0),
            PropValue::Bool(false),
        ]);
        // Replicate the possession state (dino Controller/Owner/RemoteRole/
        // Rider, character MountedDino/AttachParent, PC Pawn) BEFORE the
        // ClientRestart RPC: the client possesses the dino as a simulated
        // proxy when Restart arrives first, and its movement component then
        // never sends ServerMove (rotation-only moves, frozen mount — live
        // proof Dec 18 on the save's Pteranodon, level 232).
        for guid in [dino_guid, g.character, g.player_controller] {
            let _ = self
                .udp
                .net
                .replicate_actor_for_client(connection_id, guid, now_secs);
        }
        let _ = self.udp.net.send_client_rpc(
            connection_id,
            g.player_controller,
            "ClientSetViewTarget",
            &[PropValue::Object(dino_guid), default_transition],
        );
        let _ = self.udp.net.send_client_rpc(
            connection_id,
            g.player_controller,
            "ClientRestart",
            &[PropValue::Object(dino_guid)],
        );
    }

    /// Immediately updates a replicated dino's live properties (`Health`, `Torpor`,
    /// `bIsSleeping`, `bIsDead`, `TargetingTeam`, `TameProgress`, and status subobject)
    /// and replicates them to all joined clients on this tick.
    pub fn sync_dino_state_immediate(
        &mut self,
        world: &World,
        gameplay: &crate::gameplay_world::GameplayWorld,
        id: ObjectId,
        tame_progress: Option<f32>,
        now_secs: f64,
    ) {
        let Some(&guid) = self.world_to_net_guid.get(&id) else {
            return;
        };
        let found_status = find_actor_status_subobject(world, id);
        let wire_state = self.sync_dino_live_props(world, gameplay, id, guid, found_status.as_ref());
        if let Some(tp) = tame_progress {
            let req = 100.0f32;
            self.udp
                .net
                .set_actor_property(guid, "RequiredTameAffinity", PropValue::Float(req));
            self.udp.net.set_actor_property(
                guid,
                "CurrentTameAffinity",
                PropValue::Float(tp.clamp(0.0, 1.0) * req),
            );
        }
        let cls_name = world
            .objects()
            .class_of(id)
            .map(|r| world.names().resolve(r))
            .unwrap_or_default();
        self.sync_dino_status_subobject_for_actor(
            id,
            guid,
            &cls_name,
            found_status.as_ref(),
            &wire_state,
        );
        self.sync_dino_inventory_weight(world, id, guid, found_status.as_ref(), &wire_state);
        let cids: Vec<u32> = self.player_guids.keys().copied().collect();
        for cid in cids {
            let _ = self.udp.net.replicate_actor_for_client(cid, guid, now_secs);
        }
    }

    /// Replicates dismounting `connection_id` from `dino_guid`.
    pub fn apply_dino_dismount(&mut self, connection_id: u32, dino_guid: NetworkGuid) {
        let Some(g) = self.player_guids.get(&connection_id).copied() else {
            return;
        };
        if let Some(dino) = self.udp.net.actors.get_mut(&dino_guid) {
            dino.meta.owner_connection = None;
        }
        self.udp
            .net
            .set_actor_property(dino_guid, "Owner", PropValue::Object(NetworkGuid::INVALID));
        let ai = self.net_guid_to_world.get(&dino_guid)
            .and_then(|id| self.ai_controller_guids.get(id)).copied().unwrap_or(NetworkGuid::INVALID);
        self.udp.net.set_actor_property(dino_guid, "Controller", PropValue::Object(ai));
        self.udp
            .net
            .set_actor_property(dino_guid, "PlayerState", PropValue::Object(NetworkGuid::INVALID));
        self.udp
            .net
            .set_actor_property(dino_guid, "RemoteRole", PropValue::Byte(1));
        self.udp
            .net
            .set_actor_property(dino_guid, "Rider", PropValue::Object(NetworkGuid::INVALID));
        self.udp
            .net
            .set_actor_property(dino_guid, "bHasPlayerController", PropValue::Bool(false));

        self.udp.net.set_actor_property(
            g.character,
            "MountedDino",
            PropValue::Object(NetworkGuid::INVALID),
        );
        self.udp.net.set_actor_property(
            g.character,
            "AttachmentReplication.AttachParent",
            PropValue::Object(NetworkGuid::INVALID),
        );
        // Restore possession & first-person camera onto the survivor pawn so the client
        // does not stay locked viewing the dismounted dino.
        self.udp
            .net
            .set_actor_property(g.player_controller, "Pawn", PropValue::Object(g.character));
        self.udp
            .net
            .set_actor_property(g.character, "Controller", PropValue::Object(g.player_controller));
        let default_transition = PropValue::Struct(vec![
            PropValue::Float(0.0),
            PropValue::Byte(0),
            PropValue::Float(0.0),
            PropValue::Bool(false),
        ]);
        let _ = self.udp.net.send_client_rpc(
            connection_id,
            g.player_controller,
            "ClientSetViewTarget",
            &[PropValue::Object(g.character), default_transition],
        );
        let _ = self.udp.net.send_client_rpc(
            connection_id,
            g.player_controller,
            "ClientRestart",
            &[PropValue::Object(g.character)],
        );
        let _ = self.udp.net.send_client_rpc(
            connection_id,
            g.player_controller,
            "ClientSetCameraMode",
            &[PropValue::Name(NetName::Dynamic {
                name: "FirstPerson".into(),
                number: 0,
            })],
        );
    }

    /// Replicates a player's live `AShooterPlayerState` engram + persistent-data fields:
    /// `EngramItemBlueprints` (resolved Blueprint class guids of `unlocked_engrams`),
    /// `TotalEngramPoints`/`FreeEngramPoints`, and the dynamic `MyPlayerDataStruct`
    /// fields (UniqueID, level/XP/engram totals, spawn day) — Stage 149-D.
    #[allow(clippy::too_many_arguments)]
    pub fn sync_player_state(
        &mut self,
        connection_id: u32,
        player_data_id: u64,
        player_name: &str,
        steam_id: u64,
        extra_character_level: u16,
        experience_points: f32,
        total_engram_points: i32,
        free_engram_points: i32,
        unlocked_engrams: &[String],
        spawn_day: Option<(i32, f32)>,
        targeting_team: i32,
        is_female: bool,
    ) {
        let Some(g) = self.player_guids.get(&connection_id).copied() else {
            return;
        };
        let ps = g.player_state;
        let purchased = (total_engram_points - free_engram_points).max(0);
        // Resolve each unlocked engram's item Blueprint class guid for the wire array;
        // unresolvable classes (no cooked package reachable) are skipped, never faked.
        let engram_values: Vec<PropValue> = unlocked_engrams
            .iter()
            .filter_map(|cls| self.resolve_blueprint_class_guid(cls))
            .map(PropValue::Object)
            .collect();
        self.udp
            .net
            .set_actor_property(ps, "EngramItemBlueprints", PropValue::Array(engram_values));
        self.udp.net.set_actor_property(
            ps,
            "TotalEngramPoints",
            PropValue::Int32(total_engram_points.max(free_engram_points).max(0)),
        );
        self.udp.net.set_actor_property(
            ps,
            "FreeEngramPoints",
            PropValue::Int32(free_engram_points),
        );
        self.udp.net.set_actor_property(
            ps,
            "MyPlayerDataStruct.UniqueID",
            PropValue::UniqueNetId(UniqueNetIdRepl::steam(steam_id)),
        );
        self.udp.net.set_actor_property(ps, "TargetingTeam", PropValue::Int32(targeting_team));
        self.udp.net.set_actor_property(
            ps,
            "MyPlayerDataStruct.PlayerDataID",
            PropValue::UInt64(player_data_id.max(1)),
        );
        self.udp.net.set_actor_property(
            ps,
            "MyPlayerDataStruct.PlayerName",
            PropValue::Str(player_name.to_string()),
        );
        self.udp.net.set_actor_property(
            ps,
            "MyPlayerDataStruct.CharacterStatusComponent_ExtraCharacterLevel",
            PropValue::UInt16(extra_character_level),
        );
        self.udp.net.set_actor_property(
            ps,
            "MyPlayerDataStruct.CharacterStatusComponent_ExperiencePoints",
            PropValue::Float(experience_points),
        );
        self.udp.net.set_actor_property(
            ps,
            "MyPlayerDataStruct.PlayerState_TotalEngramPoints",
            PropValue::Int32(total_engram_points.max(free_engram_points).max(0)),
        );
        self.udp.net.set_actor_property(
            ps,
            "MyPlayerDataStruct.PlayerState_PurchasedEngramPoints",
            PropValue::Int32(purchased),
        );
        if let Some((spawn_day_number, spawn_day_time)) = spawn_day {
            self.udp.net.set_actor_property(
                ps,
                "MyPlayerDataStruct.SpawnDayNumber",
                PropValue::Int32(spawn_day_number),
            );
            self.udp.net.set_actor_property(
                ps,
                "MyPlayerDataStruct.SpawnDayTime",
                PropValue::Float(spawn_day_time),
            );
        }
        self.udp.net.set_actor_property(ps, "MyPlayerDataStruct.bFirstSpawned", PropValue::Bool(true));
        // Stock copies the whole profile struct (`MyPlayerDataStruct`); the client
        // CDO default is male, so only female survivors differ from archetype.
        if is_female {
            self.udp.net.set_actor_property(ps, "MyPlayerDataStruct.bIsFemale", PropValue::Bool(true));
        }
    }

    /// Replicates stock survivor identity, appearance (`BodyColors`, hair growth), thermal
    /// insulation (`Hypo/HyperCharacterInsulationValue`), `DefaultItemSlotClasses[0..10]`,
    /// highest level, admin flag, and full `.arktribe` member roster.
    pub fn sync_player_identity_and_insulation(
        &mut self,
        connection_id: u32,
        player: &crate::gameplay_world::LivePlayer,
        tribe: Option<&ark_mods_runtime::profiles::ArkTribe>,
        num_tribe_dinos: i32,
    ) {
        let Some(g) = self.player_guids.get(&connection_id).copied() else {
            return;
        };
        let ps = g.player_state;
        let ch = g.character;
        let st = g.status_component;

        // Pawn identity & appearance
        self.udp.net.set_actor_property(ch, "PlayerName", PropValue::Str(player.character_name.clone()));
        self.udp.net.set_actor_property(ch, "PlatformProfileName", PropValue::Str(player.platform_profile_name.clone()));
        self.udp.net.set_actor_property(ch, "bIsServerAdmin", PropValue::Bool(true));
        self.udp.net.set_actor_property(
            ch,
            "PercentOfFullFacialHairGrowth",
            PropValue::Float(player.facial_hair_growth),
        );
        self.udp.net.set_actor_property(
            ch,
            "PercentOfFullHeadHairGrowth",
            PropValue::Float(player.head_hair_growth),
        );
        const COLOR_R: [&str; 3] = ["BodyColors.R", "BodyColors.R[1]", "BodyColors.R[2]"];
        const COLOR_G: [&str; 3] = ["BodyColors.G", "BodyColors.G[1]", "BodyColors.G[2]"];
        const COLOR_B: [&str; 3] = ["BodyColors.B", "BodyColors.B[1]", "BodyColors.B[2]"];
        const COLOR_A: [&str; 3] = ["BodyColors.A", "BodyColors.A[1]", "BodyColors.A[2]"];
        for i in 0..3 {
            let c = player.body_colors[i];
            self.udp.net.set_actor_property(ch, COLOR_R[i], PropValue::Float(c[0]));
            self.udp.net.set_actor_property(ch, COLOR_G[i], PropValue::Float(c[1]));
            self.udp.net.set_actor_property(ch, COLOR_B[i], PropValue::Float(c[2]));
            self.udp.net.set_actor_property(ch, COLOR_A[i], PropValue::Float(c[3]));
        }

        // Thermal insulation on PrimalCharacterStatusComponent
        self.udp.net.set_subobject_property(
            ch,
            st,
            "HypoCharacterInsulationValue",
            PropValue::Float(player.hypo_insulation),
        );
        self.udp.net.set_subobject_property(
            ch,
            st,
            "HyperCharacterInsulationValue",
            PropValue::Float(player.hyper_insulation),
        );

        // PlayerState identity, highest extra level, and DefaultItemSlotClasses[0..10]
        self.udp.net.set_actor_property(ps, "PlayerName", PropValue::Str(player.platform_profile_name.clone()));
        self.udp.net.set_actor_property(
            ps,
            "MyPlayerDataStruct.PlayerName",
            PropValue::Str(player.platform_profile_name.clone()),
        );
        self.udp.net.set_actor_property(
            ps,
            "MyPlayerDataStruct.PlayerCharacterName",
            PropValue::Str(player.character_name.clone()),
        );
        self.udp.net.set_actor_property(
            ps,
            "MyPlayerDataStruct.CharacterStatusComponent_HighestExtraCharacterLevel",
            PropValue::Int32(i32::from(player.status.extra_character_level)),
        );
        const SLOT_CLASS_FIELDS: [&str; 10] = [
            "DefaultItemSlotClasses",
            "DefaultItemSlotClasses[1]",
            "DefaultItemSlotClasses[2]",
            "DefaultItemSlotClasses[3]",
            "DefaultItemSlotClasses[4]",
            "DefaultItemSlotClasses[5]",
            "DefaultItemSlotClasses[6]",
            "DefaultItemSlotClasses[7]",
            "DefaultItemSlotClasses[8]",
            "DefaultItemSlotClasses[9]",
        ];
        for (idx, maybe_cls) in player.default_slot_classes.iter().enumerate() {
            if let Some(cls) = maybe_cls
                && let Some(guid) = self.resolve_blueprint_class_guid(cls)
            {
                self.udp
                    .net
                    .set_actor_property(ps, SLOT_CLASS_FIELDS[idx], PropValue::Object(guid));
            }
        }
        const SLOT_ENGRAM_FIELDS: [&str; 10] = [
            "DefaultItemSlotEngrams",
            "DefaultItemSlotEngrams[1]",
            "DefaultItemSlotEngrams[2]",
            "DefaultItemSlotEngrams[3]",
            "DefaultItemSlotEngrams[4]",
            "DefaultItemSlotEngrams[5]",
            "DefaultItemSlotEngrams[6]",
            "DefaultItemSlotEngrams[7]",
            "DefaultItemSlotEngrams[8]",
            "DefaultItemSlotEngrams[9]",
        ];
        for (idx, &flag) in player.default_slot_engrams.iter().enumerate() {
            if flag != 0 {
                self.udp
                    .net
                    .set_actor_property(ps, SLOT_ENGRAM_FIELDS[idx], PropValue::Byte(flag));
            }
        }

        // Full `.arktribe` roster on MyTribeData
        if let Some(t) = tribe {
            if let Some(name) = t.tribe_name() {
                self.udp.net.set_actor_property(ps, "MyTribeData.TribeName", PropValue::Str(name.clone()));
                self.udp.net.set_actor_property(ch, "TribeName", PropValue::Str(name));
            }
            if let Some(tid) = t.tribe_id() {
                self.udp.net.set_actor_property(ps, "MyTribeData.TribeId", PropValue::Int32(tid));
            }
            if let Some(owner_id) = t.owner_player_data_id() {
                self.udp.net.set_actor_property(ps, "MyTribeData.OwnerPlayerDataID", PropValue::UInt32(owner_id));
            }
            let names: Vec<PropValue> = t.members_player_names().into_iter().map(PropValue::Str).collect();
            if !names.is_empty() {
                self.udp.net.set_actor_property(ps, "MyTribeData", PropValue::Array(names));
            }
            let ids: Vec<PropValue> = t.members_player_data_ids().into_iter().map(PropValue::UInt32).collect();
            if !ids.is_empty() {
                self.udp.net.set_actor_property(ps, "MyTribeData_1", PropValue::Array(ids));
            }
            let admins: Vec<PropValue> = t.tribe_admins().into_iter().map(PropValue::UInt32).collect();
            if !admins.is_empty() {
                self.udp.net.set_actor_property(ps, "MyTribeData_4", PropValue::Array(admins));
            }
            self.udp.net.set_actor_property(
                ps,
                "MyTribeData.bSetGovernment",
                PropValue::Bool(t.set_government().unwrap_or(true)),
            );
            // Stock `AShooterPlayerState` tribe-join path copies the GameMode tribe
            // counter (`GetTribeData(tribeId)->NumTribeDinos`, decompile
            // `AShooterPlayerState.c:888`); CDO default 0, so send only when > 0.
            if num_tribe_dinos > 0 {
                self.udp.net.set_actor_property(ps, "MyTribeData.NumTribeDinos", PropValue::Int32(num_tribe_dinos));
            }
        }
        let now = self.udp.net.sim_time;
        if self.udp.net.is_actor_channel_open(connection_id, ps) {
            let _ = self.udp.net.replicate_actor_for_client(connection_id, ps, now);
        }
        if self.udp.net.is_actor_channel_open(connection_id, ch) {
            let _ = self.udp.net.replicate_actor_for_client(connection_id, ch, now);
        }
    }

    /// Synchronizes a player's live `UPrimalCharacterStatusComponent` values (all 12 stats,
    /// max/base/current, level, XP), pawn vitals and inventory capacity.
    pub fn sync_player_status(
        &mut self,
        connection_id: u32,
        status: &ark_gameplay::status::CharacterStatus,
        carried_weight: f32,
    ) {
        let Some(g) = self.player_guids.get(&connection_id).copied() else {
            return;
        };
        let net = &mut self.udp.net;
        survivor_status::vitals(net, g.character, status, carried_weight);
        survivor_status::stats(net, g.character, g.status_component, status,
            survivor_status::SurvivorView::Connected { carried_weight });
        for (field, value) in [
            ("BaseCharacterLevel", PropValue::Int32(status.base_character_level)),
            ("ExtraCharacterLevel", PropValue::UInt16(status.extra_character_level)),
            ("ReplicatedExperiencePoints", PropValue::Float(status.experience_points)),
        ] {
            net.set_subobject_property(g.character, g.status_component, field, value);
        }
        net.set_subobject_property(
            g.character,
            g.inventory_component,
            "MaxInventoryWeight",
            PropValue::Float(status.max_values[ark_gameplay::status::Stat::Weight.index()].max(100.0)),
        );
    }

    /// Cleanly shuts down background A2S & RCON listener threads.
    pub fn shutdown(&mut self) {
        // Dropping the last handle clone runs the Steam shutdown sequence on its pump
        // thread (heartbeats off, LogOff, `SteamGameServer_Shutdown`).
        self.steam_master = None;
        self.a2s.stop();
        if let Some(mut r) = self.rcon.take() {
            r.stop();
        }
    }
}

/// Helper: appends every verified stock `FRepLayout` handle from `spec` that is not already in
/// `reserved_handles`, preserving exact ascending wire handles while keeping `runtime.rs`
/// positional slots (`properties[0..N]`) intact.
/// Resolves an actor's backing `UPrimalInventoryComponent`
/// `(ObjectId, leaf_subobject_name, inventory_class_name)` from `World`, checking the
/// actor's `MyInventoryComponent` object-ref first (real `.ark` saves) and falling back
/// to its owned `children_of` hierarchy (synthetic / delta-omitted saves).
///
/// The returned `leaf_subobject_name` (`names_of(inv_id)[0]`, e.g. `"PrimalInventory1"`,
/// `"PrimalInventoryBP_AnvilBench_C1"`, `"PrimalInventoryBP_Forge_C1"`) matches the exact
/// stably-named Blueprint default subobject on the client so `attach_subobject(..., true)`
/// resolves via `StaticFindObject(Actor, Name)` instead of allocating a bare 0-slot component.
/// The class name (e.g. `"PrimalInventoryBP_Forge_C"`) lets callers register the real
/// cooked Blueprint class GUID instead of the bare C++ component class, so the client's
/// `F`/`E` radial gates (`StaticFindObject` on the exact subobject) open.
pub fn find_actor_inventory_subobject(
    world: &World,
    actor_id: ObjectId,
) -> Option<(ObjectId, String, String)> {
    let leaf_name = |oid: ObjectId| -> Option<String> {
        let leaf = world
            .objects()
            .names_of(oid)
            .and_then(|chain| chain.first())
            .map(|&r| world.names().resolve(r))
            .filter(|s| !s.is_empty())?;
        Some(leaf)
    };
    let inv_class_name = |oid: ObjectId| -> String {
        world
            .objects()
            .class_of(oid)
            .map(|r| world.names().resolve(r))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "PrimalInventoryComponent".to_string())
    };

    if let Some(SavedObjRef::Index(idx)) = world
        .objects()
        .get_obj_ref(actor_id, world.names(), "MyInventoryComponent")
        && idx >= 0
    {
        let resolved = world
            .objects()
            .resolve_save_index(idx)
            .filter(|&oid| world.objects().is_active(oid))
            .or_else(|| {
                let direct = ObjectId {
                    index: idx as u32,
                    generation: 0,
                };
                world.objects().is_active(direct).then_some(direct)
            });
        if let Some(inv_id) = resolved {
            let name = leaf_name(inv_id).unwrap_or_else(|| "PrimalInventory1".to_string());
            let cls = inv_class_name(inv_id);
            return Some((inv_id, name, cls));
        }
    }

    for child in world.objects().children_of(actor_id) {
        if !world.objects().is_active(child) {
            continue;
        }
        let cls_matches = world
            .objects()
            .class_of(child)
            .map(|r| name_has_token(&world.names().resolve(r), "primalinventory"))
            .unwrap_or(false);
        let name_opt = leaf_name(child);
        let name_matches = name_opt
            .as_deref()
            .map(|s| name_has_token(s, "primalinventory"))
            .unwrap_or(false);
        if cls_matches || name_matches {
            let name = name_opt.unwrap_or_else(|| "PrimalInventory1".to_string());
            let cls = inv_class_name(child);
            return Some((child, name, cls));
        }
    }
    None
}

/// Exact stock status-subobject leaf name for species whose cooked Blueprint uses a
/// distinct CDO name instead of the generic `MyCharacterStatusComponent`
/// (stock Coelacanth is `DinoCharacterStatus_BP_Coel_C1`).
pub fn stock_dino_status_subobject_name(actor_class_name: &str) -> Option<&'static str> {
    match actor_class_name {
        "Coel_Character_BP_Ocean_C" | "Coel_Character_BP_C" => Some("DinoCharacterStatus_BP_Coel_C1"),
        "Dodo_Character_BP_C" => Some("DinoCharacterStatus_BP_Dodo_C1"),
        "Dilo_Character_BP_C" => Some("DinoCharacterStatus_BP_Dilo_C1"),
        "Dolphin_Character_BP_C" => Some("DinoCharacterStatus_BP_Dolphin_C1"),
        "Gacha_Claus_Character_BP_C" => Some("DinoCharacterStatus_BP_Gacha"),
        "Lystro_Character_BP_C" => Some("DinoCharacterStatus_BP_Lystro_C1"),
        "Manta_Character_BP_C" => Some("DinoCharacterStatus_BP_Manta_C1"),
        "Megalodon_Character_BP_C" => Some("DinoCharacterStatus_BP_Mega_C1"),
        "Moschops_Character_BP_C" => Some("DinoCharacterStatus_BP_Moschops_C1"),
        "Titanosaur_Character_BP_C" => Some("DinoCharacterStatus_BP_Titanosaur_C2"),
        "Trilobite_Character_C" => Some("DinoCharacterStatus_BP_Trilobite_C1"),
        "Turtle_Character_BP_C" => Some("DinoCharacterStatus_BP_Turtle_C1"),
        "Salmon_Character_BP_C" => Some("DinoCharacterStatus_BP_C1"),
        "Piranha_Character_BP_C" => Some("DinoCharacterStatus_BP_Piranha_C1"),
        "Para_Character_BP_C" => Some("DinoCharacterStatus_BP_Para_C1"),
        "Trike_Character_BP_C" => Some("DinoCharacterStatus_BP_Trike_C1"),
        "Raptor_Character_BP_C" => Some("DinoCharacterStatus_BP_Raptor_C1"),
        _ => None,
    }
}

/// Resolves a dino actor's backing `UPrimalCharacterStatusComponent` subobject
/// `(ObjectId, leaf_subobject_name, status_class_name)` from `World`, mirroring
/// `find_actor_inventory_subobject`: the saved `MyCharacterStatusComponent` object-ref
/// first (real `.ark` saves, e.g. `DinoCharacterStatus_BP_<Species>_C`), then the owned
/// `children_of` hierarchy. Stock attaches this subobject on every replicated dino and
/// clients read level/XP/stats from it — without it dino nameplates show `Lvl 1`.
pub fn find_actor_status_subobject(
    world: &World,
    actor_id: ObjectId,
) -> Option<(ObjectId, String, String)> {
    let actor_class = world
        .objects()
        .class_of(actor_id)
        .map(|r| world.names().resolve(r))
        .unwrap_or_default();
    let leaf_name = |oid: ObjectId| -> Option<String> {
        let leaf = world
            .objects()
            .names_of(oid)
            .and_then(|chain| chain.first())
            .map(|&r| world.names().resolve(r))
            .filter(|s| !s.is_empty())?;
        Some(leaf)
    };
    let status_class_name = |oid: ObjectId| -> String {
        world
            .objects()
            .class_of(oid)
            .map(|r| world.names().resolve(r))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "PrimalCharacterStatusComponent".to_string())
    };
    let resolved_name = |oid: ObjectId| -> String {
        leaf_name(oid)
            .filter(|leaf| leaf != "MyCharacterStatusComponent")
            .or_else(|| stock_dino_status_subobject_name(&actor_class).map(str::to_string))
            .unwrap_or_else(|| "MyCharacterStatusComponent".to_string())
    };

    if let Some(SavedObjRef::Index(idx)) = world
        .objects()
        .get_obj_ref(actor_id, world.names(), "MyCharacterStatusComponent")
        && idx >= 0
    {
        let resolved = world
            .objects()
            .resolve_save_index(idx)
            .filter(|&oid| world.objects().is_active(oid))
            .or_else(|| {
                let direct = ObjectId {
                    index: idx as u32,
                    generation: 0,
                };
                world.objects().is_active(direct).then_some(direct)
            });
        if let Some(status_id) = resolved {
            let name = resolved_name(status_id);
            let cls = status_class_name(status_id);
            return Some((status_id, name, cls));
        }
    }

    for child in world.objects().children_of(actor_id) {
        if !world.objects().is_active(child) {
            continue;
        }
        let cls_matches = world
            .objects()
            .class_of(child)
            .map(|r| {
                name_has_any_token(
                    &world.names().resolve(r),
                    &["characterstatus", "dinocharacterstatus"],
                )
            })
            .unwrap_or(false);
        let name_opt = leaf_name(child);
        let name_matches = name_opt
            .as_deref()
            .map(|s| name_has_any_token(s, &["characterstatus", "dinocharacterstatus"]))
            .unwrap_or(false);
        if cls_matches || name_matches {
            let name = resolved_name(child);
            let cls = status_class_name(child);
            return Some((child, name, cls));
        }
    }
    None
}

/// The base component registers levels and XP (0055fbd0). Only the player
/// subclass registers MaxStatusValues and ReplicatedCurrentStatusValues
/// (0087ed17, 0087f1df). Dinos use the global arrays (006f67e0).
fn sync_dino_status_subobject(
    net: &mut ark_server_net::server::DedicatedNetServer,
    dino_guid: NetworkGuid,
    status_guid: NetworkGuid,
    status: &ark_gameplay::status::CharacterStatus,
    state: &DinoWireState,
) {
    net.set_subobject_property(
        dino_guid,
        status_guid,
        "BaseCharacterLevel",
        PropValue::Int32(status.base_character_level),
    );
    net.set_subobject_property(
        dino_guid,
        status_guid,
        "ExtraCharacterLevel",
        PropValue::UInt16(status.extra_character_level),
    );
    net.set_subobject_property(
        dino_guid,
        status_guid,
        "ReplicatedExperiencePoints",
        PropValue::Float(status.experience_points),
    );
    net.set_subobject_property(
        dino_guid,
        status_guid,
        "bAllowLevelUps",
        PropValue::Bool(state.allow_level_ups && status.allow_level_ups),
    );
    if state.replicate_imprint {
        net.set_subobject_property(
            dino_guid, status_guid, "DinoImprintingQuality", PropValue::Float(status.imprinting_quality),
        );
    }
    // ServerSyncReplicatedValues 0057b544 copies global arrays only when
    // bReplicateGlobalStatusValues is enabled. Wild creatures still send levels.
    if !state.replicate_globals {
        return;
    }
    for idx in 0..12 {
        let suffix = if idx == 0 { String::new() } else { format!("[{idx}]") };
        let current = match idx {
            0 => state.current_health,
            2 => state.current_torpor,
            _ => status.current_values[idx],
        };
        for (field, value) in [
            ("ReplicatedGlobalMaxStatusValues", status.max_values[idx]),
            ("ReplicatedBaseLevelMaxStatusValues", status.base_level_max_values[idx]),
            ("ReplicatedGlobalCurrentStatusValues", current),
        ] {
            net.set_subobject_property(
                dino_guid, status_guid, &format!("{field}{suffix}"), PropValue::Float(value),
            );
        }
    }
}

/// Returns `true` iff `leaf_name` is a Blueprint CDO default subobject that already exists on a
/// freshly-spawned client actor (resolved via `StaticFindObject(Actor, Name)` in
/// `UActorChannel::ReadContentBlockHeader`), and `false` for dynamically spawned runtime
/// subobjects (such as tamed dino `DinoTamedInventoryComponent_*_C_0` created by `NewObject` at
/// tame time, which MUST replicate with `bStablyNamed = false` + their cooked `UClass` GUID so
/// the client constructs and attaches them via `OnSubobjectCreatedFromReplication` instead of
/// failing `StaticFindObject` and closing the `UNetConnection`).
pub fn is_stably_named_inventory_subobject(leaf_name: &str) -> bool {
    if leaf_name.starts_with("DinoTamedInventoryComponent") {
        return false;
    }
    if let Some((_, suffix)) = leaf_name.rsplit_once("_C_")
        && !suffix.is_empty()
        && suffix.bytes().all(|b| b.is_ascii_digit())
    {
        return false;
    }
    true
}

fn append_remaining_stock_handles(
    b: &mut ark_server_net::replayout::RepLayoutBuilder,
    spec: &StockClassSpec,
    reserved_handles: &[u16],
) {
    let full = spec.build_rep_layout();
    for prop in full.properties {
        if reserved_handles.contains(&prop.handle) {
            continue;
        }
        b.add_with_handle(
            prop.handle,
            prop.name,
            prop.array_index,
            prop.ty,
            prop.condition,
            prop.rep_notify,
        );
    }
}

/// Builds `PlayerPawnTest_Male_C` backed by verified stock v361.7 `AShooterCharacter` handles
/// (`Role = 13`, `RemoteRole = 4`, `ReplicatedMovement = 6`, `ReplicatedCurrentHealth = 57`,
/// `PlayerName = 85`, plus all remaining 141 stock handles).
pub fn build_player_pawn_net_class() -> (RepLayout, ClassNetCache) {
    let mut b = RepLayout::builder("PlayerPawnTest_Male_C");
    // Slots 0..5 match `runtime.rs` positional writes while emitting exact stock wire handles.
    b.add_with_handle(
        stock_handles::ACTOR_ROLE,
        "Role",
        0,
        PropType::Enum { max_value: 5 },
        LifetimeCondition::None,
        None,
    );
    b.add_with_handle(
        stock_handles::ACTOR_REMOTE_ROLE,
        "RemoteRole",
        0,
        PropType::Enum { max_value: 5 },
        LifetimeCondition::None,
        None,
    );
    b.add_with_handle(
        stock_handles::ACTOR_REPLICATED_MOVEMENT,
        "ReplicatedMovement",
        0,
        PropType::RepMovement,
        LifetimeCondition::SimulatedOrPhysics,
        None,
    );
    b.add_with_handle(
        stock_handles::CHAR_REPLICATED_CURRENT_HEALTH,
        "ReplicatedCurrentHealth",
        0,
        PropType::Float,
        LifetimeCondition::None,
        None,
    );
    b.add_with_handle(
        stock_handles::SHOOTER_CHAR_PLAYER_NAME,
        "PlayerName",
        0,
        PropType::Str,
        LifetimeCondition::None,
        None,
    );
    append_remaining_stock_handles(
        &mut b,
        &SHOOTER_CHARACTER,
        &[
            stock_handles::ACTOR_ROLE,
            stock_handles::ACTOR_REMOTE_ROLE,
            stock_handles::ACTOR_REPLICATED_MOVEMENT,
            stock_handles::CHAR_REPLICATED_CURRENT_HEALTH,
            stock_handles::SHOOTER_CHAR_PLAYER_NAME,
        ],
    );
    let layout = b.build();

    // The pawn and its movement component share an actor channel, but
    // each uses its own ClassNetCache. Putting ServerMove on the pawn
    // overwrote an actor RPC and shortened the wrapped index bitstream.
    let cache = ark_server_net::gen_layouts::find_gen_class("PlayerPawnTest_Male_C")
        .expect("generated survivor class")
        .build_inherited_class_net_cache();
    (layout, cache)
}

/// Builds `AShooterPlayerController` backed by verified stock v361.7 handles (`Role = 13`,
/// `RemoteRole = 4`, `Pawn = 18`, `PlayerState = 17`, `TargetViewRotation = 19`,
/// `CurrentPlayerCharacterLocation = 20`) and exact stock `FClassNetCache` RPC indices (`MaxIndex = 362`).
pub fn build_player_controller_net_class() -> (RepLayout, ClassNetCache) {
    let mut b = RepLayout::builder("ShooterPlayerController");
    b.add_with_handle(
        stock_handles::ACTOR_ROLE,
        "Role",
        0,
        PropType::Enum { max_value: 5 },
        LifetimeCondition::None,
        None,
    );
    b.add_with_handle(
        stock_handles::ACTOR_REMOTE_ROLE,
        "RemoteRole",
        0,
        PropType::Enum { max_value: 5 },
        LifetimeCondition::None,
        None,
    );
    b.add_with_handle(
        stock_handles::PC_PAWN,
        "Pawn",
        0,
        PropType::Object,
        LifetimeCondition::None,
        None,
    );
    // Slot 3: local-only shadow slot (handle = 0, never transmitted on wire) for `runtime.rs`
    // positional write `pc.properties[3] = PropValue::Str(player_name)`.
    b.add_with_handle(0, "LocalPlayerName", 0, PropType::Str, LifetimeCondition::OwnerOnly, None);
    append_remaining_stock_handles(
        &mut b,
        &SHOOTER_PLAYER_CONTROLLER,
        &[
            stock_handles::ACTOR_ROLE,
            stock_handles::ACTOR_REMOTE_ROLE,
            stock_handles::PC_PAWN,
        ],
    );
    let layout = b.build();

    let mut cache = SHOOTER_PLAYER_CONTROLLER.build_class_net_cache();
    cache.add_alias_or_rpc(
        "ServerChatMessage",
        stock_rpc_indices::SERVER_SEND_CHAT_MESSAGE,
        RpcFunctionDef {
            name: "ServerChatMessage".into(),
            flags: func_flags::NET | func_flags::NET_SERVER | func_flags::NET_RELIABLE,
            params: vec![("Message".into(), PropType::Str)],
        },
    );
    cache.add_alias_or_rpc(
        "ServerRequestRespawn",
        stock_rpc_indices::SERVER_REQUEST_RESPAWN_AT_POINT,
        RpcFunctionDef {
            name: "ServerRequestRespawn".into(),
            flags: func_flags::NET | func_flags::NET_SERVER | func_flags::NET_RELIABLE,
            params: vec![],
        },
    );
    (layout, cache)
}

/// Saved dinosaurs all spawn against this table, even when the species
/// declares additional fields. The offline audit checks those differences.
pub const DINO_NETWORK_CLASS: &str = "Dino_Character_BP_C";

/// Match a full class path or the CDO of that same package. Mod packages
/// may reuse a stock short name with an entirely different wire layout.
pub fn dino_rpc_table(path: &str) -> Option<&'static str> {
    let (package, name) = path.rsplit_once('.')?;
    let name = name.strip_prefix("Default__").unwrap_or(name);
    ark_server_net::dino_rpc_ranges::DINO_RPC_RANGES.iter().find_map(|&(key, _, _)| {
        let (pkg, class) = key.rsplit_once('.')?;
        (class.eq_ignore_ascii_case(name) && pkg.eq_ignore_ascii_case(package)).then_some(key)
    })
}

pub fn weapon_network_class(package: &str, class: &str) -> &'static str {
    if let Some(stem) = package.strip_prefix("/Game/PrimalEarth/CoreBlueprints/Weapons/")
        && class.strip_suffix("_C").is_some_and(|name| name.eq_ignore_ascii_case(stem))
        && let Some(native) = ark_server_net::stock_projectile_class(class)
    {
        return native;
    }
    "ShooterWeapon"
}

/// Builds `Dino_Character_BP_C` backed by all 165 verified stock v361.7 `APrimalDinoCharacter` handles.
pub fn build_dino_net_class() -> (RepLayout, ClassNetCache) {
    let mut b = RepLayout::builder(DINO_NETWORK_CLASS);
    b.add_with_handle(
        stock_handles::ACTOR_ROLE,
        "Role",
        0,
        PropType::Enum { max_value: 5 },
        LifetimeCondition::None,
        None,
    );
    b.add_with_handle(
        stock_handles::ACTOR_REMOTE_ROLE,
        "RemoteRole",
        0,
        PropType::Enum { max_value: 5 },
        LifetimeCondition::None,
        None,
    );
    b.add_with_handle(
        stock_handles::ACTOR_REPLICATED_MOVEMENT,
        "ReplicatedMovement",
        0,
        PropType::RepMovement,
        LifetimeCondition::SimulatedOrPhysics,
        None,
    );
    b.add_with_handle(
        stock_handles::CHAR_REPLICATED_CURRENT_HEALTH,
        "ReplicatedCurrentHealth",
        0,
        PropType::Float,
        LifetimeCondition::None,
        None,
    );
    b.add_with_handle(
        stock_handles::ACTOR_TARGETING_TEAM,
        "TargetingTeam",
        0,
        PropType::Int32,
        LifetimeCondition::None,
        None,
    );
    append_remaining_stock_handles(
        &mut b,
        &PRIMAL_DINO_CHARACTER,
        &[
            stock_handles::ACTOR_ROLE,
            stock_handles::ACTOR_REMOTE_ROLE,
            stock_handles::ACTOR_REPLICATED_MOVEMENT,
            stock_handles::CHAR_REPLICATED_CURRENT_HEALTH,
            stock_handles::ACTOR_TARGETING_TEAM,
        ],
    );
    let layout = b.build();
    let mut cache = PRIMAL_DINO_CHARACTER.build_class_net_cache();
    cache.class_name = "Dino_Character_BP_C".to_string();
    (layout, cache)
}

/// Builds `APrimalStructure` backed by all 45 verified stock v361.7 handles.
pub fn build_structure_net_class() -> (RepLayout, ClassNetCache) {
    let mut b = RepLayout::builder("PrimalStructure");
    b.add_with_handle(
        stock_handles::ACTOR_ROLE,
        "Role",
        0,
        PropType::Enum { max_value: 5 },
        LifetimeCondition::None,
        None,
    );
    b.add_with_handle(
        stock_handles::ACTOR_REMOTE_ROLE,
        "RemoteRole",
        0,
        PropType::Enum { max_value: 5 },
        LifetimeCondition::None,
        None,
    );
    b.add_with_handle(
        stock_handles::STRUCT_REPLICATED_HEALTH,
        "ReplicatedHealth",
        0,
        PropType::Float,
        LifetimeCondition::None,
        None,
    );
    b.add_with_handle(
        stock_handles::ACTOR_TARGETING_TEAM,
        "TargetingTeam",
        0,
        PropType::Int32,
        LifetimeCondition::None,
        None,
    );
    append_remaining_stock_handles(
        &mut b,
        &PRIMAL_STRUCTURE,
        &[
            stock_handles::ACTOR_ROLE,
            stock_handles::ACTOR_REMOTE_ROLE,
            stock_handles::STRUCT_REPLICATED_HEALTH,
            stock_handles::ACTOR_TARGETING_TEAM,
        ],
    );
    let layout = b.build();
    let cache = PRIMAL_STRUCTURE.build_class_net_cache();
    (layout, cache)
}

/// Builds `AShooterWeapon` backed by all 23 verified stock handles (the `AActor` prefix
/// 1..16 plus its own 7 replicated fields 17..23: `AssociatedItemNetInfo = 18`,
/// `MyPawn = 19`, `CurrentAmmo = 20`, `CurrentAmmoInClip = 21` (OwnerOnly), etc.).
pub fn build_shooter_weapon_net_class() -> (RepLayout, ClassNetCache) {
    (
        SHOOTER_WEAPON.build_rep_layout(),
        SHOOTER_WEAPON.build_class_net_cache(),
    )
}

/// Builds `AShooterGameState` backed by all 194 verified stock v361.7 handles (`NumPlayerConnected = 27`,
/// `DayNumber = 37`, `DayTime = 38`, `NetworkTime = 39`, etc.).
pub fn build_game_state_net_class() -> (RepLayout, ClassNetCache) {
    (
        SHOOTER_GAME_STATE.build_rep_layout(),
        SHOOTER_GAME_STATE.build_class_net_cache(),
    )
}

fn net_name_to_string(name: &NetName) -> String {
    match name {
        NetName::Hardcoded(idx) => format!("Hardcoded({idx})"),
        NetName::Dynamic { name, number } => {
            if *number > 0 {
                format!("{name}_{}", number - 1)
            } else {
                name.clone()
            }
        }
    }
}

/// Build exactly the network tables used at startup without binding sockets,
/// loading a map, or running a simulation. Used by the offline API audit.
pub fn register_core_net_tables(net: &mut ark_server_net::server::DedicatedNetServer) -> StockNetGuidRegistry {
    // 1. Register all 11 canonical stock v361.7 classes & static NetGUID outer chains.
    let stock_guids = net.register_stock_ark_classes();
    if !net.layouts.contains_key("InstancedFoliageActor") {
        net.layouts.insert(
            "InstancedFoliageActor".to_string(),
            RepLayout::builder("InstancedFoliageActor").build(),
        );
    }

    // 2. Override the 5 legacy/runtime-indexed classes with stock-handle-backed layouts preserving
    //    `runtime.rs` / `smoke_client.rs` positional slot compatibility.
    let (pawn_layout, pawn_cache) = build_player_pawn_net_class();
    let (pc_layout, pc_cache) = build_player_controller_net_class();
    let (dino_layout, dino_cache) = build_dino_net_class();
    let (struct_layout, struct_cache) = build_structure_net_class();
    let (gs_layout, gs_cache) = build_game_state_net_class();
    let (weapon_layout, weapon_cache) = build_shooter_weapon_net_class();

    net.register_class(pawn_layout, pawn_cache);
    net.register_class(pc_layout, pc_cache);
    net.register_class(dino_layout, dino_cache);
    net.register_class(struct_layout, struct_cache);
    net.register_class(gs_layout, gs_cache);
    // Projectile weapons add five functions but no replicated properties.
    // Keep the original property handles alongside the derived RPC cache.
    let mut projectile_layout = weapon_layout.clone();
    projectile_layout.class_name = "ShooterWeapon_Projectile".into();
    net.layouts.insert(projectile_layout.class_name.clone(), projectile_layout);
    net.register_class(weapon_layout, weapon_cache);

    // 2b. Stage 88.46: mount every generated stock layout (38 classes, 591 RPCs).
    //     Existing manual caches keep precedence (exact-index conflicts skipped);
    //     missing entries are merged in, and classes without a manual cache get
    //     their full inherited gen cache registered for decode.
    for spec in ALL_GEN_CLASSES.iter().chain(EXTRA_GEN_CLASSES.iter()) {
        // Stage 151-A: mount the EXTRA generated layouts too (ShooterWeapon_*,
        // PrimalStructureTurret/Bed/Door, ...). Classes without a manual layout get an
        // empty RepLayout (their field handles are not in the PDB dump); the manual
        // `ShooterWeapon` / `PrimalStructure` / etc. layouts keep precedence.
        if !net.layouts.contains_key(spec.short_name) {
            net.layouts.insert(
                spec.short_name.to_string(),
                RepLayout::builder(spec.short_name).build(),
            );
        }
        let inherited = spec.build_inherited_class_net_cache();
        if let Some(existing) = net.net_caches.get_mut(spec.short_name) {
            for def in &inherited.functions {
                if let Some(idx) = inherited.index_of(&def.name)
                    && existing.index_of(&def.name).is_none()
                    && existing.get_by_index(idx).is_none()
                {
                    existing.add_alias_or_rpc(def.name.clone(), idx, def.clone());
                }
            }
        } else {
            net
                .net_caches
                .insert(spec.short_name.to_string(), inherited);
        }
    }

    ark_server_net::inherited_rpc::register(&mut net.net_caches);
    // Keep unverified Blueprint-only slots empty. Reuse proven inherited
    // signatures with the correct per-class bound for both send and receive.
    for &(key, base, end) in ark_server_net::dino_rpc_ranges::DINO_RPC_RANGES {
        let parent = &net.net_caches[DINO_NETWORK_CLASS];
        let mut entries: Vec<_> = parent.functions.iter()
            .map(|f| (parent.index_of(&f.name).expect("registered dino RPC"), f.clone()))
            .collect();
        for &(leaf, index, owner, name) in ark_server_net::dino_rpc_ranges::DINO_RPC_FIELDS {
            if leaf == key && let Some(def) = ark_server_net::cooked_rpc_signatures::definition(owner, name) {
                assert!(index >= parent.max_field_index() && index < end && parent.index_of(name).is_none());
                entries.push((index, def));
            }
        }
        net.net_caches.insert(key.into(), ClassNetCache::with_stock_indices(key, base, end, entries));
    }
    stock_guids
}

fn register_core_ark_net_classes(
    udp: &mut UdpGameServer,
    rpc_queue: Arc<Mutex<VecDeque<PendingRpc>>>,
    client_rpc_state: Arc<Mutex<ClientRpcStateMap>>,
) -> StockNetGuidRegistry {
    let stock_guids = register_core_net_tables(&mut udp.net);
    for &(leaf, index, _, name) in ark_server_net::dino_rpc_ranges::DINO_RPC_FIELDS {
        if udp.net.net_caches[leaf].get_by_index(index).is_some_and(|f| f.direction() == RpcDirection::Server) {
            let q = Arc::clone(&rpc_queue);
            udp.net.rpc_router.register(leaf, name, move |ctx, args| {
                q.lock().unwrap().push_back(PendingRpc::MountedBlueprint {
                    connection_id: ctx.connection_id, actor_guid: ctx.actor_guid, rpc_name: name, args: args.to_vec(),
                });
                Ok(())
            });
        }
    }

    // 2c. Generic live routes for EVERY generated server RPC (own class table; inherited
    //     native RPCs resolve through `RpcRouter`'s super-class fallback, so dedicated
    //     typed handlers registered below on the parent class still win for subclasses).
    for spec in ALL_GEN_CLASSES.iter().chain(EXTRA_GEN_CLASSES.iter()) {
        for rpc in spec.rpcs {
            if gen_rpc_direction(rpc) != RpcDirection::Server {
                continue;
            }
            let q = Arc::clone(&rpc_queue);
            let st = Arc::clone(&client_rpc_state);
            let class_name = spec.short_name.to_string();
            let rpc_name = rpc.name.to_string();
            udp.net.rpc_router.register(
                spec.short_name,
                rpc.name,
                move |ctx, args| {
                    {
                        let mut map = st.lock().unwrap();
                        *map.entry(ctx.connection_id)
                            .or_default()
                            .stock_rpc_counts
                            .entry(rpc_name.clone())
                            .or_default() += 1;
                    }
                    q.lock().unwrap().push_back(PendingRpc::StockServerRpc {
                        connection_id: ctx.connection_id,
                        class_name: class_name.clone(),
                        rpc_name: rpc_name.clone(),
                        args: args.to_vec(),
                    });
                    Ok(())
                },
            );
        }
    }
    // `ServerExec` alias (idx 116 = `ServerCheat`) on the controller surface.
    {
        let q = Arc::clone(&rpc_queue);
        let st = Arc::clone(&client_rpc_state);
        udp.net
            .rpc_router
            .register("ShooterPlayerController", "ServerExec", move |ctx, args| {
                if let Some(PropValue::Str(cmd)) = args.first() {
                    st.lock()
                        .unwrap()
                        .entry(ctx.connection_id)
                        .or_default()
                        .exec_commands
                        .push(cmd.clone());
                }
                q.lock().unwrap().push_back(PendingRpc::StockServerRpc {
                    connection_id: ctx.connection_id,
                    class_name: "ShooterPlayerController".to_string(),
                    rpc_name: "ServerExec".to_string(),
                    args: args.to_vec(),
                });
                Ok(())
            });
    }

    // 3. Wire inbound stock movement RPCs on `UCharacterMovementComponent`
    //    (`ServerMove = 8`, `ServerMoveDual = 9`, `ServerMoveOld = 12`).
    movement::register(udp, &rpc_queue, &client_rpc_state);

    // Stock rotation variants on `UCharacterMovementComponent` (raw-stock-netlayout
    // 851-865 flags, 8943-9028 params): DualOnlyRotation=10, DualWithRotation=11,
    // OldWithRotation=13, OnlyRotation=14, WithRotation=15. No `ServerMoveNoBase` in ASE.
    {
        let q = Arc::clone(&rpc_queue);
        let st = Arc::clone(&client_rpc_state);
        udp.net.rpc_router.register(
            "CharacterMovementComponent",
            "ServerMoveDualOnlyRotation",
            move |ctx, args| {
                if args.len() < 5 {
                    return Err(format!(
                        "stock ServerMoveDualOnlyRotation expected 5 args, got {}",
                        args.len()
                    ));
                }
                // Stock params: (TimeStamp0, View0, TimeStamp, ClientRoll, View);
                // the Implementation is OnlyRotation(old) + OnlyRotation(new)
                // with the shared roll (0x1424da8d0).
                let time_stamp0 = match args[0] { PropValue::Float(v) => v, _ => 0.0 };
                let view0 = match args[1] { PropValue::UInt32(v) => v, _ => 0 };
                let timestamp = match args[2] { PropValue::Float(v) => v, _ => 0.0 };
                let client_roll = match args[3] { PropValue::Byte(b) => b, _ => 0 };
                let view = match args[4] { PropValue::UInt32(v) => v, _ => 0 };
                {
                    let mut map = st.lock().unwrap();
                    let entry = map.entry(ctx.connection_id).or_default();
                    entry.server_move_dual_only_rotation_count += 1;
                    entry.last_client_roll = client_roll;
                    entry.last_view = view;
                    entry.camera_pitch_and_yaw = view as i32;
                }
                let mut queue = q.lock().unwrap();
                queue.push_back(PendingRpc::ServerMoveOnlyRotation {
                    connection_id: ctx.connection_id,
                    actor_guid: ctx.actor_guid,
                    timestamp: time_stamp0,
                    client_roll,
                    view: view0,
                });
                queue.push_back(PendingRpc::ServerMoveOnlyRotation {
                    connection_id: ctx.connection_id,
                    actor_guid: ctx.actor_guid,
                    timestamp,
                    client_roll,
                    view,
                });
                Ok(())
            },
        );
    }

    {
        let q = Arc::clone(&rpc_queue);
        let st = Arc::clone(&client_rpc_state);
        udp.net.rpc_router.register(
            "CharacterMovementComponent",
            "ServerMoveOnlyRotation",
            move |ctx, args| {
                if args.len() < 3 {
                    return Err(format!(
                        "stock ServerMoveOnlyRotation expected 3 args, got {}",
                        args.len()
                    ));
                }
                let timestamp = match args[0] { PropValue::Float(v) => v, _ => 0.0 };
                let client_roll = match args[1] { PropValue::Byte(b) => b, _ => 0 };
                let view = match args[2] { PropValue::UInt32(v) => v, _ => 0 };
                {
                    let mut map = st.lock().unwrap();
                    let entry = map.entry(ctx.connection_id).or_default();
                    entry.server_move_only_rotation_count += 1;
                    entry.last_client_roll = client_roll;
                    entry.last_view = view;
                    entry.camera_pitch_and_yaw = view as i32;
                }
                q.lock().unwrap().push_back(PendingRpc::ServerMoveOnlyRotation {
                    connection_id: ctx.connection_id,
                    actor_guid: ctx.actor_guid,
                    timestamp,
                    client_roll,
                    view,
                });
                Ok(())
            },
        );
    }

    // 4. Wire inbound stock `AShooterPlayerController` RPCs:
    //    `ServerAcknowledgePossession (89)`, `ServerNotifyLoadedWorld (94)`,
    //    `ServerShortTimeout (101)`, `ServerUpdateCamera (104)`, `ServerCheat (116)`,
    //    `ServerProcessNetExecCommand (96)`, `ServerSendChatMessage (333)`,
    //    `ServerRequestRespawnAtPoint (321)`.
    {
        let st = Arc::clone(&client_rpc_state);
        let q = Arc::clone(&rpc_queue);
        udp.net.rpc_router.register(
            "ShooterPlayerController",
            "ServerAcknowledgePossession",
            move |ctx, args| {
                let pawn = match args.first() {
                    Some(PropValue::Object(g)) => *g,
                    _ => NetworkGuid::INVALID,
                };
                st.lock()
                    .unwrap()
                    .entry(ctx.connection_id)
                    .or_default()
                    .acknowledged_pawn = Some(pawn);
                q.lock().unwrap().push_back(PendingRpc::ServerNotifyLoadedWorld {
                    connection_id: ctx.connection_id,
                    world_package: String::new(),
                });
                Ok(())
            },
        );
    }

    {
        let st = Arc::clone(&client_rpc_state);
        udp.net.rpc_router.register(
            "ShooterPlayerController",
            "ServerUpdateCamera",
            move |ctx, args| {
                let cam_loc = match args.first() {
                    Some(PropValue::Vector(v)) => *v,
                    _ => NetVec3::ZERO,
                };
                let pitch_yaw = match args.get(1) {
                    Some(PropValue::Int32(v)) => *v,
                    _ => 0,
                };
                let mut map = st.lock().unwrap();
                let entry = map.entry(ctx.connection_id).or_default();
                entry.camera_location = Some(cam_loc);
                entry.camera_pitch_and_yaw = pitch_yaw;
                Ok(())
            },
        );
    }

    {
        let st = Arc::clone(&client_rpc_state);
        let q = Arc::clone(&rpc_queue);
        udp.net.rpc_router.register(
            "ShooterPlayerController",
            "ServerNotifyLoadedWorld",
            move |ctx, args| {
                let world_name = match args.first() {
                    Some(PropValue::Name(n)) => net_name_to_string(n),
                    _ => String::new(),
                };
                st.lock()
                    .unwrap()
                    .entry(ctx.connection_id)
                    .or_default()
                    .loaded_world_package = Some(world_name.clone());
                q.lock().unwrap().push_back(PendingRpc::ServerNotifyLoadedWorld {
                    connection_id: ctx.connection_id,
                    world_package: world_name,
                });
                Ok(())
            },
        );
    }

    {
        let st = Arc::clone(&client_rpc_state);
        udp.net.rpc_router.register(
            "ShooterPlayerController",
            "ServerShortTimeout",
            move |ctx, _args| {
                st.lock()
                    .unwrap()
                    .entry(ctx.connection_id)
                    .or_default()
                    .short_timeouts += 1;
                Ok(())
            },
        );
    }

    {
        // Stock `APlayerController::ServerReceivedPlayerControllerAck_Implementation`
        // (decompile `APlayerController.c`): the whole function is
        // `bAcknowledgedClientReceivedActor = 1;` — no RPCs, no reload.
        // The flag (synced into the net client's Viewer) is what makes
        // world actors relevant to this connection in stock
        // `IsNetRelevantFor`; the former synthetic
        // `ServerNotifyLoadedWorld` push on ack is gone.
        let st = Arc::clone(&client_rpc_state);
        udp.net.rpc_router.register(
            "ShooterPlayerController",
            "ServerReceivedPlayerControllerAck",
            move |ctx, _args| {
                let mut binding = st.lock().unwrap();
                let entry = binding.entry(ctx.connection_id).or_default();
                entry.client_received_actor_ack = true;
                entry.client_received_actor_ack_count += 1;
                Ok(())
            },
        );
    }

    // Stock `APrimalCharacter::ServerSetRunning` (0x1404f3620) lands on
    // the possessed pawn — the ridden dino while mounted — so register
    // on the shared `PrimalCharacter` chain head as well as
    // `ShooterCharacter` (router walks superclasses).
    for running_class in ["ShooterCharacter", "PrimalCharacter", "PrimalDinoCharacter", "Dino_Character_BP_C"] {
        let q = Arc::clone(&rpc_queue);
        udp.net
            .rpc_router
            .register(running_class, "ServerSetRunning", move |ctx, args| {
                let [PropValue::Bool(running)] = args else {
                    return Err("invalid ServerSetRunning input".into());
                };
                q.lock().unwrap().push_back(PendingRpc::ServerSetRunning {
                    connection_id: ctx.connection_id,
                    actor_guid: ctx.actor_guid,
                    running: *running,
                });
                Ok(())
            });
    }
    // Stage 153 Track 3: the former empty-closure noop routes for the ported
    // weapon/structure contract families are gone; their RPCs fall through the
    // generated class routes to `PendingRpc::StockServerRpc` -> exact-name
    // contract handlers (`handle_combat_family_rpc` / `handle_structure_family_rpc`).

    {
        let st = Arc::clone(&client_rpc_state);
        let q = Arc::clone(&rpc_queue);
        udp.net.rpc_router.register(
            "ShooterPlayerController",
            "ServerCheat",
            move |ctx, args| {
                if let Some(PropValue::Str(cmd)) = args.first() {
                    st.lock()
                        .unwrap()
                        .entry(ctx.connection_id)
                        .or_default()
                        .exec_commands
                        .push(cmd.clone());
                    let trimmed = cmd.trim();
                    let lower = trimmed.to_ascii_lowercase();
                    let chat_body = lower
                        .strip_prefix("serverchat ")
                        .or_else(|| lower.strip_prefix("broadcast "))
                        .or_else(|| lower.strip_prefix("say "))
                        .map(|rest| trimmed[trimmed.len() - rest.len()..].trim().to_string());
                    if let Some(msg) = chat_body
                        && !msg.is_empty()
                    {
                        q.lock().unwrap().push_back(PendingRpc::ServerChat {
                            connection_id: ctx.connection_id,
                            message: msg,
                            send_mode: 0,
                        });
                    } else if !trimmed.is_empty() {
                        q.lock().unwrap().push_back(PendingRpc::ServerCheatCommand {
                            connection_id: ctx.connection_id,
                            command: trimmed.to_string(),
                        });
                    }
                }
                Ok(())
            },
        );
    }

    {
        let st = Arc::clone(&client_rpc_state);
        let q = Arc::clone(&rpc_queue);
        udp.net.rpc_router.register(
            "ShooterPlayerController",
            "ServerGlobalCommand",
            move |ctx, args| {
                if let Some(PropValue::Str(cmd)) = args.first() {
                    st.lock()
                        .unwrap()
                        .entry(ctx.connection_id)
                        .or_default()
                        .exec_commands
                        .push(cmd.clone());
                    let trimmed = cmd.trim();
                    if !trimmed.is_empty() {
                        q.lock().unwrap().push_back(PendingRpc::ServerCheatCommand {
                            connection_id: ctx.connection_id,
                            command: trimmed.to_string(),
                        });
                    }
                }
                Ok(())
            },
        );
    }

    {
        let st = Arc::clone(&client_rpc_state);
        let q = Arc::clone(&rpc_queue);
        udp.net.rpc_router.register(
            "ShooterPlayerController",
            "ServerProcessNetExecCommand",
            move |ctx, args| {
                if let Some(PropValue::Name(cmd)) = args.get(1) {
                    st.lock()
                        .unwrap()
                        .entry(ctx.connection_id)
                        .or_default()
                        .exec_commands
                        .push(net_name_to_string(cmd));
                }
                // Stage 88.46: also route into `BpRpcBridge` (S+ pull/teleporter/
                // mod UI `BPServerHandleNetExecCommand`) via the generic arm.
                q.lock().unwrap().push_back(PendingRpc::StockServerRpc {
                    connection_id: ctx.connection_id,
                    class_name: "ShooterPlayerController".to_string(),
                    rpc_name: "ServerProcessNetExecCommand".to_string(),
                    args: args.to_vec(),
                });
                Ok(())
            },
        );
    }

    {
        let q = Arc::clone(&rpc_queue);
        udp.net.rpc_router.register(
            "ShooterPlayerController",
            "ServerSendChatMessage",
            move |ctx, args| {
                let msg = match args.first() {
                    Some(PropValue::Str(s)) => s.clone(),
                    _ => String::new(),
                };
                let send_mode = match args.get(1) {
                    Some(PropValue::Byte(b)) => *b,
                    _ => 0,
                };
                q.lock().unwrap().push_back(PendingRpc::ServerChat {
                    connection_id: ctx.connection_id,
                    message: msg,
                    send_mode,
                });
                Ok(())
            },
        );
    }

    {
        let st = Arc::clone(&client_rpc_state);
        let q = Arc::clone(&rpc_queue);
        udp.net.rpc_router.register(
            "ShooterPlayerController",
            "ServerReadMessageOFTheDay",
            move |ctx, args| {
                st.lock()
                    .unwrap()
                    .entry(ctx.connection_id)
                    .or_default()
                    .read_motd_count += 1;
                // Stage 88.56: also enter the live dispatch so the client
                // gets the real MOTD payload back (was counter-only).
                q.lock().unwrap().push_back(PendingRpc::StockServerRpc {
                    connection_id: ctx.connection_id,
                    class_name: "ShooterPlayerController".to_string(),
                    rpc_name: "ServerReadMessageOFTheDay".to_string(),
                    args: args.to_vec(),
                });
                Ok(())
            },
        );
    }

    {
        let q = Arc::clone(&rpc_queue);
        let st = Arc::clone(&client_rpc_state);
        udp.net.rpc_router.register(
            "ShooterPlayerController",
            "ServerRequestActorItems",
            move |ctx, args| {
                let inventory_guid = match args.first() {
                    Some(PropValue::Object(g)) => *g,
                    _ => NetworkGuid::INVALID,
                };
                let inventory_items = matches!(args.get(1), Some(PropValue::Bool(true)));
                let is_first_spawn = matches!(args.get(2), Some(PropValue::Bool(true)));
                st.lock()
                    .unwrap()
                    .entry(ctx.connection_id)
                    .or_default()
                    .request_actor_items_count += 1;
                q.lock().unwrap().push_back(PendingRpc::ServerRequestActorItems {
                    connection_id: ctx.connection_id,
                    inventory_guid,
                    inventory_items,
                    is_first_spawn,
                });
                Ok(())
            },
        );
    }

    {
        let q = Arc::clone(&rpc_queue);
        let st = Arc::clone(&client_rpc_state);
        udp.net.rpc_router.register(
            "ShooterPlayerController",
            "ServerEquipPawnItem",
            move |ctx, args| {
                let (item_id1, item_id2) = match args.first() {
                    Some(PropValue::Struct(fields)) => (
                        match fields.first() { Some(PropValue::UInt32(v)) => *v, _ => 0 },
                        match fields.get(1) { Some(PropValue::UInt32(v)) => *v, _ => 0 },
                    ),
                    _ => (0, 0),
                };
                st.lock()
                    .unwrap()
                    .entry(ctx.connection_id)
                    .or_default()
                    .equip_item_count += 1;
                q.lock().unwrap().push_back(PendingRpc::ServerEquipPawnItem {
                    connection_id: ctx.connection_id,
                    item_id1,
                    item_id2,
                });
                Ok(())
            },
        );
    }

    {
        let q = Arc::clone(&rpc_queue);
        let st = Arc::clone(&client_rpc_state);
        udp.net.rpc_router.register(
            "ShooterPlayerController",
            "ServerCraftItem",
            move |ctx, args| {
                let inventory_guid = match args.first() {
                    Some(PropValue::Object(g)) => *g,
                    _ => NetworkGuid::INVALID,
                };
                let (item_id1, item_id2) = match args.get(1) {
                    Some(PropValue::Struct(fields)) => (
                        match fields.first() { Some(PropValue::UInt32(v)) => *v, _ => 0 },
                        match fields.get(1) { Some(PropValue::UInt32(v)) => *v, _ => 0 },
                    ),
                    _ => (0, 0),
                };
                st.lock()
                    .unwrap()
                    .entry(ctx.connection_id)
                    .or_default()
                    .craft_item_count += 1;
                q.lock().unwrap().push_back(PendingRpc::ServerCraftItem {
                    connection_id: ctx.connection_id,
                    inventory_guid,
                    item_id1,
                    item_id2,
                });
                Ok(())
            },
        );
    }

    {
        let q = Arc::clone(&rpc_queue);
        let st = Arc::clone(&client_rpc_state);
        udp.net.rpc_router.register(
            "ShooterPlayerController",
            "ServerRequestLevelUp",
            move |ctx, args| {
                let status_comp_guid = match args.first() {
                    Some(PropValue::Object(g)) => *g,
                    _ => NetworkGuid::INVALID,
                };
                let stat_index = match args.get(1) {
                    Some(PropValue::Byte(b)) => *b,
                    _ => 0,
                };
                st.lock()
                    .unwrap()
                    .entry(ctx.connection_id)
                    .or_default()
                    .level_up_count += 1;
                q.lock().unwrap().push_back(PendingRpc::ServerRequestLevelUp {
                    connection_id: ctx.connection_id,
                    status_comp_guid,
                    stat_index,
                });
                Ok(())
            },
        );
    }

    {
        let q = Arc::clone(&rpc_queue);
        let st = Arc::clone(&client_rpc_state);
        udp.net.rpc_router.register(
            "ShooterPlayerController",
            "ServerMultiUse",
            move |ctx, args| {
                let target_guid = match args.first() {
                    Some(PropValue::Object(g)) => *g,
                    _ => NetworkGuid::INVALID,
                };
                let use_index = match args.get(1) {
                    Some(PropValue::Int32(v)) => *v,
                    _ => 0,
                };
                st.lock()
                    .unwrap()
                    .entry(ctx.connection_id)
                    .or_default()
                    .multi_use_count += 1;
                q.lock().unwrap().push_back(PendingRpc::ServerMultiUse {
                    connection_id: ctx.connection_id,
                    target_guid,
                    use_index,
                });
                Ok(())
            },
        );
    }

    {
        let q = Arc::clone(&rpc_queue);
        let st = Arc::clone(&client_rpc_state);
        udp.net.rpc_router.register(
            "ShooterPlayerState",
            "ServerRequestApplyEngramPoints",
            move |ctx, args| {
                let engram_class_guid = match args.first() {
                    Some(PropValue::Object(g)) => *g,
                    _ => NetworkGuid::INVALID,
                };
                st.lock()
                    .unwrap()
                    .entry(ctx.connection_id)
                    .or_default()
                    .unlock_engram_count += 1;
                q.lock().unwrap().push_back(PendingRpc::ServerRequestApplyEngramPoints {
                    connection_id: ctx.connection_id,
                    engram_class_guid,
                });
                Ok(())
            },
        );
    }

    {
        let q = Arc::clone(&rpc_queue);
        let st = Arc::clone(&client_rpc_state);
        udp.net.rpc_router.register(
            "ShooterPlayerController",
            "ServerRequestInventoryUseItem",
            move |ctx, args| {
                let inventory_guid = match args.first() {
                    Some(PropValue::Object(g)) => *g,
                    _ => NetworkGuid::INVALID,
                };
                let (item_id1, item_id2) = match args.get(1) {
                    Some(PropValue::Struct(fields)) => (
                        match fields.first() { Some(PropValue::UInt32(v)) => *v, _ => 0 },
                        match fields.get(1) { Some(PropValue::UInt32(v)) => *v, _ => 0 },
                    ),
                    _ => (0, 0),
                };
                st.lock()
                    .unwrap()
                    .entry(ctx.connection_id)
                    .or_default()
                    .use_item_count += 1;
                q.lock().unwrap().push_back(PendingRpc::ServerRequestInventoryUseItem {
                    connection_id: ctx.connection_id,
                    inventory_guid,
                    item_id1,
                    item_id2,
                });
                Ok(())
            },
        );
    }

    {
        let q = Arc::clone(&rpc_queue);
        let st = Arc::clone(&client_rpc_state);
        udp.net.rpc_router.register(
            "ShooterPlayerController",
            "ServerRequestPlaceStructure",
            move |ctx, args| {
                let structure_index = match args.first() {
                    Some(PropValue::Int32(v)) => *v,
                    _ => 0,
                };
                let build_location = match args.get(1) {
                    Some(PropValue::Vector(v)) => [v.x, v.y, v.z],
                    _ => [0.0; 3],
                };
                let build_rotation = match args.get(2) {
                    Some(PropValue::Rotator(r)) => [r.pitch, r.yaw, r.roll],
                    _ => [0.0; 3],
                };
                let (item_id1, item_id2) = match args.get(8) {
                    Some(PropValue::Struct(fields)) => (
                        match fields.first() { Some(PropValue::UInt32(v)) => *v, _ => 0 },
                        match fields.get(1) { Some(PropValue::UInt32(v)) => *v, _ => 0 },
                    ),
                    _ => (0, 0),
                };
                let snapped = matches!(args.get(9), Some(PropValue::Bool(true)));
                st.lock()
                    .unwrap()
                    .entry(ctx.connection_id)
                    .or_default()
                    .place_structure_count += 1;
                q.lock().unwrap().push_back(PendingRpc::ServerRequestPlaceStructure {
                    connection_id: ctx.connection_id,
                    structure_index,
                    build_location,
                    build_rotation,
                    item_id1,
                    item_id2,
                    snapped,
                });
                Ok(())
            },
        );
    }

    for (rpc_name, alt_fire) in [
        ("ServerStartWeaponFire", false),
        ("ServerStartWeaponAltFire", true),
    ] {
        let q = Arc::clone(&rpc_queue);
        let st = Arc::clone(&client_rpc_state);
        udp.net.rpc_router.register(
            "ShooterPlayerController",
            rpc_name,
            move |ctx, args| {
                let weapon_guid = match args.first() {
                    Some(PropValue::Object(g)) => *g,
                    _ => NetworkGuid::INVALID,
                };
                st.lock()
                    .unwrap()
                    .entry(ctx.connection_id)
                    .or_default()
                    .weapon_fire_count += 1;
                q.lock().unwrap().push_back(PendingRpc::ServerStartWeaponFire {
                    connection_id: ctx.connection_id,
                    weapon_guid,
                    alt_fire,
                });
                Ok(())
            },
        );
    }

    // Stage 150-A: `ShooterWeapon` actor fire/stop/reload RPCs (PDB
    // `RPCS_SHOOTERWEAPON`) typed-routed to `runtime.rs` `weapon_fire_route` —
    // melee harvest for fists/tools, `CombatRpcDispatcher` for ranged weapons.
    // (`ServerNotifyHit` does not exist in the PDB layouts; the hitscan notify
    // analogue `ShooterWeapon_Instant::ServerNotifyShot` rides the same route.)
    for (rpc_name, alt_fire) in [("ServerStartFire", false), ("ServerStartAltFire", true)] {
        let q = Arc::clone(&rpc_queue);
        let st = Arc::clone(&client_rpc_state);
        udp.net.rpc_router.register(
            "ShooterWeapon",
            rpc_name,
            move |ctx, args| {
                let weapon_guid = if ctx.actor_guid != NetworkGuid::INVALID {
                    ctx.actor_guid
                } else {
                    match args.first() {
                        Some(PropValue::Object(g)) => *g,
                        _ => NetworkGuid::INVALID,
                    }
                };
                st.lock()
                    .unwrap()
                    .entry(ctx.connection_id)
                    .or_default()
                    .weapon_fire_count += 1;
                q.lock().unwrap().push_back(PendingRpc::WeaponFire {
                    connection_id: ctx.connection_id,
                    weapon_guid,
                    alt_fire,
                });
                Ok(())
            },
        );
    }
    for (rpc_name, alt_fire) in [("ServerStopFire", false), ("ServerStopAltFire", true)] {
        let q = Arc::clone(&rpc_queue);
        let st = Arc::clone(&client_rpc_state);
        udp.net.rpc_router.register(
            "ShooterWeapon",
            rpc_name,
            move |ctx, args| {
                let weapon_guid = if ctx.actor_guid != NetworkGuid::INVALID {
                    ctx.actor_guid
                } else {
                    match args.first() {
                        Some(PropValue::Object(g)) => *g,
                        _ => NetworkGuid::INVALID,
                    }
                };
                st.lock()
                    .unwrap()
                    .entry(ctx.connection_id)
                    .or_default()
                    .weapon_fire_count += 1;
                q.lock().unwrap().push_back(PendingRpc::WeaponStopFire {
                    connection_id: ctx.connection_id,
                    weapon_guid,
                    alt_fire,
                });
                Ok(())
            },
        );
    }
    // Literal secondary-action / reload / notify registrations (Stage 150-A):
    // written out per name so each typed route is individually auditable.
    {
        let q = Arc::clone(&rpc_queue);
        let st = Arc::clone(&client_rpc_state);
        udp.net.rpc_router.register(
            "ShooterWeapon",
            "ServerStartSecondaryAction",
            move |ctx, args| {
                let weapon_guid = if ctx.actor_guid != NetworkGuid::INVALID {
                    ctx.actor_guid
                } else {
                    match args.first() {
                        Some(PropValue::Object(g)) => *g,
                        _ => NetworkGuid::INVALID,
                    }
                };
                st.lock()
                    .unwrap()
                    .entry(ctx.connection_id)
                    .or_default()
                    .weapon_fire_count += 1;
                // Stock: ServerStartSecondaryAction_Implementation -> StartSecondaryAction()
                // (virtual on the weapon actor), never alt-fire. Dedicated route so
                // runtime applies stock semantics + issuer validation.
                q.lock().unwrap().push_back(PendingRpc::WeaponSecondaryAction {
                    connection_id: ctx.connection_id,
                    weapon_guid,
                });
                Ok(())
            },
        );
    }
    {
        let q = Arc::clone(&rpc_queue);
        let st = Arc::clone(&client_rpc_state);
        udp.net.rpc_router.register(
            "ShooterWeapon",
            "ServerStopSecondaryAction",
            move |ctx, args| {
                let weapon_guid = if ctx.actor_guid != NetworkGuid::INVALID {
                    ctx.actor_guid
                } else {
                    match args.first() {
                        Some(PropValue::Object(g)) => *g,
                        _ => NetworkGuid::INVALID,
                    }
                };
                st.lock()
                    .unwrap()
                    .entry(ctx.connection_id)
                    .or_default()
                    .weapon_fire_count += 1;
                // Stock: ServerStopSecondaryAction_Implementation -> StopSecondaryAction()
                // (base: event only). Must not release alt-fire like WeaponStopFire did.
                q.lock().unwrap().push_back(PendingRpc::WeaponSecondaryStop {
                    connection_id: ctx.connection_id,
                    weapon_guid,
                });
                Ok(())
            },
        );
    }
    {
        let q = Arc::clone(&rpc_queue);
        let st = Arc::clone(&client_rpc_state);
        udp.net.rpc_router.register(
            "ShooterWeapon",
            "ServerStartReload",
            move |ctx, args| {
                let weapon_guid = if ctx.actor_guid != NetworkGuid::INVALID {
                    ctx.actor_guid
                } else {
                    match args.first() {
                        Some(PropValue::Object(g)) => *g,
                        _ => NetworkGuid::INVALID,
                    }
                };
                st.lock()
                    .unwrap()
                    .entry(ctx.connection_id)
                    .or_default()
                    .weapon_fire_count += 1;
                q.lock().unwrap().push_back(PendingRpc::WeaponReload {
                    connection_id: ctx.connection_id,
                    weapon_guid,
                });
                Ok(())
            },
        );
    }
    {
        let q = Arc::clone(&rpc_queue);
        let st = Arc::clone(&client_rpc_state);
        udp.net.rpc_router.register(
            "ShooterWeapon_ChainSaw",
            "ServerReloadWeapon",
            move |ctx, args| {
                let weapon_guid = if ctx.actor_guid != NetworkGuid::INVALID {
                    ctx.actor_guid
                } else {
                    match args.first() {
                        Some(PropValue::Object(g)) => *g,
                        _ => NetworkGuid::INVALID,
                    }
                };
                st.lock()
                    .unwrap()
                    .entry(ctx.connection_id)
                    .or_default()
                    .weapon_fire_count += 1;
                q.lock().unwrap().push_back(PendingRpc::WeaponReload {
                    connection_id: ctx.connection_id,
                    weapon_guid,
                });
                Ok(())
            },
        );
    }
    {
        // Hitscan client-simulated shot reported to server: same authoritative
        // fire route as a primary trigger pull.
        let q = Arc::clone(&rpc_queue);
        let st = Arc::clone(&client_rpc_state);
        udp.net.rpc_router.register(
            "ShooterWeapon_Instant",
            "ServerNotifyShot",
            move |ctx, args| {
                let weapon_guid = if ctx.actor_guid != NetworkGuid::INVALID {
                    ctx.actor_guid
                } else {
                    match args.first() {
                        Some(PropValue::Object(g)) => *g,
                        _ => NetworkGuid::INVALID,
                    }
                };
                st.lock()
                    .unwrap()
                    .entry(ctx.connection_id)
                    .or_default()
                    .weapon_fire_count += 1;
                q.lock().unwrap().push_back(PendingRpc::WeaponFire {
                    connection_id: ctx.connection_id,
                    weapon_guid,
                    alt_fire: false,
                });
                Ok(())
            },
        );
    }

    {
        let q = Arc::clone(&rpc_queue);
        let st = Arc::clone(&client_rpc_state);
        udp.net.rpc_router.register(
            "PrimalInventoryComponent",
            "ServerAddItemToSlot",
            move |ctx, args| {
                let (item_id1, item_id2) = match args.first() {
                    Some(PropValue::Struct(fields)) => (
                        match fields.first() { Some(PropValue::UInt32(v)) => *v, _ => 0 },
                        match fields.get(1) { Some(PropValue::UInt32(v)) => *v, _ => 0 },
                    ),
                    _ => (0, 0),
                };
                let slot_index = match args.get(1) {
                    Some(PropValue::Int32(v)) => *v,
                    _ => -1,
                };
                st.lock()
                    .unwrap()
                    .entry(ctx.connection_id)
                    .or_default()
                    .slot_change_count += 1;
                q.lock().unwrap().push_back(PendingRpc::ServerAddItemToSlot {
                    connection_id: ctx.connection_id,
                    item_id1,
                    item_id2,
                    slot_index,
                });
                Ok(())
            },
        );
    }

    {
        let q = Arc::clone(&rpc_queue);
        let st = Arc::clone(&client_rpc_state);
        udp.net.rpc_router.register(
            "PrimalInventoryComponent",
            "ServerRemoveItemFromSlot",
            move |ctx, args| {
                let (item_id1, item_id2) = match args.first() {
                    Some(PropValue::Struct(fields)) => (
                        match fields.first() { Some(PropValue::UInt32(v)) => *v, _ => 0 },
                        match fields.get(1) { Some(PropValue::UInt32(v)) => *v, _ => 0 },
                    ),
                    _ => (0, 0),
                };
                st.lock()
                    .unwrap()
                    .entry(ctx.connection_id)
                    .or_default()
                    .slot_change_count += 1;
                q.lock().unwrap().push_back(PendingRpc::ServerRemoveItemFromSlot {
                    connection_id: ctx.connection_id,
                    item_id1,
                    item_id2,
                });
                Ok(())
            },
        );
    }

    // Stage 88.58: no dedicated `ServerRequestDinoOrderGroups` registration —
    // the counter-only handler here shadowed `LiveDispatchers`, which now
    // answers with real `ClientRefreshDinoOrderGroup` emits (generic gen
    // route above queues `StockServerRpc` -> `handle_stock_rpc`).

    {
        let q = Arc::clone(&rpc_queue);
        let st = Arc::clone(&client_rpc_state);
        udp.net.rpc_router.register(
            "ShooterPlayerState",
            "ServerRequestCreateNewTribe",
            move |ctx, args| {
                let tribe_name = match args.first() {
                    Some(PropValue::Str(s)) => s.clone(),
                    _ => String::new(),
                };
                st.lock()
                    .unwrap()
                    .entry(ctx.connection_id)
                    .or_default()
                    .create_tribe_count += 1;
                q.lock().unwrap().push_back(PendingRpc::ServerCreateNewTribe {
                    connection_id: ctx.connection_id,
                    tribe_name,
                });
                Ok(())
            },
        );
    }

    {
        let q = Arc::clone(&rpc_queue);
        let st = Arc::clone(&client_rpc_state);
        udp.net.rpc_router.register(
            "ShooterPlayerState",
            "ServerRequestLeaveTribe",
            move |ctx, _args| {
                st.lock()
                    .unwrap()
                    .entry(ctx.connection_id)
                    .or_default()
                    .leave_tribe_count += 1;
                q.lock().unwrap().push_back(PendingRpc::ServerLeaveTribe {
                    connection_id: ctx.connection_id,
                });
                Ok(())
            },
        );
    }

    {
        let q = Arc::clone(&rpc_queue);
        let st = Arc::clone(&client_rpc_state);
        udp.net.rpc_router.register(
            "ShooterPlayerController",
            "ServerTransferToRemoteInventory",
            move |ctx, args| {
                let inventory_guid = match args.first() {
                    Some(PropValue::Object(g)) => *g,
                    _ => NetworkGuid::INVALID,
                };
                let (item_id1, item_id2) = match args.get(1) {
                    Some(PropValue::Struct(fields)) => (
                        match fields.first() { Some(PropValue::UInt32(v)) => *v, _ => 0 },
                        match fields.get(1) { Some(PropValue::UInt32(v)) => *v, _ => 0 },
                    ),
                    _ => (0, 0),
                };
                let also_equip = matches!(args.get(2), Some(PropValue::Bool(true)));
                let requested_quantity = match args.get(3) {
                    Some(PropValue::Int32(v)) => *v,
                    _ => -1,
                };
                st.lock()
                    .unwrap()
                    .entry(ctx.connection_id)
                    .or_default()
                    .transfer_to_remote_count += 1;
                q.lock()
                    .unwrap()
                    .push_back(PendingRpc::ServerTransferToRemoteInventory {
                        connection_id: ctx.connection_id,
                        inventory_guid,
                        item_id1,
                        item_id2,
                        also_equip,
                        requested_quantity,
                    });
                Ok(())
            },
        );
    }

    {
        let q = Arc::clone(&rpc_queue);
        let st = Arc::clone(&client_rpc_state);
        udp.net.rpc_router.register(
            "ShooterPlayerController",
            "ServerTransferFromRemoteInventory",
            move |ctx, args| {
                let inventory_guid = match args.first() {
                    Some(PropValue::Object(g)) => *g,
                    _ => NetworkGuid::INVALID,
                };
                let (item_id1, item_id2) = match args.get(1) {
                    Some(PropValue::Struct(fields)) => (
                        match fields.first() { Some(PropValue::UInt32(v)) => *v, _ => 0 },
                        match fields.get(1) { Some(PropValue::UInt32(v)) => *v, _ => 0 },
                    ),
                    _ => (0, 0),
                };
                let requested_quantity = match args.get(2) {
                    Some(PropValue::Int32(v)) => *v,
                    _ => -1,
                };
                let to_slot_index = match args.get(3) {
                    Some(PropValue::Int32(v)) => *v,
                    _ => -1,
                };
                let equip_item = matches!(args.get(4), Some(PropValue::Bool(true)));
                st.lock()
                    .unwrap()
                    .entry(ctx.connection_id)
                    .or_default()
                    .transfer_from_remote_count += 1;
                q.lock()
                    .unwrap()
                    .push_back(PendingRpc::ServerTransferFromRemoteInventory {
                        connection_id: ctx.connection_id,
                        inventory_guid,
                        item_id1,
                        item_id2,
                        requested_quantity,
                        to_slot_index,
                        equip_item,
                    });
                Ok(())
            },
        );
    }

    {
        let q = Arc::clone(&rpc_queue);
        let st = Arc::clone(&client_rpc_state);
        udp.net.rpc_router.register(
            "ShooterPlayerController",
            "ServerTransferAllToRemoteInventory",
            move |ctx, args| {
                let inventory_guid = match args.first() {
                    Some(PropValue::Object(g)) => *g,
                    _ => NetworkGuid::INVALID,
                };
                st.lock()
                    .unwrap()
                    .entry(ctx.connection_id)
                    .or_default()
                    .transfer_to_remote_count += 1;
                q.lock()
                    .unwrap()
                    .push_back(PendingRpc::ServerTransferAllToRemoteInventory {
                        connection_id: ctx.connection_id,
                        inventory_guid,
                    });
                Ok(())
            },
        );
    }

    {
        let q = Arc::clone(&rpc_queue);
        let st = Arc::clone(&client_rpc_state);
        udp.net.rpc_router.register(
            "ShooterPlayerController",
            "ServerTransferAllFromRemoteInventory",
            move |ctx, args| {
                let inventory_guid = match args.first() {
                    Some(PropValue::Object(g)) => *g,
                    _ => NetworkGuid::INVALID,
                };
                st.lock()
                    .unwrap()
                    .entry(ctx.connection_id)
                    .or_default()
                    .transfer_from_remote_count += 1;
                q.lock()
                    .unwrap()
                    .push_back(PendingRpc::ServerTransferAllFromRemoteInventory {
                        connection_id: ctx.connection_id,
                        inventory_guid,
                    });
                Ok(())
            },
        );
    }

    for dino_class in ["PrimalDinoCharacter", "Dino_Character_BP_C"] {
        let q = Arc::clone(&rpc_queue);
        let st = Arc::clone(&client_rpc_state);
        udp.net.rpc_router.register(
            dino_class,
            "ServerClearRider",
            move |ctx, args| {
                let override_unboard_dir = match args.first() {
                    Some(PropValue::Int32(v)) => *v,
                    _ => 0,
                };
                st.lock()
                    .unwrap()
                    .entry(ctx.connection_id)
                    .or_default()
                    .clear_rider_count += 1;
                q.lock().unwrap().push_back(PendingRpc::ServerClearRider {
                    connection_id: ctx.connection_id,
                    dino_guid: ctx.actor_guid,
                    override_unboard_dir,
                });
                Ok(())
            },
        );
    }

    {
        let q = Arc::clone(&rpc_queue);
        let st = Arc::clone(&client_rpc_state);
        udp.net.rpc_router.register(
            "ShooterPlayerController",
            "ServerRequestRespawnAtPoint",
            move |ctx, args| {
                // Keep the choice with this request even if two arrive in one tick.
                let spawn_point = arg_i32_at(args, 0).ok_or("missing SpawnPointID")?;
                {
                    let mut guard = st.lock().unwrap();
                    let state = guard.entry(ctx.connection_id).or_default();
                    record_respawn_at_point_state(state, args);
                }
                q.lock().unwrap().push_back(PendingRpc::ServerRequestRespawn {
                    spawn_point: Some(spawn_point),
                    connection_id: ctx.connection_id,
                });
                Ok(())
            },
        );
    }

    // Stage 88.58: no dedicated `ServerRequestMySpawnPoints` registration —
    // the counter-only handler here shadowed `LiveDispatchers`, which now
    // answers with the real hydrated bed list (generic gen route above
    // queues `StockServerRpc` -> `handle_stock_rpc`).

    // Legacy controller chat route. Movement belongs to CharMoveComp.
    {
        let q_chat = Arc::clone(&rpc_queue);
        udp.net
            .rpc_router
            .register("ShooterPlayerController", "ServerChatMessage", move |ctx, args| {
                let msg = match args.first() {
                    Some(PropValue::Str(s)) => s.clone(),
                    _ => String::new(),
                };
                q_chat.lock().unwrap().push_back(PendingRpc::ServerChat {
                    connection_id: ctx.connection_id,
                    message: msg,
                    send_mode: 0,
                });
                Ok(())
            });
    }

    {
        let q_respawn = Arc::clone(&rpc_queue);
        udp.net.rpc_router.register(
            "ShooterPlayerController",
            "ServerRequestRespawn",
            move |ctx, _args| {
                q_respawn
                    .lock()
                    .unwrap()
                    .push_back(PendingRpc::ServerRequestRespawn {
                        spawn_point: None,
                        connection_id: ctx.connection_id,
                    });
                Ok(())
            },
        );
    }

    stock_guids
}

use ark_package::item_cdo::heuristic_use_item_stats_for_class;

/// Canonical core starter tools/weapons `WeaponTemplate` fallback table
/// (`(package_path, weapon_class)`), used when no cooked CDO chain is reachable
/// (offline runs, unit tests) so equip still resolves cleanly.
pub(crate) fn canonical_weapon_template(class_name: &str) -> Option<(String, String)> {
    let weapons_dir = "/Game/PrimalEarth/CoreBlueprints/Weapons";
    let template = match class_name {
        "PrimalItem_WeaponStonePick_C" => "WeapStonePick_C",
        "PrimalItem_WeaponStoneHatchet_C" => "WeapStoneHatchet_C",
        "PrimalItem_WeaponMetalPick_C" => "WeapMetalPick_C",
        "PrimalItem_WeaponMetalHatchet_C" => "WeapMetalHatchet_C",
        "PrimalItem_WeaponTorch_C" => "WeapTorch_C",
        "PrimalItem_WeaponSpear_C" => "WeapSpear_C",
        "PrimalItem_WeaponCrossbow_C" => "WeapCrossbow_C",
        "PrimalItem_WeaponGun_C" => "WeapGun_C",
        "PrimalItem_WeaponOneShotRifle_C" => "WeapOneShotRifle_C",
        _ => return None,
    };
    let stem = template.strip_suffix("_C").unwrap_or(template);
    Some((format!("{weapons_dir}/{stem}"), template.to_string()))
}

/// Fallback table of canonical ASE Blueprint package paths for common TheIsland beach dinos
/// and structures when running against a sparse Tiny `Content/` directory where not every
/// species `.uasset` is present locally on disk.
fn canonical_blueprint_package_path(stem_lower: &str) -> Option<&'static str> {
    match stem_lower {
        "dodo_character_bp" => Some("/Game/PrimalEarth/Dinos/Dodo/Dodo_Character_BP"),
        "para_character_bp" => Some("/Game/PrimalEarth/Dinos/Para/Para_Character_BP"),
        "trike_character_bp" => Some("/Game/PrimalEarth/Dinos/Trike/Trike_Character_BP"),
        "turtle_character_bp" => Some("/Game/PrimalEarth/Dinos/Turtle/Turtle_Character_BP"),
        "dilo_character_bp" => Some("/Game/PrimalEarth/Dinos/Dilo/Dilo_Character_BP"),
        "raptor_character_bp" => Some("/Game/PrimalEarth/Dinos/Raptor/Raptor_Character_BP"),
        "ptero_character_bp" => Some("/Game/PrimalEarth/Dinos/Ptero/Ptero_Character_BP"),
        "phiomia_character_bp" => Some("/Game/PrimalEarth/Dinos/Phiomia/Phiomia_Character_BP"),
        "stego_character_bp" => Some("/Game/PrimalEarth/Dinos/Stego/Stego_Character_BP"),
        "sauropod_character_bp" => Some("/Game/PrimalEarth/Dinos/Sauropod/Sauropod_Character_BP"),
        "coel_character_bp" => Some("/Game/PrimalEarth/Dinos/Coelacanth/Coel_Character_BP"),
        "coel_character_bp_ocean" => Some("/Game/PrimalEarth/Dinos/Coelacanth/Coel_Character_BP_Ocean"),
        "salmon_character_bp" => Some("/Game/PrimalEarth/Dinos/Salmon/Salmon_Character_BP"),
        "megalodon_character_bp" => Some("/Game/PrimalEarth/Dinos/Megalodon/Megalodon_Character_BP"),
        "dolphin_character_bp" => Some("/Game/PrimalEarth/Dinos/Dolphin/Dolphin_Character_BP"),
        "manta_character_bp" => Some("/Game/PrimalEarth/Dinos/Manta/Manta_Character_BP"),
        "piranha_character_bp" => Some("/Game/PrimalEarth/Dinos/Piranha/Piranha_Character_BP"),
        "sarco_character_bp" => Some("/Game/PrimalEarth/Dinos/Sarco/Sarco_Character_BP"),
        "rex_character_bp" => Some("/Game/PrimalEarth/Dinos/Rex/Rex_Character_BP"),
        "carno_character_bp" => Some("/Game/PrimalEarth/Dinos/Carno/Carno_Character_BP"),
        "ankylo_character_bp" => Some("/Game/PrimalEarth/Dinos/Ankylo/Ankylo_Character_BP"),
        "pachy_character_bp" => Some("/Game/PrimalEarth/Dinos/Pachy/Pachy_Character_BP"),
        "dimorph_character_bp" => Some("/Game/PrimalEarth/Dinos/Dimorphodon/Dimorph_Character_BP"),
        "compy_character_bp" => Some("/Game/PrimalEarth/Dinos/Compy/Compy_Character_BP"),
        "lystro_character_bp" => Some("/Game/PrimalEarth/Dinos/Lystrosaurus/Lystro_Character_BP"),
        "moschops_character_bp" => Some("/Game/PrimalEarth/Dinos/Moschops/Moschops_Character_BP"),
        "pegomastax_character_bp" => Some("/Game/PrimalEarth/Dinos/Pegomastax/Pegomastax_Character_BP"),
        "ichthyornis_character_bp" => Some("/Game/PrimalEarth/Dinos/Ichthyornis/Ichthyornis_Character_BP"),
        "trilobite_character" => Some("/Game/PrimalEarth/Dinos/Trilobite/Trilobite_Character"),
        "titanomyrma_character_bp" => Some("/Game/PrimalEarth/Dinos/Ant/Ant_Character_BP"),
        "ant_character_bp" => Some("/Game/PrimalEarth/Dinos/Ant/Ant_Character_BP"),
        "flyingant_character_bp" => Some("/Game/PrimalEarth/Dinos/Ant/FlyingAnt_Character_BP"),
        "dragonfly_character_bp" => Some("/Game/PrimalEarth/Dinos/Dragonfly/Dragonfly_Character_BP"),
        "hesperornis_character_bp" => Some("/Game/PrimalEarth/Dinos/Hesperornis/Hesperornis_Character_BP"),
        "pelagornis_character_bp" => Some("/Game/PrimalEarth/Dinos/Pelagornis/Pelagornis_Character_BP"),
        "therizino_character_bp" => Some("/Game/PrimalEarth/Dinos/Therizinosaurus/Therizino_Character_BP"),
        "spino_character_bp" => Some("/Game/PrimalEarth/Dinos/Spino/Spino_Character_BP"),
        "baryonyx_character_bp" => Some("/Game/PrimalEarth/Dinos/Baryonyx/Baryonyx_Character_BP"),
        // Species paths below verified against cooked assets (tools/sim/cooked-taming.json blueprintPath extraction).
        "achatina_character_bp" => Some("/Game/PrimalEarth/Dinos/Achatina/Achatina_Character_BP"),
        "allo_character_bp" => Some("/Game/PrimalEarth/Dinos/Allosaurus/Allo_Character_BP"),
        "amargasaurus_character_bp" => Some("/Game/LostIsland/Dinos/Amargasaurus/Amargasaurus_Character_BP"),
        "andrewsarchus_character_bp" => Some("/Game/Fjordur/Dinos/Andrewsarchus/Andrewsarchus_Character_BP"),
        "angler_character_bp" => Some("/Game/PrimalEarth/Dinos/Anglerfish/Angler_Character_BP"),
        "archa_character_bp" => Some("/Game/PrimalEarth/Dinos/Archaeopteryx/Archa_Character_BP"),
        "argent_character_bp" => Some("/Game/PrimalEarth/Dinos/Argentavis/Argent_Character_BP"),
        "arthro_character_bp" => Some("/Game/PrimalEarth/Dinos/Arthropluera/Arthro_Character_BP"),
        "basilisk_character_bp" => Some("/Game/Aberration/Dinos/Basilisk/Basilisk_Character_BP"),
        "basilosaurus_character_bp" => Some("/Game/PrimalEarth/Dinos/Basilosaurus/Basilosaurus_Character_BP"),
        "bat_character_bp" => Some("/Game/PrimalEarth/Dinos/Bat/Bat_Character_BP"),
        "beaver_character_bp" => Some("/Game/PrimalEarth/Dinos/Beaver/Beaver_Character_BP"),
        "bee_character_bp" => Some("/Game/PrimalEarth/Dinos/Bee/Bee_Character_BP"),
        "bee_queen_character_bp" => Some("/Game/PrimalEarth/Dinos/Bee/Bee_Queen_Character_BP"),
        "bigfoot_character_bp" => Some("/Game/PrimalEarth/Dinos/Bigfoot/Bigfoot_Character_BP"),
        "bionicgigant_character_bp" => Some("/Game/PrimalEarth/Dinos/Giganotosaurus/BionicGigant_Character_BP"),
        "bionicpara_character_bp" => Some("/Game/PrimalEarth/Dinos/Para/BionicPara_Character_BP"),
        "bionicquetz_character_bp" => Some("/Game/PrimalEarth/Dinos/Quetzalcoatlus/BionicQuetz_Character_BP"),
        "bionicraptor_character_bp" => Some("/Game/PrimalEarth/Dinos/Raptor/BionicRaptor_Character_BP"),
        "bionicrex_character_bp" => Some("/Game/PrimalEarth/Dinos/Rex/BionicRex_Character_BP"),
        "bionicstego_character_bp" => Some("/Game/PrimalEarth/Dinos/Stego/BionicStego_Character_BP"),
        "bionictrike_character_bp" => Some("/Game/PrimalEarth/Dinos/Trike/BionicTrike_Character_BP"),
        "boafrill_character_bp" => Some("/Game/PrimalEarth/Dinos/BoaFrill/BoaFrill_Character_BP"),
        "bogspider_character_bp" => Some("/Game/Genesis/Dinos/BogSpider/BogSpider_Character_BP"),
        "brainslug_character_bp" => Some("/Game/Genesis2/Dinos/BrainSlug/BrainSlug_Character_BP"),
        "camelsaurus_character_bp" => Some("/Game/ScorchedEarth/Dinos/Camelsaurus/camelsaurus_Character_BP"),
        "carcha_character_bp" => Some("/Game/PrimalEarth/Dinos/Carcharodontosaurus/Carcha_Character_BP"),
        "cavewolf_character_bp" => Some("/Game/Aberration/Dinos/CaveWolf/CaveWolf_Character_BP"),
        "chalico_character_bp" => Some("/Game/PrimalEarth/Dinos/Chalicotherium/Chalico_Character_BP"),
        "cherufe_character_bp" => Some("/Game/Genesis/Dinos/Cherufe/Cherufe_Character_BP"),
        "chupacabra_character_bp" => Some("/Game/Aberration/Dinos/ChupaCabra/ChupaCabra_Character_BP"),
        "cnidaria_character_bp" => Some("/Game/PrimalEarth/Dinos/Cnidaria/Cnidaria_Character_BP"),
        "crab_character_bp" => Some("/Game/Aberration/Dinos/Crab/Crab_Character_BP"),
        "crystalwyvern_character_bp_blood" => Some("/Game/PrimalEarth/Dinos/CrystalWyvern/CrystalWyvern_Character_BP_Blood"),
        "crystalwyvern_character_bp_ember" => Some("/Game/PrimalEarth/Dinos/CrystalWyvern/CrystalWyvern_Character_BP_Ember"),
        "crystalwyvern_character_bp_ws" => Some("/Game/PrimalEarth/Dinos/CrystalWyvern/CrystalWyvern_Character_BP_WS"),
        "daeodon_character_bp" => Some("/Game/PrimalEarth/Dinos/Daeodon/Daeodon_Character_BP"),
        "deathworm_character_bp" => Some("/Game/ScorchedEarth/Dinos/Deathworm/Deathworm_Character_BP"),
        "defender_character_bp" => Some("/Game/Extinction/Dinos/Tank/Defender_Character_BP"),
        "deinonychus_character_bp" => Some("/Game/PrimalEarth/Dinos/Raptor/Uberraptor/Deinonychus_Character_BP"),
        "desmodus_character_bp" => Some("/Game/Fjordur/Dinos/Desmodus/Desmodus_Character_BP"),
        "dimetro_character_bp" => Some("/Game/PrimalEarth/Dinos/Dimetrodon/Dimetro_Character_BP"),
        "dinopithecus_character_bp" => Some("/Game/LostIsland/Dinos/Dinopithecus/Dinopithecus_Character_BP"),
        "diplocaulus_character_bp" => Some("/Game/PrimalEarth/Dinos/Diplocaulus/Diplocaulus_Character_BP"),
        "diplodocus_character_bp" => Some("/Game/PrimalEarth/Dinos/Diplodocus/Diplodocus_Character_BP"),
        "direbear_character_bp" => Some("/Game/PrimalEarth/Dinos/Direbear/Direbear_Character_BP"),
        "direwolf_character_bp" => Some("/Game/PrimalEarth/Dinos/Direwolf/Direwolf_Character_BP"),
        "doed_character_bp" => Some("/Game/PrimalEarth/Dinos/Doedicurus/Doed_Character_BP"),
        "dungbeetle_character_bp" => Some("/Game/PrimalEarth/Dinos/DungBeetle/DungBeetle_Character_BP"),
        "dunkle_character_bp" => Some("/Game/PrimalEarth/Dinos/Dunkleosteus/Dunkle_Character_BP"),
        "eel_character_bp" => Some("/Game/PrimalEarth/Dinos/Eel/Eel_Character_BP"),
        "enforcer_character_bp" => Some("/Game/Extinction/Dinos/Enforcer/Enforcer_Character_BP"),
        "equus_character_bp" => Some("/Game/PrimalEarth/Dinos/Equus/Equus_Character_BP"),
        "equus_character_bp_unicorn" => Some("/Game/PrimalEarth/Dinos/Equus/Equus_Character_BP_Unicorn"),
        "exosuit_character_bp" => Some("/Game/Genesis2/Dinos/Exosuit/Exosuit_Character_BP"),
        "fenrir_character_bp" => Some("/Game/Fjordur/Dinos/Fenrir/Fenrir_Character_BP"),
        "fjordhawk_character_bp" => Some("/Game/Fjordur/Dinos/Fjordhawk/Fjordhawk_Character_BP"),
        "gacha_character_bp" => Some("/Game/Extinction/Dinos/Gacha/Gacha_Character_BP"),
        "gacha_claus_character_bp" => Some("/Game/Extinction/Dinos/Gacha/Gacha_Claus_Character_BP"),
        "galli_character_bp" => Some("/Game/PrimalEarth/Dinos/Gallimimus/Galli_Character_BP"),
        "gasbags_character_bp" => Some("/Game/Extinction/Dinos/GasBag/GasBags_Character_BP"),
        "gigant_character_bp" => Some("/Game/PrimalEarth/Dinos/Giganotosaurus/Gigant_Character_BP"),
        "griffin_character_bp" => Some("/Game/PrimalEarth/Dinos/Griffin/Griffin_Character_BP"),
        "hyaenodon_character_bp" => Some("/Game/PrimalEarth/Dinos/Hyaenodon/Hyaenodon_Character_BP"),
        "icegolem_character_bp" => Some("/Game/PrimalEarth/Dinos/IceGolem/IceGolem_Character_BP"),
        "icejumper_character_bp" => Some("/Game/Extinction/Dinos/IceJumper/IceJumper_Character_BP"),
        "iguanodon_character_bp" => Some("/Game/PrimalEarth/Dinos/Iguanodon/Iguanodon_Character_BP"),
        "jerboa_character_bp" => Some("/Game/ScorchedEarth/Dinos/Jerboa/Jerboa_Character_BP"),
        "jugbug_oil_character_bp" => Some("/Game/ScorchedEarth/Dinos/JugBug/Jugbug_Oil_Character_BP"),
        "jugbug_water_character_bp" => Some("/Game/ScorchedEarth/Dinos/JugBug/Jugbug_Water_Character_BP"),
        "kairuku_character_bp" => Some("/Game/PrimalEarth/Dinos/Kairuku/Kairuku_Character_BP"),
        "kaprosuchus_character_bp" => Some("/Game/PrimalEarth/Dinos/Kaprosuchus/Kaprosuchus_Character_BP"),
        "kentro_character_bp" => Some("/Game/PrimalEarth/Dinos/Kentrosaurus/Kentro_Character_BP"),
        "lanternbird_character_bp" => Some("/Game/Aberration/Dinos/LanternBird/LanternBird_Character_BP"),
        "lanterngoat_character_bp" => Some("/Game/Aberration/Dinos/LanternGoat/LanternGoat_Character_BP"),
        "lanternlizard_character_bp" => Some("/Game/Aberration/Dinos/LanternLizard/LanternLizard_Character_BP"),
        "lanternpug_character_bp" => Some("/Game/Aberration/Dinos/LanternPug/LanternPug_Character_BP"),
        "leedsichthys_character_bp" => Some("/Game/PrimalEarth/Dinos/Leedsichthys/Leedsichthys_Character_BP"),
        "lionfishlion_character_bp" => Some("/Game/Genesis2/Dinos/LionfishLion/LionfishLion_Character_BP"),
        "liopleurodon_character_bp" => Some("/Game/PrimalEarth/Dinos/Liopleurodon/Liopleurodon_Character_BP"),
        "mammoth_character_bp" => Some("/Game/PrimalEarth/Dinos/Mammoth/Mammoth_Character_BP"),
        "mantis_character_bp" => Some("/Game/ScorchedEarth/Dinos/Mantis/Mantis_Character_BP"),
        "mek_character_bp" => Some("/Game/Extinction/Dinos/Mek/Mek_Character_BP"),
        "microraptor_character_bp" => Some("/Game/PrimalEarth/Dinos/Microraptor/Microraptor_Character_BP"),
        "milkglider_character_bp" => Some("/Game/Genesis2/Dinos/MilkGlider/MilkGlider_Character_BP"),
        "molerat_character_bp" => Some("/Game/Aberration/Dinos/MoleRat/MoleRat_Character_BP"),
        "monkey_character_bp" => Some("/Game/PrimalEarth/Dinos/Monkey/Monkey_Character_BP"),
        "mosa_character_bp" => Some("/Game/PrimalEarth/Dinos/Mosasaurus/Mosa_Character_BP"),
        "moth_character_bp" => Some("/Game/ScorchedEarth/Dinos/Moth/Moth_Character_BP"),
        "otter_character_bp" => Some("/Game/PrimalEarth/Dinos/Otter/Otter_Character_BP"),
        "oviraptor_character_bp" => Some("/Game/PrimalEarth/Dinos/Oviraptor/Oviraptor_Character_BP"),
        "owl_character_bp" => Some("/Game/Extinction/Dinos/Owl/Owl_Character_BP"),
        "pachyrhino_character_bp" => Some("/Game/PrimalEarth/Dinos/Pachyrhinosaurus/Pachyrhino_Character_BP"),
        "paracer_character_bp" => Some("/Game/PrimalEarth/Dinos/Paraceratherium/Paracer_Character_BP"),
        "pela_character_bp" => Some("/Game/PrimalEarth/Dinos/Pelagornis/Pela_Character_BP"),
        "phoenix_character_bp" => Some("/Game/ScorchedEarth/Dinos/Phoenix/Phoenix_Character_BP"),
        "plesiosaur_character_bp" => Some("/Game/PrimalEarth/Dinos/Plesiosaur/Plesiosaur_Character_BP"),
        "procoptodon_character_bp" => Some("/Game/PrimalEarth/Dinos/Procoptodon/Procoptodon_Character_BP"),
        "purlovia_character_bp" => Some("/Game/PrimalEarth/Dinos/Purlovia/Purlovia_Character_BP"),
        "purlovia_character_bp_polar" => Some("/Game/PrimalEarth/Dinos/Purlovia/Purlovia_Character_BP_Polar"),
        "quetz_character_bp" => Some("/Game/PrimalEarth/Dinos/Quetzalcoatlus/Quetz_Character_BP"),
        "rhino_character_bp" => Some("/Game/PrimalEarth/Dinos/WoollyRhino/Rhino_Character_BP"),
        "rhynio_character_bp" => Some("/Game/PrimalEarth/Dinos/Rhyniognatha/Rhynio_Character_BP"),
        "rockdrake_character_bp" => Some("/Game/Aberration/Dinos/RockDrake/RockDrake_Character_BP"),
        "rockgolem_character_bp" => Some("/Game/ScorchedEarth/Dinos/RockGolem/RockGolem_Character_BP"),
        "rubblegolem_character_bp" => Some("/Game/ScorchedEarth/Dinos/RockGolem/RubbleGolem_Character_BP"),
        "saber_character_bp" => Some("/Game/PrimalEarth/Dinos/Saber/Saber_Character_BP"),
        "scorpion_character_bp" => Some("/Game/PrimalEarth/Dinos/Scorpion/Scorpion_Character_BP"),
        "shapeshifter_large_character_bp" => Some("/Game/Genesis/Dinos/Shapeshifter/Shapeshifter_Large/Shapeshifter_Large_Character_BP"),
        "sheep_character_bp" => Some("/Game/PrimalEarth/Dinos/Sheep/Sheep_Character_BP"),
        "sinomacrops_character_bp" => Some("/Game/LostIsland/Dinos/Sinomacrops/Sinomacrops_Character_BP"),
        "spacedolphin_character_bp" => Some("/Game/Genesis2/Dinos/SpaceDolphin/SpaceDolphin_Character_BP"),
        "spacewhale_character_bp" => Some("/Game/Genesis/Dinos/SpaceWhale/SpaceWhale_Character_BP"),
        "spiders_character_bp" => Some("/Game/PrimalEarth/Dinos/Spider-Small/SpiderS_Character_BP"),
        "spindles_character_bp" => Some("/Game/Extinction/Dinos/Spindles/Spindles_Character_BP"),
        "spineylizard_character_bp" => Some("/Game/ScorchedEarth/Dinos/SpineyLizard/SpineyLizard_Character_BP"),
        "summoner_character_bp" => Some("/Game/Genesis2/Dinos/Summoner/Summoner_Character_BP"),
        "tapejara_character_bp" => Some("/Game/PrimalEarth/Dinos/Tapejara/Tapejara_Character_BP"),
        "tekstrider_character_bp" => Some("/Game/Genesis2/Dinos/TekStrider/TekStrider_Character_BP"),
        "tekwyvern_character_bp" => Some("/Game/Genesis2/Dinos/TekWyvern/TekWyvern_Character_BP"),
        "terrorbird_character_bp" => Some("/Game/PrimalEarth/Dinos/TerrorBird/TerrorBird_Character_BP"),
        "thylacoleo_character_bp" => Some("/Game/PrimalEarth/Dinos/Thylacoleo/Thylacoleo_Character_BP"),
        "titanosaur_character_bp" => Some("/Game/PrimalEarth/Dinos/Titanosaur/Titanosaur_Character_BP"),
        "toad_character_bp" => Some("/Game/PrimalEarth/Dinos/Toad/Toad_Character_BP"),
        "troodon_character_bp" => Some("/Game/PrimalEarth/Dinos/Troodon/Troodon_Character_BP"),
        "tropeognathus_character_bp" => Some("/Game/PrimalEarth/Dinos/Tropeognathus/Tropeognathus_Character_BP"),
        "tusoteuthis_character_bp" => Some("/Game/PrimalEarth/Dinos/Tusoteuthis/Tusoteuthis_Character_BP"),
        "vulture_character_bp" => Some("/Game/ScorchedEarth/Dinos/Vulture/Vulture_Character_BP"),
        "wyvern_character_bp_fire" => Some("/Game/ScorchedEarth/Dinos/Wyvern/Wyvern_Character_BP_Fire"),
        "wyvern_character_bp_lightning" => Some("/Game/ScorchedEarth/Dinos/Wyvern/Wyvern_Character_BP_Lightning"),
        "wyvern_character_bp_poison" => Some("/Game/ScorchedEarth/Dinos/Wyvern/Wyvern_Character_BP_Poison"),
        "xenomorph_character_bp_female" => Some("/Game/Aberration/Dinos/Nameless/Xenomorph_Character_BP_Female"),
        "xenomorph_character_bp_male_chupa" => Some("/Game/Aberration/Dinos/Nameless/Xenomorph_Character_BP_Male_Chupa"),
        "xenomorph_character_bp_male_surface" => Some("/Game/Aberration/Dinos/Nameless/Xenomorph_Character_BP_Male_Surface"),
        "xenomorph_character_bp_male_tamed" => Some("/Game/Aberration/Dinos/Nameless/Xenomorph_Character_BP_Male_Tamed"),
        "yeti_character_bp" => Some("/Game/PrimalEarth/Dinos/Bigfoot/Yeti_Character_BP"),
        "yutyrannus_character_bp" => Some("/Game/PrimalEarth/Dinos/Yutyrannus/Yutyrannus_Character_BP"),
        "zombiedodo_character_bp" => Some("/Game/PrimalEarth/Dinos/Dodo/ZombieDodo_Character_BP"),
        "thatchfoundation" => Some("/Game/PrimalEarth/Structures/Thatch/Thatch_Floor"),
        "thatch_floor" => Some("/Game/PrimalEarth/Structures/Thatch/Thatch_Floor"),
        "thatch_wall" => Some("/Game/PrimalEarth/Structures/Thatch/Thatch_Wall"),
        "thatch_wall_small" => Some("/Game/PrimalEarth/Structures/Thatch/Thatch_Wall_Small"),
        "thatch_doorframe" => Some("/Game/PrimalEarth/Structures/Thatch/Thatch_Doorframe"),
        "thatch_ceiling" => Some("/Game/PrimalEarth/Structures/Thatch/Thatch_Ceiling"),
        "wood_floor" | "floor_wood_sm_new" => Some("/Game/PrimalEarth/Structures/Wooden/Floor_Wood_SM_New"),
        "stone_floor" => Some("/Game/PrimalEarth/Structures/Stone/Stone_Floor/Stone_Floor"),
        // Stone structure family verified against depot 346111 manifest file
        // paths (`ShooterGame/Content/PrimalEarth/Structures/Stone/...`):
        // without these, sparse Stream content (no loose BP `.uasset`) made
        // `resolve_blueprint_archetype` return `None` and every saved stone
        // wall/floor/ceiling was silently skipped during world sync
        // (stock-compare run-GyPPd6: 54x Wall_Stone_C, 14x Floor_Stone_C,
        // 14x Ceiling_Stone_C missing while canonical Thatch pieces spawned).
        "wall_stone" => Some("/Game/PrimalEarth/Structures/Stone/Stone_Wall/Wall_Stone"),
        "ceiling_stone" => Some("/Game/PrimalEarth/Structures/Stone/Stone_Ceiling/Ceiling_Stone"),
        "floor_stone" => Some("/Game/PrimalEarth/Structures/Stone/Stone_Floor/Floor_Stone"),
        "door_stone" => Some("/Game/PrimalEarth/Structures/Stone/Stone_Door/Door_Stone"),
        "doorframe_stone" => Some("/Game/PrimalEarth/Structures/Stone/Stone_Doorframe/Doorframe_Stone"),
        "supplycrate_level03" => Some("/Game/PrimalEarth/Structures/SupplyCrate_Level03"),
        "supplycrate_level15" => Some("/Game/PrimalEarth/Structures/SupplyCrate_Level15"),
        "supplycrate_level25" => Some("/Game/PrimalEarth/Structures/SupplyCrate_Level25"),
        "supplycrate_level35" => Some("/Game/PrimalEarth/Structures/SupplyCrate_Level35"),
        "supplycrate_level45" => Some("/Game/PrimalEarth/Structures/SupplyCrate_Level45"),
        "supplycrate_level45_double" => Some("/Game/PrimalEarth/Structures/SupplyCrate_Level45_Double"),
        "preservingbin" => Some("/Game/PrimalEarth/Structures/PreservingBin/PreservingBin"),
        "campfire" => Some("/Game/PrimalEarth/Structures/Campfire"),
        "storagebox_small" => Some("/Game/PrimalEarth/Structures/StorageBox_Small"),
        "storagebox_large" => Some("/Game/PrimalEarth/Structures/StorageBox_Large"),
        "simplebed" => Some("/Game/PrimalEarth/Structures/SimpleBed"),
        "standingtorch" => Some("/Game/PrimalEarth/Structures/StandingTorch"),
        // Core survival items & weapons (`UPrimalItem` Blueprints)
        "primalitem_weaponstonepick" => Some("/Game/PrimalEarth/CoreBlueprints/Weapons/PrimalItem_WeaponStonePick"),
        "primalitem_weaponstonehatchet" => Some("/Game/PrimalEarth/CoreBlueprints/Weapons/PrimalItem_WeaponStoneHatchet"),
        "primalitem_weapontorch" => Some("/Game/PrimalEarth/CoreBlueprints/Weapons/PrimalItem_WeaponTorch"),
        "primalitem_weaponspear" => Some("/Game/PrimalEarth/CoreBlueprints/Weapons/PrimalItem_WeaponSpear"),
        "primalitem_startingnote" => Some("/Game/PrimalEarth/CoreBlueprints/PrimalItem_StartingNote"),
        "primalitemresource_stone" => Some("/Game/PrimalEarth/CoreBlueprints/Resources/PrimalItemResource_Stone"),
        "primalitemresource_wood" => Some("/Game/PrimalEarth/CoreBlueprints/Resources/PrimalItemResource_Wood"),
        "primalitemresource_thatch" => Some("/Game/PrimalEarth/CoreBlueprints/Resources/PrimalItemResource_Thatch"),
        "primalitemresource_fibers" => Some("/Game/PrimalEarth/CoreBlueprints/Resources/PrimalItemResource_Fibers"),
        "primalitemresource_flint" => Some("/Game/PrimalEarth/CoreBlueprints/Resources/PrimalItemResource_Flint"),
        "primalitemresource_hide" => Some("/Game/PrimalEarth/CoreBlueprints/Resources/PrimalItemResource_Hide"),
        "primalitemconsumable_rawmeat" => Some("/Game/PrimalEarth/CoreBlueprints/Items/Consumables/PrimalItemConsumable_RawMeat"),
        "primalitemconsumable_berry_amarberry" => Some("/Game/PrimalEarth/CoreBlueprints/Items/Consumables/PrimalItemConsumable_Berry_Amarberry"),
        "primalitemstructure_campfire" => Some("/Game/PrimalEarth/CoreBlueprints/Items/Structures/Misc/PrimalItemStructure_Campfire"),
        "primalitemstructure_thatchfloor" => Some("/Game/PrimalEarth/CoreBlueprints/Items/Structures/Thatch/PrimalItemStructure_ThatchFloor"),
        "primalitemstructure_thatchwall" => Some("/Game/PrimalEarth/CoreBlueprints/Items/Structures/Thatch/PrimalItemStructure_ThatchWall"),
        "primalitemstructure_woodfloor" => Some("/Game/PrimalEarth/CoreBlueprints/Items/Structures/Wooden/PrimalItemStructure_WoodFloor"),
        "primalitemstructure_storagebox_small" => Some("/Game/PrimalEarth/CoreBlueprints/Items/Structures/Misc/PrimalItemStructure_StorageBox_Small"),
        "primalitemstructure_bed_simple" => Some("/Game/PrimalEarth/CoreBlueprints/Items/Structures/Misc/PrimalItemStructure_Bed_Simple"),
        "primalitemstructure_standingtorch" => Some("/Game/PrimalEarth/CoreBlueprints/Items/Structures/Misc/PrimalItemStructure_StandingTorch"),
        _ => None,
    }
}

/// Normalizes either a short Blueprint class name (`PrimalItem_WeaponStoneHatchet_C`) or a
/// full `.arkprofile` UE4 object reference (`BlueprintGeneratedClass'/Game/.../Foo.Foo_C'` or
/// `/Game/.../Foo.Foo_C`) into `(Option<package_path>, class_name)`.
pub(crate) fn parse_blueprint_ref(raw: &str) -> Option<(Option<&str>, &str)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let body = trimmed
        .split_once('\'')
        .map(|(_, rest)| rest.trim_end_matches('\''))
        .or_else(|| trimmed.split_once(' ').map(|(_, rest)| rest))
        .unwrap_or(trimmed)
        .trim();
    if let Some((pkg, cls)) = body.rsplit_once('.') {
        if cls.ends_with("_C") && pkg.starts_with('/') {
            return Some((Some(pkg), cls));
        }
        if cls.ends_with("_C") {
            return Some((None, cls));
        }
    }
    if body.ends_with("_C") {
        Some((None, body))
    } else {
        None
    }
}

pub use ark_gameplay::inventory::{combine_item_id, split_item_id};

#[cfg(test)]
mod tests {
    use super::*;
    use ark_server_net::actor_channel::ActorChannel;
    use ark_server_net::bitstream::{NetName, Rotator, UniqueNetIdRepl, Vec3};
    use ark_server_net::control::ControlMessage;
    use ark_server_net::netguid::{NetGuidCache, PackageMapClient};
    use ark_server_net::packet::NetConnection;
    use ark_server_net::stock_layouts::{CHARACTER_MOVEMENT_COMPONENT, SHOOTER_PLAYER_CONTROLLER};
    use std::net::SocketAddr;

    #[test]
    fn net_bridge_wires_stock_world_singletons_post_join_and_inbound_rpcs() {
        let mut srv = NetworkRuntime::bind(
            "127.0.0.1",
            0,
            0,
            0,
            false,
            String::new(),
            "OpenARK NetBridge Test".into(),
            "TheIsland".into(),
            "/Game/Maps/TheIslandSubMaps/TheIsland".into(),
            None,
            10,
            true,
            false,
            &[],
        )
        .expect("bind NetworkRuntime");

        // World singletons must be spawned with real stock classes.
        assert!(srv.udp.net.actors.contains_key(&srv.world_singletons.world_settings));
        assert!(srv.udp.net.actors.contains_key(&srv.world_singletons.day_cycle_manager));
        assert!(srv.udp.net.actors.contains_key(&srv.world_singletons.game_state));

        // Drive a client handshake through NMT_Join directly into `srv.udp.net`.
        let peer: SocketAddr = "127.0.0.1:59011".parse().unwrap();
        let mut client = NetConnection::new();
        let mut t = 1.0;
        client
            .send_bunch(
                ControlMessage::Hello {
                    is_little_endian: 1,
                    client_info: String::new(),
                    remote_network_version: srv.udp.net.config.network_version,
                    remote_network_features: srv.udp.net.config.network_features,
                    checksum_guid: Guid::ZERO,
                    client_checksum: 0,
                }
                .to_bunch(true),
            )
            .unwrap();
        for (_, pkt) in client.flush_net(t) {
            t += 0.01;
            let (replies, _) = srv.udp.net.on_udp_packet(peer, &pkt, t).unwrap();
            for (_, r) in replies {
                let _ = client.received_packet(&r, t).unwrap();
            }
        }
        client
            .send_bunch(
                ControlMessage::Login {
                    client_response: "OK".into(),
                    request_url: "TheIsland?Name=BridgeTester".into(),
                    unique_id: UniqueNetIdRepl::steam(76561198000000777),
                    flags: 0,
                }
                .to_bunch(false),
            )
            .unwrap();
        client.send_bunch(ControlMessage::Netspeed { net_speed: 60_000 }.to_bunch(false)).unwrap();
        client.send_bunch(ControlMessage::Join { join_token: 99 }.to_bunch(false)).unwrap();
        let mut joined_cid = None;
        for (_, pkt) in client.flush_net(t) {
            t += 0.01;
            let (replies, evs) = srv.udp.net.on_udp_packet(peer, &pkt, t).unwrap();
            for (_, r) in replies {
                let _ = client.received_packet(&r, t).unwrap();
            }
            for ev in evs {
                if let ServerEvent::PlayerJoined { connection_id, .. } = ev {
                    joined_cid = Some(connection_id);
                }
            }
        }
        let cid = joined_cid.expect("PlayerJoined");

        let guids = srv
            .spawn_stock_post_join_player(&PostJoinPlayerConfig {
                connection_id: cid,
                steam_id: 76561198000000777,
                player_id: 7,
                player_name: "BridgeTester".into(),
                tribe_name: "BridgeTribe".into(),
                targeting_team: 50_007,
                spawn_location: Vec3::new(10.0, 20.0, 96.0),
                spawn_rotation: Rotator::ZERO,
                max_health: 100.0,
                current_health: 100.0,
                max_inventory_weight: 200.0,
                base_character_level: 1,
                include_unique_id: true,
            })
            .expect("spawn_stock_post_join_player");

        // Flush initial actor channel opens so PC and Character channels exist.
        t += 0.05;
        let _ = srv.udp.net.tick_replicate(0.05, t).unwrap();
        let pc_ch_idx = srv.udp.net.clients[&cid].actor_channels[&guids.player_controller].ch_index;
        let char_ch_idx = srv.udp.net.clients[&cid].actor_channels[&guids.character].ch_index;

        // Send inbound stock RPCs (ServerAcknowledgePossession, ServerUpdateCamera,
        // ServerNotifyLoadedWorld, ServerMove, ServerMoveDual, ServerMoveOld).
        let pc_layout = SHOOTER_PLAYER_CONTROLLER.build_rep_layout();
        let pc_cache = SHOOTER_PLAYER_CONTROLLER.build_class_net_cache();
        let mv_cache = CHARACTER_MOVEMENT_COMPONENT.build_class_net_cache();
        let mut cpm = PackageMapClient::new();
        let ccache = NetGuidCache::new();
        let pc_ch = ActorChannel::new(pc_ch_idx, guids.player_controller, &pc_layout);
        let char_ch = ActorChannel::new(char_ch_idx, guids.character, &pc_layout);

        client
            .send_bunch(
                pc_ch
                    .build_rpc_bunch(
                        &pc_cache,
                        guids.player_controller,
                        "ServerAcknowledgePossession",
                        &[PropValue::Object(guids.character)],
                        &mut cpm,
                        &ccache,
                    )
                    .unwrap()
                    .0,
            )
            .unwrap();
        client
            .send_bunch(
                pc_ch
                    .build_rpc_bunch(
                        &pc_cache,
                        guids.player_controller,
                        "ServerUpdateCamera",
                        &[PropValue::Vector(Vec3::new(400.0, 500.0, 200.0)), PropValue::Int32(0)],
                        &mut cpm,
                        &ccache,
                    )
                    .unwrap()
                    .0,
            )
            .unwrap();
        client
            .send_bunch(
                pc_ch
                    .build_rpc_bunch(
                        &pc_cache,
                        guids.player_controller,
                        "ServerNotifyLoadedWorld",
                        &[PropValue::Name(NetName::Dynamic {
                            name: "/Game/Maps/TheIslandSubMaps/TheIsland".into(),
                            number: 0,
                        })],
                        &mut cpm,
                        &ccache,
                    )
                    .unwrap()
                    .0,
            )
            .unwrap();
        client
            .send_bunch(
                char_ch
                    .build_client_subobject_rpc_bunch(
                        &mv_cache,
                        guids.movement_component,
                        "ServerMove",
                        &[
                            PropValue::Float(0.5),
                            PropValue::Vector(Vec3::new(10.0, 0.0, 0.0)),
                            PropValue::Vector(Vec3::new(15.0, 20.0, 96.0)),
                            PropValue::Byte(0),
                            PropValue::Byte(0),
                            PropValue::UInt32(0),
                            PropValue::Object(NetworkGuid::INVALID),
                            PropValue::Name(NetName::Hardcoded(0)),
                            PropValue::Byte(1),
                        ],
                        &mut cpm,
                        &ccache,
                    )
                    .unwrap()
                    .0,
            )
            .unwrap();

        // All 5 stock rotation RPCs (10, 11, 13, 14, 15) on the movement subobject.
        let rot = Rotator::new(0.0, 45.0, 0.0);
        for (name, args) in [
            (
                "ServerMoveDualOnlyRotation",
                vec![
                    PropValue::Float(0.40),
                    PropValue::UInt32(0x1000),
                    PropValue::Float(0.44),
                    PropValue::Byte(1),
                    PropValue::UInt32(0x2000),
                ],
            ),
            (
                "ServerMoveDualWithRotation",
                vec![
                    PropValue::Float(0.40),
                    PropValue::Vector(Vec3::new(5.0, 0.0, 0.0)),
                    PropValue::Byte(0),
                    PropValue::UInt32(0x1000),
                    PropValue::Float(0.44),
                    PropValue::Vector(Vec3::new(10.0, 0.0, 0.0)),
                    PropValue::Vector(Vec3::new(20.0, 20.0, 96.0)),
                    PropValue::Byte(0),
                    PropValue::Byte(2),
                    PropValue::UInt32(0x3000),
                    PropValue::Object(NetworkGuid::INVALID),
                    PropValue::Name(NetName::Hardcoded(0)),
                    PropValue::Byte(1),
                    PropValue::Rotator(rot),
                    PropValue::Rotator(rot),
                ],
            ),
            (
                "ServerMoveOldWithRotation",
                vec![
                    PropValue::Float(0.30),
                    PropValue::Vector(Vec3::new(5.0, 0.0, 0.0)),
                    PropValue::Byte(0),
                    PropValue::Rotator(rot),
                ],
            ),
            (
                "ServerMoveOnlyRotation",
                vec![PropValue::Float(0.46), PropValue::Byte(3), PropValue::UInt32(0x4000)],
            ),
            (
                "ServerMoveWithRotation",
                vec![
                    PropValue::Float(0.48),
                    PropValue::Vector(Vec3::new(10.0, 0.0, 0.0)),
                    PropValue::Vector(Vec3::new(25.0, 20.0, 96.0)),
                    PropValue::Byte(0),
                    PropValue::Byte(4),
                    PropValue::UInt32(0x5000),
                    PropValue::Object(NetworkGuid::INVALID),
                    PropValue::Name(NetName::Hardcoded(0)),
                    PropValue::Byte(1),
                    PropValue::Rotator(rot),
                ],
            ),
        ] {
            client
                .send_bunch(
                    char_ch
                        .build_client_subobject_rpc_bunch(
                            &mv_cache,
                            guids.movement_component,
                            name,
                            &args,
                            &mut cpm,
                            &ccache,
                        )
                        .unwrap()
                        .0,
                )
                .unwrap();
        }

        for (_, pkt) in client.flush_net(t) {
            t += 0.01;
            let _ = srv.udp.net.on_udp_packet(peer, &pkt, t).unwrap();
        }
        srv.sync_client_rpc_state();

        let rpc_st = srv.connection_rpc_state(cid).expect("connection_rpc_state");
        assert_eq!(rpc_st.acknowledged_pawn, Some(guids.character));
        assert_eq!(
            rpc_st.loaded_world_package.as_deref(),
            Some("/Game/Maps/TheIslandSubMaps/TheIsland")
        );
        assert!(rpc_st.camera_location.is_some());
        assert_eq!(rpc_st.server_move_dual_only_rotation_count, 1);
        assert_eq!(rpc_st.server_move_dual_with_rotation_count, 1);
        assert_eq!(rpc_st.server_move_old_with_rotation_count, 1);
        assert_eq!(rpc_st.server_move_only_rotation_count, 1);
        assert_eq!(rpc_st.server_move_with_rotation_count, 1);
        assert_eq!(rpc_st.last_view, 0x5000);
        assert_eq!(rpc_st.last_client_roll, 4);
        assert_eq!(rpc_st.last_rotation.map(|r| r.yaw), Some(45.0));
        assert_eq!(srv.udp.net.clients[&cid].acknowledged_pawn_guid, Some(guids.character));

        let pending = srv.drain_rpcs();
        assert!(
            pending
                .iter()
                .any(|r| matches!(r, PendingRpc::ServerMove { connection_id, .. } if *connection_id == cid)),
            "expected queued ServerMove from CharacterMovementComponent subobject RPC"
        );
        let moves: Vec<_> = pending.iter().filter_map(|rpc| match rpc {
            PendingRpc::ServerMove { connection_id, input, .. } if *connection_id == cid => Some(input),
            _ => None,
        }).collect();
        assert_eq!(moves.len(), 4);
        let pending_move = moves[1];
        assert_eq!(pending_move.timestamp, 0.40);
        assert_eq!(pending_move.in_accel, MoveVec3::new(5.0, 0.0, 0.0));
        assert_eq!(pending_move.view, 0x1000);
        assert_eq!(pending_move.client_loc, ark_movement::SKIP_CLIENT_ERROR_CHECK_LOC);
        assert_eq!(moves[2].timestamp, 0.44);
        assert_eq!(moves[2].in_accel, MoveVec3::new(10.0, 0.0, 0.0));
        assert_eq!(moves[2].view, 0x3000);
        assert!(pending.iter().any(|rpc| matches!(rpc,
            PendingRpc::ServerMoveOld { input, .. } if input.old_timestamp == 0.30)));
        srv.a2s.stop();
    }

    #[test]
    fn stage_88_30_inbound_rpcs_chat_and_real_blueprint_world_replication() {
        let mut srv = NetworkRuntime::bind(
            "127.0.0.1",
            0,
            0,
            0,
            false,
            String::new(),
            "OpenARK 88.30 Test".into(),
            "TheIsland".into(),
            "/Game/Maps/TheIslandSubMaps/TheIsland".into(),
            None,
            10,
            true,
            false,
            &[],
        )
        .expect("bind NetworkRuntime");

        // Verify real Blueprint archetype resolution for both VFS-mapped & canonical beach classes.
        let mut vpaths = HashMap::new();
        vpaths.insert(
            "custommod_dino_bp".into(),
            "/Game/Mods/12345/CustomMod_Dino_BP.uasset".into(),
        );
        srv.set_class_vpaths(vpaths);
        let dodo_arch = srv
            .resolve_blueprint_archetype("Dodo_Character_BP_C")
            .expect("canonical Dodo archetype");
        assert_eq!(
            srv.udp.net.guid_cache.full_path(dodo_arch).as_deref(),
            Some("/Game/PrimalEarth/Dinos/Dodo/Dodo_Character_BP.Default__Dodo_Character_BP_C")
        );
        let mod_arch = srv
            .resolve_blueprint_archetype("CustomMod_Dino_BP_C")
            .expect("VFS mod archetype");
        assert_eq!(
            srv.udp.net.guid_cache.full_path(mod_arch).as_deref(),
            Some("/Game/Mods/12345/CustomMod_Dino_BP.Default__CustomMod_Dino_BP_C")
        );

        // Spawn a nearby dino & structure in `World` and verify dynamic relevancy replication.
        let mut world = World::new();
        let dodo_id = world.spawn_actor("Dodo_Character_BP_C", [100.0, 200.0, 98.0, 0.0, 45.0, 0.0]);
        let thatch_id = world.spawn_actor("ThatchFoundation_C", [300.0, 200.0, 98.0, 0.0, 0.0, 0.0]);
        let mut gp = crate::gameplay_world::GameplayWorld::new(ark_gameplay::ServerRules::default());
        gp.spawn_player_for_connection(
            &mut world,
            1,
            76561198000000777,
            "BeachTester".into(),
            NetworkGuid(100),
            NetworkGuid(101),
            [0.0, 0.0, 98.0],
        );

        let replicated_count = srv.sync_nearby_world_actors(&world, &gp);
        assert_eq!(replicated_count, 2, "expected Dodo + ThatchFoundation replicated nearby");
        assert!(srv.world_to_net_guid.contains_key(&dodo_id));
        assert!(srv.world_to_net_guid.contains_key(&thatch_id));

        // Verify ClientChatMessage, ServerReadMessageOFTheDay, ServerRequestActorItems, and
        // ServerRequestDinoOrderGroups exist in the live ClassNetCaches.
        let pc_cache = srv.udp.net.net_caches.get("ShooterPlayerController").unwrap();
        assert_eq!(pc_cache.get_by_index(128).map(|f| f.name.as_str()), Some("ClientChatMessage"));
        assert_eq!(pc_cache.get_by_index(141).map(|f| f.name.as_str()), Some("ClientFinishedReceivingActorItems"));
        assert_eq!(pc_cache.get_by_index(208).map(|f| f.name.as_str()), Some("ClientSetHUDAndInitUIScenes"));
        assert_eq!(pc_cache.get_by_index(289).map(|f| f.name.as_str()), Some("ServerReadMessageOFTheDay"));
        assert_eq!(pc_cache.get_by_index(299).map(|f| f.name.as_str()), Some("ServerRequestActorItems"));
        let ps_cache = srv.udp.net.net_caches.get("ShooterPlayerState").unwrap();
        assert_eq!(ps_cache.get_by_index(85).map(|f| f.name.as_str()), Some("ServerRequestDinoOrderGroups"));

        srv.a2s.stop();
    }

    #[test]
    fn stone_structures_resolve_archetype_and_replicate_without_vfs_index() {
        // Regression (stock-compare run-GyPPd6): with sparse Stream content the
        // VFS stem index has no loose BP `.uasset` for stone structures, and
        // the canonical fallback table lacked them, so
        // `resolve_blueprint_archetype` returned `None` and world sync silently
        // skipped every saved Wall_Stone_C (54), Floor_Stone_C (14) and
        // Ceiling_Stone_C (14) while canonical Thatch pieces spawned.
        let mut srv = NetworkRuntime::bind(
            "127.0.0.1",
            0,
            0,
            0,
            false,
            String::new(),
            "OpenARK Stone Structure Test".into(),
            "TheIsland".into(),
            "/Game/Maps/TheIslandSubMaps/TheIsland".into(),
            None,
            10,
            true,
            false,
            &[],
        )
        .expect("bind NetworkRuntime");
        // No VFS stem index at all: resolution must come from the canonical table.
        srv.set_class_vpaths(HashMap::new());

        for (class, expected_arch) in [
            (
                "Wall_Stone_C",
                "/Game/PrimalEarth/Structures/Stone/Stone_Wall/Wall_Stone.Default__Wall_Stone_C",
            ),
            (
                "Ceiling_Stone_C",
                "/Game/PrimalEarth/Structures/Stone/Stone_Ceiling/Ceiling_Stone.Default__Ceiling_Stone_C",
            ),
            (
                "Floor_Stone_C",
                "/Game/PrimalEarth/Structures/Stone/Stone_Floor/Floor_Stone.Default__Floor_Stone_C",
            ),
            (
                "Thatch_Wall_Small_C",
                "/Game/PrimalEarth/Structures/Thatch/Thatch_Wall_Small.Default__Thatch_Wall_Small_C",
            ),
            (
                "Door_Stone_C",
                "/Game/PrimalEarth/Structures/Stone/Stone_Door/Door_Stone.Default__Door_Stone_C",
            ),
            (
                "Doorframe_Stone_C",
                "/Game/PrimalEarth/Structures/Stone/Stone_Doorframe/Doorframe_Stone.Default__Doorframe_Stone_C",
            ),
            (
                "SupplyCrate_Level03_C",
                "/Game/PrimalEarth/Structures/SupplyCrate_Level03.Default__SupplyCrate_Level03_C",
            ),
        ] {
            let arch = srv
                .resolve_blueprint_archetype(class)
                .unwrap_or_else(|| panic!("canonical archetype for {class}"));
            assert_eq!(
                srv.udp.net.guid_cache.full_path(arch).as_deref(),
                Some(expected_arch),
                "{class} archetype path"
            );
        }

        // Saved stone/thatch structures near the player must enter replication
        // (not just resolve): spawn them exactly as a `.ark` load would classify.
        let mut world = World::new();
        let wall_id = world.spawn_actor("Wall_Stone_C", [300.0, 200.0, 98.0, 0.0, 45.0, 0.0]);
        let small_wall_id =
            world.spawn_actor("Thatch_Wall_Small_C", [500.0, 200.0, 98.0, 0.0, 0.0, 0.0]);
        for id in [wall_id, small_wall_id] {
            assert!(world.set_prop_str(id, "OwnerName", "Stone Tribe"));
        }
        assert!(world.set_prop_str(small_wall_id, "OwningPlayerName", "Builder"));
        srv.udp.net.load_actor_defaults(
            "/Game/PrimalEarth/Structures/Stone/Stone_Wall/Wall_Stone.Default__Wall_Stone_C\tbCanBeDamaged\tBoolProperty\tfalse\n"
        ).unwrap();
        assert_eq!(world.objects().kind_of(wall_id), Some(ObjectKind::Structure));
        assert_eq!(
            world.objects().kind_of(small_wall_id),
            Some(ObjectKind::Structure)
        );
        let mut gp = crate::gameplay_world::GameplayWorld::new(ark_gameplay::ServerRules::default());
        gp.hydrate_from_world(&mut world, 15.);
        gp.spawn_player_for_connection(
            &mut world,
            1,
            76561198000000778,
            "StoneTester".into(),
            NetworkGuid(100),
            NetworkGuid(101),
            [0.0, 0.0, 98.0],
        );

        srv.sync_nearby_world_actors(&world, &gp);
        assert!(
            srv.world_to_net_guid.contains_key(&wall_id),
            "Wall_Stone_C must replicate without a VFS archetype index"
        );
        assert!(
            srv.world_to_net_guid.contains_key(&small_wall_id),
            "Thatch_Wall_Small_C must replicate without a VFS archetype index"
        );
        let prop = |id, name| {
            let actor = &srv.udp.net.actors[&srv.world_to_net_guid[&id]];
            srv.udp.net.layouts[&actor.class_name].get_by_name(&actor.properties, name).cloned()
        };
        for id in [wall_id, small_wall_id] {
            assert_eq!(prop(id, "OwnerName"), Some(PropValue::Str("Stone Tribe".into())));
        }
        assert_eq!(prop(wall_id, "OwningPlayerName"), Some(PropValue::Str(String::new())));
        assert_eq!(prop(small_wall_id, "OwningPlayerName"), Some(PropValue::Str("Builder".into())));
        assert_eq!(prop(wall_id, "bCanBeDamaged"), Some(PropValue::Bool(false)));
        assert_eq!(prop(small_wall_id, "bCanBeDamaged"), Some(PropValue::Bool(true)));

        srv.a2s.stop();
    }

    #[test]
    fn secondary_action_routes_to_dedicated_variants_not_alt_fire() {
        // Stock: ServerStartSecondaryAction_Implementation -> StartSecondaryAction()
        // (never alt-fire). The dedicated ShooterWeapon registrations must queue
        // WeaponSecondaryAction/WeaponSecondaryStop, not WeaponFire{alt_fire:true}.
        let mut srv = NetworkRuntime::bind(
            "127.0.0.1",
            0,
            0,
            0,
            false,
            String::new(),
            "OpenARK Secondary Test".into(),
            "TheIsland".into(),
            "/Game/Maps/TheIslandSubMaps/TheIsland".into(),
            None,
            10,
            true,
            false,
            &[],
        )
        .expect("bind NetworkRuntime");

        use ark_server_net::replayout::{DecodedRpc, RpcContext};
        let weapon_guid = NetworkGuid(4242);
        let ctx = RpcContext {
            connection_id: 7,
            actor_guid: weapon_guid,
            target_guid: NetworkGuid::INVALID,
        };
        let mk = |name: &str| DecodedRpc {
            function_name: name.to_string(),
            field_net_index: 0,
            reliable: true,
            direction: RpcDirection::Server,
            args: vec![PropValue::Object(weapon_guid)],
        };
        assert!(
            srv.udp
                .net
                .rpc_router
                .dispatch("ShooterWeapon", &ctx, &mk("ServerStartSecondaryAction"))
                .expect("dispatch start secondary"),
            "ServerStartSecondaryAction must be handled by a dedicated registration"
        );
        assert!(
            srv.udp
                .net
                .rpc_router
                .dispatch("ShooterWeapon", &ctx, &mk("ServerStopSecondaryAction"))
                .expect("dispatch stop secondary"),
            "ServerStopSecondaryAction must be handled by a dedicated registration"
        );

        let pending = srv.drain_rpcs();
        assert_eq!(pending.len(), 2, "expected exactly the two secondary-action RPCs: {pending:?}");
        assert!(matches!(
            &pending[0],
            PendingRpc::WeaponSecondaryAction { connection_id: 7, weapon_guid: g } if *g == weapon_guid
        ));
        assert!(matches!(
            &pending[1],
            PendingRpc::WeaponSecondaryStop { connection_id: 7, weapon_guid: g } if *g == weapon_guid
        ));
        assert!(
            pending.iter().all(|r| !matches!(r, PendingRpc::WeaponFire { .. } | PendingRpc::WeaponStopFire { .. })),
            "secondary action must never queue alt-fire: {pending:?}"
        );
        srv.a2s.stop();
    }

    #[test]
    fn stage_145_hud_bp_and_remote_inventory_subobjects() {
        let mut srv = NetworkRuntime::bind(
            "127.0.0.1",
            0,
            0,
            0,
            false,
            String::new(),
            "OpenARK 145 Test".into(),
            "TheIsland".into(),
            "/Game/Maps/TheIslandSubMaps/TheIsland".into(),
            None,
            10,
            true,
            false,
            &[],
        )
        .expect("bind NetworkRuntime");

        // 1. Cooked Blueprint HUD + PlayerController (prevents HubWidgetClass == NULL crash on pressing I).
        assert_eq!(
            srv.udp.net.guid_cache.full_path(srv.class_shooter_hud).as_deref(),
            Some("/Game/PrimalEarth/CoreBlueprints/ShooterHudBP.ShooterHudBP_C")
        );
        assert_eq!(
            srv.udp.net.guid_cache.full_path(srv.archetype_player_controller).as_deref(),
            Some("/Game/PrimalEarth/CoreBlueprints/PlayerControllerBlueprint.Default__PlayerControllerBlueprint_C")
        );

        // 2. Dino + container structure with child PrimalInventoryComponent subobjects replicate
        // exact PrimalInventoryComponent leaf names independently of rider prediction.
        let mut vpaths = HashMap::new();
        vpaths.insert("forge".into(), "/Game/PrimalEarth/Structures/Forge.uasset".into());
        srv.set_class_vpaths(vpaths);
        let mut world = World::new();
        let dodo_id = world.spawn_actor("Dodo_Character_BP_C", [100.0, 200.0, 98.0, 0.0, 45.0, 0.0]);
        let dodo_inv = world
            .spawn_component(dodo_id, "PrimalInventoryComponent", "PrimalInventory1")
            .expect("dodo inventory component");
        let forge_id = world.spawn_actor("Forge_C", [300.0, 200.0, 98.0, 0.0, 0.0, 0.0]);
        let forge_inv = world
            .spawn_component(forge_id, "PrimalInventoryBP_Forge_C", "PrimalInventoryBP_Forge_C1")
            .expect("forge inventory component");

        assert_eq!(
            find_actor_inventory_subobject(&world, dodo_id),
            Some((
                dodo_inv,
                "PrimalInventory1".to_string(),
                "PrimalInventoryComponent".to_string()
            ))
        );
        assert_eq!(
            find_actor_inventory_subobject(&world, forge_id),
            Some((
                forge_inv,
                "PrimalInventoryBP_Forge_C1".to_string(),
                "PrimalInventoryBP_Forge_C".to_string()
            ))
        );

        let mut gp = crate::gameplay_world::GameplayWorld::new(ark_gameplay::ServerRules::default());
        gp.spawn_player_for_connection(
            &mut world,
            1,
            76561198000000777,
            "ChestTester".into(),
            NetworkGuid(100),
            NetworkGuid(101),
            [0.0, 0.0, 98.0],
        );

        let replicated_count = srv.sync_nearby_world_actors(&world, &gp);
        assert_eq!(replicated_count, 2);
        let dino = srv.world_to_net_guid[&dodo_id];
        let movement_count = |srv: &NetworkRuntime| srv.udp.net.actors[&dino].subobjects.iter()
            .filter(|sub| sub.class_name == "CharacterMovementComponent").count();
        assert_eq!(movement_count(&srv), 0);
        assert!(!srv.world_to_move_guid.contains_key(&dodo_id));
        // Exercise replication directly, independent of species-specific ride eligibility.
        let guids = srv.spawn_stock_post_join_player(&PostJoinPlayerConfig {
            connection_id: 1, steam_id: 76561198000000777, player_id: 1, player_name: "ChestTester".into(),
            tribe_name: String::new(), targeting_team: 50_001, spawn_location: Vec3::new(0.0, 0.0, 98.0),
            spawn_rotation: Rotator::ZERO, max_health: 100.0, current_health: 100.0,
            max_inventory_weight: 200.0, base_character_level: 1, include_unique_id: true,
        }).expect("player");
        srv.player_guids.insert(1, guids);
        srv.apply_dino_mount(1, dino, 1.0);
        let movement = srv.world_to_move_guid[&dodo_id];
        assert_eq!(movement_count(&srv), 1);
        assert_eq!(srv.udp.net.guid_cache.get(movement).unwrap().path_name, "CharMoveComp");
        let mounted = srv.udp.net.actors[&dino].subobjects.iter()
            .find(|sub| sub.class_name == "CharacterMovementComponent").unwrap();
        let layout = &srv.udp.net.layouts["CharacterMovementComponent"];
        for prop in ["bIsActive", "bReplicates"] {
            assert_eq!(layout.get_by_name(&mounted.properties, prop), Some(&PropValue::Bool(true)), "{prop}");
        }
        srv.apply_dino_dismount(1, dino);
        srv.apply_dino_mount(1, dino, 2.0);
        assert_eq!(srv.world_to_move_guid[&dodo_id], movement);
        assert_eq!(movement_count(&srv), 1);
        let dodo_inv_guid = *srv.world_to_inv_guid.get(&dodo_id).expect("dino inventory guid");
        let forge_inv_guid = *srv.world_to_inv_guid.get(&forge_id).expect("forge inventory guid");
        assert_eq!(srv.resolve_remote_inventory_world_id(dodo_inv_guid), Some(dodo_inv));
        assert_eq!(srv.resolve_remote_inventory_world_id(forge_inv_guid), Some(forge_inv));
        assert_eq!(
            srv.udp.net.guid_cache.get(forge_inv_guid).map(|e| e.path_name.as_str()),
            Some("PrimalInventoryBP_Forge_C1")
        );

        // 3. FItemNetInfo::ItemQuantity is 0-based on the wire (`UPrimalItem::InitFromNetInfo` adds +1).
        let pick = ark_gameplay::inventory::PrimalItem::resource(1, "PrimalItem_WeaponStonePick_C", 1, 1, 2.0);
        let net_pick = srv.build_item_net_info(&pick, Some(0), 10.0).expect("pick net info");
        assert_eq!(net_pick.item_quantity, 0, "quantity 1 must encode as 0 on the wire");
        let meat = ark_gameplay::inventory::PrimalItem::resource(2, "PrimalItemResource_Stone_C", 42, 100, 0.5);
        let net_meat = srv.build_item_net_info(&meat, Some(5), 10.0).expect("stone net info");
        assert_eq!(net_meat.item_quantity, 41, "quantity 42 must encode as 41 on the wire");

        srv.a2s.stop();
    }

    #[test]
    fn item_net_info_creation_time_preserves_saved_value_not_send_clock() {
        // Stock-compare run-GyPPd6: 318 shared ClientAddActorItem ids differed
        // only in creation_time because we sent the send-time world clock.
        // Keep the item's value (Some(0.0) for a missing property). Only new
        // runtime items may use the caller-supplied creation moment.
        let mut srv = NetworkRuntime::bind(
            "127.0.0.1",
            0,
            0,
            0,
            false,
            String::new(),
            "OpenARK CreationTime Test".into(),
            "TheIsland".into(),
            "/Game/Maps/TheIslandSubMaps/TheIsland".into(),
            None,
            10,
            true,
            false,
            &[],
        )
        .expect("bind NetworkRuntime");

        let mut saved = ark_gameplay::inventory::PrimalItem::resource(1, "PrimalItem_WeaponStonePick_C", 1, 1, 2.0);
        saved.creation_time = Some(743051.897020014);
        let net_saved = srv.build_item_net_info(&saved, None, 9999.0).expect("saved net info");
        assert_eq!(net_saved.creation_time, 743051.897020014);

        let mut delta_default = ark_gameplay::inventory::PrimalItem::resource(2, "PrimalItem_WeaponStonePick_C", 1, 1, 2.0);
        delta_default.creation_time = Some(0.0);
        let net_default = srv.build_item_net_info(&delta_default, None, 9999.0).expect("delta-default net info");
        assert_eq!(net_default.creation_time, 0.0, "delta-omitted saved items must send 0.0 like stock, not the clock");

        let fresh = ark_gameplay::inventory::PrimalItem::resource(3, "PrimalItem_WeaponStonePick_C", 1, 1, 2.0);
        let net_fresh = srv.build_item_net_info(&fresh, None, 9999.0).expect("fresh net info");
        assert_eq!(net_fresh.creation_time, 9999.0, "never-hydrated runtime items keep the caller creation moment");

        let net_engram = srv
            .build_engram_item_net_info(&crate::gameplay_world::SavedEngram {
                class: "PrimalItem_WeaponStonePick_C".into(), id: 12345, creation_time: 9999.0,
                custom_item_id: 18, slot: Some(9), quantity: 5, durability: 2.5, base_durability: 80.0,
            }, Some(9))
            .expect("engram net info");
        assert_eq!(net_engram.creation_time, 9999.0);
        assert_eq!(net_engram.slot_index, 10);
        assert_eq!(net_engram.custom_item_id, 18);
        assert_eq!(net_engram.item_quantity, 4);
        assert_eq!(net_engram.durability, 2.5);

        srv.a2s.stop();
    }

    #[test]
    fn streamed_level_channels_follow_each_viewer_and_restore_the_saved_mask() {
        use ark_server_net::{control::HandshakeState, server::ClientSession};

        let mut srv = NetworkRuntime::bind(
            "127.0.0.1", 0, 0, 0, false, String::new(), "Foliage".into(),
            "TheIsland".into(), "/Game/Maps/TheIslandSubMaps/TheIsland".into(),
            None, 10, true, false, &[],
        ).unwrap();
        let path = "/Game/Maps/North.North:PersistentLevel.InstancedFoliageActor_0";
        srv.set_foliage_visibility_actors(vec![crate::foliage_visibility::ResolvedFoliageVisibilityActor {
            static_actor_path: path.into(), package_guid: [1;16], sublevel_name: "North".into(),
            actor_name: "InstancedFoliageActor_0".into(), centroid: None,
            components: vec![("HierarchicalInstancedStaticMeshComponent_7".into(),vec![u32::MAX])],
        }]);
        for cid in [1, 2] {
            let addr = format!("127.0.0.1:{}", 28000 + cid).parse().unwrap();
            let mut client = ClientSession::new(cid, addr, 0);
            client.handshake.state = HandshakeState::Joined;
            srv.udp.net.clients.insert(cid, client);
            let guids = srv.spawn_stock_post_join_player(&PostJoinPlayerConfig {
                connection_id: cid,
                steam_id: u64::from(cid),
                player_id: cid as i32,
                player_name: format!("Viewer {cid}"),
                tribe_name: String::new(),
                targeting_team: cid as i32,
                spawn_location: NetVec3::ZERO,
                spawn_rotation: NetRotator::ZERO,
                max_health: 100.0,
                current_health: 100.0,
                max_inventory_weight: 100.0,
                base_character_level: 1,
                include_unique_id: false,
            }).unwrap();
            srv.player_guids.insert(cid, guids);
        }
        let update = |srv: &mut NetworkRuntime, cid, name: &str, number, visible, now| {
            srv.live.handle_stock_rpc(cid, "ServerUpdateLevelVisibility", &[
                PropValue::Name(NetName::Dynamic { name: name.into(), number }),
                PropValue::Bool(visible),
            ], now);
            crate::live_world_sync::emit_queued_client_events(srv, cid, now);
        };
        update(&mut srv, 1, "/Game/Other/North", 0, true, 0.0);
        update(&mut srv, 2, "/Game/Maps/North", 1, true, 0.0);
        assert!(srv.foliage_actor_guids.is_empty());

        update(&mut srv, 1, "/Game/Maps/North", 0, true, 1.0);
        let guid = srv.foliage_actor_guids[path];
        srv.udp.net.replicate_actor_for_client(2, guid, 1.0).unwrap();
        srv.udp.net.tick_replicate(0.1, 1.0).unwrap();
        let first_channel = srv.udp.net.clients[&1].actor_channels[&guid].ch_index;
        assert!(!srv.udp.net.clients[&2].actor_channels.contains_key(&guid));

        update(&mut srv, 2, "/Game/Maps/North", 0, true, 2.0);
        srv.udp.net.tick_replicate(0.1, 2.0).unwrap();
        let other_channel = srv.udp.net.clients[&2].actor_channels[&guid].ch_index;

        update(&mut srv, 1, "/game/maps/north", 0, false, 3.0);
        assert!(!srv.udp.net.clients[&1].actor_channels.contains_key(&guid));
        srv.udp.net.tick_replicate(0.1, 3.0).unwrap();
        assert!(!srv.udp.net.clients[&1].actor_channels.contains_key(&guid));
        assert_eq!(srv.udp.net.clients[&2].actor_channels[&guid].ch_index, other_channel);
        update(&mut srv, 1, "/Game/Maps/North", 0, true, 4.0);
        srv.udp.net.tick_replicate(0.1, 4.0).unwrap();

        let actor = &srv.udp.net.actors[&guid];
        assert_eq!(actor.subobjects.len(), 1);
        let sub = &actor.subobjects[0];
        let layout = srv.udp.net.layouts.get(&sub.class_name).unwrap();
        let client = &srv.udp.net.clients[&1];
        assert_ne!(client.actor_channels[&guid].ch_index, first_channel);
        assert_eq!(layout.get_by_name(&client.subobject_rep_states[&sub.guid].values, "InstancesVisibility"),
            Some(&PropValue::Array(vec![PropValue::UInt32(u32::MAX)])));
    }

    #[test]
    fn stage_147c_equip_player_weapon_spawns_shooter_weapon_and_sets_current_weapon() {
        let mut srv = NetworkRuntime::bind(
            "127.0.0.1",
            0,
            0,
            0,
            false,
            String::new(),
            "OpenARK 147C Equip Test".into(),
            "TheIsland".into(),
            "/Game/Maps/TheIslandSubMaps/TheIsland".into(),
            None,
            10,
            true,
            false,
            &[],
        )
        .expect("bind NetworkRuntime");
        let guids = srv
            .spawn_stock_post_join_player(&PostJoinPlayerConfig {
                connection_id: 1,
                steam_id: 76561198000000888,
                player_id: 7,
                player_name: "Picker".into(),
                tribe_name: String::new(),
                targeting_team: 50_007,
                spawn_location: Vec3::new(10.0, 20.0, 96.0),
                spawn_rotation: Rotator::ZERO,
                max_health: 100.0,
                current_health: 100.0,
                max_inventory_weight: 200.0,
                base_character_level: 1,
                include_unique_id: true,
            })
            .expect("spawn_stock_post_join_player");
        srv.player_guids.insert(1, guids);

        let pick = ark_gameplay::inventory::PrimalItem::resource(1, "PrimalItem_WeaponStonePick_C", 1, 1, 2.0);
        let weapon_guid = srv
            .equip_player_weapon(1, &pick, 10.0)
            .expect("stone pick equips a ShooterWeapon actor");
        assert_eq!(srv.player_weapon_guids.get(&1), Some(&weapon_guid));

        let weapon = srv.udp.net.actors.get(&weapon_guid).expect("weapon actor spawned");
        assert_eq!(weapon.class_name, "ShooterWeapon");
        assert_eq!(weapon.meta.owner_connection, Some(1));
        assert!(weapon.meta.always_relevant);
        assert_eq!(weapon.meta.net_priority, 7.2);
        let weapon_layout = srv.udp.net.layouts.get("ShooterWeapon").unwrap();
        let wp = |name: &str| weapon_layout.get_by_name(&weapon.properties, name).cloned();
        assert_eq!(wp("MyPawn"), Some(PropValue::Object(guids.character)));
        assert_eq!(wp("Owner"), Some(PropValue::Object(guids.character)));
        assert_eq!(wp("Instigator"), Some(PropValue::Object(guids.character)));
        assert_eq!(wp("TargetingTeam"), Some(PropValue::Int32(50_007)));
        assert!(matches!(wp("AssociatedItemNetInfo"), Some(PropValue::ItemNetInfo(_))));
        assert_eq!(wp("CurrentAmmo"), Some(PropValue::Int32(0)));
        assert_eq!(wp("CurrentAmmoInClip"), Some(PropValue::Int32(0)));
        assert_eq!(wp("Role"), Some(PropValue::Byte(3)));
        assert_eq!(wp("RemoteRole"), Some(PropValue::Byte(2)));

        // Pawn `CurrentWeapon` (handle 90) now points at the weapon actor.
        let char_actor = srv.udp.net.actors.get(&guids.character).unwrap();
        let char_layout = srv.udp.net.layouts.get(&char_actor.class_name).cloned().unwrap();
        assert_eq!(
            char_layout
                .property_by_handle(stock_handles::SHOOTER_CHAR_CURRENT_WEAPON)
                .map(|(_, p)| p.name.as_str()),
            Some("CurrentWeapon")
        );
        assert_eq!(
            char_layout.get_by_name(&char_actor.properties, "CurrentWeapon"),
            Some(&PropValue::Object(weapon_guid))
        );

        // A non-weapon item does not unequip the held weapon.
        let meat = ark_gameplay::inventory::PrimalItem::resource(2, "PrimalItemConsumable_RawMeat_C", 1, 1, 0.5);
        assert_eq!(srv.equip_player_weapon(1, &meat, 11.0), None);
        assert_eq!(srv.player_weapon_guids.get(&1), Some(&weapon_guid));

        let generation = srv.udp.net.actors[&guids.character].change_gen;
        let fists = srv.equip_player_fists(1, 12.0).unwrap();
        assert!(!srv.udp.net.actors.contains_key(&weapon_guid));
        assert_eq!(srv.udp.net.actors[&guids.character].change_gen, generation + 1);
        let weapon_guid = srv.equip_player_weapon(1, &pick, 13.0).unwrap();
        assert!(!srv.udp.net.actors.contains_key(&fists));
        assert_eq!(srv.udp.net.actors[&guids.character].change_gen, generation + 2);

        // Unequip clears the handle, the map entry, and the actor itself.
        srv.unequip_player_weapon(1);
        assert!(!srv.player_weapon_guids.contains_key(&1));
        assert!(!srv.udp.net.actors.contains_key(&weapon_guid));
        let char_actor = srv.udp.net.actors.get(&guids.character).unwrap();
        assert_eq!(
            char_layout.get_by_name(&char_actor.properties, "CurrentWeapon"),
            Some(&PropValue::Object(NetworkGuid::INVALID))
        );

        srv.a2s.stop();
    }

    #[test]
    fn stage_147c_dino_container_subobject_parity_and_tamed_team_normalization() {
        let mut srv = NetworkRuntime::bind(
            "127.0.0.1",
            0,
            0,
            0,
            false,
            String::new(),
            "OpenARK 147C FE Test".into(),
            "TheIsland".into(),
            "/Game/Maps/TheIslandSubMaps/TheIsland".into(),
            None,
            10,
            true,
            false,
            &[],
        )
        .expect("bind NetworkRuntime");
        let mut vpaths = HashMap::new();
        vpaths.insert("forge".into(), "/Game/PrimalEarth/Structures/Forge.uasset".into());
        srv.set_class_vpaths(vpaths);

        let mut world = World::new();
        let dodo_id = world.spawn_actor("Dodo_Character_BP_C", [100.0, 200.0, 98.0, 0.0, 45.0, 0.0]);
        srv.udp.net.load_actor_defaults(
            "/Game/PrimalEarth/Dinos/Dodo/Dodo_Character_BP.Default__Dodo_Character_BP_C\tbPreventUploading\tBoolProperty\tfalse\n\
             /Game/PrimalEarth/Dinos/Dodo/Dodo_Character_BP.Default__Dodo_Character_BP_C\tbCanBeDamaged\tBoolProperty\ttrue"
        ).unwrap();
        let created = 777756.2869661055_f64;
        for (field, time) in [("OriginalCreationTime", created), ("LastInAllyRangeTime", created + 90.0)] {
            let name = world.names_mut().intern(field);
            let ty = world.names_mut().intern("DoubleProperty");
            world.objects_mut().set_property(dodo_id, ue_archive::tagged::Property {
                name, ty, size: 8, index: 0, tag: ue_archive::tagged::Tag::None,
                value: time.to_le_bytes().to_vec(),
            });
        }
        let _dodo_inv = world
            .spawn_component(dodo_id, "PrimalInventoryComponent", "PrimalInventory1")
            .expect("dodo inventory component");
        let forge_id = world.spawn_actor("Forge_C", [300.0, 200.0, 98.0, 0.0, 0.0, 0.0]);
        let _forge_inv = world
            .spawn_component(forge_id, "PrimalInventoryBP_Forge_C", "PrimalInventoryBP_Forge_C1")
            .expect("forge inventory component");
        // Saved team below the tribe band (7) on a tamed dino: the replicated team
        // must still normalize into the >= 50_000 band so F/E gates open.
        {
            let n = world.names_mut().intern("TargetingTeam");
            let ty = world.names_mut().intern("IntProperty");
            world.objects_mut().set_property(
                dodo_id,
                ue_archive::tagged::Property {
                    name: n,
                    ty,
                    size: 4,
                    index: 0,
                    tag: ue_archive::tagged::Tag::None,
                    value: 7i32.to_le_bytes().to_vec(),
                },
            );
        }
        assert_eq!(
            find_actor_inventory_subobject(&world, dodo_id),
            Some((
                _dodo_inv,
                "PrimalInventory1".to_string(),
                "PrimalInventoryComponent".to_string()
            ))
        );

        let mut gp = crate::gameplay_world::GameplayWorld::new(ark_gameplay::ServerRules::default());
        gp.spawn_player_for_connection(
            &mut world,
            1,
            76561198000000999,
            "Tamer".into(),
            NetworkGuid(100),
            NetworkGuid(101),
            [0.0, 0.0, 98.0],
        );
        gp.dino_stubs.insert(
            dodo_id,
            crate::gameplay_world::StasisedDino {
                pos: [100.0, 200.0, 98.0],
                team: ark_ai::perception::TargetingTeam::Tribe(7),
                is_tamed: true,
                owner_tribe: Some(7),
                is_herbivore_flee: false,
                habitat: ark_ai::dino_ai::DinoHabitat::Land,
                is_land_walker: false,
                bad_floor_penetrations: 0,
                ground_clearance_z: None,
                stasis_mult: 1.0,
                tick_id: None,
            },
        );

        use ark_gameplay::status::{CharacterStatus, Stat, StatusSpeciesDefaults, StatMultipliers, STAT_COUNT};
        let mut status = CharacterStatus::new(StatusSpeciesDefaults::rex(), [0; STAT_COUNT], true,
            &StatMultipliers::official_defaults());
        status.max_values[Stat::Weight.index()] = 82.0;
        gp.statuses.insert(dodo_id, status);
        let name = world.names_mut().intern("bMaxInventoryWeightUseCharacterStatus");
        let ty = world.names_mut().intern("BoolProperty");
        world.objects_mut().set_property(_dodo_inv, ue_archive::tagged::Property {
            name, ty, size: 0, index: 0, tag: ue_archive::tagged::Tag::Bool(1), value: Vec::new(),
        });
        let replicated_count = srv.sync_nearby_world_actors(&world, &gp);
        assert_eq!(replicated_count, 2);

        let sub_prop = |srv: &NetworkRuntime, actor_guid: NetworkGuid, sub_class: &str, prop: &str| {
            let actor = srv.udp.net.actors.get(&actor_guid).expect("actor");
            let sub = actor
                .subobjects
                .iter()
                .find(|s| s.class_name == sub_class)
                .expect("subobject attached");
            let layout = srv.udp.net.layouts.get(sub_class).expect("layout");
            layout.get_by_name(&sub.properties, prop).cloned()
        };

        let dodo_guid = *srv.world_to_net_guid.get(&dodo_id).expect("dodo guid");
        let dodo_layout = srv.udp.net.layouts.get("Dino_Character_BP_C").unwrap().clone();
        {
            let actor = srv.udp.net.actors.get(&dodo_guid).unwrap();
            assert_eq!(
                dodo_layout.get_by_name(&actor.properties, "UploadEarliestValidTime"),
                Some(&PropValue::Double(created))
            );
            assert_eq!(
                dodo_layout.get_by_name(&actor.properties, "TargetingTeam"),
                Some(&PropValue::Int32(50_007))
            );
            assert_eq!(
                dodo_layout.get_by_name(&actor.properties, "bCheatForceTameRide"),
                Some(&PropValue::Bool(false))
            );
        }
        assert!(!srv.udp.net.actors[&dodo_guid].subobjects.iter()
            .any(|sub| sub.class_name == "CharacterMovementComponent"));
        for prop in ["bIsActive", "bReplicates"] {
            assert_eq!(
                sub_prop(&srv, dodo_guid, "PrimalInventoryComponent", prop),
                Some(PropValue::Bool(true)),
                "unmounted dino inventory {prop}"
            );
        }

        let forge_guid = *srv.world_to_net_guid.get(&forge_id).expect("forge guid");
        assert_eq!(
            sub_prop(&srv, forge_guid, "PrimalInventoryComponent", "bIsActive"),
            Some(PropValue::Bool(true))
        );
        assert_eq!(
            sub_prop(&srv, forge_guid, "PrimalInventoryComponent", "bReplicates"),
            Some(PropValue::Bool(true))
        );

        // Update path: a later stub team below the band re-normalizes too.
        let weight = |srv:&NetworkRuntime| sub_prop(srv,dodo_guid,"PrimalInventoryComponent","MaxInventoryWeight");
        assert_eq!(weight(&srv), Some(PropValue::Float(82.0)));
        world.set_prop_f32(dodo_id, "BabyAge", 0.25);
        gp.statuses.get_mut(&dodo_id).unwrap().max_values[Stat::Weight.index()] = 96.0;
        if let Some(stub) = gp.dino_stubs.get_mut(&dodo_id) {
            stub.team = ark_ai::perception::TargetingTeam::Tribe(9);
        }
        let _ = srv.sync_nearby_world_actors(&world, &gp);
        assert_eq!(weight(&srv), Some(PropValue::Float(96.0)));
        let actor = srv.udp.net.actors.get(&dodo_guid).unwrap();
        assert_eq!(
            dodo_layout.get_by_name(&actor.properties, "TargetingTeam"),
            Some(&PropValue::Int32(50_009))
        );
        let baby = world.names_mut().intern("bIsBaby");
        world.objects_mut().set_property(dodo_id, ue_archive::tagged::Property {
            name: baby, ty, size: 0, index: 0, tag: ue_archive::tagged::Tag::Bool(1), value: Vec::new(),
        });
        let _ = srv.sync_nearby_world_actors(&world, &gp);
        assert_eq!(weight(&srv), Some(PropValue::Float(24.0)));
        world.objects_mut().set_property(_dodo_inv, ue_archive::tagged::Property {
            name, ty, size: 0, index: 0, tag: ue_archive::tagged::Tag::Bool(0), value: Vec::new(),
        });
        gp.statuses.get_mut(&dodo_id).unwrap().infinite_weight = true;
        let _ = srv.sync_nearby_world_actors(&world, &gp);
        assert_eq!(weight(&srv), Some(PropValue::Float(24.0)));

        srv.a2s.stop();
    }

    #[test]
    fn heuristic_use_item_stats_regression_mammoth_water_ammo_skin() {
        // "mAMMOth" must never trip an ammo exclusion; saddles inherit bUseItemStats=true.
        assert!(heuristic_use_item_stats_for_class("PrimalItemArmor_MammothSaddle_C"));
        assert!(heuristic_use_item_stats_for_class("PrimalItemArmor_HideBoots_C"));
        assert!(heuristic_use_item_stats_for_class("PrimalItem_WeaponCrossbow_C"));
        // Engram fallback (Dec 18 live disconnect): Stone Club's cooked package is
        // absent from sparse Tiny content, so the engram builder's class-name
        // heuristic must still yield stats=true or the client drops the bunch.
        assert!(heuristic_use_item_stats_for_class("PrimalItem_WeaponStoneClub_C"));
        assert!(heuristic_use_item_stats_for_class("PrimalItem_WeaponStoneClub"));
        assert!(!heuristic_use_item_stats_for_class("TaxidermyTool_LR_C"));
        assert!(!heuristic_use_item_stats_for_class("PrimalItem_WeaponTaxidermyTool_C"));
        assert!(heuristic_use_item_stats_for_class("Whip_LR_C"));
        assert!(heuristic_use_item_stats_for_class("PrimalItem_WeaponWhip_C"));
        assert!(!heuristic_use_item_stats_for_class("PrimalItem_WeaponMagnifyingGlass_C"));
        assert!(!heuristic_use_item_stats_for_class("PrimalItem_WeaponSpyglass_C"));
        assert!(!heuristic_use_item_stats_for_class("PrimalItem_WeaponCompass_C"));
        assert!(!heuristic_use_item_stats_for_class("PrimalItem_WeaponPaintbrush_C"));
        assert!(!heuristic_use_item_stats_for_class("PrimalItem_WeaponBoomerang_US_C"));
        assert!(!heuristic_use_item_stats_for_class("PrimalItem_WeaponOilJar_US_C"));
        assert!(!heuristic_use_item_stats_for_class("PrimalItem_WeaponAlarmTrap_US_C"));
        assert!(!heuristic_use_item_stats_for_class("PrimalItem_WeaponPoisonTrap_US_C"));
        assert!(!heuristic_use_item_stats_for_class("PrimalItem_WeaponFishingNet_US_C"));
        // Water containers have durability but bUseItemStats=false.
        assert!(!heuristic_use_item_stats_for_class("PrimalItemConsumable_WaterJarCraftable_C"));
        assert!(!heuristic_use_item_stats_for_class("PrimalItemConsumable_WaterskinCraftable_C"));
        assert!(!heuristic_use_item_stats_for_class("PrimalItemConsumable_CanteenCraftable_C"));
        // Real ammo, skins, and structures never have item stats.
        assert!(!heuristic_use_item_stats_for_class("PrimalItemAmmo_ArrowStone_C"));
        assert!(!heuristic_use_item_stats_for_class("PrimalItemSkin_BoneHelmet_C"));
        assert!(!heuristic_use_item_stats_for_class("PrimalItemStructure_Bed_Simple_C"));
    }
}

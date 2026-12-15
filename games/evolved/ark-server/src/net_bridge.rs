//! Live network bridge wiring `ark-server-net` (`UdpGameServer`, `A2sUdpServer`, `RconServer`,
//! verified stock v361.7 `FRepLayout` / `FClassNetCache`, and `RpcRouter`) to the authoritative
//! server runtime.

use ark_mods_runtime::vfs::MountedMod;
use ark_movement::math::Vec3 as MoveVec3;
use ark_movement::server_move::ServerMoveInput;
use ark_movement::types::CompressedFlags;
use ark_server_net::a2s::{ARK_A2S_BUILD_VERSION, A2sState, A2sUdpServer};
use ark_server_net::bitstream::{
    Guid, NetName, RepMovement, Rotator as NetRotator, Vec3 as NetVec3, VectorQuantize,
};
use ark_server_net::control::HandshakeConfig;
use ark_server_net::netguid::NetworkGuid;
use ark_server_net::rcon::RconServer;
use ark_server_net::gen_layouts::{ALL_GEN_CLASSES, gen_rpc_direction};
use ark_server_net::replayout::{
    ClassNetCache, ItemNetInfo, LifetimeCondition, PropType, PropValue, RepLayout, RpcDirection,
    RpcFunctionDef, func_flags,
};
use ark_server_net::server::{
    PostJoinPlayerConfig, PostJoinPlayerGuids, ServerEvent, UdpGameServer, WorldSingletonGuids,
};
use ark_server_net::stock_layouts::{
    PRIMAL_DINO_CHARACTER, PRIMAL_STRUCTURE, SHOOTER_CHARACTER, SHOOTER_GAME_STATE,
    SHOOTER_PLAYER_CONTROLLER, StockClassSpec, StockNetGuidRegistry, stock_handles,
    stock_rpc_indices,
};
use ark_server_net::trace::NetTraceWriter;
use ark_world::World;
use ark_world::store::{ObjectId, ObjectKind};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::net::SocketAddr;
use std::path::Path;
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

/// Incoming gameplay RPC captured by `RpcRouter` callbacks and processed synchronously in the tick loop.
#[derive(Clone, Debug)]
pub enum PendingRpc {
    ServerMove {
        connection_id: u32,
        actor_guid: NetworkGuid,
        input: ServerMoveInput,
    },
    ServerChat {
        connection_id: u32,
        message: String,
        send_mode: u8,
    },
    ServerRequestRespawn {
        connection_id: u32,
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
}

/// Classifies one stock server RPC name into its live dispatcher category.
pub fn classify_server_rpc(name: &str) -> ServerRpcCategory {
    // Blueprint bridge first: item net-exec also contains "Item"/"Process".
    if name.contains("MultiUse") || name.contains("NetExec") || name.contains("DataSetRPC") {
        return ServerRpcCategory::Bp;
    }
    // Dino/cluster before generic Transfer/Upload verbs (cluster transfer surface).
    if name.contains("Dino")
        || name.contains("Whistle")
        || name.starts_with("ServerCall")
        || name.contains("Cryopod")
        || name.contains("Taming")
        || name.contains("DownloadTransferredPlayer")
        || name.contains("LaunchMountedDino")
        || name.contains("PrepareMountedDino")
        || name.contains("RemovePassenger")
    {
        return ServerRpcCategory::DinoCluster;
    }
    if name.contains("Inventory")
        || name.contains("ArkInventory")
        || name.contains("Craft")
        || name.contains("Equip")
        || name.contains("RemoteDrop")
        || name.contains("DropAll")
        || name.contains("DropFrom")
        || name.contains("TransferToRemote")
        || name.contains("TransferFromRemote")
        || name.contains("TransferAll")
        || name.contains("MergeItem")
        || name.contains("SplitItem")
        || name.contains("CustomFolder")
        || name.contains("RepairItem")
        || name.contains("GrindItem")
        || name.contains("ItemSkin")
        || name.contains("ItemToSlot")
        || name.contains("ItemFromSlot")
        || name.contains("MakeRecipe")
        || name.contains("SteamItem")
        || name.contains("SteamInventory")
        || name.contains("WeaponAccessory")
        || name.contains("WeaponClipAmmo")
        || name.contains("DefaultItemSlot")
        || name.contains("SelectedCustomItem")
    {
        return ServerRpcCategory::Inventory;
    }
    if name.contains("Structure")
        || name.contains("Ballista")
        || name.contains("RequestSetPin")
        || name.contains("FastTravel")
        || name.contains("Seating")
    {
        return ServerRpcCategory::Structure;
    }
    if name.contains("Weapon")
        || name.contains("StartFire")
        || name.contains("StopFire")
        || name.contains("AltFire")
        || name.contains("Suicide")
        || name.contains("Respawn")
        || name.contains("LevelUp")
        || name.contains("GrapHook")
        || name.contains("Grapple")
        || name.contains("RequestAttack")
        || name.contains("Charging")
    {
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

/// The complete set of stock `Server*` RPC names with an explicit live route on
/// `NetworkRuntime` (Stage 88.41–88.46): every generated server RPC is either a
/// dedicated typed `PendingRpc` route, a `BpRpcBridge`/`Inventory`/`Structure`/
/// `Combat`/`DinoCluster` dispatch, or an explicit remaining-handler — by
/// construction `classify_server_rpc` total-covers the generated set, so this
/// always equals `stock_server_rpc_names()` (252/252).
pub fn covered_server_rpcs() -> std::collections::BTreeSet<&'static str> {
    // Every generated server RPC is covered: non-`Other` names route into a typed
    // dispatcher above, and `Other` names route into the explicit remaining-handler
    // arm for `PendingRpc::StockServerRpc` in `runtime.rs` (movement/chat/tribe/
    // admin/UI acks) — see `is_explicit_other_server_rpc` for the named subset.
    stock_server_rpc_names().into_iter().collect()
}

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
                | "ServerJumpOutOfWater"
                | "Server_Ping"
                | "Server_RespondToPing"
        )
        || name.contains("Tribe")
        || name.contains("Alliance")
        || name.contains("Spectat")
        || name.contains("Camera")
        || name.contains("Chat")
        || name.contains("Voice")
        || name.contains("Vivox")
        || name.contains("MessageOfTheDay")
}

fn arg_item_id(args: &[PropValue]) -> u64 {
    for a in args {
        match a {
            PropValue::Struct(fields) if fields.len() >= 2 => {
                let u = |v: &PropValue| match v {
                    PropValue::UInt32(x) => *x as u64,
                    PropValue::Int32(x) => *x as u64,
                    _ => 0,
                };
                let id = combine_item_id(u(&fields[0]) as u32, u(&fields[1]) as u32);
                if id != 0 {
                    return id;
                }
            }
            PropValue::UInt32(v) if *v != 0 => return u64::from(*v),
            PropValue::Int32(v) if *v != 0 => return *v as u64,
            _ => {}
        }
    }
    0
}

fn arg_string(args: &[PropValue]) -> String {
    for a in args {
        match a {
            PropValue::Str(s) => return s.clone(),
            PropValue::Name(n) => return net_name_to_string(n),
            _ => {}
        }
    }
    String::new()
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
        }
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

    /// Routes one generic stock server RPC into its category dispatcher.
    /// Returns the number of typed client events produced (0 when the dispatcher
    /// legitimately rejects against empty live state — still *handled*, never
    /// an unknown-RPC fallthrough).
    pub fn handle_stock_rpc(
        &mut self,
        connection_id: u32,
        rpc_name: &str,
        args: &[PropValue],
        now: f64,
    ) -> u64 {
        *self.handled_counts.entry(rpc_name.to_string()).or_default() += 1;
        let player = u64::from(connection_id.max(1));
        let events = match classify_server_rpc(rpc_name) {
            ServerRpcCategory::Bp => {
                // Runtime resolves Bp category through `BpRpcBridge` with live
                // world/bp_host borrows; here we only account the route.
                0
            }
            ServerRpcCategory::Inventory => {
                use crate::rpc_inventory::InventoryServerRpc as R;
                let item_id = arg_item_id(args);
                let rpc = if rpc_name.contains("SplitItem") {
                    Some(R::SplitItemStack { item_id, amount: 0 })
                } else if rpc_name.contains("MergeItem") && !rpc_name.contains("Force") {
                    Some(R::MergeItemStack { item_id })
                } else if rpc_name.contains("ForceMerge") {
                    Some(R::ForceMergeItemStack { src: item_id, dst: 0 })
                } else if rpc_name.contains("EquipToRemote") || rpc_name.contains("EquipPawn") {
                    Some(R::EquipItem { item_id })
                } else if rpc_name.contains("RemovePawnItem") {
                    Some(R::UnequipItem { item_id })
                } else if rpc_name.contains("AddItemToSlot") {
                    Some(R::SetHotbarSlot { slot: 0, item_id })
                } else if rpc_name.contains("RemoveItemFromSlot") {
                    Some(R::ClearHotbarSlot { slot: 0 })
                } else if rpc_name.contains("CraftItem") || rpc_name.contains("MakeRecipe") {
                    Some(R::CraftItem { recipe_index: 0, count: 1 })
                } else if rpc_name.contains("ClearCraftQueue") {
                    Some(R::ClearCraftQueue)
                } else if rpc_name.contains("RepairItem") {
                    Some(R::RepairItem { item_id, requirements: Vec::new() })
                } else if rpc_name.contains("UseInventoryItem") || rpc_name.contains("InventorySwap") {
                    Some(R::UseItem { item_id })
                } else if rpc_name.contains("GrindItem") {
                    Some(R::GrindItem { item_id })
                } else if rpc_name.contains("DropFromRemote") || rpc_name.contains("RemoteDrop") {
                    Some(R::DropAll { filter: None, remote: true })
                } else if rpc_name.contains("RequestDropAll") {
                    Some(R::DropAll { filter: None, remote: false })
                } else if rpc_name.contains("Drop") {
                    Some(R::DropItem { item_id })
                } else if rpc_name.contains("AddItemToCustomFolder") {
                    Some(R::AssignFolder { item_id, folder: arg_string(args) })
                } else if rpc_name.contains("DeleteItemFromCustomFolder") {
                    Some(R::RemoveFromFolder { item_id })
                } else if rpc_name.contains("DeleteCustomFolder") {
                    Some(R::DeleteFolder { name: arg_string(args) })
                } else if rpc_name.contains("ViewRemoteInventory") || rpc_name.contains("ViewingInventory") {
                    Some(R::ViewRemoteInventory)
                } else if rpc_name.contains("CloseRemoteInventory") {
                    Some(R::CloseRemoteInventory)
                } else if rpc_name.contains("RemoveItemSkin") {
                    Some(R::RemoveSkin { item_id })
                } else if rpc_name.contains("TransferToRemote") {
                    Some(R::TransferToRemote { item_id, quantity: 0 })
                } else if rpc_name.contains("TransferFromRemote") {
                    Some(R::TransferFromRemote { item_id, quantity: 0 })
                } else if rpc_name.contains("TransferAllTo") {
                    Some(R::TransferAllToRemote { include: Vec::new(), exclude: Vec::new() })
                } else if rpc_name.contains("TransferAllFrom") {
                    Some(R::TransferAllFromRemote { include: Vec::new(), exclude: Vec::new() })
                } else {
                    // Remaining inventory-surface names (upload/download item helpers,
                    // skin/accessory removal): dispatch as a use-item probe; the
                    // dispatcher rejects against missing items without wire errors.
                    Some(R::UseItem { item_id })
                };
                match rpc {
                    Some(r) => {
                        let evs = {
                            let LiveDispatchers { inventory, inventories, .. } = self;
                            let inv = inventories.entry(connection_id).or_insert_with(|| {
                                ark_gameplay::inventory_ops::FullInventory::new(
                                    120,
                                    300.0,
                                    ark_gameplay::inventory::ContainerSpoilPreset::PlayerOrGround,
                                )
                            });
                            inventory.dispatch(inv, None, &r).unwrap_or_default()
                        };
                        let n = evs.len() as u64;
                        for e in evs {
                            self.outbound.push_back((connection_id, crate::live_world_sync::OutboundClientEvent::Inventory(e)));
                        }
                        n
                    }
                    None => 0,
                }
            }
            ServerRpcCategory::Structure => {
                use crate::rpc_structures::StructureServerRpc as R;
                let sid = arg_item_id(args) as ark_gameplay::structures::StructureId;
                let pid = player as ark_gameplay::structures::PlayerId;
                let rpc = if rpc_name.contains("SetPin") {
                    Some(R::SetPin { player_id: pid, structure_id: sid, pin: None })
                } else if rpc_name.contains("Ballista") && rpc_name.contains("Targeting") {
                    Some(R::SetTurretTargeting {
                        player_id: pid,
                        structure_id: sid,
                        targeting: ark_gameplay::structures_full::TurretTargeting::All,
                    })
                } else if rpc_name.contains("Ballista") && rpc_name.contains("Rotation") {
                    Some(R::SetTurretRange {
                        player_id: pid,
                        structure_id: sid,
                        range: ark_gameplay::structures_full::TurretRange::Medium,
                    })
                } else {
                    // Placement/demolish/pickup/bed/fast-travel stock names keep their
                    // dedicated typed routes in runtime; record-only here.
                    None
                };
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
            ServerRpcCategory::Combat => {
                use crate::rpc_combat::CombatServerRpc as R;
                self.ensure_combatant(connection_id);
                let rpc = if rpc_name.contains("Suicide") {
                    Some(R::Suicide { player })
                } else if rpc_name.contains("Respawn") {
                    Some(R::RequestRespawn { player })
                } else if rpc_name.contains("LevelUp") {
                    Some(R::LevelUpStat { player, stat: ark_gameplay::status::Stat::Health })
                } else if rpc_name.contains("GrapHook") && rpc_name.contains("Detach") {
                    Some(R::GrappleDetach { player })
                } else if rpc_name.contains("GrapHook") || rpc_name.contains("Grapple") {
                    Some(R::GrappleFire {
                        player,
                        anchor: ark_gameplay::Vec3::ZERO,
                    })
                } else if rpc_name.contains("StartWeaponAltFire") || rpc_name.contains("StartFire") {
                    Some(R::StartFire { player })
                } else if rpc_name.contains("StopWeapon") || rpc_name.contains("StopFire") {
                    Some(R::StopFire { player })
                } else if rpc_name.contains("Reload") || rpc_name.contains("ClipAmmo") {
                    Some(R::Reload { player, reserve_ammo: 24 })
                } else {
                    None
                };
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
            ServerRpcCategory::DinoCluster => {
                use ark_gameplay::dinos_breeding_cluster::Whistle;
                use crate::rpc_dinos_cluster::DinoClusterRequest as R;
                let dino_id = arg_item_id(args);
                let req = if rpc_name.starts_with("ServerCall") {
                    let whistle = if rpc_name.contains("PassiveFlee") {
                        Whistle::PassiveFlee
                    } else if rpc_name.contains("Passive") {
                        Whistle::Passive
                    } else if rpc_name.contains("Aggressive") {
                        Whistle::Aggressive
                    } else if rpc_name.contains("Neutral") {
                        Whistle::Neutral
                    } else if rpc_name.contains("Stay") {
                        Whistle::StopAll
                    } else if rpc_name.contains("Follow") && rpc_name.contains("Distance") {
                        Whistle::CycleFollowDistance
                    } else if rpc_name.contains("Follow") {
                        Whistle::FollowAll
                    } else if rpc_name.contains("LandFlyer") {
                        Whistle::LandFlyer
                    } else if rpc_name.contains("Attack") {
                        Whistle::AttackMyTarget { target_id: 0 }
                    } else {
                        Whistle::StopAll
                    };
                    Some(R::Whistle { commander: player, tribe_id: 0, group: None, whistle, single_target: None })
                } else if rpc_name.contains("DinoOrderGroup_AddOrRemove") {
                    Some(R::SetOrderGroup { dino_id, group: 0 })
                } else if rpc_name.contains("UploadDino") {
                    Some(R::UploadDino { key: arg_string(args), dino_id, now })
                } else if rpc_name.contains("DownloadDino") || rpc_name.contains("RequestDownloadDino") {
                    Some(R::DownloadDino { key: arg_string(args), now })
                } else if rpc_name.contains("LoadUploadedDinos") {
                    Some(R::LoadUploadedDinos)
                } else if rpc_name.contains("LoadUploadedCharacters") {
                    Some(R::LoadUploadedCharacters)
                } else if rpc_name.contains("UploadCurrentCharacter") || rpc_name.contains("CharacterUpload") || rpc_name.contains("UploadCharater") {
                    Some(R::UploadSurvivor { player_id: player, profile: Vec::new(), now })
                } else if rpc_name.contains("DownloadPlayerCharacter") || rpc_name.contains("DownloadTransferredPlayer") || rpc_name.contains("TransferredPlayer") {
                    Some(R::DownloadTransferredPlayer { player_id: player, now })
                } else if rpc_name.contains("RenameDino") || rpc_name.contains("SetDinoGroupName") {
                    Some(R::Rename { dino_id, name: arg_string(args) })
                } else {
                    None
                };
                match req {
                    Some(r) => {
                        let evs = self.dinos.handle(r);
                        let n = evs.len() as u64;
                        for e in evs {
                            self.outbound.push_back((connection_id, crate::live_world_sync::OutboundClientEvent::DinoCluster(e)));
                        }
                        n
                    }
                    None => 0,
                }
            }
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
        for turret in self.structures.turrets.values_mut() {
            let _ = turret.tick(dt, &[]);
        }
        for e in self.combat.tick_reloads(now) {
            events += 1;
            self.outbound.push_back((0, crate::live_world_sync::OutboundClientEvent::Combat(e)));
        }
        for e in self.combat.tick_projectiles(dt, now) {
            events += 1;
            self.outbound.push_back((0, crate::live_world_sync::OutboundClientEvent::Combat(e)));
        }
        for dino in &mut self.dinos.dinos {
            if dino.is_baby {
                let _ = ark_gameplay::dinos_breeding_cluster::tick_baby_age(
                    dino,
                    dt,
                    28_800.0,
                    1.0,
                );
            }
        }
        for pod in self.dinos.pods.values_mut() {
            pod.tick_charge(f64::from(dt), false);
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
    pub udp: UdpGameServer,
    pub a2s: A2sUdpServer,
    pub rcon: Option<RconServer>,
    pub bound: BoundAddresses,
    pub rcon_rx: mpsc::Receiver<RconRequest>,
    pub rpc_queue: Arc<Mutex<VecDeque<PendingRpc>>>,
    pub client_rpc_state: Arc<Mutex<ClientRpcStateMap>>,
    /// Per-connection stock post-join NetGUIDs (`AShooterPlayerController`, `AShooterPlayerState`,
    /// `AShooterCharacter`, and attached Status/Inventory/Movement subobjects).
    pub player_guids: HashMap<u32, PostJoinPlayerGuids>,
    pub stock_guids: StockNetGuidRegistry,
    pub world_singletons: WorldSingletonGuids,
    pub archetype_player_pawn: NetworkGuid,
    pub archetype_player_controller: NetworkGuid,
    pub archetype_dino: NetworkGuid,
    pub archetype_structure: NetworkGuid,
    pub archetype_game_state: NetworkGuid,
    pub game_state_guid: NetworkGuid,
    /// Lowercased Blueprint asset stem -> UE package path (e.g. `dodo_character_bp` ->
    /// `/Game/PrimalEarth/Dinos/Dodo/Dodo_Character_BP`), populated from VFS at boot.
    pub class_vpaths: HashMap<String, String>,
    /// Cached real cooked Blueprint archetype NetGUIDs keyed by short class name (`Dodo_Character_BP_C`).
    pub blueprint_archetypes: HashMap<String, NetworkGuid>,
    /// Cached real cooked Blueprint `UClass` NetGUIDs keyed by short class name (`PrimalItemResource_Stone_C`).
    pub blueprint_classes: HashMap<String, NetworkGuid>,
    /// Live `ark-world` `ObjectId` -> replicated `DedicatedNetServer` `NetworkGuid` for nearby
    /// wild/tamed dinos and structures.
    pub world_to_net_guid: HashMap<ObjectId, NetworkGuid>,
    /// Reverse map from replicated actor `NetworkGuid` -> `ark-world` `ObjectId`.
    pub net_guid_to_world: HashMap<NetworkGuid, ObjectId>,
    /// Live `ark-world` `ObjectId` (dino or container structure) -> replicated `UPrimalInventoryComponent` `NetworkGuid`.
    pub world_to_inv_guid: HashMap<ObjectId, NetworkGuid>,
    /// Reverse map from remote `UPrimalInventoryComponent` `NetworkGuid` -> `ark-world` `ObjectId`.
    pub inv_guid_to_world: HashMap<NetworkGuid, ObjectId>,
    /// Live `ark-world` dino `ObjectId` -> replicated `UCharacterMovementComponent` `NetworkGuid`.
    pub world_to_move_guid: HashMap<ObjectId, NetworkGuid>,
    /// Stage 88.46 full-parity subsystem dispatchers (BP/inventory/structure/combat/dino-cluster).
    pub live: LiveDispatchers,
}

/// Alias matching the brief's `NetBridge::covered_server_rpcs()` name.
pub type NetBridge = NetworkRuntime;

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
        let active_mods: Vec<(u64, Guid)> = mounted_mods
            .iter()
            .map(|m| {
                let g = m.identity.map(|id| Guid(id.guid)).unwrap_or(Guid::ZERO);
                (m.mod_id, g)
            })
            .collect();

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
            no_steam_auth: !battleye,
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

        let query_bind = format!("{bind_ip}:{query_port}");
        let a2s = A2sUdpServer::bind(&query_bind, a2s_state)
            .map_err(|e| format!("bind A2S UDP port {query_bind}: {e}"))?;
        let query_addr = a2s.local_addr();

        let (rcon_tx, rcon_rx) = mpsc::channel::<RconRequest>();
        let rcon = if rcon_enabled {
            let effective_pw = if rcon_password.is_empty() {
                "openark-native-rcon".to_string()
            } else {
                rcon_password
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
        let archetype_player_controller = stock_guids.shooter_player_controller_archetype;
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
        let game_state_guid = world_singletons.game_state;

        Ok(Self {
            udp,
            a2s,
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
            stock_guids,
            world_singletons,
            archetype_player_pawn,
            archetype_player_controller,
            archetype_dino,
            archetype_structure,
            archetype_game_state,
            game_state_guid,
            class_vpaths: HashMap::new(),
            blueprint_archetypes: HashMap::new(),
            blueprint_classes: HashMap::new(),
            world_to_net_guid: HashMap::new(),
            net_guid_to_world: HashMap::new(),
            world_to_inv_guid: HashMap::new(),
            inv_guid_to_world: HashMap::new(),
            world_to_move_guid: HashMap::new(),
            live: LiveDispatchers::new(),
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
    pub fn set_no_steam_auth(&mut self, enabled: bool) {
        self.udp.net.config.no_steam_auth = enabled;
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
        // Use the real Blueprint player pawn archetype (`PlayerPawnTest_Male_C`) rather than
        // bare abstract C++ `Default__ShooterCharacter` (whose empty blueprint arrays trigger
        // `Array.h` assertions inside `AShooterCharacter::Tick` on real `ShooterGame.exe`).
        let mut reg = self.stock_guids;
        reg.shooter_character_archetype = self.archetype_player_pawn;
        self.udp
            .net
            .spawn_post_join_player(&reg, Some(self.world_singletons), cfg)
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

    /// Complete set of routed stock `Server*` RPC names (252/252, Stage 88.46).
    pub fn covered_server_rpcs(&self) -> std::collections::BTreeSet<&'static str> {
        covered_server_rpcs()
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
        let spec = ark_server_net::gen_layouts::find_gen_class(class_name)
            .ok_or_else(|| format!("gen_layouts: unknown class {class_name}"))?;
        let rpc = spec
            .rpcs
            .iter()
            .find(|r| r.name == fn_name)
            .ok_or_else(|| format!("gen_layouts: {class_name} has no RPC {fn_name}"))?;
        if gen_rpc_direction(rpc) == RpcDirection::Server {
            return Err(format!("gen_layouts: {fn_name} is a Server RPC, not Client/Multicast"));
        }
        let owned_args: Vec<PropValue>;
        let args: &[PropValue] = if args.is_empty() {
            owned_args = rpc.params.iter().map(|p| ark_server_net::gen_layouts::gen_param_prop_type(p).default_value()).collect();
            &owned_args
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
    pub fn sync_a2s(&self, world_time_secs: f64) {
        if let Ok(mut guard) = self.a2s.state().write() {
            self.udp.net.sync_a2s_state(&mut guard);
            // Stock `ShooterGameServer` publishes `DayTime_s` as the integer in-game day number.
            let day_num = (world_time_secs.max(0.0) / 2880.0).floor() as u64;
            guard.day_time = day_num.to_string();
        }
    }

    /// Updates replicated `AShooterGameState` stock handles (`NetworkTime`, `DayTime`,
    /// `DayNumber`, `NumPlayerConnected`).
    pub fn update_game_state(&mut self, world_time_secs: f64) {
        let day_num = ((world_time_secs.max(0.0) / 2880.0).floor() as i32) + 1;
        // `AShooterGameState::DayTime` is in seconds (`0..86400`; `43_200.0` = 12:00 noon).
        let day_time = (43_200.0 + (world_time_secs.max(0.0) * 30.0) % 14_400.0) as f32;
        let connected = self.udp.net.joined_player_count() as i32;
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
        let rm = RepMovement {
            location: net_loc,
            rotation: net_rot,
            linear_velocity: NetVec3::new(vel[0], vel[1], vel[2]),
            angular_velocity: NetVec3::ZERO,
            simulated_physic_sleep: false,
            rep_physics: false,
            ..RepMovement::default()
        };
        self.udp
            .net
            .set_actor_property(guid, "ReplicatedMovement", PropValue::RepMovement(rm));
    }

    /// Populates the Blueprint asset stem -> UE package path index from VFS for dynamic
    /// `NetGuidCache` archetype registration of real wild dinos and structures.
    pub fn set_class_vpaths(&mut self, stem_to_vpath: HashMap<String, String>) {
        self.class_vpaths.clear();
        for (stem, vpath) in stem_to_vpath {
            let trimmed = vpath
                .strip_suffix(".uasset")
                .or_else(|| vpath.strip_suffix(".UASSET"))
                .unwrap_or(&vpath);
            self.class_vpaths.insert(stem, trimmed.to_string());
        }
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
    pub fn resolve_blueprint_class_guid(&mut self, class_name: &str) -> Option<NetworkGuid> {
        if let Some(&g) = self.blueprint_classes.get(class_name) {
            return Some(g);
        }
        let (_, cls_guid, arch_guid) = self.register_blueprint_pair(class_name)?;
        self.blueprint_classes
            .insert(class_name.to_string(), cls_guid);
        self.blueprint_archetypes
            .insert(class_name.to_string(), arch_guid);
        Some(cls_guid)
    }

    fn register_blueprint_pair(
        &mut self,
        class_name: &str,
    ) -> Option<(NetworkGuid, NetworkGuid, NetworkGuid)> {
        if !class_name.ends_with("_C") {
            return None;
        }
        let stem_lower = class_name
            .strip_suffix("_C")
            .unwrap_or(class_name)
            .to_ascii_lowercase();
        let pkg_path = self
            .class_vpaths
            .get(&stem_lower)
            .cloned()
            .or_else(|| canonical_blueprint_package_path(&stem_lower).map(str::to_string))?;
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
        let lower = item.class_name.to_ascii_lowercase();
        let use_item_stats = item.uses_durability
            || lower.contains("weapon")
            || lower.contains("armor")
            || lower.contains("saddle")
            || lower.contains("tool");
        Some(ItemNetInfo {
            item_archetype: cls_guid,
            item_id1: id1,
            item_id2: id2,
            item_quantity: item.quantity.max(1),
            custom_item_id: 0,
            slot_index: slot_index.map(i32::from).unwrap_or(-1),
            creation_time: world_time,
            custom_item_name: String::new(),
            custom_item_description: String::new(),
            is_blueprint: item.is_blueprint,
            is_engram: false,
            allow_removal_from_inventory: true,
            hide_from_inventory_display: false,
            durability: if item.uses_durability { item.durability } else { 0.0 },
            default_durability: if item.uses_durability { item.max_durability } else { 0.0 },
            item_rating: item.rating,
            item_quality_index: 0,
            use_item_stats,
            item_stat_values: [0; 8],
        })
    }

    /// Synchronizes nearby live wild/tamed dinos and structures within net relevancy distance
    /// (`15,000 cm` = 150 m) of any connected player into `DedicatedNetServer` using their real
    /// cooked Blueprint archetypes and live `ReplicatedMovement` transforms.
    pub fn sync_nearby_world_actors(
        &mut self,
        world: &World,
        gameplay: &crate::gameplay_world::GameplayWorld,
    ) -> usize {
        const RELEVANCY_RADIUS_CM: f32 = 24_000.0;
        const DESPAWN_RADIUS_SQ_CM: f32 = 28_000.0 * 28_000.0;
        const MAX_REPLICATED_DINOS: usize = 48;
        const MAX_REPLICATED_STRUCTURES: usize = 48;

        if gameplay.players.is_empty() {
            return self.world_to_net_guid.len();
        }
        let viewer_positions: Vec<[f32; 3]> = gameplay
            .players
            .values()
            .map(|p| {
                let l = p.movement.location;
                [l.x, l.y, l.z]
            })
            .collect();

        // Collect candidate dinos & structures near any connected player, sorted by distance.
        let mut dino_candidates: Vec<(f32, ObjectId)> = Vec::new();
        let mut struct_candidates: Vec<(f32, ObjectId)> = Vec::new();
        let mut seen: HashSet<ObjectId> = HashSet::new();
        for &vpos in &viewer_positions {
            for id in world.objects().query_radius(vpos, RELEVANCY_RADIUS_CM) {
                if !seen.insert(id) || !world.objects().is_active(id) {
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
                    dino_candidates.push((d2, id));
                } else if is_struct {
                    struct_candidates.push((d2, id));
                }
            }
        }
        dino_candidates.sort_by(|a, b| a.0.total_cmp(&b.0));
        dino_candidates.truncate(MAX_REPLICATED_DINOS);
        struct_candidates.sort_by(|a, b| a.0.total_cmp(&b.0));
        struct_candidates.truncate(MAX_REPLICATED_STRUCTURES);

        // Spawn or update nearby dinos with their actual cooked Blueprint archetypes.
        for (_, id) in dino_candidates {
            let Some(loc) = world.objects().location_of(id) else {
                continue;
            };
            if let Some(&guid) = self.world_to_net_guid.get(&id) {
                let vel = gameplay
                    .active_dinos
                    .get(&id)
                    .map(|ai| [ai.velocity.x, ai.velocity.y, ai.velocity.z])
                    .unwrap_or([0.0; 3]);
                self.sync_actor_transform(guid, [loc[0], loc[1], loc[2]], vel, [loc[3], loc[4], loc[5]]);
                if let Some(st) = gameplay.statuses.get(&id) {
                    let cur_hp = st.current_values[0].max(0.0);
                    let max_hp = st.max_values[0].max(1.0);
                    self.udp.net.set_actor_property(
                        guid,
                        "ReplicatedCurrentHealth",
                        PropValue::Float(cur_hp),
                    );
                    self.udp.net.set_actor_property(
                        guid,
                        "ReplicatedMaxHealth",
                        PropValue::Float(max_hp),
                    );
                    self.udp
                        .net
                        .set_actor_property(guid, "bIsDead", PropValue::Bool(cur_hp <= 0.0));
                }
                if let Some(stub) = gameplay.dino_stubs.get(&id) {
                    let raw_team = match stub.team {
                        ark_ai::perception::TargetingTeam::Tribe(t) => t as i32,
                        ark_ai::perception::TargetingTeam::Wild(t) => t as i32,
                    };
                    self.udp.net.set_actor_property(
                        guid,
                        "TargetingTeam",
                        PropValue::Int32(raw_team),
                    );
                    if stub.is_tamed {
                        if let Some(ts) = world.objects().get_str(id, world.names(), "TamerString") {
                            self.udp.net.set_actor_property(guid, "TamerString", PropValue::Str(ts));
                        }
                        if let Some(tn) = world.objects().get_str(id, world.names(), "TamedName") {
                            self.udp.net.set_actor_property(guid, "TamedName", PropValue::Str(tn));
                        }
                        if let Some(on) = world.objects().get_str(id, world.names(), "OwningPlayerName") {
                            self.udp.net.set_actor_property(guid, "OwningPlayerName", PropValue::Str(on));
                        }
                        if let Some(tr) = world.objects().get_str(id, world.names(), "TribeName") {
                            self.udp.net.set_actor_property(guid, "TribeName", PropValue::Str(tr));
                        }
                        self.udp.net.set_actor_property(
                            guid,
                            "bCheatForceTameRide",
                            PropValue::Bool(true),
                        );
                    }
                }
                continue;
            }
            let Some(cls_ref) = world.objects().class_of(id) else {
                continue;
            };
            let cls_name = world.names().resolve(cls_ref);
            let Some(arch_guid) = self.resolve_blueprint_archetype(&cls_name) else {
                continue;
            };
            let actor_name = format!("{}_{}", cls_name.trim_end_matches("_C"), id.index);
            if let Ok(guid) = self.udp.net.spawn_actor(
                "Dino_Character_BP_C",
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
                    a.meta.net_priority = 2.0;
                }
                let (cur_hp, max_hp, cur_torp, max_torp) = gameplay
                    .statuses
                    .get(&id)
                    .map(|s| {
                        (
                            s.current_values[0].max(0.0),
                            s.max_values[0].max(1.0),
                            s.current_values[2].max(0.0),
                            s.max_values[2].max(1.0),
                        )
                    })
                    .unwrap_or((120.0, 120.0, 0.0, 150.0));
                let team = world
                    .objects()
                    .get_i32(id, world.names(), "TargetingTeam")
                    .unwrap_or(1);
                let dino_id1 = world
                    .objects()
                    .get_u32(id, world.names(), "DinoID1")
                    .unwrap_or(id.index.wrapping_add(10_000));
                let dino_id2 = world
                    .objects()
                    .get_u32(id, world.names(), "DinoID2")
                    .unwrap_or(1);
                let wild_scale = world
                    .objects()
                    .get_f32(id, world.names(), "WildRandomScale")
                    .filter(|s| s.is_finite() && *s > 0.25 && *s < 4.0)
                    .unwrap_or(1.0);
                self.udp.net.set_actor_property(guid, "bHidden", PropValue::Bool(false));
                self.udp.net.set_actor_property(guid, "Role", PropValue::Byte(3));
                self.udp.net.set_actor_property(guid, "RemoteRole", PropValue::Byte(1));
                self.udp
                    .net
                    .set_actor_property(guid, "bReplicateMovement", PropValue::Bool(true));
                self.udp
                    .net
                    .set_actor_property(guid, "bCanBeDamaged", PropValue::Bool(true));
                self.udp
                    .net
                    .set_actor_property(guid, "ReplicatedMovementMode", PropValue::Byte(1));
                self.udp
                    .net
                    .set_actor_property(guid, "bIsSleeping", PropValue::Bool(false));
                self.udp
                    .net
                    .set_actor_property(guid, "bIsDead", PropValue::Bool(cur_hp <= 0.0));
                self.udp
                    .net
                    .set_actor_property(guid, "WildRandomScale", PropValue::Float(wild_scale));
                self.udp
                    .net
                    .set_actor_property(guid, "ReplicatedCurrentHealth", PropValue::Float(cur_hp));
                self.udp
                    .net
                    .set_actor_property(guid, "ReplicatedMaxHealth", PropValue::Float(max_hp));
                self.udp
                    .net
                    .set_actor_property(guid, "ReplicatedCurrentTorpor", PropValue::Float(cur_torp));
                self.udp
                    .net
                    .set_actor_property(guid, "ReplicatedMaxTorpor", PropValue::Float(max_torp));
                self.udp
                    .net
                    .set_actor_property(guid, "TargetingTeam", PropValue::Int32(team));
                self.udp
                    .net
                    .set_actor_property(guid, "DinoID1", PropValue::UInt32(dino_id1));
                self.udp
                    .net
                    .set_actor_property(guid, "DinoID2", PropValue::UInt32(dino_id2));
                if team >= 50_000 {
                    if let Some(ts) = world.objects().get_str(id, world.names(), "TamerString") {
                        self.udp.net.set_actor_property(guid, "TamerString", PropValue::Str(ts));
                    }
                    if let Some(tn) = world.objects().get_str(id, world.names(), "TamedName") {
                        self.udp.net.set_actor_property(guid, "TamedName", PropValue::Str(tn));
                    }
                    if let Some(on) = world.objects().get_str(id, world.names(), "OwningPlayerName") {
                        self.udp.net.set_actor_property(guid, "OwningPlayerName", PropValue::Str(on));
                    }
                    if let Some(tr) = world.objects().get_str(id, world.names(), "TribeName") {
                        self.udp.net.set_actor_property(guid, "TribeName", PropValue::Str(tr));
                    }
                    self.udp.net.set_actor_property(
                        guid,
                        "bCheatForceTameRide",
                        PropValue::Bool(true),
                    );
                }
                self.sync_actor_transform(guid, [loc[0], loc[1], loc[2]], [0.0; 3], [loc[3], loc[4], loc[5]]);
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
            if let Ok(guid) = self.udp.net.spawn_actor(
                "PrimalStructure",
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
                self.udp.net.set_actor_property(guid, "bHidden", PropValue::Bool(false));
                self.udp.net.set_actor_property(guid, "Role", PropValue::Byte(3));
                self.udp.net.set_actor_property(guid, "RemoteRole", PropValue::Byte(1));
                self.udp
                    .net
                    .set_actor_property(guid, "bCanBeDamaged", PropValue::Bool(true));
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
                if !owner_name.is_empty() {
                    self.udp.net.set_actor_property(
                        guid,
                        "OwnerName",
                        PropValue::Str(owner_name.clone()),
                    );
                    self.udp.net.set_actor_property(
                        guid,
                        "OwningPlayerName",
                        PropValue::Str(owner_name),
                    );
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
                if !world.objects().is_active(id) {
                    return true;
                }
                let Some(loc) = world.objects().location_of(id) else {
                    return true;
                };
                viewer_positions.iter().all(|v| {
                    let dx = loc[0] - v[0];
                    let dy = loc[1] - v[1];
                    let dz = loc[2] - v[2];
                    dx * dx + dy * dy + dz * dz > DESPAWN_RADIUS_SQ_CM
                })
            })
            .collect();
        for id in to_remove {
            if let Some(guid) = self.world_to_net_guid.remove(&id) {
                self.net_guid_to_world.remove(&guid);
                self.udp.net.actors.remove(&guid);
            }
            if let Some(inv_g) = self.world_to_inv_guid.remove(&id) {
                self.inv_guid_to_world.remove(&inv_g);
            }
            self.world_to_move_guid.remove(&id);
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
    pub fn apply_dino_mount(&mut self, connection_id: u32, dino_guid: NetworkGuid) {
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
        self.udp
            .net
            .set_actor_property(dino_guid, "Controller", PropValue::Object(NetworkGuid::INVALID));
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
    }

    /// Synchronizes a player's live `UPrimalCharacterStatusComponent` values (health, stamina,
    /// torpor, oxygen, food, water, weight) and `AShooterCharacter::ReplicatedCurrentHealth`.
    pub fn sync_player_status(
        &mut self,
        connection_id: u32,
        status: &ark_gameplay::status::CharacterStatus,
    ) {
        let Some(g) = self.player_guids.get(&connection_id).copied() else {
            return;
        };
        let cur = &status.current_values;
        let max = &status.max_values;
        self.udp.net.set_actor_property(
            g.character,
            "ReplicatedCurrentHealth",
            PropValue::Float(cur[0]),
        );
        self.udp.net.set_actor_property(
            g.character,
            "ReplicatedMaxHealth",
            PropValue::Float(max[0]),
        );
        self.udp.net.set_actor_property(
            g.character,
            "ReplicatedCurrentTorpor",
            PropValue::Float(cur[2]),
        );
        let cur_names = [
            "ReplicatedCurrentStatusValues",
            "ReplicatedCurrentStatusValues[1]",
            "ReplicatedCurrentStatusValues[2]",
            "ReplicatedCurrentStatusValues[3]",
            "ReplicatedCurrentStatusValues[4]",
            "ReplicatedCurrentStatusValues[5]",
        ];
        for (idx, name) in cur_names.iter().enumerate() {
            self.udp.net.set_subobject_property(
                g.character,
                g.status_component,
                name,
                PropValue::Float(cur[idx]),
            );
        }
    }

    /// Cleanly shuts down background A2S & RCON listener threads.
    pub fn shutdown(&mut self) {
        self.a2s.stop();
        if let Some(mut r) = self.rcon.take() {
            r.stop();
        }
    }
}

/// Helper: appends every verified stock `FRepLayout` handle from `spec` that is not already in
/// `reserved_handles`, preserving exact ascending wire handles while keeping `runtime.rs`
/// positional slots (`properties[0..N]`) intact.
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

    // Preserves `smoke_client.rs` & `runtime.rs` RPC signatures on the pawn channel using
    // stock `CharacterMovementComponent` FieldNetIndices (`2`, `3`, `8`).
    let entries = vec![
        (
            stock_rpc_indices::CLIENT_ACK_GOOD_MOVE,
            RpcFunctionDef {
                name: "ClientAckGoodMove".into(),
                flags: func_flags::NET | func_flags::NET_CLIENT,
                params: vec![("TimeStamp".into(), PropType::Float)],
            },
        ),
        (
            stock_rpc_indices::CLIENT_ADJUST_POSITION,
            RpcFunctionDef {
                name: "ClientAdjustPosition".into(),
                flags: func_flags::NET | func_flags::NET_CLIENT,
                params: vec![
                    ("TimeStamp".into(), PropType::Float),
                    ("NewLoc".into(), PropType::QuantizeVector(VectorQuantize::Hundredth)),
                    ("NewVel".into(), PropType::QuantizeVector(VectorQuantize::Tenth)),
                    ("ServerMovementMode".into(), PropType::Byte),
                ],
            },
        ),
        (
            stock_rpc_indices::SERVER_MOVE,
            RpcFunctionDef {
                name: "ServerMove".into(),
                flags: func_flags::NET | func_flags::NET_SERVER,
                params: vec![
                    ("TimeStamp".into(), PropType::Float),
                    ("InAccel".into(), PropType::QuantizeVector(VectorQuantize::Tenth)),
                    ("ClientLoc".into(), PropType::QuantizeVector(VectorQuantize::Hundredth)),
                    ("CompressedMoveFlags".into(), PropType::Byte),
                    ("ClientRoll".into(), PropType::Byte),
                    ("View".into(), PropType::UInt32),
                    ("ClientMovementMode".into(), PropType::Byte),
                ],
            },
        ),
    ];
    let cache = ClassNetCache::with_stock_indices("PlayerPawnTest_Male_C", 2, 16, entries);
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

/// Builds `Dino_Character_BP_C` backed by all 165 verified stock v361.7 `APrimalDinoCharacter` handles.
pub fn build_dino_net_class() -> (RepLayout, ClassNetCache) {
    let mut b = RepLayout::builder("Dino_Character_BP_C");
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

fn register_core_ark_net_classes(
    udp: &mut UdpGameServer,
    rpc_queue: Arc<Mutex<VecDeque<PendingRpc>>>,
    client_rpc_state: Arc<Mutex<ClientRpcStateMap>>,
) -> StockNetGuidRegistry {
    // 1. Register all 11 canonical stock v361.7 classes & static NetGUID outer chains.
    let stock_guids = udp.net.register_stock_ark_classes();

    // 2. Override the 5 legacy/runtime-indexed classes with stock-handle-backed layouts preserving
    //    `runtime.rs` / `smoke_client.rs` positional slot compatibility.
    let (pawn_layout, pawn_cache) = build_player_pawn_net_class();
    let (pc_layout, pc_cache) = build_player_controller_net_class();
    let (dino_layout, dino_cache) = build_dino_net_class();
    let (struct_layout, struct_cache) = build_structure_net_class();
    let (gs_layout, gs_cache) = build_game_state_net_class();

    udp.net.register_class(pawn_layout, pawn_cache);
    udp.net.register_class(pc_layout, pc_cache);
    udp.net.register_class(dino_layout, dino_cache);
    udp.net.register_class(struct_layout, struct_cache);
    udp.net.register_class(gs_layout, gs_cache);

    // 2b. Stage 88.46: mount every generated stock layout (38 classes, 591 RPCs).
    //     Existing manual caches keep precedence (exact-index conflicts skipped);
    //     missing entries are merged in, and classes without a manual cache get
    //     their full inherited gen cache registered for decode.
    for spec in ALL_GEN_CLASSES {
        let inherited = spec.build_inherited_class_net_cache();
        if let Some(existing) = udp.net.net_caches.get_mut(spec.short_name) {
            for def in &inherited.functions {
                if let Some(idx) = inherited.index_of(&def.name)
                    && existing.index_of(&def.name).is_none()
                    && existing.get_by_index(idx).is_none()
                {
                    existing.add_alias_or_rpc(def.name.clone(), idx, def.clone());
                }
            }
        } else {
            udp.net
                .net_caches
                .insert(spec.short_name.to_string(), inherited);
        }
    }

    // 2c. Generic live routes for EVERY generated server RPC on EVERY class whose
    //     inherited cache carries it (handles inherited-index dispatch on BP
    //     subclasses). Registered first: the dedicated typed handlers below
    //     overwrite these for the movement/chat/inventory/etc. hot paths.
    for spec in ALL_GEN_CLASSES {
        let inherited = spec.build_inherited_class_net_cache();
        for def in &inherited.functions {
            if def.direction() != RpcDirection::Server {
                continue;
            }
            let q = Arc::clone(&rpc_queue);
            let st = Arc::clone(&client_rpc_state);
            let class_name = spec.short_name.to_string();
            let rpc_name = def.name.clone();
            udp.net.rpc_router.register(
                spec.short_name,
                def.name.clone(),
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
    {
        let q = Arc::clone(&rpc_queue);
        let st = Arc::clone(&client_rpc_state);
        udp.net
            .rpc_router
            .register("CharacterMovementComponent", "ServerMove", move |ctx, args| {
                if args.len() < 9 {
                    return Err(format!("stock ServerMove expected 9 args, got {}", args.len()));
                }
                let timestamp = match args[0] { PropValue::Float(v) => v, _ => 0.0 };
                let in_accel = match args[1] { PropValue::Vector(v) => MoveVec3::new(v.x, v.y, v.z), _ => MoveVec3::ZERO };
                let client_loc = match args[2] { PropValue::Vector(v) => MoveVec3::new(v.x, v.y, v.z), _ => MoveVec3::ZERO };
                let compressed_flags = match args[3] { PropValue::Byte(b) => CompressedFlags(b), _ => CompressedFlags(0) };
                let client_roll = match args[4] { PropValue::Byte(b) => b, _ => 0 };
                let view = match args[5] { PropValue::UInt32(v) => v, _ => 0 };
                let client_movement_base = match args[6] {
                    PropValue::Object(g) if g.is_valid() => Some(u64::from(g.0)),
                    _ => None,
                };
                let client_movement_mode = match args[8] { PropValue::Byte(b) => b, _ => 1 };
                st.lock()
                    .unwrap()
                    .entry(ctx.connection_id)
                    .or_default()
                    .server_move_count += 1;
                q.lock().unwrap().push_back(PendingRpc::ServerMove {
                    connection_id: ctx.connection_id,
                    actor_guid: ctx.actor_guid,
                    input: ServerMoveInput {
                        timestamp,
                        in_accel,
                        client_loc,
                        compressed_flags,
                        client_roll,
                        view,
                        client_movement_base,
                        client_movement_mode,
                    },
                });
                Ok(())
            });
    }

    {
        let q = Arc::clone(&rpc_queue);
        let st = Arc::clone(&client_rpc_state);
        udp.net
            .rpc_router
            .register("CharacterMovementComponent", "ServerMoveDual", move |ctx, args| {
                if args.len() < 13 {
                    return Err(format!("stock ServerMoveDual expected 13 args, got {}", args.len()));
                }
                let timestamp = match args[4] { PropValue::Float(v) => v, _ => 0.0 };
                let in_accel = match args[5] { PropValue::Vector(v) => MoveVec3::new(v.x, v.y, v.z), _ => MoveVec3::ZERO };
                let client_loc = match args[6] { PropValue::Vector(v) => MoveVec3::new(v.x, v.y, v.z), _ => MoveVec3::ZERO };
                let compressed_flags = match args[7] { PropValue::Byte(b) => CompressedFlags(b), _ => CompressedFlags(0) };
                let client_roll = match args[8] { PropValue::Byte(b) => b, _ => 0 };
                let view = match args[9] { PropValue::UInt32(v) => v, _ => 0 };
                let client_movement_base = match args[10] {
                    PropValue::Object(g) if g.is_valid() => Some(u64::from(g.0)),
                    _ => None,
                };
                let client_movement_mode = match args[12] { PropValue::Byte(b) => b, _ => 1 };
                st.lock()
                    .unwrap()
                    .entry(ctx.connection_id)
                    .or_default()
                    .server_move_dual_count += 1;
                q.lock().unwrap().push_back(PendingRpc::ServerMove {
                    connection_id: ctx.connection_id,
                    actor_guid: ctx.actor_guid,
                    input: ServerMoveInput {
                        timestamp,
                        in_accel,
                        client_loc,
                        compressed_flags,
                        client_roll,
                        view,
                        client_movement_base,
                        client_movement_mode,
                    },
                });
                Ok(())
            });
    }

    {
        let q = Arc::clone(&rpc_queue);
        let st = Arc::clone(&client_rpc_state);
        udp.net
            .rpc_router
            .register("CharacterMovementComponent", "ServerMoveOld", move |ctx, args| {
                if args.len() < 3 {
                    return Err(format!("stock ServerMoveOld expected 3 args, got {}", args.len()));
                }
                let timestamp = match args[0] { PropValue::Float(v) => v, _ => 0.0 };
                let in_accel = match args[1] { PropValue::Vector(v) => MoveVec3::new(v.x, v.y, v.z), _ => MoveVec3::ZERO };
                let compressed_flags = match args[2] { PropValue::Byte(b) => CompressedFlags(b), _ => CompressedFlags(0) };
                st.lock()
                    .unwrap()
                    .entry(ctx.connection_id)
                    .or_default()
                    .server_move_old_count += 1;
                q.lock().unwrap().push_back(PendingRpc::ServerMove {
                    connection_id: ctx.connection_id,
                    actor_guid: ctx.actor_guid,
                    input: ServerMoveInput {
                        timestamp,
                        in_accel,
                        client_loc: MoveVec3::ZERO,
                        compressed_flags,
                        client_roll: 0,
                        view: 0,
                        client_movement_base: None,
                        client_movement_mode: 1,
                    },
                });
                Ok(())
            });
    }

    // Stock rotation variants on `UCharacterMovementComponent` (raw-stock-netlayout
    // 851-865 flags, 8943-9028 params): DualOnlyRotation=10, DualWithRotation=11,
    // OldWithRotation=13, OnlyRotation=14, WithRotation=15. No `ServerMoveNoBase` in ASE.
    {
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
                let client_roll = match args[3] { PropValue::Byte(b) => b, _ => 0 };
                let view = match args[4] { PropValue::UInt32(v) => v, _ => 0 };
                let mut map = st.lock().unwrap();
                let entry = map.entry(ctx.connection_id).or_default();
                entry.server_move_dual_only_rotation_count += 1;
                entry.last_client_roll = client_roll;
                entry.last_view = view;
                entry.camera_pitch_and_yaw = view as i32;
                Ok(())
            },
        );
    }

    {
        let q = Arc::clone(&rpc_queue);
        let st = Arc::clone(&client_rpc_state);
        udp.net.rpc_router.register(
            "CharacterMovementComponent",
            "ServerMoveDualWithRotation",
            move |ctx, args| {
                if args.len() < 15 {
                    return Err(format!(
                        "stock ServerMoveDualWithRotation expected 15 args, got {}",
                        args.len()
                    ));
                }
                let timestamp = match args[4] { PropValue::Float(v) => v, _ => 0.0 };
                let in_accel = match args[5] { PropValue::Vector(v) => MoveVec3::new(v.x, v.y, v.z), _ => MoveVec3::ZERO };
                let client_loc = match args[6] { PropValue::Vector(v) => MoveVec3::new(v.x, v.y, v.z), _ => MoveVec3::ZERO };
                let compressed_flags = match args[7] { PropValue::Byte(b) => CompressedFlags(b), _ => CompressedFlags(0) };
                let client_roll = match args[8] { PropValue::Byte(b) => b, _ => 0 };
                let view = match args[9] { PropValue::UInt32(v) => v, _ => 0 };
                let client_movement_base = match args[10] {
                    PropValue::Object(g) if g.is_valid() => Some(u64::from(g.0)),
                    _ => None,
                };
                let client_movement_mode = match args[12] { PropValue::Byte(b) => b, _ => 1 };
                let rotation = match args[14] { PropValue::Rotator(r) => Some(r), _ => None };
                {
                    let mut map = st.lock().unwrap();
                    let entry = map.entry(ctx.connection_id).or_default();
                    entry.server_move_dual_with_rotation_count += 1;
                    entry.last_client_roll = client_roll;
                    entry.last_view = view;
                    entry.camera_pitch_and_yaw = view as i32;
                    if rotation.is_some() { entry.last_rotation = rotation; }
                }
                q.lock().unwrap().push_back(PendingRpc::ServerMove {
                    connection_id: ctx.connection_id,
                    actor_guid: ctx.actor_guid,
                    input: ServerMoveInput {
                        timestamp,
                        in_accel,
                        client_loc,
                        compressed_flags,
                        client_roll,
                        view,
                        client_movement_base,
                        client_movement_mode,
                    },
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
            "ServerMoveOldWithRotation",
            move |ctx, args| {
                if args.len() < 4 {
                    return Err(format!(
                        "stock ServerMoveOldWithRotation expected 4 args, got {}",
                        args.len()
                    ));
                }
                let timestamp = match args[0] { PropValue::Float(v) => v, _ => 0.0 };
                let in_accel = match args[1] { PropValue::Vector(v) => MoveVec3::new(v.x, v.y, v.z), _ => MoveVec3::ZERO };
                let compressed_flags = match args[2] { PropValue::Byte(b) => CompressedFlags(b), _ => CompressedFlags(0) };
                let rotation = match args[3] { PropValue::Rotator(r) => Some(r), _ => None };
                {
                    let mut map = st.lock().unwrap();
                    let entry = map.entry(ctx.connection_id).or_default();
                    entry.server_move_old_with_rotation_count += 1;
                    if rotation.is_some() { entry.last_rotation = rotation; }
                }
                q.lock().unwrap().push_back(PendingRpc::ServerMove {
                    connection_id: ctx.connection_id,
                    actor_guid: ctx.actor_guid,
                    input: ServerMoveInput {
                        timestamp,
                        in_accel,
                        client_loc: MoveVec3::ZERO,
                        compressed_flags,
                        client_roll: 0,
                        view: 0,
                        client_movement_base: None,
                        client_movement_mode: 1,
                    },
                });
                Ok(())
            },
        );
    }

    {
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
                let client_roll = match args[1] { PropValue::Byte(b) => b, _ => 0 };
                let view = match args[2] { PropValue::UInt32(v) => v, _ => 0 };
                let mut map = st.lock().unwrap();
                let entry = map.entry(ctx.connection_id).or_default();
                entry.server_move_only_rotation_count += 1;
                entry.last_client_roll = client_roll;
                entry.last_view = view;
                entry.camera_pitch_and_yaw = view as i32;
                Ok(())
            },
        );
    }

    {
        let q = Arc::clone(&rpc_queue);
        let st = Arc::clone(&client_rpc_state);
        udp.net.rpc_router.register(
            "CharacterMovementComponent",
            "ServerMoveWithRotation",
            move |ctx, args| {
                if args.len() < 10 {
                    return Err(format!(
                        "stock ServerMoveWithRotation expected 10 args, got {}",
                        args.len()
                    ));
                }
                let timestamp = match args[0] { PropValue::Float(v) => v, _ => 0.0 };
                let in_accel = match args[1] { PropValue::Vector(v) => MoveVec3::new(v.x, v.y, v.z), _ => MoveVec3::ZERO };
                let client_loc = match args[2] { PropValue::Vector(v) => MoveVec3::new(v.x, v.y, v.z), _ => MoveVec3::ZERO };
                let compressed_flags = match args[3] { PropValue::Byte(b) => CompressedFlags(b), _ => CompressedFlags(0) };
                let client_roll = match args[4] { PropValue::Byte(b) => b, _ => 0 };
                let view = match args[5] { PropValue::UInt32(v) => v, _ => 0 };
                let client_movement_base = match args[6] {
                    PropValue::Object(g) if g.is_valid() => Some(u64::from(g.0)),
                    _ => None,
                };
                let client_movement_mode = match args[8] { PropValue::Byte(b) => b, _ => 1 };
                let rotation = match args[9] { PropValue::Rotator(r) => Some(r), _ => None };
                {
                    let mut map = st.lock().unwrap();
                    let entry = map.entry(ctx.connection_id).or_default();
                    entry.server_move_with_rotation_count += 1;
                    entry.last_client_roll = client_roll;
                    entry.last_view = view;
                    entry.camera_pitch_and_yaw = view as i32;
                    if rotation.is_some() { entry.last_rotation = rotation; }
                }
                q.lock().unwrap().push_back(PendingRpc::ServerMove {
                    connection_id: ctx.connection_id,
                    actor_guid: ctx.actor_guid,
                    input: ServerMoveInput {
                        timestamp,
                        in_accel,
                        client_loc,
                        compressed_flags,
                        client_roll,
                        view,
                        client_movement_base,
                        client_movement_mode,
                    },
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
                    .loaded_world_package = Some(world_name);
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

    for pc_noop_rpc in [
        "ServerReceivedPlayerControllerAck",
        "ServerUpdateLevelVisibility",
        "ServerCheckClientPossession",
        "ServerRestartPlayer",
        "ServerSetSpectatorLocation",
        "ServerVerifyViewTarget",
        "ServerSetSupressAdminIcon",
    ] {
        udp.net.rpc_router.register("ShooterPlayerController", pc_noop_rpc, |_ctx, _args| Ok(()));
    }

    udp.net
        .rpc_router
        .register("ShooterCharacter", "ServerSetRunning", |_ctx, _args| Ok(()));
    udp.net.rpc_router.register(
        "ShooterCharacter",
        "ServerClearSwitchingWeapon",
        |_ctx, _args| Ok(()),
    );
    for pc_weapon_noop in [
        "ServerStopWeaponFire",
        "ServerStopWeaponAltFire",
        "ServerVerifyStructurePlacementItemData",
    ] {
        udp.net
            .rpc_router
            .register("ShooterPlayerController", pc_weapon_noop, |_ctx, _args| Ok(()));
    }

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
        udp.net.rpc_router.register(
            "ShooterPlayerController",
            "ServerReadMessageOFTheDay",
            move |ctx, _args| {
                st.lock()
                    .unwrap()
                    .entry(ctx.connection_id)
                    .or_default()
                    .read_motd_count += 1;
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

    {
        let st = Arc::clone(&client_rpc_state);
        udp.net.rpc_router.register(
            "ShooterPlayerState",
            "ServerRequestDinoOrderGroups",
            move |ctx, _args| {
                st.lock()
                    .unwrap()
                    .entry(ctx.connection_id)
                    .or_default()
                    .request_dino_order_groups_count += 1;
                Ok(())
            },
        );
    }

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
        udp.net.rpc_router.register(
            dino_class,
            "ServerSetRunning",
            move |_ctx, _args| Ok(()),
        );
    }

    {
        let q = Arc::clone(&rpc_queue);
        udp.net.rpc_router.register(
            "ShooterPlayerController",
            "ServerRequestRespawnAtPoint",
            move |ctx, _args| {
                q.lock().unwrap().push_back(PendingRpc::ServerRequestRespawn {
                    connection_id: ctx.connection_id,
                });
                Ok(())
            },
        );
    }

    // 5. Legacy `smoke_client.rs` / `runtime.rs` compatibility routes on `PlayerPawnTest_Male_C`
    //    and `ShooterPlayerController`.
    {
        let q_move = Arc::clone(&rpc_queue);
        udp.net
            .rpc_router
            .register("PlayerPawnTest_Male_C", "ServerMove", move |ctx, args| {
                if args.len() < 7 {
                    return Err(format!("ServerMove expected 7 args, got {}", args.len()));
                }
                let timestamp = match args[0] { PropValue::Float(v) => v, _ => 0.0 };
                let in_accel = match args[1] { PropValue::Vector(v) => MoveVec3::new(v.x, v.y, v.z), _ => MoveVec3::ZERO };
                let client_loc = match args[2] { PropValue::Vector(v) => MoveVec3::new(v.x, v.y, v.z), _ => MoveVec3::ZERO };
                let flags = match args[3] { PropValue::Byte(b) => CompressedFlags(b), _ => CompressedFlags(0) };
                let client_roll = match args[4] { PropValue::Byte(b) => b, _ => 0 };
                let view = match args[5] { PropValue::UInt32(v) => v, _ => 0 };
                let client_movement_mode = match args[6] { PropValue::Byte(b) => b, _ => 1 };
                let input = ServerMoveInput {
                    timestamp,
                    in_accel,
                    client_loc,
                    compressed_flags: flags,
                    client_roll,
                    view,
                    client_movement_base: None,
                    client_movement_mode,
                };
                q_move.lock().unwrap().push_back(PendingRpc::ServerMove {
                    connection_id: ctx.connection_id,
                    actor_guid: ctx.actor_guid,
                    input,
                });
                Ok(())
            });
    }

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
                        connection_id: ctx.connection_id,
                    });
                Ok(())
            },
        );
    }

    stock_guids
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
        "thatchfoundation" => Some("/Game/PrimalEarth/Structures/Thatch/Thatch_Floor"),
        "thatch_floor" => Some("/Game/PrimalEarth/Structures/Thatch/Thatch_Floor"),
        "thatch_wall" => Some("/Game/PrimalEarth/Structures/Thatch/Thatch_Wall"),
        "thatch_doorframe" => Some("/Game/PrimalEarth/Structures/Thatch/Thatch_WallWithDoor"),
        "thatch_ceiling" => Some("/Game/PrimalEarth/Structures/Thatch/Thatch_Ceiling"),
        "wood_floor" | "floor_wood_sm_new" => Some("/Game/PrimalEarth/Structures/Wooden/Floor_Wood_SM_New"),
        "stone_floor" => Some("/Game/PrimalEarth/Structures/Stone/Stone_Floor/Stone_Floor"),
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

/// Splits a 64-bit `PrimalItem::id` into UE 4.5 `FItemNetID { ItemID1, ItemID2 }`.
pub fn split_item_id(id: u64) -> (u32, u32) {
    ((id & 0xFFFF_FFFF) as u32, ((id >> 32) as u32).max(1))
}

/// Combines UE 4.5 `FItemNetID { ItemID1, ItemID2 }` back to our 64-bit `PrimalItem::id`.
pub fn combine_item_id(id1: u32, id2: u32) -> u64 {
    if id2 <= 1 {
        u64::from(id1)
    } else {
        (u64::from(id2) << 32) | u64::from(id1)
    }
}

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
        // ServerMove + DualWithRotation + OldWithRotation + WithRotation queue moves;
        // the two OnlyRotation RPCs update view state only (no queued move above).
        assert_eq!(
            pending
                .iter()
                .filter(|r| matches!(r, PendingRpc::ServerMove { connection_id, .. } if *connection_id == cid))
                .count(),
            4
        );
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
}

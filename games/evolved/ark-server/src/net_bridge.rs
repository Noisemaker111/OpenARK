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

mod dispatchers;
mod rpc_types;
#[cfg(test)]
mod tests;
pub use dispatchers::LiveDispatchers;
pub use rpc_types::*;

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

mod net_tables;
pub use net_tables::*;

pub use ark_package::item_cdo::heuristic_use_item_stats_for_class;
pub use ark_gameplay::inventory::{combine_item_id, split_item_id};


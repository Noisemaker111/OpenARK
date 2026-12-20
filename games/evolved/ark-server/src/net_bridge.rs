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


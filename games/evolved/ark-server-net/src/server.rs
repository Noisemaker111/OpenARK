//! Integrated UE 4.5 / ARK dedicated server network driver (`DedicatedNetServer`).
//!
//! Connects all modules together:
//! - Per-peer `NetConnection` (reliable UDP framing, ACKs/NAKs, partial bunch reassembly)
//! - Control channel `HandshakeDriver` (`Hello -> Challenge -> Login -> Welcome -> Netspeed -> Join`)
//! - Global `NetGuidCache` + per-connection `PackageMapClient`
//! - Class `RepLayout` + `ClassNetCache` registry + `RpcRouter`
//! - `RelevancyScheduler` + per-connection `ActorChannel` replication
//! - Live `A2sState` synchronization & built-in ARK RCON command dispatch.

use crate::a2s::{A2sPlayer, A2sState};
use crate::actor_channel::{
    ActorBunchBlock, ActorChannel, ActorSpawnHeader, SubobjectRepInput,
};
use crate::bitstream::{NetName, Rotator, UniqueNetIdRepl, Vec3};
use crate::control::{
    ARK_PROJECT_ID, ControlMessage, HandshakeConfig, HandshakeDriver, HandshakeEvent, HandshakeState,
};
use crate::netguid::{NetGuidCache, NetworkGuid, PackageMapClient};
use crate::packet::{
    ARK_BUILD_ID, Bunch, CONTROL_CHANNEL_INDEX, ChannelType, NetConnection, parse_ark_preconnect,
};
use crate::rcon::format_ark_list_players;
use crate::relevancy::{NetActorMeta, RelevancyScheduler, Viewer};
use crate::replayout::{
    ClassNetCache, ItemNetInfo, PropValue, RepLayout, RepState, ReplicationFlags, RpcContext,
    RpcRouter,
};
use crate::sns::{SnsInbound, SnsTransport};
use crate::stock_layouts::{ALL_CORE_STOCK_CLASSES, StockNetGuidRegistry};
use crate::trace::{NetTraceRecord, NetTraceWriter, TraceDir, sniff_non_ue_datagram};
use std::collections::{HashMap, HashSet};
use std::net::{SocketAddr, UdpSocket};
use std::sync::Arc;

mod actor_defaults;
mod player_status;
use actor_defaults::ActorDefaults;

pub const PLAYER_CONTROLLER_NETWORK_CLASS: &str = "ShooterPlayerController";

// ASE UNetDriver::InternalProcessRemoteFunction (0x025f9375) checks
// FUNC_NetReliable before UNetConnection::IsNetReady(false). Check before
// allocating a channel or staging exports. Unknown names still go through
// the encoder so a typo cannot turn into a successful send under load.
fn skip_unreliable_rpc(conn: &NetConnection, cache: &ClassNetCache, name: &str) -> bool {
    cache.index_of(name).and_then(|i| cache.get_by_index(i)).is_some_and(|rpc| !rpc.is_reliable())
        && !conn.is_net_ready(false)
}

/// Replicated subobject component attached to a [`ReplicatedActor`] (e.g.
/// `UPrimalCharacterStatusComponent`, `UPrimalInventoryComponent`, `UCharacterMovementComponent`).
#[derive(Clone, Debug)]
pub struct ReplicatedSubobject {
    pub guid: NetworkGuid,
    pub class_guid: NetworkGuid,
    pub class_name: String,
    pub stably_named: bool,
    pub properties: Vec<PropValue>,
}

/// Replicated world actor owned by the dedicated server.
#[derive(Clone, Debug)]
pub struct ReplicatedActor {
    pub guid: NetworkGuid,
    pub archetype_guid: NetworkGuid,
    initial_defaults: ActorDefaults,
    placed_defaults: Option<Vec<PropValue>>,
    pub class_name: String,
    /// A Blueprint may extend the RPC range without changing the native
    /// property slots or the handler that owns an inherited method.
    pub rpc_table: Option<&'static str>,
    pub meta: NetActorMeta,
    pub rotation: Rotator,
    pub properties: Vec<PropValue>,
    pub subobjects: Vec<ReplicatedSubobject>,
    /// Monotonic generation bumped whenever any actor/subobject property value changes
    /// or a subobject is attached; lets open `ActorChannel`s skip O(N) property diffs
    /// when nothing mutated since the last replication.
    pub change_gen: u64,
}

/// Initial survivor identity/appearance fields that carry `COND_InitialOnly` on
/// `AShooterCharacter` (`PlayerName`, `BodyColors[0..3]`, hair growth) and must be
/// populated *before* the pawn's opening actor-channel bunch (`net_initial = true`).
#[derive(Clone, Debug)]
pub struct PostJoinPlayerAppearance {
    pub character_name: String,
    pub platform_profile_name: String,
    pub body_colors: [[f32; 4]; 3],
    pub facial_hair_growth: f32,
    pub head_hair_growth: f32,
}

impl Default for PostJoinPlayerAppearance {
    fn default() -> Self {
        Self::stock_default("")
    }
}

impl PostJoinPlayerAppearance {
    pub fn stock_default(player_name: &str) -> Self {
        Self {
            character_name: player_name.to_string(),
            platform_profile_name: player_name.to_string(),
            body_colors: [
                [0.9, 1.0, 1.0, 1.0],
                [0.31, 0.192, 0.16, 1.0],
                [0.08, 0.08152, 0.055545, 1.0],
            ],
            facial_hair_growth: 0.25,
            head_hair_growth: 0.25,
        }
    }
}

/// Configuration for the stock UE 4.5 / ARK post-`NMT_Join` initial actor-channel sequence.
#[derive(Clone, Debug)]
pub struct PostJoinPlayerConfig {
    pub connection_id: u32,
    pub steam_id: u64,
    pub player_id: i32,
    pub player_name: String,
    pub tribe_name: String,
    pub targeting_team: i32,
    pub spawn_location: Vec3,
    pub spawn_rotation: Rotator,
    pub max_health: f32,
    pub current_health: f32,
    pub max_inventory_weight: f32,
    pub base_character_level: i32,
    pub include_unique_id: bool,
}

/// NetGUIDs created by [`DedicatedNetServer::spawn_world_singletons`].
#[derive(Clone, Copy, Debug)]
pub struct WorldSingletonGuids {
    pub world_settings: NetworkGuid,
    pub day_cycle_manager: NetworkGuid,
    pub game_state: NetworkGuid,
}

/// NetGUIDs created for one joined player by [`DedicatedNetServer::spawn_post_join_player`].
#[derive(Clone, Copy, Debug)]
pub struct PostJoinPlayerGuids {
    pub player_controller: NetworkGuid,
    pub player_state: NetworkGuid,
    pub character: NetworkGuid,
    pub status_component: NetworkGuid,
    pub inventory_component: NetworkGuid,
    pub movement_component: NetworkGuid,
}

fn resolve_inventory_path(
    bytes: &[u8], client: &ClientSession,
    actors: &HashMap<NetworkGuid, ReplicatedActor>, cache: &NetGuidCache,
) -> Option<NetworkGuid> {
    let mut reader = crate::bitstream::BitReader::new(bytes, bytes.len() * 8).ok()?;
    let parent = NetworkGuid(reader.read_u32().ok()?);
    let name = reader.read_fstring().ok()?;
    if reader.bits_left() != 0 || !client.actor_channels.get(&parent)?.opened {
        return None;
    }
    let mut matches = actors.get(&parent)?.subobjects.iter().filter(|sub| {
        sub.class_name == "PrimalInventoryComponent" && cache.get(sub.guid)
            .is_some_and(|entry| entry.outer == parent && entry.path_name == name)
    });
    let guid = matches.next()?.guid;
    matches.next().is_none().then_some(guid)
}

/// One connected client session managed by [`DedicatedNetServer`].
pub struct ClientSession {
    pub id: u32,
    pub addr: SocketAddr,
    pub conn: NetConnection,
    pub handshake: HandshakeDriver,
    pub package_map: PackageMapClient,
    pub viewer: Viewer,
    pub actor_channels: HashMap<NetworkGuid, ActorChannel>,
    // The owner may still send a release between unequip and channel close.
    retiring_weapons: HashMap<NetworkGuid, ReplicatedActor>,
    pub subobject_rep_states: HashMap<NetworkGuid, RepState>,
    pub channel_to_actor: HashMap<u32, NetworkGuid>,
    next_actor_channel: u32,
    pub joined_at_secs: Option<f64>,
    pub player_controller_guid: Option<NetworkGuid>,
    pub player_state_guid: Option<NetworkGuid>,
    pub pawn_guid: Option<NetworkGuid>,
    pub acknowledged_pawn_guid: Option<NetworkGuid>,
    /// Stock `APlayerController::bAcknowledgedClientReceivedActor`: set when
    /// the client sends `ServerReceivedPlayerControllerAck` (it received its
    /// PlayerController actor). Until then stock `IsNetRelevantFor` returns
    /// false for this viewer (see `relevancy::Viewer`).
    pub client_received_actor_ack: bool,
    pub loaded_world_package: Option<String>,
    visible_streamed_levels: HashSet<String>,
    /// True when this peer initiated with ARK's 156-byte raw-UDP pre-connection packet
    /// (`UIpNetDriver::TickDispatch`), enabling strict stock BuildId/ProjectID validation.
    pub strict_ark_hello: bool,
    /// NetGUIDs exported in bunches queued on `conn` awaiting the next `flush_net` packet ID.
    pending_packet_exports: Vec<NetworkGuid>,
}

impl ClientSession {
    pub fn streamed_level_is_visible(&self, package: &str) -> bool {
        self.visible_streamed_levels.contains(package)
    }

    /// ASE UNetConnection::ClientHasInitializedLevelFor checks streamed packages
    /// against this connection's ClientVisibleLevelNames before actor relevancy.
    pub fn has_initialized_level_for(&self, actor: &NetActorMeta) -> bool {
        actor.streamed_level.as_deref().is_none_or(|package| {
            self.streamed_level_is_visible(package)
        })
    }

    pub fn new(id: u32, addr: SocketAddr, nonce: u64) -> Self {
        Self {
            id,
            addr,
            conn: NetConnection::new(),
            handshake: HandshakeDriver::new(id as i32, nonce),
            package_map: PackageMapClient::new(),
            viewer: Viewer::new(id, Vec3::ZERO, Vec3::new(1.0, 0.0, 0.0)),
            actor_channels: HashMap::new(),
            retiring_weapons: HashMap::new(),
            subobject_rep_states: HashMap::new(),
            channel_to_actor: HashMap::new(),
            next_actor_channel: 2, // 0 = Control, 1 = Voice/reserved, 2+ = Actor channels
            joined_at_secs: None,
            player_controller_guid: None,
            player_state_guid: None,
            pawn_guid: None,
            acknowledged_pawn_guid: None,
            client_received_actor_ack: false,
            loaded_world_package: None,
            visible_streamed_levels: HashSet::new(),
            strict_ark_hello: false,
            pending_packet_exports: Vec::new(),
        }
    }

    fn new_ark_preconnect(id: u32, addr: SocketAddr, nonce: u64, using_tiny_token: bool) -> Self {
        let mut conn = NetConnection::new_ark_server();
        conn.using_per_packet_tiny_token = using_tiny_token;
        Self {
            id,
            addr,
            conn,
            handshake: HandshakeDriver::new(id as i32, nonce),
            package_map: PackageMapClient::new(),
            viewer: Viewer::new(id, Vec3::ZERO, Vec3::new(1.0, 0.0, 0.0)),
            actor_channels: HashMap::new(),
            retiring_weapons: HashMap::new(),
            subobject_rep_states: HashMap::new(),
            channel_to_actor: HashMap::new(),
            next_actor_channel: 2,
            joined_at_secs: None,
            player_controller_guid: None,
            player_state_guid: None,
            pawn_guid: None,
            acknowledged_pawn_guid: None,
            client_received_actor_ack: false,
            loaded_world_package: None,
            visible_streamed_levels: HashSet::new(),
            strict_ark_hello: true,
            pending_packet_exports: Vec::new(),
        }
    }

    fn alloc_actor_channel(&mut self, guid: NetworkGuid, layout: &RepLayout) -> &mut ActorChannel {
        if !self.actor_channels.contains_key(&guid) {
            let ch_idx = self.next_actor_channel;
            self.next_actor_channel += 1;
            self.conn.open_channel(ch_idx, ChannelType::Actor);
            self.channel_to_actor.insert(ch_idx, guid);
            self.actor_channels.insert(guid, ActorChannel::new(ch_idx, guid, layout));
        }
        self.actor_channels.get_mut(&guid).unwrap()
    }
}

/// High-level server event emitted to gameplay/world code.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ServerEvent {
    PlayerJoined {
        connection_id: u32,
        steam_id: u64,
        player_name: String,
        join_token: u64,
    },
    PlayerDisconnected {
        connection_id: u32,
        reason: String,
    },
    RpcReceived {
        connection_id: u32,
        actor_guid: NetworkGuid,
        function_name: String,
    },
}

/// Interval at which an idle connection gets a real UE4 keepalive packet
/// (`NetConnection::send_keepalive`) so the client's `UNetConnection::LastReceiveTime`
/// keeps refreshing throughout long mod/map loads. SNS ACK frames alone never reach
/// UE4's `ReceivedRawPacket`, so without this the client times out during loads.
pub const UE_KEEPALIVE_INTERVAL_SECS: f64 = 0.5;

/// Full UE 4.5 / ARK dedicated server network state machine.
pub struct DedicatedNetServer {
    actor_defaults: HashMap<String, ActorDefaults>,
    player_status_layout: Option<RepLayout>,
    pub config: HandshakeConfig,
    pub guid_cache: NetGuidCache,
    pub layouts: HashMap<String, RepLayout>,
    pub net_caches: HashMap<String, ClassNetCache>,
    pub rpc_router: RpcRouter,
    pub scheduler: RelevancyScheduler,
    pub actors: HashMap<NetworkGuid, ReplicatedActor>,
    pub clients: HashMap<u32, ClientSession>,
    addr_to_client: HashMap<SocketAddr, u32>,
    next_client_id: u32,
    pub chat_log: Vec<String>,
    pub sim_time: f64,
    /// Optional structured JSONL wire tracer (`--net-trace <jsonl>`).
    pub trace: Option<Arc<NetTraceWriter>>,
    /// Valve GameNetworkingSockets v5 (`STEAMOPENSOURCE`) UDP transport multiplexer.
    pub sns: SnsTransport,
    /// Seconds a handshaking (`!Joined`) peer may stay silent before pruning. Generous
    /// (180) to cover long modded Tiny loads where the UE4 game thread is paused.
    pub initial_connect_timeout_secs: f64,
    /// Seconds a `Joined` peer may stay silent before pruning as a ghost connection.
    pub connection_timeout_secs: f64,
}

impl DedicatedNetServer {
    pub fn new(config: HandshakeConfig) -> Self {
        let mut server = Self {
            actor_defaults: HashMap::new(),
            player_status_layout: None,
            config,
            guid_cache: NetGuidCache::new(),
            layouts: HashMap::new(),
            net_caches: HashMap::new(),
            rpc_router: RpcRouter::new(),
            scheduler: RelevancyScheduler::new(),
            actors: HashMap::new(),
            clients: HashMap::new(),
            addr_to_client: HashMap::new(),
            next_client_id: 1,
            chat_log: Vec::new(),
            sim_time: 0.0,
            trace: None,
            sns: SnsTransport::new(90100000000000001),
            initial_connect_timeout_secs: 180.0,
            connection_timeout_secs: 45.0,
        };
        server.register_pdb_replicated_class_layouts();
        server
    }

    /// Registers live `RepLayout`s for all 84 PDB `GetLifetimeReplicatedProps` classes.
    pub fn register_pdb_replicated_class_layouts(&mut self) {
        for (name, layout) in crate::gen_replicated_classes::all_pdb_replicated_layouts() {
            self.layouts.insert(name.to_string(), layout);
        }
    }

    pub fn set_trace(&mut self, writer: Option<Arc<NetTraceWriter>>) {
        self.trace = writer;
    }

    #[inline]
    fn emit_trace(&self, rec: &NetTraceRecord) {
        if let Some(ref tr) = self.trace {
            tr.record(rec);
        }
    }

    pub fn register_class(&mut self, layout: RepLayout, net_cache: ClassNetCache) {
        let name = layout.class_name.clone();
        if name == "PrimalCharacterStatusComponent" {
            self.player_status_layout = Some(player_status::layout(&layout));
        }
        self.layouts.insert(name.clone(), layout);
        self.net_caches.insert(name, net_cache);
    }

    /// Registers all 10 verified stock v361.7 replicated classes plus `UCharacterMovementComponent`
    /// and their static UE 4.5 `NetGUID` package/class/archetype outer chains.
    pub fn register_stock_ark_classes(&mut self) -> StockNetGuidRegistry {
        for spec in ALL_CORE_STOCK_CLASSES {
            self.register_class(spec.build_rep_layout(), spec.build_class_net_cache());
        }
        StockNetGuidRegistry::register_all(&mut self.guid_cache)
    }

    /// Load a matching server's class defaults before spawning dynamic
    /// Blueprints. Existing actors retain their original channel baseline.
    pub fn load_actor_defaults(&mut self, text: &str) -> Result<(), String> {
        self.actor_defaults = ActorDefaults::parse(text)?;
        Ok(())
    }

    /// Spawns a dynamic replicated actor in the server world and assigns it a dynamic `NetGUID`.
    pub fn spawn_actor(
        &mut self,
        class_name: &str,
        archetype_guid: NetworkGuid,
        instance_name: impl Into<String>,
        location: Vec3,
        rotation: Rotator,
    ) -> Result<NetworkGuid, String> {
        let layout = self
            .layouts
            .get(class_name)
            .ok_or_else(|| format!("class {class_name} not registered"))?;
        let guid = self.guid_cache.assign_dynamic(NetworkGuid::INVALID, instance_name);
        let initial_defaults = if self.actor_defaults.is_empty() {
            ActorDefaults::default()
        } else {
            self.guid_cache.full_path(archetype_guid)
                .and_then(|path| self.actor_defaults.get(&path.to_ascii_lowercase()).copied())
                .unwrap_or_default()
        };
        let mut properties = layout.default_values();
        initial_defaults.apply(layout, &mut properties);
        let rpc_table = if class_name.starts_with("PrimalStructure") ||
            matches!(class_name, "PrimalBuff" | "Actor" | "MatineeActor" | "PlayerPawnTest_Male_C" | "ShooterCharacter")
        {
            self.guid_cache.full_path(archetype_guid)
                .and_then(|path| crate::inherited_rpc::binding(&path))
                .filter(|&(_, parent)| parent == class_name ||
                    (class_name.starts_with("PrimalStructure") && parent.starts_with("PrimalStructure")) ||
                    (class_name == "ShooterCharacter" && parent == "PlayerPawnTest_Male_C"))
                .map(|(key, _)| key)
                .filter(|key| self.net_caches.contains_key(*key))
        } else {
            None
        };
        let meta = NetActorMeta::new(guid, location);
        self.actors.insert(
            guid,
            ReplicatedActor {
                guid,
                archetype_guid,
                initial_defaults,
                placed_defaults: None,
                class_name: class_name.to_string(),
                rpc_table,
                meta,
                rotation,
                properties,
                subobjects: Vec::new(),
                change_gen: 1,
            },
        );
        Ok(guid)
    }

    /// Registers a stably-named level actor (such as `InstancedFoliageActor_0` inside a streamed
    /// sublevel `.umap`) with a static (odd) `NetGUID` outer chain. On the wire, its channel opens
    /// with [`ActorSpawnHeader::stably_named`] so the client resolves the existing level actor
    /// without spawning a duplicate dynamic actor.
    pub fn spawn_stably_named_actor(
        &mut self,
        class_name: &str,
        static_path: &str,
        package_guid: crate::bitstream::Guid,
        location: Vec3,
    ) -> Result<NetworkGuid, String> {
        let layout = self
            .layouts
            .get(class_name)
            .ok_or_else(|| format!("class {class_name} not registered"))?;
        let guid = self.guid_cache.register_static_path(static_path, package_guid);
        let properties = layout.default_values();
        let meta = NetActorMeta::new(guid, location);
        self.actors.insert(
            guid,
            ReplicatedActor {
                guid,
                archetype_guid: NetworkGuid::INVALID,
                initial_defaults: ActorDefaults::default(),
                placed_defaults: None,
                class_name: class_name.to_string(),
                rpc_table: None,
                meta,
                rotation: Rotator::ZERO,
                properties,
                subobjects: Vec::new(),
                change_gen: 1,
            },
        );
        Ok(guid)
    }

    /// Attaches a dynamic replicated subobject component (such as `UPrimalCharacterStatusComponent`,
    /// `UPrimalInventoryComponent`, or `UCharacterMovementComponent`) to an existing actor.
    pub fn attach_subobject(
        &mut self,
        actor_guid: NetworkGuid,
        class_name: &str,
        class_guid: NetworkGuid,
        component_name: impl Into<String>,
        stably_named: bool,
    ) -> Result<NetworkGuid, String> {
        let layout = self
            .layouts
            .get(class_name)
            .ok_or_else(|| format!("subobject class {class_name} not registered"))?;
        let properties = layout.default_values();
        let sub_guid = if stably_named {
            self.guid_cache
                .get_or_assign_static(actor_guid, component_name, None)
        } else {
            self.guid_cache.assign_dynamic(actor_guid, component_name)
        };
        let actor = self
            .actors
            .get_mut(&actor_guid)
            .ok_or_else(|| format!("parent actor {actor_guid:?} not found"))?;
        actor.subobjects.push(ReplicatedSubobject {
            guid: sub_guid,
            class_guid,
            class_name: class_name.to_string(),
            stably_named,
            properties,
        });
        actor.change_gen = actor.change_gen.wrapping_add(1).max(1);
        Ok(sub_guid)
    }

    /// Seed missing native flags before restoring saved properties. Explicit
    /// false values from the Blueprint or the save must both survive.
    pub fn seed_actor_flags(&mut self, guid: NetworkGuid, damage: bool, movement: bool) {
        let Some(actor) = self.actors.get(&guid) else { return };
        let defaults = actor.initial_defaults;
        if defaults.damage.is_none() {
            self.set_actor_property(guid, "bCanBeDamaged", PropValue::Bool(damage));
        }
        if defaults.movement.is_none() {
            self.set_actor_property(guid, "bReplicateMovement", PropValue::Bool(movement));
        }
    }

    /// Dino GetLifetimeReplicatedProps excludes the upload deadline for
    /// upload-prevented classes. A missing class sample is not permission.
    pub fn dino_prevents_upload(&self, guid: NetworkGuid) -> Option<bool> {
        self.actors.get(&guid)?.initial_defaults.prevent_uploading
    }

    /// Sets a replicated property by name on an actor.
    pub fn set_actor_property(
        &mut self,
        actor_guid: NetworkGuid,
        prop_name: &str,
        value: PropValue,
    ) -> bool {
        let Some(actor) = self.actors.get_mut(&actor_guid) else {
            return false;
        };
        let Some(layout) = self.layouts.get(&actor.class_name) else {
            return false;
        };
        let (found, changed) = layout.set_by_name_changed(&mut actor.properties, prop_name, value);
        if changed {
            actor.change_gen = actor.change_gen.wrapping_add(1).max(1);
        }
        found
    }

    /// Sets a replicated property by name on a subobject attached to `actor_guid`.
    pub fn set_subobject_property(
        &mut self,
        actor_guid: NetworkGuid,
        subobject_guid: NetworkGuid,
        prop_name: &str,
        value: PropValue,
    ) -> bool {
        let Some(actor) = self.actors.get_mut(&actor_guid) else {
            return false;
        };
        let Some(sub) = actor.subobjects.iter_mut().find(|s| s.guid == subobject_guid) else {
            return false;
        };
        let Some(layout) = self.layouts.get(&sub.class_name) else {
            return false;
        };
        let (found, changed) = layout.set_by_name_changed(&mut sub.properties, prop_name, value);
        if changed {
            actor.change_gen = actor.change_gen.wrapping_add(1).max(1);
        }
        found
    }

    /// Spawns the 3 world singletons replicated first after `NMT_Join`:
    /// 1. `AWorldSettings`
    /// 2. `ADayCycleManager`
    /// 3. `AShooterGameState`
    pub fn spawn_world_singletons(
        &mut self,
        reg: &StockNetGuidRegistry,
        session_name: &str,
        day_number: i32,
        day_time: f32,
        network_time: f64,
        is_pve: bool,
    ) -> Result<WorldSingletonGuids, String> {
        let world_settings = self.spawn_actor(
            "WorldSettings",
            reg.world_settings_archetype,
            "WorldSettings_0",
            Vec3::ZERO,
            Rotator::ZERO,
        )?;
        if let Some(ws) = self.actors.get_mut(&world_settings) {
            ws.meta.always_relevant = true;
            ws.meta.net_priority = 10.0;
        }
        self.set_actor_property(world_settings, "Role", PropValue::Byte(3));
        self.set_actor_property(world_settings, "RemoteRole", PropValue::Byte(1));
        self.set_actor_property(world_settings, "WorldGravityZ", PropValue::Float(-980.0));
        self.set_actor_property(world_settings, "TimeDilation", PropValue::Float(1.0));
        self.set_actor_property(world_settings, "MatineeTimeDilation", PropValue::Float(1.0));

        let day_cycle_manager = self.spawn_actor(
            "DayCycleManager",
            reg.day_cycle_manager_archetype,
            "DayCycleManager_0",
            Vec3::ZERO,
            Rotator::ZERO,
        )?;
        if let Some(dc) = self.actors.get_mut(&day_cycle_manager) {
            dc.meta.always_relevant = true;
            dc.meta.net_priority = 9.5;
        }
        self.set_actor_property(day_cycle_manager, "Role", PropValue::Byte(3));
        self.set_actor_property(day_cycle_manager, "RemoteRole", PropValue::Byte(1));

        let game_state = self.spawn_actor(
            "ShooterGameState",
            reg.shooter_game_state_archetype,
            "ShooterGameState_0",
            Vec3::ZERO,
            Rotator::ZERO,
        )?;
        if let Some(gs) = self.actors.get_mut(&game_state) {
            gs.meta.always_relevant = true;
            gs.meta.net_priority = 9.0;
            gs.meta.net_update_frequency = 2.0;
        }
        self.set_actor_property(game_state, "Role", PropValue::Byte(3));
        self.set_actor_property(game_state, "RemoteRole", PropValue::Byte(1));
        // `MatchState` / `bIsDediServer` are owned by `AShooterGameState`
        // (`AWorldSettings` carries neither); set them cleanly here so every
        // later force re-replication (`reassert_world_singletons_and_hud`)
        // re-sends them intact in the final map `UWorld`.
        self.set_actor_property(
            game_state,
            "MatchState",
            PropValue::Name(NetName::Dynamic { name: "InProgress".into(), number: 0 }),
        );
        self.set_actor_property(game_state, "DayNumber", PropValue::Int32(day_number));
        self.set_actor_property(game_state, "DayTime", PropValue::Float(day_time));
        self.set_actor_property(game_state, "NetworkTime", PropValue::Double(network_time));
        self.set_actor_property(game_state, "NumPlayerConnected", PropValue::Int32(0));
        self.set_actor_property(game_state, "bIsDediServer", PropValue::Bool(true));
        self.set_actor_property(game_state, "bServerPVE", PropValue::Bool(is_pve));
        self.set_actor_property(game_state, "bAllowThirdPersonPlayer", PropValue::Bool(true));
        self.set_actor_property(game_state, "bServerCrosshair", PropValue::Bool(true));
        self.set_actor_property(game_state, "bServerForceNoHUD", PropValue::Bool(false));
        self.set_actor_property(game_state, "bMapPlayerLocation", PropValue::Bool(true));
        self.set_actor_property(
            game_state,
            "ServerSessionName",
            PropValue::Str(session_name.to_string()),
        );

        Ok(WorldSingletonGuids { world_settings, day_cycle_manager, game_state })
    }

    /// Replicate world settings on the persistent level's existing actor channel.
    /// The replacement happens at boot, before any connection can see the fallback ID.
    pub fn bind_placed_world_settings(
        &mut self,
        fallback: NetworkGuid,
        cooked: &ark_package::level::WorldSettingsExport,
    ) -> Option<NetworkGuid> {
        use crate::gen_layouts::find_gen_class;

        const CLASS: &str = "WorldSettings";
        const CLASS_PATH: &str = "/Script/Engine.WorldSettings";
        let native = find_gen_class(CLASS_PATH)?;
        let mut class = find_gen_class(&cooked.class_path)?;
        while class.class_path != CLASS_PATH {
            if class.field_count != 0 || class.max_field_index != native.max_field_index {
                return None;
            }
            class = find_gen_class(class.super_class?)?;
        }
        if !self.clients.is_empty() || !fallback.is_dynamic() {
            return None;
        }
        let previous = self.actors.get(&fallback).filter(|a| a.class_name == CLASS)?;
        let layout = self.layouts.get(CLASS)?;
        let mut properties = previous.properties.clone();
        let mut meta = previous.meta.clone();
        // A placed actor already exists on the client with its cooked state.
        layout.set_by_name(&mut properties, "TimeDilation", PropValue::Float(cooked.time_dilation));
        layout.set_by_name(&mut properties, "MatineeTimeDilation", PropValue::Float(cooked.matinee_time_dilation));
        let mut defaults = properties.clone();
        layout.set_by_name(&mut defaults, "WorldGravityZ", PropValue::Float(cooked.gravity_z));
        let guid = self.spawn_stably_named_actor(CLASS, &cooked.path, crate::bitstream::Guid::from_bytes(cooked.package_guid), meta.location).ok()?;
        meta.actor_guid = guid;
        let actor = self.actors.get_mut(&guid)?;
        actor.meta = meta;
        actor.placed_defaults = Some(defaults);
        actor.properties = properties;
        self.actors.remove(&fallback);
        Some(guid)
    }

    /// Spawns a joined player's stock UE 4.5 / ARK actor set after `NMT_Join`:
    /// - `AShooterPlayerController` (`Role = Authority (3)`, `RemoteRole = AutonomousProxy (2)`, owner-only)
    /// - `AShooterPlayerState` (linked to controller, `PlayerName`, `PlayerId`, optional `UniqueID`)
    /// - `AShooterCharacter` pawn (`Role = Authority (3)`, `RemoteRole = AutonomousProxy (2)`)
    ///   with attached `UPrimalCharacterStatusComponent`, `UPrimalInventoryComponent`, and
    ///   `UCharacterMovementComponent` subobjects.
    ///
    /// Also opens the player's actor channels in exact stock order and queues the initial
    /// possession RPCs (`ClientSetViewTarget`, `ClientRestart`, `ClientGotoState`,
    /// `ClientEnableNetworkVoice`) on `AShooterPlayerController`.
    pub fn spawn_post_join_player(
        &mut self,
        reg: &StockNetGuidRegistry,
        world: Option<WorldSingletonGuids>,
        cfg: &PostJoinPlayerConfig,
    ) -> Result<PostJoinPlayerGuids, String> {
        let appearance = PostJoinPlayerAppearance::stock_default(&cfg.player_name);
        self.spawn_post_join_player_with_appearance(reg, world, cfg, &appearance)
    }

    /// Same as [`Self::spawn_post_join_player`], using restored `COND_InitialOnly` survivor
    /// appearance (`PlayerName`, `PlatformProfileName`, `BodyColors[0..3]`, hair growth) so
    /// the pawn's opening bunch (`net_initial = true`) carries the exact saved survivor look.
    pub fn spawn_post_join_player_with_appearance(
        &mut self,
        reg: &StockNetGuidRegistry,
        world: Option<WorldSingletonGuids>,
        cfg: &PostJoinPlayerConfig,
        appearance: &PostJoinPlayerAppearance,
    ) -> Result<PostJoinPlayerGuids, String> {
        let guids = self.spawn_post_join_player_staged(reg, world, cfg, appearance)?;
        self.commit_post_join_player(cfg.connection_id, world, guids);
        Ok(guids)
    }

    /// Creates a joined player's `PlayerController`, `PlayerState`, and `ShooterCharacter`
    /// (plus attached subobjects) and populates their baseline properties WITHOUT opening
    /// their actor channels yet. Callers can layer hydrated saved properties (all 700+
    /// `EngramItemBlueprints`, Level-78 `MaxStatusValues`, `MyTribeData`, insulation) onto
    /// the actors first, then call [`Self::commit_post_join_player`] so every initial
    /// property rides reliably inside each channel's opening bunch (`bOpen = true, bReliable = true`),
    /// matching stock `ShooterGameServer`.
    pub fn spawn_post_join_player_staged(
        &mut self,
        reg: &StockNetGuidRegistry,
        world: Option<WorldSingletonGuids>,
        cfg: &PostJoinPlayerConfig,
        appearance: &PostJoinPlayerAppearance,
    ) -> Result<PostJoinPlayerGuids, String> {
        let cid = cfg.connection_id;
        let pc = self.spawn_actor(
            PLAYER_CONTROLLER_NETWORK_CLASS,
            reg.shooter_player_controller_archetype,
            format!("ShooterPlayerController_{cid}"),
            cfg.spawn_location,
            cfg.spawn_rotation,
        )?;
        let ps = self.spawn_actor(
            "ShooterPlayerState",
            reg.shooter_player_state_archetype,
            format!("ShooterPlayerState_{cid}"),
            Vec3::ZERO,
            Rotator::ZERO,
        )?;
        let character = self.spawn_actor(
            "ShooterCharacter",
            reg.shooter_character_archetype,
            format!("ShooterCharacter_{cid}"),
            cfg.spawn_location,
            cfg.spawn_rotation,
        )?;

        // All 3 components exist on `PlayerPawnTest_Male_C` as stably-named subobjects
        // (`PlayerCharacterStatus`, `PrimalInventory1`, `CharMoveComp` — verified from cooked
        // `PlayerPawnTest.uasset` / `PlayerPawnTest_Male.uasset`); using `stably_named = true`
        // resolves them via `StaticFindObject(Actor, Name)` instead of calling `NewObject`
        // (whose `UPrimalInventoryComponent::OnRegister` at `0x1407541f0` would overwrite
        // `PlayerPawn->MyInventoryComponent` with a bare 0-slot C++ instance and assert
        // `ItemSlots[0]` out-of-bounds in `AShooterCharacter::Tick`).
        let status_component = self.attach_subobject(
            character,
            "PrimalCharacterStatusComponent",
            reg.status_component_class,
            "PlayerCharacterStatus",
            true,
        )?;
        let inventory_component = self.attach_subobject(
            character,
            "PrimalInventoryComponent",
            reg.inventory_component_class,
            "PrimalInventory1",
            true,
        )?;
        let movement_component = self.attach_subobject(
            character,
            "CharacterMovementComponent",
            reg.movement_component_class,
            "CharMoveComp",
            true,
        )?;

        // Configure relevancy & priorities matching UE 4.5 initial replication order:
        // WorldSettings (10.0) -> DayCycleManager (9.5) -> GameState (9.0) ->
        // PlayerController (8.5) -> PlayerState (8.0) -> ShooterCharacter (7.5) -> nearby actors.
        if let Some(a) = self.actors.get_mut(&pc) {
            a.meta.owner_connection = Some(cid);
            a.meta.only_relevant_to_owner = true;
            a.meta.net_priority = 8.5;
        }
        if let Some(a) = self.actors.get_mut(&ps) {
            a.meta.owner_connection = Some(cid);
            a.meta.always_relevant = true;
            a.meta.net_priority = 8.0;
        }
        if let Some(a) = self.actors.get_mut(&character) {
            a.meta.owner_connection = Some(cid);
            a.meta.always_relevant = true;
            a.meta.net_priority = 7.5;
        }

        // Populate `AShooterPlayerController` stock handles.
        self.set_actor_property(pc, "Role", PropValue::Byte(3));
        self.set_actor_property(pc, "RemoteRole", PropValue::Byte(2));
        self.set_actor_property(pc, "TargetingTeam", PropValue::Int32(cfg.targeting_team));
        self.set_actor_property(pc, "PlayerState", PropValue::Object(ps));
        self.set_actor_property(pc, "Pawn", PropValue::Object(character));
        self.set_actor_property(
            pc,
            "CurrentPlayerCharacterLocation",
            PropValue::Vector(cfg.spawn_location),
        );

        // Populate `AShooterPlayerState` stock handles.
        self.set_actor_property(ps, "Role", PropValue::Byte(3));
        self.set_actor_property(ps, "RemoteRole", PropValue::Byte(1));
        self.set_actor_property(ps, "Owner", PropValue::Object(pc));
        self.set_actor_property(ps, "TargetingTeam", PropValue::Int32(cfg.targeting_team));
        self.set_actor_property(ps, "PlayerName", PropValue::Str(cfg.player_name.clone()));
        self.set_actor_property(ps, "PlayerId", PropValue::Int32(cfg.player_id));
        // Stock `AShooterPlayerState::StartTime` (seconds since world start) and
        // `FPlayerData::SavedNetworkAddress` (peer IP): both are in the stock PlayerState
        // RepLayout and must replicate on initial spawn (never default 0/empty).
        let start_time = if self.sim_time > 0.0 {
            (self.sim_time as i32).max(1)
        } else {
            1
        };
        self.set_actor_property(ps, "StartTime", PropValue::Int32(start_time));
        let peer_ip = self
            .clients
            .get(&cid)
            .map(|c| c.addr.ip().to_string())
            .unwrap_or_default();
        self.set_actor_property(
            ps,
            "MyPlayerDataStruct.SavedNetworkAddress",
            PropValue::Str(peer_ip),
        );
        self.set_actor_property(
            ps,
            "MyPlayerDataStruct.PlayerDataID",
            PropValue::UInt64(cfg.player_id.max(1) as u64),
        );
        self.set_actor_property(
            ps,
            "MyPlayerDataStruct.PlayerName",
            PropValue::Str(appearance.platform_profile_name.clone()),
        );
        self.set_actor_property(
            ps,
            "MyPlayerDataStruct.PlayerCharacterName",
            PropValue::Str(appearance.character_name.clone()),
        );
        self.set_actor_property(ps, "MyPlayerDataStruct.bFirstSpawned", PropValue::Bool(true));
        self.set_actor_property(
            ps,
            "MyPlayerDataStruct.TribeId",
            PropValue::Int32(cfg.targeting_team),
        );
        if cfg.targeting_team >= 50_000 || !cfg.tribe_name.is_empty() {
            let pid_u32 = cfg.player_id.max(1) as u32;
            self.set_actor_property(
                ps,
                "MyTribeData.TribeName",
                PropValue::Str(cfg.tribe_name.clone()),
            );
            self.set_actor_property(
                ps,
                "MyTribeData.TribeId",
                PropValue::Int32(cfg.targeting_team),
            );
            self.set_actor_property(
                ps,
                "MyTribeData.OwnerPlayerDataID",
                PropValue::UInt32(pid_u32),
            );
            self.set_actor_property(
                ps,
                "MyTribeData.bSetGovernment",
                PropValue::Bool(true),
            );
            self.set_actor_property(
                ps,
                "MyTribeData",
                PropValue::Array(vec![PropValue::Str(cfg.player_name.clone())]),
            );
            self.set_actor_property(
                ps,
                "MyTribeData_1",
                PropValue::Array(vec![PropValue::UInt32(pid_u32)]),
            );
            self.set_actor_property(
                ps,
                "MyTribeData_4",
                PropValue::Array(vec![PropValue::UInt32(pid_u32)]),
            );
        }
        if cfg.include_unique_id {
            self.set_actor_property(
                ps,
                "UniqueID",
                PropValue::UniqueNetId(UniqueNetIdRepl::steam(cfg.steam_id)),
            );
        }

        // Populate `AShooterCharacter` stock handles.
        self.set_actor_property(character, "bReplicateMovement", PropValue::Bool(true));
        self.set_actor_property(character, "Role", PropValue::Byte(3));
        self.set_actor_property(character, "RemoteRole", PropValue::Byte(2));
        self.set_actor_property(character, "Owner", PropValue::Object(pc));
        self.set_actor_property(character, "Instigator", PropValue::Object(character));
        self.set_actor_property(character, "TargetingTeam", PropValue::Int32(cfg.targeting_team));
        self.set_actor_property(character, "PlayerState", PropValue::Object(ps));
        self.set_actor_property(character, "Controller", PropValue::Object(pc));
        self.set_actor_property(character, "ReplicatedMovementMode", PropValue::Byte(1));
        self.set_actor_property(character, "bIsSleeping", PropValue::Bool(false));
        self.set_actor_property(character, "bIsDead", PropValue::Bool(false));
        // Never leave `bPlaySpawnAnim = true` stuck on the pawn: the client keeps
        // `UPlayerHUDUI::bExtraHide = true` and blocks `TryAccessInventory` while it is true.
        self.set_actor_property(character, "bPlaySpawnAnim", PropValue::Bool(false));
        self.set_actor_property(character, "bPlayFirstSpawnAnim", PropValue::Bool(false));
        self.set_actor_property(character, "bIsConnected", PropValue::Bool(true));
        self.set_actor_property(
            character,
            "LinkedPlayerDataID",
            PropValue::UInt64(cfg.player_id.max(1) as u64),
        );
        if !cfg.tribe_name.is_empty() {
            self.set_actor_property(character, "TribeName", PropValue::Str(cfg.tribe_name.clone()));
        }
        self.set_actor_property(
            character,
            "ReplicatedCurrentHealth",
            PropValue::Float(cfg.current_health),
        );
        self.set_actor_property(
            character,
            "ReplicatedMaxHealth",
            PropValue::Float(cfg.max_health),
        );
        self.set_actor_property(character, "ReplicatedCurrentTorpor", PropValue::Float(0.0));
        self.set_actor_property(character, "ReplicatedMaxTorpor", PropValue::Float(200.0));
        self.set_actor_property(
            character,
            "PlayerName",
            PropValue::Str(appearance.character_name.clone()),
        );
        // Stock post-join `APlayerPawnTest_Male_C` identity/appearance fields. `set_actor_property`
        // silently no-ops on properties absent from the class RepLayout.
        self.set_actor_property(
            character,
            "PlatformProfileName",
            PropValue::Str(appearance.platform_profile_name.clone()),
        );
        if cfg.include_unique_id {
            self.set_actor_property(
                character,
                "PlatformProfileID",
                PropValue::UniqueNetId(UniqueNetIdRepl::steam(cfg.steam_id)),
            );
        }
        self.set_actor_property(
            character,
            "UniqueNetIdTypeHash",
            PropValue::UInt32(cfg.steam_id as u32),
        );
        self.set_actor_property(
            character,
            "PercentOfFullFacialHairGrowth",
            PropValue::Float(appearance.facial_hair_growth),
        );
        self.set_actor_property(
            character,
            "PercentOfFullHeadHairGrowth",
            PropValue::Float(appearance.head_hair_growth),
        );
        self.set_actor_property(
            character,
            "UploadEarliestValidTime",
            PropValue::Double(self.sim_time),
        );
        // Body-color linear slots 0..=2 (`[3]` stays at its Replicated class default).
        const COLOR_SUFFIXES: [&str; 3] = ["", "[1]", "[2]"];
        for (suffix, [r, g, b, a]) in COLOR_SUFFIXES.into_iter().zip(appearance.body_colors) {
            for (channel, value) in [("R", r), ("G", g), ("B", b), ("A", a)] {
                self.set_actor_property(
                    character,
                    &format!("BodyColors.{channel}{suffix}"),
                    PropValue::Float(value),
                );
            }
        }

        // Populate attached subobjects (`UPrimalCharacterStatusComponent`, `UPrimalInventoryComponent`,
        // `UCharacterMovementComponent`).
        self.set_subobject_property(character, status_component, "bIsActive", PropValue::Bool(true));
        self.set_subobject_property(character, status_component, "bReplicates", PropValue::Bool(true));
        let max_stats: [(&str, f32); 12] = [
            ("MaxStatusValues", cfg.max_health),
            ("MaxStatusValues[1]", 100.0),  // Stamina
            ("MaxStatusValues[2]", 200.0),  // Torpidity
            ("MaxStatusValues[3]", 100.0),  // Oxygen
            ("MaxStatusValues[4]", 100.0),  // Food
            ("MaxStatusValues[5]", 100.0),  // Water
            ("MaxStatusValues[6]", 0.0),    // Temperature
            ("MaxStatusValues[7]", cfg.max_inventory_weight), // Weight
            ("MaxStatusValues[8]", 0.0),    // MeleeDamageMultiplier (0.0 = 100% display)
            ("MaxStatusValues[9]", 0.0),    // SpeedMultiplier (0.0 = 100% display)
            ("MaxStatusValues[10]", 0.0),   // TemperatureFortitude
            ("MaxStatusValues[11]", 0.0),   // CraftingSpeedMultiplier (0.0 = 100% display)
        ];
        for (prop, val) in max_stats {
            self.set_subobject_property(character, status_component, prop, PropValue::Float(val));
        }
        self.set_subobject_property(
            character,
            status_component,
            "BaseCharacterLevel",
            PropValue::Int32(cfg.base_character_level),
        );
        let cur_stats: [(&str, f32); 12] = [
            ("ReplicatedCurrentStatusValues", cfg.current_health),
            ("ReplicatedCurrentStatusValues[1]", 100.0), // Stamina
            ("ReplicatedCurrentStatusValues[2]", 0.0),   // Torpidity (awake)
            ("ReplicatedCurrentStatusValues[3]", 100.0), // Oxygen
            ("ReplicatedCurrentStatusValues[4]", 100.0), // Food
            ("ReplicatedCurrentStatusValues[5]", 100.0), // Water
            ("ReplicatedCurrentStatusValues[6]", 0.0),   // Temperature
            ("ReplicatedCurrentStatusValues[7]", 0.0),   // Current carried weight (NOT max weight!)
            ("ReplicatedCurrentStatusValues[8]", 0.0),
            ("ReplicatedCurrentStatusValues[9]", 0.0),
            ("ReplicatedCurrentStatusValues[10]", 0.0),
            ("ReplicatedCurrentStatusValues[11]", 0.0),
        ];
        for (prop, val) in cur_stats {
            self.set_subobject_property(character, status_component, prop, PropValue::Float(val));
        }
        // Stock post-join temperature status state (`EPrimalCharacterStatusState` index 6).
        self.set_subobject_property(
            character,
            status_component,
            "CurrentStatusStates[6]",
            PropValue::Int8(-2),
        );

        self.set_subobject_property(character, inventory_component, "bIsActive", PropValue::Bool(true));
        self.set_subobject_property(character, inventory_component, "bReplicates", PropValue::Bool(true));
        self.set_subobject_property(
            character,
            inventory_component,
            "MaxInventoryWeight",
            PropValue::Float(cfg.max_inventory_weight),
        );

        self.set_subobject_property(character, movement_component, "bIsActive", PropValue::Bool(true));
        self.set_subobject_property(character, movement_component, "bReplicates", PropValue::Bool(true));

        // Update GameState connected-player count if world singletons exist.
        if let Some(w) = world {
            let connected = self.joined_player_count().max(1) as i32;
            self.set_actor_property(w.game_state, "NumPlayerConnected", PropValue::Int32(connected));
            self.set_actor_property(w.game_state, "NumPlayerActors", PropValue::Int32(connected));
        }

        if let Some(client) = self.clients.get_mut(&cid) {
            client.player_controller_guid = Some(pc);
            client.player_state_guid = Some(ps);
            client.pawn_guid = Some(character);
            client.viewer.location = cfg.spawn_location;
        }

        Ok(PostJoinPlayerGuids {
            player_controller: pc,
            player_state: ps,
            character,
            status_component,
            inventory_component,
            movement_component,
        })
    }

    /// Opens the staged player's actor channels in exact stock order (`WorldSettings`,
    /// `GameState`, `PlayerController`, `PlayerState`, `ShooterCharacter`) and queues the
    /// initial possession/state RPCs on `PlayerController`.
    pub fn commit_post_join_player(
        &mut self,
        cid: u32,
        world: Option<WorldSingletonGuids>,
        guids: PostJoinPlayerGuids,
    ) {
        let pc = guids.player_controller;
        let ps = guids.player_state;
        let character = guids.character;
        let inventory_component = guids.inventory_component;

        // Replicate the exact initial stock actor-channel open sequence immediately so that
        // `ClientSetViewTarget` + `ClientRestart` + `ClientSendFolderData` follow already-open
        // `PlayerController` and `ShooterCharacter` (`PrimalInventory1`) channels:
        // 1. WorldSettings, DayCycleManager, GameState
        // 2. PlayerController, ShooterCharacter (+ Status/Inventory/Movement subobjects, 1 pkt)
        // 3. PlayerState (carries 700+ EngramItemBlueprints across ~110 paced reliable chunks)
        if let Some(w) = world {
            let _ = self.replicate_actor_for_client(cid, w.world_settings, self.sim_time);
            if self.actors.get(&w.day_cycle_manager).is_some_and(|a| a.meta.always_relevant) {
                let _ = self.replicate_actor_for_client(cid, w.day_cycle_manager, self.sim_time);
            }
            let _ = self.replicate_actor_for_client(cid, w.game_state, self.sim_time);
        }
        let _ = self.replicate_actor_for_client(cid, pc, self.sim_time);
        let _ = self.replicate_actor_for_client(cid, character, self.sim_time);
        let _ = self.replicate_actor_for_client(cid, ps, self.sim_time);

        // Queue core UE 4.5 / ARK possession, camera & state transition RPCs on
        // `AShooterPlayerController`. Do NOT send `ClientSetHUDAndInitUIScenes` here:
        // the client is still transitioning into the map and hasn't laid out its
        // viewport yet; calling `InitUIScenes(false)` pre-load latches
        // `bInitializedUIScenes = true` on an uninitialized HUD and makes later calls
        // no-ops. `reassert_world_singletons_and_hud` sends it once after world load.
        let default_transition = PropValue::Struct(vec![
            PropValue::Float(0.0),
            PropValue::Byte(0),
            PropValue::Float(0.0),
            PropValue::Bool(false),
        ]);
        // Stock post-join bandwidth/voice handshake sequence.
        let _ = self.send_client_rpc(cid, pc, "ClientCapBandwidth", &[PropValue::Int32(1_000_000)]);
        let _ = self.send_client_rpc(cid, pc, "ClientVoiceHandshakeComplete", &[]);
        let _ = self.send_client_rpc(cid, pc, "ClientEnableNetworkVoice", &[PropValue::Bool(false)]);
        let _ = self.send_client_rpc(
            cid,
            pc,
            "ClientSetViewTarget",
            &[PropValue::Object(character), default_transition],
        );
        // Stock sends this on the possessed pawn actor (`AShooterCharacter`).
        if self
            .net_caches
            .get("ShooterCharacter")
            .and_then(|cache| cache.index_of("ClientClearTribeRequest"))
            .is_some()
        {
            let _ = self.send_client_rpc(cid, character, "ClientClearTribeRequest", &[]);
        }
        if let Err(e) = self.send_client_rpc(cid, pc, "ClientRestart", &[PropValue::Object(character)]) {
            eprintln!("[openark-net] ClientRestart failed for cid={cid}: {e}");
        }
        let _ = self.send_client_rpc(
            cid,
            pc,
            "ClientSetCameraMode",
            &[PropValue::Name(NetName::Dynamic { name: "FirstPerson".into(), number: 0 })],
        );
        let _ = self.send_client_rpc(
            cid,
            pc,
            "ClientGotoState",
            &[PropValue::Name(NetName::Dynamic { name: "Playing".into(), number: 0 })],
        );
        // Stock `AShooterGameMode::PostLogin` sends `ClientGameStarted` + `ClientStartOnlineGame`:
        // `ClientGameStarted` sets `ABasePlayerController::bAllowGameActions = true` (required by
        // `IsGameInputAllowed`, `OnUsePress`, `TryAccessInventory`) and calls
        // `SetCinematicMode(false, false, true, true, true)`.
        if let Err(e) = self.send_client_rpc(cid, pc, "ClientGameStarted", &[]) {
            eprintln!("[openark-net] ClientGameStarted failed for cid={cid}: {e}");
        }
        let _ = self.send_client_rpc(cid, pc, "ClientStartOnlineGame", &[]);
        let _ = self.send_client_rpc(
            cid,
            pc,
            "ClientSendFolderData",
            &[PropValue::Object(inventory_component), PropValue::Array(Vec::new())],
        );
    }

    /// True if `cid` already has an opened actor channel for `actor_guid`.
    pub fn is_actor_channel_open(&self, cid: u32, actor_guid: NetworkGuid) -> bool {
        self.clients
            .get(&cid)
            .and_then(|c| c.actor_channels.get(&actor_guid))
            .is_some_and(|ch| ch.opened)
    }

    /// Marks an already-open actor channel dirty for `cid` by resetting its
    /// per-connection shadow state to class defaults, so the next
    /// [`Self::replicate_actor_for_client`] re-sends every non-default
    /// replicated property instead of diffing to a no-op. No-op when the
    /// channel does not exist yet (replication will open it) or is not
    /// opened yet (the open bunch already carries net-initial state).
    fn mark_replication_dirty(&mut self, cid: u32, actor_guid: NetworkGuid) {
        let Some(actor) = self.actors.get(&actor_guid) else {
            return;
        };
        let Some(client) = self.clients.get_mut(&cid) else {
            return;
        };
        let Some(channel) = client.actor_channels.get_mut(&actor_guid) else {
            return;
        };
        if channel.opened
            && let Some(layout) = self.layouts.get(&actor.class_name)
        {
            channel.rep_state = RepState::new(layout);
            actor.seed_replication_shadow(layout, &mut channel.rep_state);
            channel.last_replicated_gen = 0;
        }
    }

    /// Post-`ServerNotifyLoadedWorld` re-assertion of the world singletons
    /// and HUD init for one joined client.
    ///
    /// A client can receive its initial singleton replication, possess its
    /// pawn, and run `ClientSetHUDAndInitUIScenes` against a pre-load
    /// `UWorld` whose `GameState` is not yet populated in the final map
    /// `UWorld` — `UPlayerHUDUI::Tick_Implementation` then starves. This
    /// force-replicates `world_settings`, `day_cycle_manager`, and
    /// `game_state` to `cid` (opening the channel when it is not open yet,
    /// or resetting its shadow dirty when it already is, so
    /// `MatchState`/`DayNumber`/`DayTime`/`bIsDediServer`/`bServerPVE`
    /// re-send), re-points the controller at the possessed pawn, and
    /// re-sends `ClientRestart` + `ClientSetHUDAndInitUIScenes(hud_class)`
    /// so `AShooterHUD::InitUIScenes` runs with a live `GameState` and
    /// possessed pawn in the final map `UWorld`. Errors are returned loud
    /// (never swallowed) so callers can log/retry with context.
    pub fn reassert_world_singletons_and_hud(
        &mut self,
        cid: u32,
        pc: NetworkGuid,
        character: NetworkGuid,
        hud_class: NetworkGuid,
        world: &WorldSingletonGuids,
    ) -> Result<(), String> {
        if !self.clients.contains_key(&cid) {
            return Err(format!("client {cid} not found"));
        }

        // Re-assert the live GameState values (owned by `AShooterGameState`)
        // so the shadow reset below re-sends them intact; fall back to the
        // stock defaults for any property the layout snapshot lacks.
        let game_state_snapshot: Vec<(&str, PropValue)> = {
            let Some(actor) = self.actors.get(&world.game_state) else {
                return Err(format!("game_state actor {:?} not found", world.game_state));
            };
            let Some(layout) = self.layouts.get(&actor.class_name) else {
                return Err(format!("missing RepLayout {}", actor.class_name));
            };
            [
                "MatchState",
                "DayNumber",
                "DayTime",
                "NetworkTime",
                "bIsDediServer",
                "bServerPVE",
                "bServerCrosshair",
                "bAllowThirdPersonPlayer",
                "bMapPlayerLocation",
                "bServerForceNoHUD",
            ]
                .into_iter()
                .filter_map(|name| layout.get_by_name(&actor.properties, name).map(|v| (name, v.clone())))
                .collect()
        };
        let has_prop = |name: &str| game_state_snapshot.iter().any(|(n, _)| *n == name);
        for (name, value) in &game_state_snapshot {
            self.set_actor_property(world.game_state, name, value.clone());
        }
        if !has_prop("MatchState") {
            self.set_actor_property(
                world.game_state,
                "MatchState",
                PropValue::Name(NetName::Dynamic { name: "InProgress".into(), number: 0 }),
            );
        }
        if !has_prop("bIsDediServer") {
            self.set_actor_property(world.game_state, "bIsDediServer", PropValue::Bool(true));
        }

        // Force-replicate the singletons in stock priority order: open the
        // channel when `cid` has none yet, otherwise mark it dirty first so
        // the shadow diff cannot suppress the re-send.
        for guid in [world.world_settings, world.day_cycle_manager, world.game_state] {
            if guid == world.day_cycle_manager
                && !self.actors.get(&guid).is_some_and(|a| a.meta.always_relevant)
            {
                continue;
            }
            self.mark_replication_dirty(cid, guid);
            self.replicate_actor_for_client(cid, guid, self.sim_time)
                .map_err(|e| format!("reassert singleton {guid:?} for cid={cid} failed: {e}"))?;
        }

        // Re-point controller/pawn both ways, then re-run possession + HUD
        // init against the now-populated final-map GameState.
        self.set_actor_property(pc, "Pawn", PropValue::Object(character));
        self.set_actor_property(character, "Controller", PropValue::Object(pc));
        self.send_client_rpc(cid, pc, "ClientRestart", &[PropValue::Object(character)])
            .map_err(|e| format!("ClientRestart re-assert failed for cid={cid}: {e}"))?;
        self.send_client_rpc(cid, pc, "ClientSetHUDAndInitUIScenes", &[PropValue::Object(hud_class)])
            .map_err(|e| format!("ClientSetHUDAndInitUIScenes re-assert failed for cid={cid}: {e}"))?;
        Ok(())
    }

    /// Replicates one actor (plus any attached subobjects) to `cid` immediately, queuing its
    /// bunch on the client's `NetConnection` and returning exported NetGUIDs.
    pub fn replicate_actor_for_client(
        &mut self,
        cid: u32,
        actor_guid: NetworkGuid,
        now_secs: f64,
    ) -> Result<Vec<NetworkGuid>, String> {
        let Some(actor) = self.actors.get(&actor_guid) else {
            return Ok(Vec::new());
        };
        let Some(layout) = self.layouts.get(&actor.class_name) else {
            return Ok(Vec::new());
        };
        let mut spawn = if !actor.guid.is_dynamic() {
            ActorSpawnHeader::stably_named(actor.guid)
        } else {
            ActorSpawnHeader::dynamic(
                actor.guid,
                actor.archetype_guid,
                actor.meta.location,
                actor.rotation,
            )
        };
        if actor.guid.is_dynamic()
            && let Some(PropValue::RepMovement(m)) = layout.get_by_name(&actor.properties, "ReplicatedMovement")
        {
            spawn.velocity = Some(m.linear_velocity);
        }
        if actor.class_name.contains("PlayerController") {
            // `APlayerController::OnSerializeNewActor` (`0x14262ac70`) writes `NetPlayerIndex` (`u8`)
            // right after `SerializeNewActor` so `OnActorChannelOpen` (`0x14262ab90`) binds the
            // local player controller (`NetPlayerIndex = 0`).
            spawn.net_player_index = Some(0);
        }
        let flags = ReplicationFlags {
            net_initial: false,
            net_owner: actor.meta.owner_connection == Some(cid),
            net_simulated: actor.meta.owner_connection != Some(cid),
            rep_physics: false,
            replay: false,
            dormant_structure: actor.initial_defaults.dormant_structure(&actor.class_name),
            untameable_dino: actor.initial_defaults.untameable_dino(&actor.class_name),
        };

        let c = self
            .clients
            .get_mut(&cid)
            .ok_or_else(|| format!("client {cid} not found"))?;
        if !c.has_initialized_level_for(&actor.meta) {
            return Ok(Vec::new());
        }
        if let Some(ch) = c.actor_channels.get(&actor.guid)
            && ch.opened
            && ch.last_replicated_gen == actor.change_gen
        {
            self.scheduler.record_replicated(cid, actor.guid, now_secs);
            return Ok(Vec::new());
        }
        if !c.actor_channels.contains_key(&actor.guid) {
            c.alloc_actor_channel(actor.guid, layout);
        }

        // A channel that closed on loss of relevancy may leave old
        // subobject shadows behind. The new client instances haven't seen
        // any of those properties yet.
        let opening = !c.actor_channels[&actor.guid].opened;
        let mut sub_shadows: Vec<RepState> = Vec::with_capacity(actor.subobjects.len());
        for sub in &actor.subobjects {
            if let Some(sub_layout) = self.layouts.get(&sub.class_name) {
                let st = c
                    .subobject_rep_states
                    .remove(&sub.guid)
                    .filter(|_| !opening)
                    .unwrap_or_else(|| RepState::new(sub_layout));
                sub_shadows.push(st);
            } else {
                sub_shadows.push(RepState::default());
            }
        }

        let mut sub_inputs: Vec<SubobjectRepInput<'_>> = Vec::with_capacity(actor.subobjects.len());
        for (sub, shadow) in actor.subobjects.iter().zip(sub_shadows.iter_mut()) {
            let layout = if actor.class_name == "ShooterCharacter" && sub.class_name == "PrimalCharacterStatusComponent" {
                self.player_status_layout.as_ref()
            } else {
                None
            };
            if let Some(sub_layout) = layout.or_else(|| self.layouts.get(&sub.class_name)) {
                sub_inputs.push(SubobjectRepInput {
                    guid: sub.guid,
                    class_guid: sub.class_guid,
                    stably_named: sub.stably_named,
                    layout: sub_layout,
                    live_values: &sub.properties,
                    shadow,
                });
            }
        }

        let ch = c.actor_channels.get_mut(&actor.guid).unwrap();
        if opening {
            actor.seed_replication_shadow(layout, &mut ch.rep_state);
        }
        let rep_res = ch.replicate_actor_and_subobjects(
            &spawn,
            layout,
            &actor.properties,
            &mut sub_inputs,
            flags,
            &mut c.package_map,
            &self.guid_cache,
        )?;
        ch.last_replicated_gen = actor.change_gen;
        drop(sub_inputs);
        for (sub, shadow) in actor.subobjects.iter().zip(sub_shadows) {
            c.subobject_rep_states.insert(sub.guid, shadow);
        }

        if let Some((bunch, exports)) = rep_res {
            let was_open = bunch.open;
            let ch_index = bunch.ch_index;
            let reliable = bunch.reliable;
            let num_bits = bunch.num_bits;
            let bunch_hex: String = bunch.data.iter().take(54).map(|b| format!("{b:02x}")).collect();
            let peer = c.addr;
            c.conn.send_bunch(bunch)?;
            c.pending_packet_exports.extend(exports.iter().copied());
            self.scheduler.record_replicated(cid, actor.guid, now_secs);
            if let Some(ref tr) = self.trace {
                if !exports.is_empty() {
                    let sample_paths: Vec<String> = exports
                        .iter()
                        .take(6)
                        .map(|g| {
                            format!(
                                "{}={}",
                                g.0,
                                self.guid_cache
                                    .full_path(*g)
                                    .unwrap_or_else(|| "?".into())
                            )
                        })
                        .collect();
                    tr.record(
                        &NetTraceRecord::new(now_secs, TraceDir::Out, "netguid_export")
                            .with_peer(peer)
                            .with_conn(cid)
                            .with_channel(ch_index, "Actor", None)
                            .with_name(actor.class_name.clone())
                            .with_detail(format!(
                                "count={} guids=[{}]",
                                exports.len(),
                                sample_paths.join(", ")
                            )),
                    );
                }
                let kind = if was_open { "actor_open" } else { "rep_props" };
                let path = self
                    .guid_cache
                    .full_path(actor.guid)
                    .unwrap_or_else(|| format!("guid:{}", actor.guid.0));
                tr.record(
                    &NetTraceRecord::new(now_secs, TraceDir::Out, kind)
                        .with_peer(peer)
                        .with_conn(cid)
                        .with_channel(ch_index, "Actor", None)
                        .with_flags(reliable, was_open, false, false)
                        .with_name(actor.class_name.clone())
                        .with_bits(num_bits)
                        .with_detail(format!(
                            "guid={} arch={} path={} subs={} hex={}",
                            actor.guid.0,
                            actor.archetype_guid.0,
                            path,
                            actor.subobjects.len(),
                            bunch_hex
                        )),
                );
            }
            Ok(exports)
        } else {
            Ok(Vec::new())
        }
    }

    pub fn joined_player_count(&self) -> usize {
        self.clients
            .values()
            .filter(|c| c.handshake.state == HandshakeState::Joined)
            .count()
    }

    /// Prunes clients whose UDP peer has been silent too long and returns a
    /// `PlayerDisconnected` event per pruned client. `last_activity` is the more
    /// recent of the UE4 packet timestamp and the SNS session timestamp (SNS ACKs
    /// can keep arriving from the client's background thread while its UE4 game
    /// thread is paused in a long load). Clients whose activity was never recorded
    /// (`last_activity == 0.0`, e.g. synthetic unit tests) are never pruned.
    /// Orphan SNS sessions (no live client for the peer) idle longer than
    /// `connection_timeout_secs` are pruned too.
    pub fn prune_timed_out_clients(&mut self, now_secs: f64) -> Vec<ServerEvent> {
        let stale: Vec<(u32, SocketAddr, f64, f64)> = self
            .clients
            .iter()
            .filter_map(|(&cid, c)| {
                let last_activity = c
                    .conn
                    .stats
                    .last_recv_time
                    .max(self.sns.session(&c.addr).map(|s| s.last_recv_time).unwrap_or(0.0));
                if last_activity <= 0.0 {
                    return None;
                }
                let limit = if c.handshake.state == HandshakeState::Joined {
                    self.connection_timeout_secs
                } else {
                    self.initial_connect_timeout_secs
                };
                let idle = now_secs - last_activity;
                (idle > limit).then_some((cid, c.addr, idle, limit))
            })
            .collect();

        let mut events = Vec::with_capacity(stale.len());
        for (cid, peer, idle, limit) in stale {
            self.clients.remove(&cid);
            self.addr_to_client.remove(&peer);
            self.scheduler.remove_connection(cid);
            self.sns.remove_peer(&peer);
            events.push(ServerEvent::PlayerDisconnected {
                connection_id: cid,
                reason: format!("timed out: inactive for {idle:.1}s (limit {limit:.0}s)"),
            });
        }

        let live_peers: std::collections::HashSet<SocketAddr> =
            self.addr_to_client.keys().copied().collect();
        self.sns.prune_stale_orphans(now_secs, self.connection_timeout_secs, &live_peers);
        events
    }

    /// Feeds one incoming UDP datagram from `peer` (either Valve GameNetworkingSockets v5 or raw
    /// UE 4.5 UDP), processes control messages / RPCs / ACKs, and returns `(outgoing_packets, server_events)`.
    #[allow(clippy::type_complexity)]
    pub fn on_udp_packet(
        &mut self,
        peer: SocketAddr,
        raw: &[u8],
        now_secs: f64,
    ) -> Result<(Vec<(SocketAddr, Vec<u8>)>, Vec<ServerEvent>), String> {
        self.sim_time = now_secs;

        match self.sns.handle_inbound(peer, raw, now_secs) {
            SnsInbound::PassThroughRaw => self.on_ue_datagram(peer, raw, now_secs),
            SnsInbound::Control { kind, reply, detail, closed } => {
                self.emit_trace(
                    &NetTraceRecord::new(now_secs, TraceDir::In, kind)
                        .with_peer(peer)
                        .with_bytes(raw.len())
                        .with_detail(detail.clone()),
                );
                let mut events = Vec::new();
                if closed && let Some(cid) = self.addr_to_client.remove(&peer) {
                    self.clients.remove(&cid);
                    self.scheduler.remove_connection(cid);
                    events.push(ServerEvent::PlayerDisconnected {
                        connection_id: cid,
                        reason: format!("{kind}({detail})"),
                    });
                }
                let mut out = Vec::new();
                if let Some(pkt) = reply {
                    self.emit_trace(
                        &NetTraceRecord::new(now_secs, TraceDir::Out, kind)
                            .with_peer(peer)
                            .with_bytes(pkt.len()),
                    );
                    out.push((peer, pkt));
                }
                Ok((out, events))
            }
            SnsInbound::Data { wire_seq, payloads, immediate_ack, warning } => {
                if let Some(w) = warning {
                    self.emit_trace(
                        &NetTraceRecord::new(now_secs, TraceDir::In, "warn")
                            .with_peer(peer)
                            .with_bytes(raw.len())
                            .with_hex_prefix(raw, 48)
                            .with_detail(format!("sns_seq={wire_seq}"))
                            .with_error(w),
                    );
                }
                let mut out = Vec::new();
                let mut events = Vec::new();
                // Process any 156-byte ARK preconnect packet in this SNS frame FIRST so
                // `using_per_packet_tiny_token` is armed before sibling UE datagrams in the
                // same frame are decoded.
                let mut ordered_payloads = payloads;
                ordered_payloads.sort_by_key(|p| usize::from(parse_ark_preconnect(p).is_none()));
                for ue_pkt in ordered_payloads {
                    match self.on_ue_datagram(peer, &ue_pkt, now_secs) {
                        Ok((replies, evs)) => {
                            events.extend(evs);
                            for (to, pkt) in replies {
                                let wrapped = self.sns.wrap_outbound(to, pkt, now_secs);
                                out.push((to, wrapped));
                            }
                        }
                        Err(e) => {
                            self.emit_trace(
                                &NetTraceRecord::new(now_secs, TraceDir::In, "error")
                                    .with_peer(peer)
                                    .with_bytes(ue_pkt.len())
                                    .with_hex_prefix(&ue_pkt, 64)
                                    .with_detail(format!("sns_seq={wire_seq}"))
                                    .with_error(format!("on_ue_datagram: {e}")),
                            );
                        }
                    }
                }
                if out.is_empty() && let Some(ack_pkt) = immediate_ack {
                    out.push((peer, ack_pkt));
                }
                Ok((out, events))
            }
        }
    }

    #[allow(clippy::type_complexity)]
    fn on_ue_datagram(
        &mut self,
        peer: SocketAddr,
        raw: &[u8],
        now_secs: f64,
    ) -> Result<(Vec<(SocketAddr, Vec<u8>)>, Vec<ServerEvent>), String> {
        self.sim_time = now_secs;

        // Handle ARK's 156-byte raw-UDP pre-connection packet (`UIpNetDriver::TickDispatch`
        // `0x02432351..0x0243290a`): stock accepts it silently (no UDP reply) and creates a
        // server `UNetConnection` expecting client ACK ping-hashes and strict BuildId/ProjectID.
        if let Some(pre) = parse_ark_preconnect(raw) {
            let using_tiny = pre.tiny_token != 0;
            let conn_id = if let Some(&id) = self.addr_to_client.get(&peer) {
                if let Some(c) = self.clients.get_mut(&id) {
                    if !c.strict_ark_hello {
                        let nonce = (id as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ now_secs.to_bits();
                        *c = ClientSession::new_ark_preconnect(id, peer, nonce, using_tiny);
                    } else {
                        c.conn.using_per_packet_tiny_token = using_tiny;
                    }
                }
                id
            } else {
                let id = self.next_client_id;
                self.next_client_id += 1;
                let nonce = (id as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ now_secs.to_bits();
                self.addr_to_client.insert(peer, id);
                self.clients
                    .insert(id, ClientSession::new_ark_preconnect(id, peer, nonce, using_tiny));
                id
            };
            self.emit_trace(
                &NetTraceRecord::new(now_secs, TraceDir::In, "preconnect")
                    .with_peer(peer)
                    .with_conn(conn_id)
                    .with_bytes(raw.len())
                    .with_detail(format!(
                        "build_id={} has_hmac={} tiny_token=0x{:08x}",
                        pre.build_id, pre.has_hmac, pre.tiny_token
                    )),
            );
            return Ok((Vec::new(), Vec::new()));
        }

        if let Some(sniff) = sniff_non_ue_datagram(raw) {
            self.emit_trace(
                &NetTraceRecord::new(now_secs, TraceDir::In, "warn")
                    .with_peer(peer)
                    .with_name(sniff)
                    .with_bytes(raw.len())
                    .with_hex_prefix(raw, 48)
                    .with_detail("non-UE4 datagram arrived on game UDP port"),
            );
        }

        let client_id = if let Some(&id) = self.addr_to_client.get(&peer) {
            id
        } else {
            let id = self.next_client_id;
            self.next_client_id += 1;
            let nonce = (id as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ now_secs.to_bits();
            self.addr_to_client.insert(peer, id);
            self.clients.insert(id, ClientSession::new(id, peer, nonce));
            id
        };

        let joined_count = self.joined_player_count();
        let recv_res = {
            let client = self.clients.get_mut(&client_id).unwrap();
            match client.conn.received_packet_without_ack(raw, now_secs) {
                Ok(r) => r,
                Err(e) => {
                    self.emit_trace(
                        &NetTraceRecord::new(now_secs, TraceDir::In, "error")
                            .with_peer(peer)
                            .with_conn(client_id)
                            .with_bytes(raw.len())
                            .with_hex_prefix(raw, 64)
                            .with_error(e.clone()),
                    );
                    return Err(e);
                }
            }
        };

        if self.trace.is_some() {
            self.emit_trace(
                &NetTraceRecord::new(now_secs, TraceDir::In, "udp")
                    .with_peer(peer)
                    .with_conn(client_id)
                    .with_packet_id(recv_res.packet_id)
                    .with_bytes(raw.len())
                    .with_detail(format!(
                        "acks={:?} naks={:?} bunches={} closed={:?}",
                        recv_res.acked_packets,
                        recv_res.naked_packets,
                        recv_res.delivered_bunches.len(),
                        recv_res.closed_channels
                    )),
            );
        }

        // Propagate packet ACKs / NAKs to PackageMapClient so NetGUID exports are confirmed or re-sent.
        {
            let client = self.clients.get_mut(&client_id).unwrap();
            for ack in &recv_res.acked_packets {
                client.package_map.on_packet_acked(*ack);
            }
            for nak in &recv_res.naked_packets {
                client.package_map.on_packet_naked(*nak);
            }
        }

        let mut events = Vec::new();
        let mut disconnect_reason: Option<String> = None;
        let mut had_control_reply = false;
        let had_bunches = !recv_res.delivered_bunches.is_empty();

        for bunch in recv_res.delivered_bunches {
            if bunch.ch_index == CONTROL_CHANNEL_INDEX && bunch.ch_type == ChannelType::Control {
                let msgs = match ControlMessage::decode_bunch(&bunch) {
                    Ok(m) => m,
                    Err(e) => {
                        self.emit_trace(
                            &NetTraceRecord::new(now_secs, TraceDir::In, "error")
                                .with_peer(peer)
                                .with_conn(client_id)
                                .with_packet_id(recv_res.packet_id)
                                .with_channel(bunch.ch_index, "Control", Some(bunch.ch_sequence))
                                .with_bits(bunch.num_bits)
                                .with_hex_prefix(&bunch.data, 64)
                                .with_error(e.clone()),
                        );
                        return Err(e);
                    }
                };
                for msg in msgs {
                    if self.trace.is_some() {
                        self.emit_trace(
                            &NetTraceRecord::new(now_secs, TraceDir::In, "control")
                                .with_peer(peer)
                                .with_conn(client_id)
                                .with_packet_id(recv_res.packet_id)
                                .with_channel(bunch.ch_index, "Control", Some(bunch.ch_sequence))
                                .with_flags(bunch.reliable, bunch.open, bunch.close, bunch.partial)
                                .with_name(msg.name())
                                .with_bits(bunch.num_bits)
                                .with_detail(msg.trace_detail()),
                        );
                    }
                    let hs_events = {
                        let client = self.clients.get_mut(&client_id).unwrap();
                        if client.strict_ark_hello {
                            let mut strict_cfg = self.config.clone();
                            if strict_cfg.expected_checksum.is_none() {
                                strict_cfg.expected_checksum = Some(ARK_BUILD_ID);
                            }
                            if strict_cfg.expected_project_id.is_none() {
                                strict_cfg.expected_project_id = Some(ARK_PROJECT_ID);
                            }
                            client.handshake.on_message(msg, &strict_cfg, joined_count)
                        } else {
                            client.handshake.on_message(msg, &self.config, joined_count)
                        }
                    };
                    for ev in hs_events {
                        match ev {
                            HandshakeEvent::SendControl(reply) => {
                                had_control_reply = true;
                                let out_bunch = reply.to_bunch(false);
                                if self.trace.is_some() {
                                    self.emit_trace(
                                        &NetTraceRecord::new(now_secs, TraceDir::Out, "control")
                                            .with_peer(peer)
                                            .with_conn(client_id)
                                            .with_channel(0, "Control", None)
                                            .with_flags(true, false, false, false)
                                            .with_name(reply.name())
                                            .with_bits(out_bunch.num_bits)
                                            .with_detail(reply.trace_detail()),
                                    );
                                }
                                let client = self.clients.get_mut(&client_id).unwrap();
                                client.conn.send_bunch(out_bunch)?;
                            }
                            HandshakeEvent::UpdateNetSpeed(speed) => {
                                let client = self.clients.get_mut(&client_id).unwrap();
                                // Keep broadband/LAN rate (>= 60 KB/s, matching stock NMT_Netspeed ceiling)
                                // so large bases never starve nearby dinos behind a 10 KB/s default.
                                client.conn.current_net_speed = speed.max(60_000);
                            }
                            HandshakeEvent::SpawnPlayerController {
                                steam_id,
                                player_name,
                                join_token,
                                ..
                            } => {
                                // A reconnect with a SteamID that an older (possibly
                                // ghost) connection still holds supersedes that stale
                                // connection: evict it before announcing this join.
                                if steam_id != 0 {
                                    let stale: Vec<(u32, SocketAddr)> = self
                                        .clients
                                        .iter()
                                        .filter(|entry| {
                                            *entry.0 != client_id
                                                && entry.1.handshake.steam_id == Some(steam_id)
                                        })
                                        .map(|(&cid, c)| (cid, c.addr))
                                        .collect();
                                    for (old_cid, old_peer) in stale {
                                        self.clients.remove(&old_cid);
                                        self.addr_to_client.remove(&old_peer);
                                        self.scheduler.remove_connection(old_cid);
                                        self.sns.remove_peer(&old_peer);
                                        events.push(ServerEvent::PlayerDisconnected {
                                            connection_id: old_cid,
                                            reason: format!(
                                                "superseded by reconnect (cid={client_id})"
                                            ),
                                        });
                                    }
                                }
                                let client = self.clients.get_mut(&client_id).unwrap();
                                client.joined_at_secs = Some(now_secs);
                                events.push(ServerEvent::PlayerJoined {
                                    connection_id: client_id,
                                    steam_id,
                                    player_name,
                                    join_token,
                                });
                            }
                            HandshakeEvent::Disconnect { reason } => {
                                disconnect_reason = Some(reason);
                            }
                        }
                    }
                }
            } else if bunch.ch_type == ChannelType::Actor {
                if let Err(e) = self.handle_incoming_actor_bunch(client_id, &bunch, &mut events) {
                    self.emit_trace(
                        &NetTraceRecord::new(now_secs, TraceDir::In, "warn")
                            .with_peer(peer)
                            .with_conn(client_id)
                            .with_packet_id(recv_res.packet_id)
                            .with_channel(bunch.ch_index, "Actor", Some(bunch.ch_sequence))
                            .with_bits(bunch.num_bits)
                            .with_hex_prefix(&bunch.data, 64)
                            .with_error(e),
                    );
                }
            } else if self.trace.is_some() {
                self.emit_trace(
                    &NetTraceRecord::new(now_secs, TraceDir::In, "warn")
                        .with_peer(peer)
                        .with_conn(client_id)
                        .with_packet_id(recv_res.packet_id)
                        .with_channel(bunch.ch_index, "Other", Some(bunch.ch_sequence))
                        .with_bits(bunch.num_bits)
                        .with_detail(format!("ch_type={:?}", bunch.ch_type)),
                );
            }
        }

        // Flush control replies / ACKs in exact stock `UNetConnection::ReceivedPacket` order:
        // 1. Control messages flush BEFORE `SendAck(packet_id)` (so RECV[0] carries Challenge or
        //    rejection without ACK(0), and ACK(0) rides on RECV[1]).
        // 2. On disconnect, emit the rejection control packet first, then close Control Channel 0
        //    as a second packet (`bClose=1, bReliable=1, num_bits=0`).
        let mut out_packets = Vec::new();
        if let Some(reason) = disconnect_reason {
            self.emit_trace(
                &NetTraceRecord::new(now_secs, TraceDir::Event, "disconnect")
                    .with_peer(peer)
                    .with_conn(client_id)
                    .with_detail(reason.clone()),
            );
            let (flushed_1, flushed_2) = {
                let client = self.clients.get_mut(&client_id).unwrap();
                let f1 = client.conn.flush_net(now_secs);
                let _ = client.conn.close_channel(CONTROL_CHANNEL_INDEX, false);
                let f2 = client.conn.flush_net(now_secs);
                (f1, f2)
            };
            for (pid, pkt) in flushed_1 {
                if self.trace.is_some() {
                    self.emit_trace(
                        &NetTraceRecord::new(now_secs, TraceDir::Out, "udp")
                            .with_peer(peer)
                            .with_conn(client_id)
                            .with_packet_id(pid)
                            .with_bytes(pkt.len())
                            .with_detail("disconnect_flush"),
                    );
                }
                out_packets.push((peer, pkt));
            }
            for (pid, pkt) in flushed_2 {
                if self.trace.is_some() {
                    self.emit_trace(
                        &NetTraceRecord::new(now_secs, TraceDir::Out, "udp")
                            .with_peer(peer)
                            .with_conn(client_id)
                            .with_packet_id(pid)
                            .with_bytes(pkt.len())
                            .with_detail("control_close"),
                    );
                }
                out_packets.push((peer, pkt));
            }
            self.clients.remove(&client_id);
            self.addr_to_client.remove(&peer);
            self.scheduler.remove_connection(client_id);
            events.push(ServerEvent::PlayerDisconnected { connection_id: client_id, reason });
        } else if had_control_reply {
            let client = self.clients.get_mut(&client_id).unwrap();
            let flushed = client.conn.flush_net(now_secs);
            client.conn.queue_ack(recv_res.packet_id);
            for (pid, pkt) in flushed {
                if self.trace.is_some() {
                    self.emit_trace(
                        &NetTraceRecord::new(now_secs, TraceDir::Out, "udp")
                            .with_peer(peer)
                            .with_conn(client_id)
                            .with_packet_id(pid)
                            .with_bytes(pkt.len())
                            .with_detail("control_reply"),
                    );
                }
                out_packets.push((peer, pkt));
            }
        } else {
            let client = self.clients.get_mut(&client_id).unwrap();
            client.conn.queue_ack(recv_res.packet_id);
            // Match `UNetConnection::ReceivedPacket` + `SendAck`: never ping-pong an immediate
            // ACK-only packet in response to a peer's ACK-only packet (0 bunches, 0 pending data).
            // However, if a client skipped `packet_id = 0` during handshake (e.g. SNS delivered
            // `packet_id = 1 / ch_seq = 2` before `ch_seq = 1 / NMT_Hello`), flush the ACK at once
            // so the client detects the implicit NAK and retransmits `NMT_Hello` immediately.
            let handshake_missing_seq1 = recv_res.packet_id > 0
                && client.handshake.state == HandshakeState::AwaitingHello
                && client.conn.channel(CONTROL_CHANNEL_INDEX).is_some_and(|ch| ch.in_reliable == 0);
            let should_flush =
                had_bunches || client.conn.has_pending_data() || handshake_missing_seq1;
            if should_flush {
                const MAX_PACKETS_PER_FLUSH: usize = 16;
                let flushed = client.conn.flush_net_capped(now_secs, MAX_PACKETS_PER_FLUSH);
                if client.conn.queued_bunches_len() == 0 {
                    let all_exports = std::mem::take(&mut client.pending_packet_exports);
                    if let Some(&(last_pid, _)) = flushed.last()
                        && !all_exports.is_empty()
                    {
                        client.package_map.record_packet_exports(last_pid, all_exports);
                    }
                }
                for (pid, pkt) in flushed {
                    if self.trace.is_some() {
                        self.emit_trace(
                            &NetTraceRecord::new(now_secs, TraceDir::Out, "udp")
                                .with_peer(peer)
                                .with_conn(client_id)
                                .with_packet_id(pid)
                                .with_bytes(pkt.len()),
                        );
                    }
                    out_packets.push((peer, pkt));
                }
            }
        }

        Ok((out_packets, events))
    }

    pub fn retire_weapon(&mut self, owner: u32, guid: NetworkGuid) {
        if let Some(actor) = self.actors.remove(&guid)
            && matches!(actor.class_name.as_str(), "ShooterWeapon" | "ShooterWeapon_Projectile")
            && actor.meta.owner_connection == Some(owner)
            && let Some(c) = self.clients.get_mut(&owner)
            && c.actor_channels.contains_key(&guid)
        {
            c.retiring_weapons.insert(guid, actor);
        }
    }

    fn handle_incoming_actor_bunch(
        &mut self,
        client_id: u32,
        bunch: &Bunch,
        events: &mut Vec<ServerEvent>,
    ) -> Result<(), String> {
        let actor_guid = {
            let client = self.clients.get(&client_id).unwrap();
            let Some(&g) = client.channel_to_actor.get(&bunch.ch_index) else {
                return Ok(());
            };
            g
        };
        let retiring = !self.actors.contains_key(&actor_guid);
        let old_weapon = if retiring { self.clients[&client_id].retiring_weapons.get(&actor_guid).cloned() } else { None };
        let Some(actor) = self.actors.get(&actor_guid).or(old_weapon.as_ref()) else {
            return Ok(());
        };
        let class_name = actor.class_name.as_str();
        let layout = self
            .layouts
            .get(class_name)
            .ok_or_else(|| format!("missing RepLayout for {class_name}"))?;
        let net_cache = self
            .net_caches
            .get(actor.rpc_table.unwrap_or(class_name))
            .ok_or_else(|| format!("missing ClassNetCache for {class_name}"))?;

        // Parse leading exports + content blocks, resolving subobject RPCs/properties against
        // their own component `RepLayout` / `ClassNetCache` (e.g. `CharacterMovementComponent`).
        let sim_now = self.sim_time;
        let mut r = bunch.reader()?;
        let mut decoded_blocks: Vec<(String, ActorBunchBlock)> = Vec::new();
        let mut block_warnings: Vec<(String, usize, String)> = Vec::new();
        let peer;
        {
            let client = self.clients.get_mut(&client_id).unwrap();
            peer = client.addr;
            if bunch.has_guids {
                let _ = client.package_map.read_export_block(&mut r, &mut self.guid_cache)?;
            }
            if bunch.has_must_be_mapped_guids {
                let count = usize::from(r.read_u16()?);
                for _ in 0..count {
                    let _ = r.read_u32()?;
                }
            }
            if bunch.open {
                let _ = ActorSpawnHeader::read_from(
                    &mut r,
                    &mut client.package_map,
                    &mut self.guid_cache,
                )?;
            }
            let mut scratch_props: Option<Vec<PropValue>> = None;
            while r.bits_left() >= 2 {
                let hdr = crate::actor_channel::ContentBlockHeader::read_from_client(
                    &mut r,
                    actor_guid,
                    &mut client.package_map,
                    &mut self.guid_cache,
                )?;
                if hdr.is_deleted_subobject() {
                    continue;
                }
                let payload_bits = r.read_int_packed()? as usize;
                let payload_bytes = r.read_bits(payload_bits)?;
                let mut pr = crate::bitstream::BitReader::new(&payload_bytes, payload_bits)?;
                let target_class: &str = if hdr.is_actor {
                    class_name
                } else {
                    actor
                        .subobjects
                        .iter()
                        .find(|s| s.guid == hdr.target_guid)
                        .map(|s| s.class_name.as_str())
                        .unwrap_or(class_name)
                };
                if hdr.has_rep_layout {
                    let target_layout = self.layouts.get(target_class).unwrap_or(layout);
                    let mut target_props = if hdr.is_actor {
                        scratch_props
                            .get_or_insert_with(|| actor.properties.clone())
                            .clone()
                    } else {
                        target_layout.default_values()
                    };
                    match target_layout.receive_properties(
                        &mut pr,
                        &mut target_props,
                        &mut client.package_map,
                        &mut self.guid_cache,
                    ) {
                        Ok(res) => {
                            if hdr.is_actor {
                                scratch_props = Some(target_props);
                            }
                            decoded_blocks.push((
                                target_class.to_string(),
                                ActorBunchBlock::Properties {
                                    target_guid: hdr.target_guid,
                                    result: res,
                                },
                            ));
                        }
                        Err(e) => {
                            block_warnings.push((target_class.to_string(), payload_bits, format!("rep_props: {e}")));
                        }
                    }
                } else {
                    let target_cache = if hdr.is_actor {
                        net_cache
                    } else {
                        self.net_caches.get(target_class).unwrap_or(net_cache)
                    };
                    *client.package_map.capture_inline.get_mut() = Some(Vec::new());
                    let decoded = target_cache.decode_rpc(
                        &mut pr,
                        &mut client.package_map,
                        &mut self.guid_cache,
                    );
                    let paths = client.package_map.capture_inline.get_mut().take().unwrap_or_default();
                    match decoded {
                        Ok(mut rpc) => {
                            // Before its first export the inventory is a path relative to
                            // a replicated actor. DEFAULT alone is never a reply address.
                            if rpc.function_name == "ServerRequestActorItems"
                                && let Some(PropValue::Object(g)) = rpc.args.first_mut()
                                && g.is_default()
                            {
                                let resolved = paths.first().and_then(|path|
                                    resolve_inventory_path(path, client, &self.actors, &self.guid_cache));
                                let Some(guid) = resolved else {
                                    block_warnings.push((target_class.to_string(), payload_bits, "unresolved inventory path".into()));
                                    continue;
                                };
                                *g = guid;
                            }
                            // Only Blueprint additions dispatch on the leaf.
                            // Inherited methods keep their native handlers.
                            let route = actor.rpc_table.filter(|_| hdr.is_actor).and_then(|key| {
                                if let Some((_, parent)) = crate::inherited_rpc::binding(key) {
                                    return Some(if rpc.field_net_index >= self.net_caches[parent].max_field_index() {
                                        key
                                    } else {
                                        parent
                                    });
                                }
                                (rpc.field_net_index >= self.net_caches[class_name].max_field_index()).then_some(key)
                            });
                            decoded_blocks.push((
                                route.unwrap_or(target_class).to_string(),
                                ActorBunchBlock::Rpc {
                                    target_guid: hdr.target_guid,
                                    rpc,
                                },
                            ));
                        }
                        Err(e) => {
                            block_warnings.push((
                                target_class.to_string(),
                                payload_bits,
                                format!("rpc(target={}): {e}", hdr.target_guid.0),
                            ));
                        }
                    }
                }
            }
        }

        for (target_class, bits, warn) in block_warnings {
            self.emit_trace(
                &NetTraceRecord::new(sim_now, TraceDir::In, "warn")
                    .with_peer(peer)
                    .with_conn(client_id)
                    .with_channel(bunch.ch_index, "Actor", Some(bunch.ch_sequence))
                    .with_name(target_class)
                    .with_bits(bits)
                    .with_error(warn),
            );
        }

        for (target_class, block) in decoded_blocks {
            match block {
                ActorBunchBlock::Rpc { target_guid, rpc } => {
                    if matches!(rpc.function_name.as_str(), "ServerFireProjectile" | "ServerFireProjectileEx")
                        && (target_guid != actor_guid || self.actors.get(&actor_guid)
                            .and_then(|a| a.meta.owner_connection) != Some(client_id))
                    {
                        continue;
                    }
                    if retiring && (target_guid != actor_guid ||
                        !matches!(rpc.function_name.as_str(), "ServerStopFire" | "ServerStopAltFire" | "ServerStopSecondaryAction")) {
                        continue;
                    }
                    if self.trace.is_some() {
                        self.emit_trace(
                            &NetTraceRecord::new(sim_now, TraceDir::In, "rpc")
                                .with_peer(peer)
                                .with_conn(client_id)
                                .with_channel(bunch.ch_index, "Actor", Some(bunch.ch_sequence))
                                .with_name(format!("{target_class}::{}", rpc.function_name))
                                .with_bits(bunch.num_bits)
                                .with_detail(format!(
                                    "idx={} actor={} target={} args={}",
                                    rpc.field_net_index,
                                    actor_guid.0,
                                    target_guid.0,
                                    rpc.args.len()
                                )),
                        );
                    }
                    let ctx = RpcContext { connection_id: client_id, actor_guid, target_guid };
                    if let Err(e) = self.rpc_router.dispatch(&target_class, &ctx, &rpc) {
                        self.emit_trace(
                            &NetTraceRecord::new(sim_now, TraceDir::In, "warn")
                                .with_peer(peer)
                                .with_conn(client_id)
                                .with_channel(bunch.ch_index, "Actor", Some(bunch.ch_sequence))
                                .with_name(format!("{target_class}::{}", rpc.function_name))
                                .with_error(e),
                        );
                    }
                    events.push(ServerEvent::RpcReceived {
                        connection_id: client_id,
                        actor_guid,
                        function_name: rpc.function_name,
                    });
                }
                ActorBunchBlock::Properties { target_guid, result } => {
                    if self.trace.is_some() {
                        self.emit_trace(
                            &NetTraceRecord::new(sim_now, TraceDir::In, "rep_props")
                                .with_peer(peer)
                                .with_conn(client_id)
                                .with_channel(bunch.ch_index, "Actor", Some(bunch.ch_sequence))
                                .with_name(target_class)
                                .with_bits(bunch.num_bits)
                                .with_detail(format!(
                                    "target={} changed={}",
                                    target_guid.0,
                                    result.changed_properties.len()
                                )),
                        );
                    }
                }
            }
        }
        Ok(())
    }

    /// Sends a Server -> Client RPC on `actor_guid` to `connection_id`.
    ///
    /// `ClientRefreshDinoOrderGroup` expands into stock's 10-group refresh
    /// (`groupIndex = 0..=9`, `UseCurrentlySelectedGroup = 0`) with clean empty group
    /// data (`["", [], []]`) whenever no real dino group data is supplied, never the old
    /// fabricated `"Group N"` / `"Dino N"` labels. Stock only has 10 order groups (0..=9);
    /// sending groupIndex >= 10 writes out-of-bounds on the client and crashes `FMallocBinned`.
    pub fn send_client_rpc(
        &mut self,
        connection_id: u32,
        actor_guid: NetworkGuid,
        func_name: &str,
        args: &[PropValue],
    ) -> Result<(), String> {
        if func_name == "ClientRefreshDinoOrderGroup" {
            let empty_group = PropValue::Struct(vec![
                PropValue::Str(String::new()),
                PropValue::Array(Vec::new()),
                PropValue::Array(Vec::new()),
            ]);
            // Preserve a supplied group only when it is real data; reject the old
            // fabricated `"Group N"` / `"Dino N"` labels and emit every empty slot cleanly.
            let supplied = match (args.first(), args.get(1)) {
                (Some(PropValue::Int32(idx)), Some(data @ PropValue::Struct(fields)))
                    if (0..10).contains(idx) =>
                {
                    let mut fake = matches!(
                        fields.first(),
                        Some(PropValue::Str(name)) if name.starts_with("Group ")
                    );
                    if let Some(PropValue::Array(ids)) = fields.get(2) {
                        for entry in ids {
                            if let PropValue::Struct(entry_fields) = entry
                                && matches!(
                                    entry_fields.get(2),
                                    Some(PropValue::Str(name)) if name.starts_with("Dino ")
                                )
                            {
                                fake = true;
                            }
                        }
                    }
                    (!fake).then(|| (*idx, data.clone()))
                }
                _ => None,
            };
            for group_index in 0..10 {
                let group_data = match &supplied {
                    Some((idx, data)) if *idx == group_index => data.clone(),
                    _ => empty_group.clone(),
                };
                self.send_client_rpc_raw(
                    connection_id,
                    actor_guid,
                    func_name,
                    &[PropValue::Int32(group_index), group_data, PropValue::Int32(0)],
                )?;
            }
            return Ok(());
        }
        self.send_client_rpc_raw(connection_id, actor_guid, func_name, args)
    }

    fn send_client_rpc_raw(
        &mut self,
        connection_id: u32,
        actor_guid: NetworkGuid,
        func_name: &str,
        args: &[PropValue],
    ) -> Result<(), String> {
        let actor = self
            .actors
            .get(&actor_guid)
            .ok_or_else(|| format!("actor {actor_guid:?} not found"))?;
        let layout = self
            .layouts
            .get(&actor.class_name)
            .ok_or_else(|| format!("missing RepLayout {}", actor.class_name))?;
        let net_cache = self
            .net_caches
            .get(actor.rpc_table.unwrap_or(&actor.class_name))
            .ok_or_else(|| format!("missing ClassNetCache {}", actor.class_name))?;

        let actor_class = actor.class_name.as_str();
        let client = self
            .clients
            .get_mut(&connection_id)
            .ok_or_else(|| format!("client {connection_id} not found"))?;
        if !client.has_initialized_level_for(&actor.meta) {
            return Ok(());
        }
        if skip_unreliable_rpc(&client.conn, net_cache, func_name) {
            return Ok(());
        }
        let peer = client.addr;
        if !client.actor_channels.contains_key(&actor_guid) {
            client.alloc_actor_channel(actor_guid, layout);
        }
        let ch = client.actor_channels.get(&actor_guid).unwrap();
        let (bunch, exports) =
            ch.build_rpc_bunch(net_cache, actor_guid, func_name, args, &mut client.package_map, &self.guid_cache)?;
        let num_bits = bunch.num_bits;
        let reliable = bunch.reliable;
        let ch_index = bunch.ch_index;
        let bunch_hex: String = bunch.data.iter().take(54).map(|b| format!("{b:02x}")).collect();
        client.conn.send_bunch(bunch)?;
        client.pending_packet_exports.extend(exports.iter().copied());
        if self.trace.is_some() {
            let rpc_label = format!("{actor_class}::{func_name}");
            self.emit_trace(
                &NetTraceRecord::new(self.sim_time, TraceDir::Out, "rpc")
                    .with_peer(peer)
                    .with_conn(connection_id)
                    .with_channel(ch_index, "Actor", None)
                    .with_flags(reliable, false, false, false)
                    .with_name(rpc_label)
                    .with_bits(num_bits)
                    .with_detail(format!(
                        "actor={} args={} exports={} hex={}",
                        actor_guid.0,
                        args.len(),
                        exports.len(),
                        bunch_hex
                    )),
            );
        }
        Ok(())
    }

    /// Sends a Server -> Client RPC targeting an attached subobject (such as
    /// `UCharacterMovementComponent::ClientAckGoodMove` / `ClientAdjustPosition`).
    pub fn send_subobject_client_rpc(
        &mut self,
        connection_id: u32,
        actor_guid: NetworkGuid,
        subobject_guid: NetworkGuid,
        func_name: &str,
        args: &[PropValue],
    ) -> Result<(), String> {
        let actor = self
            .actors
            .get(&actor_guid)
            .ok_or_else(|| format!("actor {actor_guid:?} not found"))?;
        let sub = actor
            .subobjects
            .iter()
            .find(|s| s.guid == subobject_guid)
            .ok_or_else(|| format!("subobject {subobject_guid:?} not found on {actor_guid:?}"))?;
        let sub_class_guid = sub.class_guid;
        let stably_named = sub.stably_named;
        let actor_layout = self
            .layouts
            .get(&actor.class_name)
            .ok_or_else(|| format!("missing RepLayout {}", actor.class_name))?;
        let sub_net_cache = self
            .net_caches
            .get(&sub.class_name)
            .ok_or_else(|| format!("missing ClassNetCache {}", sub.class_name))?;

        let sub_class_name = sub.class_name.as_str();
        let client = self
            .clients
            .get_mut(&connection_id)
            .ok_or_else(|| format!("client {connection_id} not found"))?;
        if !client.has_initialized_level_for(&actor.meta) {
            return Ok(());
        }
        if skip_unreliable_rpc(&client.conn, sub_net_cache, func_name) {
            if self.trace.is_some() {
                let balance = client.conn.queued_bits;
                self.emit_trace(&NetTraceRecord::new(self.sim_time, TraceDir::Out, "unreliable_skipped")
                    .with_conn(connection_id)
                    .with_name(func_name)
                    .with_detail(format!("queued_bits={balance}")));
            }
            return Ok(());
        }
        let peer = client.addr;
        if !client.actor_channels.contains_key(&actor_guid) {
            client.alloc_actor_channel(actor_guid, actor_layout);
        }
        let ch = client.actor_channels.get(&actor_guid).unwrap();
        let (bunch, exports) = ch.build_subobject_rpc_bunch(
            sub_net_cache,
            subobject_guid,
            sub_class_guid,
            stably_named,
            func_name,
            args,
            &mut client.package_map,
            &self.guid_cache,
        )?;
        let num_bits = bunch.num_bits;
        let reliable = bunch.reliable;
        let ch_index = bunch.ch_index;
        client.conn.send_bunch(bunch)?;
        client.pending_packet_exports.extend(exports.iter().copied());
        if self.trace.is_some() {
            let rpc_label = format!("{sub_class_name}::{func_name}");
            self.emit_trace(
                &NetTraceRecord::new(self.sim_time, TraceDir::Out, "rpc")
                    .with_peer(peer)
                    .with_conn(connection_id)
                    .with_channel(ch_index, "Actor", None)
                    .with_flags(reliable, false, false, false)
                    .with_name(rpc_label)
                    .with_bits(num_bits)
                    .with_detail(format!(
                        "actor={} sub={} args={} exports={}",
                        actor_guid.0,
                        subobject_guid.0,
                        args.len(),
                        exports.len()
                    )),
            );
        }
        Ok(())
    }

    /// Sends a stock `AShooterPlayerController::ClientChatMessage` (`FieldNetIndex = 128`,
    /// 13-field `FChatMessage` struct) to `connection_id` so the message renders on the client HUD.
    #[allow(clippy::too_many_arguments)]
    pub fn send_client_chat_message(
        &mut self,
        connection_id: u32,
        pc_guid: NetworkGuid,
        sender_name: &str,
        sender_steam_name: &str,
        sender_tribe_name: &str,
        sender_id: u32,
        message: &str,
        sender_team_index: i32,
        received_time: f64,
        send_mode: u8,
        user_id: &str,
    ) -> Result<(), String> {
        let chat_struct = PropValue::Struct(vec![
            PropValue::Str(sender_name.to_string()),
            PropValue::Str(sender_steam_name.to_string()),
            PropValue::Str(sender_tribe_name.to_string()),
            PropValue::UInt32(sender_id),
            PropValue::Str(message.to_string()),
            PropValue::Str(String::new()), // Receiver
            PropValue::Int32(sender_team_index),
            PropValue::Double(received_time),
            PropValue::Byte(send_mode),
            PropValue::UInt32(0), // RadioFrequency
            PropValue::Byte(0),   // ChatType (0 = GlobalChatList)
            PropValue::Object(NetworkGuid::INVALID), // SenderIcon
            PropValue::Str(user_id.to_string()),
        ]);
        self.send_client_rpc(connection_id, pc_guid, "ClientChatMessage", &[chat_struct])
    }

    /// Number of unacknowledged reliable bunches currently in flight on `actor_guid`'s
    /// channel for `connection_id` (`0` if the client or channel is not open).
    pub fn reliable_in_flight_for_actor(&self, connection_id: u32, actor_guid: NetworkGuid) -> usize {
        let Some(client) = self.clients.get(&connection_id) else {
            return 0;
        };
        let Some(ach) = client.actor_channels.get(&actor_guid) else {
            return 0;
        };
        client.conn.channel_reliable_in_flight(ach.ch_index)
    }

    /// Sends `AShooterPlayerController::ClientAddActorItem` (`FieldNetIndex = 122`) to add a live
    /// replicated `FItemNetInfo` to `inv_guid` on the client HUD/inventory/hotbar.
    pub fn send_client_add_actor_item(
        &mut self,
        connection_id: u32,
        pc_guid: NetworkGuid,
        inv_guid: NetworkGuid,
        item: ItemNetInfo,
        equip_item: bool,
        show_hud_notification: bool,
    ) -> Result<(), String> {
        if self.trace.is_some() {
            eprintln!("net: item cid={connection_id} id={}:{} guid={} path={:?} stats={} engram={}",
                item.item_id1, item.item_id2, item.item_archetype.0,
                self.guid_cache.full_path(item.item_archetype), item.use_item_stats, item.is_engram);
        }
        self.send_client_rpc(
            connection_id,
            pc_guid,
            "ClientAddActorItem",
            &[
                PropValue::Object(inv_guid),
                PropValue::ItemNetInfo(Box::new(item)),
                PropValue::Bool(equip_item),
                PropValue::Bool(show_hud_notification),
            ],
        )
    }

    /// Sends `AShooterPlayerController::ClientUpdateItemQuantity` (`FieldNetIndex = 228`).
    pub fn send_client_update_item_quantity(
        &mut self,
        connection_id: u32,
        pc_guid: NetworkGuid,
        inv_guid: NetworkGuid,
        item_id1: u32,
        item_id2: u32,
        quantity: i32,
    ) -> Result<(), String> {
        let item_id = PropValue::Struct(vec![PropValue::UInt32(item_id1), PropValue::UInt32(item_id2)]);
        self.send_client_rpc(
            connection_id,
            pc_guid,
            "ClientUpdateItemQuantity",
            &[PropValue::Object(inv_guid), item_id, PropValue::Int32(quantity)],
        )
    }

    /// Sends `AShooterPlayerController::ClientRemoveActorItem` (`FieldNetIndex = 190`).
    pub fn send_client_remove_actor_item(
        &mut self,
        connection_id: u32,
        pc_guid: NetworkGuid,
        inv_guid: NetworkGuid,
        item_id1: u32,
        item_id2: u32,
        show_hud_message: bool,
    ) -> Result<(), String> {
        let item_id = PropValue::Struct(vec![PropValue::UInt32(item_id1), PropValue::UInt32(item_id2)]);
        self.send_client_rpc(
            connection_id,
            pc_guid,
            "ClientRemoveActorItem",
            &[
                PropValue::Object(inv_guid),
                item_id,
                PropValue::Bool(show_hud_message),
            ],
        )
    }

    /// Sends `AShooterPlayerController::ClientNotifyUnlockedEngram` (`FieldNetIndex = 169`).
    pub fn send_client_notify_unlocked_engram(
        &mut self,
        connection_id: u32,
        pc_guid: NetworkGuid,
        item_class_guid: NetworkGuid,
        is_tek_gram: bool,
    ) -> Result<(), String> {
        self.send_client_rpc(
            connection_id,
            pc_guid,
            "ClientNotifyUnlockedEngram",
            &[PropValue::Object(item_class_guid), PropValue::Bool(is_tek_gram)],
        )
    }

    /// Sends stock `AShooterPlayerController::ClientRunLocalConsoleCommand` (`FieldNetIndex = 195`,
    /// `Command: StrProperty, bWriteToLog: BoolProperty`) so the client executes a local console
    /// command (used for the seamless-handover `arkmods reconnect <line>` instruction).
    pub fn send_client_run_local_console_command(
        &mut self,
        connection_id: u32,
        pc_guid: NetworkGuid,
        command: &str,
        write_to_log: bool,
    ) -> Result<(), String> {
        self.send_client_rpc(
            connection_id,
            pc_guid,
            "ClientRunLocalConsoleCommand",
            &[PropValue::Str(command.to_string()), PropValue::Bool(write_to_log)],
        )
    }

    /// Sends stock `APlayerController::ClientTravelInternal` (`FieldNetIndex = 82`,
    /// `URL: StrProperty, TravelType: ByteProperty(4:ETravelType), bSeamless: BoolProperty,
    /// MapPackageGuid: FGuid/4xInt`) so a vanilla client travels to `url` (used for the
    /// seamless-handover reconnect of clients without the OpenARK payload).
    pub fn send_client_travel(
        &mut self,
        connection_id: u32,
        pc_guid: NetworkGuid,
        url: &str,
        travel_type: u8,
        seamless: bool,
        package_guid: [i32; 4],
    ) -> Result<(), String> {
        let guid = PropValue::Struct(
            package_guid
                .iter()
                .map(|&v| PropValue::Int32(v))
                .collect::<Vec<_>>(),
        );
        self.send_client_rpc(
            connection_id,
            pc_guid,
            "ClientTravelInternal",
            &[
                PropValue::Str(url.to_string()),
                PropValue::Byte(travel_type),
                PropValue::Bool(seamless),
                guid,
            ],
        )
    }

    /// Sends `UPrimalInventoryComponent::NetAddItemToSlot` (`FieldNetIndex = 6`) on the
    /// character's inventory subobject so the item appears in the client's HUD hotbar slot `0..9`.
    #[allow(clippy::too_many_arguments)]
    pub fn send_net_add_item_to_slot(
        &mut self,
        connection_id: u32,
        character_guid: NetworkGuid,
        inv_guid: NetworkGuid,
        item_id1: u32,
        item_id2: u32,
        slot_index: i32,
        force: bool,
    ) -> Result<(), String> {
        let item_id = PropValue::Struct(vec![PropValue::UInt32(item_id1), PropValue::UInt32(item_id2)]);
        self.send_subobject_client_rpc(
            connection_id,
            character_guid,
            inv_guid,
            "NetAddItemToSlot",
            &[item_id, PropValue::Int32(slot_index), PropValue::Bool(force)],
        )
    }

    /// Update the connection and close its channels for a level on unload.
    /// ServerUpdateLevelVisibility closes them before the next replication pass.
    pub fn set_streamed_level_visibility(&mut self, cid: u32, package: &str, visible: bool, now: f64) {
        let Some(client) = self.clients.get_mut(&cid) else { return };
        let package = package.to_ascii_lowercase();
        if visible {
            client.visible_streamed_levels.insert(package);
        } else if client.visible_streamed_levels.remove(&package) {
            let unloaded: Vec<_> = client.actor_channels.keys().copied().filter(|guid| {
                self.actors.get(guid).is_some_and(|actor| {
                    actor.meta.streamed_level.as_deref() == Some(package.as_str())
                })
            }).collect();
            for guid in unloaded {
                self.close_actor_channel(cid, guid, now, "level-hidden");
            }
        }
    }

    fn close_actor_channel(&mut self, cid: u32, guid: NetworkGuid, now: f64, reason: &str) {
        let client = self.clients.get_mut(&cid).unwrap();
        let Some(channel) = client.actor_channels.remove(&guid) else { return };
        client.retiring_weapons.remove(&guid);
        client.channel_to_actor.remove(&channel.ch_index);
        let _ = client.conn.close_channel(channel.ch_index, false);
        let peer = client.addr;
        self.emit_trace(
            &NetTraceRecord::new(now, TraceDir::Out, "actor_close")
                .with_peer(peer)
                .with_conn(cid)
                .with_channel(channel.ch_index, "Actor", None)
                .with_flags(true, false, true, false)
                .with_detail(format!("guid={} reason={reason}", guid.0)),
        );
    }

    /// Runs one server replication tick (`UNetDriver::ServerReplicateActors`) for every joined
    /// client, returning all outgoing UDP packets `(peer_addr, bytes)`.
    pub fn tick_replicate(&mut self, dt: f64, now_secs: f64) -> Result<Vec<(SocketAddr, Vec<u8>)>, String> {
        self.sim_time = now_secs;
        let actor_metas: Vec<NetActorMeta> = self.actors.values().map(|a| a.meta.clone()).collect();
        let client_ids: Vec<u32> = self.clients.keys().copied().collect();
        let mut outgoing = Vec::new();

        // Stock `AShooterGameMode::Tick` inline-auth completion sweep: for
        // each parked login (`AwaitingAuth`), a completed backend verdict
        // either Welcomes the player or kicks it with
        // "Invalid authentication token."; an unfinished check older than
        // 120 s is kicked with "Timed Out Authenticating".
        {
            let pending: Vec<u32> = self
                .clients
                .iter()
                .filter(|(_, c)| c.handshake.state == HandshakeState::AwaitingAuth)
                .map(|(&cid, _)| cid)
                .collect();
            for cid in pending {
                let hs_events = {
                    let client = match self.clients.get_mut(&cid) {
                        Some(c) => c,
                        None => continue,
                    };
                    if client.handshake.auth_started_secs.is_none() {
                        client.handshake.auth_started_secs = Some(now_secs);
                    }
                    let verdict = client
                        .handshake
                        .steam_id
                        .and_then(|sid| self.config.ticket_verifier.as_ref().and_then(|v| v.take_verdict(sid)));
                    match verdict {
                        Some(passed) => {
                            let cfg = self.config.clone();
                            client.handshake.on_auth_verdict(&cfg, passed)
                        }
                        None => client.handshake.poll_auth_timeout(now_secs),
                    }
                };
                if hs_events.is_empty() {
                    continue;
                }
                let mut disconnect = false;
                if let Some(client) = self.clients.get_mut(&cid) {
                    for ev in &hs_events {
                        match ev {
                            HandshakeEvent::SendControl(reply) => {
                                client.conn.send_bunch(reply.to_bunch(false))?;
                            }
                            HandshakeEvent::Disconnect { .. } => disconnect = true,
                            _ => {}
                        }
                    }
                }
                let peer = self.clients.get(&cid).map(|c| c.addr);
                let flushed = match self.clients.get_mut(&cid) {
                    Some(client) => {
                        let mut pkts = client.conn.flush_net(now_secs);
                        if disconnect {
                            let _ = client.conn.close_channel(CONTROL_CHANNEL_INDEX, false);
                            pkts.extend(client.conn.flush_net(now_secs));
                        }
                        pkts
                    }
                    None => Vec::new(),
                };
                if let Some(peer) = peer {
                    for (_pid, pkt) in flushed {
                        outgoing.push((peer, pkt));
                    }
                }
                if disconnect {
                    if let Some(client) = self.clients.remove(&cid) {
                        self.addr_to_client.remove(&client.addr);
                    }
                    self.scheduler.remove_connection(cid);
                    if let Some(peer) = peer {
                        self.sns.remove_peer(&peer);
                    }
                }
            }
        }

        for cid in client_ids {
            let (is_joined, viewer, open_guids, bit_budget, peer) = {
                let c = &self.clients[&cid];
                let budget = ((c.conn.current_net_speed as f64 * 8.0 * dt).max(512.0) as i64)
                    .saturating_sub(c.conn.queued_bits.max(0));
                let open: Vec<NetworkGuid> = c.actor_channels.keys().copied().collect();
                (c.handshake.state == HandshakeState::Joined, c.viewer, open, budget, c.addr)
            };

            if is_joined {
                // UE 4.5 `UPrimalInventoryComponent::InitializeInventory` (line 1797)
                // asserts `Client had no PlayerController when received a PrimalInventoryComponent!`.
                // Never replicate world containers, supply crates, dinos, or foliage to a
                // client until its own `ShooterPlayerController` actor channel is already
                // open, and always replicate `ShooterPlayerController` ahead of owned
                // `Pawn`/`Weapon` actors on that first frame.
                let is_ark_session = self.actors.values().any(|a| {
                    a.class_name == "ShooterGameState" || a.class_name == "ShooterPlayerController"
                });
                let has_pc_open = self.actors.values().any(|a| {
                    a.meta.owner_connection == Some(cid)
                        && a.class_name == "ShooterPlayerController"
                        && open_guids.contains(&a.guid)
                });
                let gated_metas: Vec<NetActorMeta>;
                let metas_for_client: &[NetActorMeta] = if is_ark_session && !has_pc_open {
                    gated_metas = actor_metas
                        .iter()
                        .filter(|m| {
                            self.actors.get(&m.actor_guid).is_some_and(|a| {
                                a.class_name == "WorldSettings"
                                    || a.class_name == "ShooterGameState"
                                    || a.meta.owner_connection == Some(cid)
                            })
                        })
                        .cloned()
                        .collect();
                    &gated_metas
                } else {
                    &actor_metas
                };
                let client = &self.clients[&cid];
                let channels = &client.actor_channels;
                let mut plan = self.scheduler.schedule_pending(
                    &viewer,
                    metas_for_client,
                    &open_guids,
                    now_secs,
                    bit_budget,
                    256,
                    |actor| client.has_initialized_level_for(actor),
                    |guid| !channels.get(&guid).is_some_and(|ch| ch.opened &&
                        self.actors.get(&guid).is_some_and(|a| ch.last_replicated_gen == a.change_gen)),
                );
                if is_ark_session && !has_pc_open {
                    plan.replicate_now.sort_by_key(|pa| {
                        match self.actors.get(&pa.actor_guid).map(|a| a.class_name.as_str()) {
                            Some("WorldSettings") => 0u8,
                            Some("ShooterGameState") => 1,
                            Some("ShooterPlayerController") => 2,
                            Some("ShooterPlayerState") => 3,
                            _ => 4,
                        }
                    });
                }

                // Close channels that became irrelevant.
                for irr_guid in plan.become_irrelevant {
                    self.close_actor_channel(cid, irr_guid, now_secs, "irrelevant");
                }

                // Replicate prioritized actors (and any attached subobjects) within bandwidth budget.
                let mut pending_exports: Vec<NetworkGuid> = Vec::new();
                for pa in plan.replicate_now {
                    let exports = self.replicate_actor_for_client(cid, pa.actor_guid, now_secs)?;
                    pending_exports.extend(exports);
                }

                let flushed = {
                    let c = self.clients.get_mut(&cid).unwrap();
                    // Pace outbound UDP datagrams per tick (`<= 16` packets/tick @ 30 Hz =
                    // ~200 KB/s) so large initial partial-bunch bursts (e.g. 700+ engram
                    // NetGUID exports on `ShooterPlayerState`) never overflow client UDP
                    // socket buffers. Tie `pending_packet_exports` to the *last* packet once
                    // the queued-bunch backlog finishes draining so `PackageMapServer` can
                    // never elide a NetGUID export before the final partial bunch carrying it
                    // has been ACKed by the client (otherwise `FItemNetInfo::NetSerialize`
                    // sees an unmapped `DefaultItem == nullptr` and fails `ReceivedBunch`).
                    const MAX_PACKETS_PER_TICK: usize = 16;
                    let mut flushed = if c.conn.has_pending_data()
                        || (now_secs - c.conn.stats.last_send_time) >= 0.2
                    {
                        c.conn.flush_net_capped(now_secs, MAX_PACKETS_PER_TICK)
                    } else {
                        Vec::new()
                    };
                    c.pending_packet_exports.extend(pending_exports);
                    if c.conn.queued_bunches_len() == 0 {
                        let all_exports = std::mem::take(&mut c.pending_packet_exports);
                        if let Some(&(last_pid, _)) = flushed.last()
                            && !all_exports.is_empty()
                        {
                            c.package_map.record_packet_exports(last_pid, all_exports);
                        }
                    }
                    // Real UE4 keepalive (not just an SNS ACK frame) so the client's
                    // `LastReceiveTime` stays fresh while replication is idle. Guarded
                    // on `packets_sent > 0` to never perturb the first handshake packet.
                    if flushed.is_empty()
                        && c.conn.stats.packets_sent > 0
                        && (now_secs - c.conn.stats.last_send_time) >= UE_KEEPALIVE_INTERVAL_SECS
                    {
                        flushed.push(c.conn.send_keepalive(now_secs));
                    }
                    flushed
                };
                for (pid, pkt) in flushed {
                    if self.trace.is_some() {
                        self.emit_trace(
                            &NetTraceRecord::new(now_secs, TraceDir::Out, "udp")
                                .with_peer(peer)
                                .with_conn(cid)
                                .with_packet_id(pid)
                                .with_bytes(pkt.len())
                                .with_detail("replicate"),
                        );
                    }
                    outgoing.push((peer, pkt));
                }
            } else {
                // Only flush handshaking clients when they have queued data/resends or after the
                // stock keepalive interval (~0.5s), so passive ACKs piggyback on the next control
                // reply (matching stock `UNetConnection::Tick` where `ACK(0)` rides on `RECV[1]`).
                let flushed = {
                    let c = self.clients.get_mut(&cid).unwrap();
                    let mut flushed = if c.conn.has_pending_data()
                        || (now_secs - c.conn.stats.last_send_time) >= 0.2
                    {
                        c.conn.flush_net(now_secs)
                    } else {
                        Vec::new()
                    };
                    // During a long mod/map load the UE4 game thread sends nothing, but
                    // stock expects periodic packets: emit a real UE4 keepalive every
                    // `UE_KEEPALIVE_INTERVAL_SECS` (never before the first handshake
                    // packet, so Challenge/ACK(0) ordering is untouched).
                    if flushed.is_empty()
                        && c.conn.stats.packets_sent > 0
                        && (now_secs - c.conn.stats.last_send_time) >= UE_KEEPALIVE_INTERVAL_SECS
                    {
                        flushed.push(c.conn.send_keepalive(now_secs));
                    }
                    flushed
                };
                for (pid, pkt) in flushed {
                    if self.trace.is_some() {
                        self.emit_trace(
                            &NetTraceRecord::new(now_secs, TraceDir::Out, "udp")
                                .with_peer(peer)
                                .with_conn(cid)
                                .with_packet_id(pid)
                                .with_bytes(pkt.len())
                                .with_detail("handshake_flush"),
                        );
                    }
                    outgoing.push((peer, pkt));
                }
            }
            // ASE UNetConnection::Tick purges ACKs and flushes before it
            // drains QueuedBytes and caps unused credit for the next frame.
            self.clients.get_mut(&cid).unwrap().conn.tick_bandwidth(dt);
        }

        // Wrap outgoing UE4 packets for any GameNetworkingSockets v5 peers and emit SNS keepalives.
        let mut wrapped_out = Vec::with_capacity(outgoing.len());
        for (peer, pkt) in outgoing {
            let wire = self.sns.wrap_outbound(peer, pkt, now_secs);
            wrapped_out.push((peer, wire));
        }
        wrapped_out.extend(self.sns.tick_keepalives(now_secs));

        if let Some(ref tr) = self.trace {
            tr.flush();
        }

        Ok(wrapped_out)
    }

    /// Synchronizes current joined players and active mods into an [`A2sState`] snapshot.
    pub fn sync_a2s_state(&self, a2s: &mut A2sState) {
        a2s.mods = self.config.active_mods.clone();
        a2s.password_protected = self.config.server_password.as_deref().is_some_and(|p| !p.is_empty());
        a2s.max_players = self.config.max_players.min(255) as u8;
        a2s.players = self
            .clients
            .values()
            .filter(|c| c.handshake.state == HandshakeState::Joined)
            .map(|c| A2sPlayer {
                name: c.handshake.player_name.clone(),
                score: 0,
                duration_secs: c.joined_at_secs.map(|t| (self.sim_time - t).max(0.0) as f32).unwrap_or(0.0),
            })
            .collect();
    }

    /// Executes a standard ARK RCON admin command against this server's state.
    pub fn handle_rcon_command(&mut self, cmd: &str) -> String {
        let trimmed = cmd.trim();
        let (verb, rest) = trimmed.split_once(' ').unwrap_or((trimmed, ""));
        match verb.to_ascii_lowercase().as_str() {
            "listplayers" => {
                let mut list: Vec<(String, u64)> = self
                    .clients
                    .values()
                    .filter(|c| c.handshake.state == HandshakeState::Joined)
                    .map(|c| (c.handshake.player_name.clone(), c.handshake.steam_id.unwrap_or(0)))
                    .collect();
                list.sort_by_key(|(_, id)| *id);
                format_ark_list_players(&list)
            }
            "serverchat" | "broadcast" => {
                let msg = rest.trim();
                self.chat_log.push(format!("SERVER: {msg}"));
                "Server received, But no response!! \n ".into()
            }
            "getchat" => {
                if self.chat_log.is_empty() {
                    "Server received, But no response!! \n ".into()
                } else {
                    format!("{}\n \n ", std::mem::take(&mut self.chat_log).join("\n"))
                }
            }
            "saveworld" => "World Saved \n ".into(),
            "kickplayer" => {
                let target = rest.trim().parse::<u64>().ok();
                if let Some(steam_id) = target
                    && let Some((&cid, addr)) = self
                        .clients
                        .iter()
                        .find(|(_, c)| c.handshake.steam_id == Some(steam_id))
                        .map(|(k, c)| (k, c.addr))
                {
                    self.clients.remove(&cid);
                    self.addr_to_client.remove(&addr);
                    self.scheduler.remove_connection(cid);
                    return format!("Kicked {steam_id}");
                }
                "Player not found".into()
            }
            _ => format!("Unknown command: {trimmed}"),
        }
    }
}

/// Non-blocking UDP socket driver wrapping [`DedicatedNetServer`] for live socket I/O.
pub struct UdpGameServer {
    socket: UdpSocket,
    pub net: DedicatedNetServer,
}

impl UdpGameServer {
    pub fn bind(bind_addr: &str, config: HandshakeConfig) -> std::io::Result<Self> {
        let socket = UdpSocket::bind(bind_addr)?;
        socket.set_nonblocking(true)?;
        Ok(Self { socket, net: DedicatedNetServer::new(config) })
    }

    pub fn local_addr(&self) -> std::io::Result<SocketAddr> {
        self.socket.local_addr()
    }

    /// Drains all waiting UDP datagrams, dispatches control/RPCs, runs one replication tick,
    /// and transmits all resulting UDP packets.
    pub fn poll_and_tick(&mut self, dt: f64, now_secs: f64) -> Result<Vec<ServerEvent>, String> {
        let events = self.poll_inputs(now_secs)?;
        self.replicate_and_flush(dt, now_secs)?;
        Ok(events)
    }

    /// Receive one bounded input batch. Control replies (including rejection
    /// and disconnect) are immediate. Leave gameplay ACKs buffered so the
    /// owner can dispatch queued RPCs before this frame's replication.
    pub fn poll_inputs(&mut self, now_secs: f64) -> Result<Vec<ServerEvent>, String> {
        /// Upper bound on datagrams drained in one tick so a burst of concurrent clients
        /// (or a UDP flood) cannot livelock `recv_from` and starve simulation/replication.
        const MAX_PACKETS_PER_TICK: usize = 256;
        let mut buf = [0u8; 4096];
        let mut events = Vec::new();
        for _ in 0..MAX_PACKETS_PER_TICK {
            match self.socket.recv_from(&mut buf) {
                Ok((n, peer)) => match self.net.on_udp_packet(peer, &buf[..n], now_secs) {
                    Ok((replies, evs)) => {
                        events.extend(evs);
                        for (to, pkt) in replies {
                            let _ = self.socket.send_to(&pkt, to);
                        }
                    }
                    Err(e) => {
                        // Never kill the live dedicated server loop on one malformed or unexpected
                        // peer datagram; record it to `--net-trace` and continue serving.
                        self.net.emit_trace(
                            &NetTraceRecord::new(now_secs, TraceDir::In, "error")
                                .with_peer(peer)
                                .with_bytes(n)
                                .with_hex_prefix(&buf[..n], 64)
                                .with_error(format!("on_udp_packet: {e}")),
                        );
                    }
                },
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                // Windows Winsock returns WSAECONNRESET (10054) on unconnected UDP sockets
                // when an earlier send_to hit a peer port that has since closed (ICMP unreachable).
                Err(e) if e.kind() == std::io::ErrorKind::ConnectionReset => continue,
                Err(e) => return Err(format!("UDP recv_from error: {e}")),
            }
        }
        Ok(events)
    }

    /// Finish one frame after its gameplay handlers have run.
    pub fn replicate_and_flush(&mut self, dt:f64, now_secs:f64) -> Result<(), String> {
        let out = self.net.tick_replicate(dt, now_secs)?;
        for (to, pkt) in out {
            let _ = self.socket.send_to(&pkt, to);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bitstream::Guid;

    #[test]
    fn saturated_connections_still_send_reliable_rpcs_and_report_unknown_names() {
        use crate::stock_layouts::{CHARACTER_MOVEMENT_COMPONENT, SHOOTER_PLAYER_CONTROLLER};
        let movement = CHARACTER_MOVEMENT_COMPONENT.build_class_net_cache();
        let controller = SHOOTER_PLAYER_CONTROLLER.build_class_net_cache();
        let mut conn = NetConnection::new_ark_server();
        assert!(!skip_unreliable_rpc(&conn, &movement, "ClientAckGoodMove"));
        conn.queue_ack(34);
        // 14 packet bits, one ACK flag and 14 bits for the acknowledged ID.
        conn.queued_bits = -3 * 8;
        assert!(skip_unreliable_rpc(&conn, &movement, "ClientAckGoodMove"));
        assert!(!skip_unreliable_rpc(&conn, &controller, "ClientChatMessage"));
        conn.queued_bits = -4 * 8;
        assert!(!skip_unreliable_rpc(&conn, &movement, "ClientAckGoodMove"));
        conn.queued_bits = 8;
        for name in ["ClientAckGoodMove", "ClientAdjustPosition", "ClientVeryShortAdjustPosition"] {
            assert!(skip_unreliable_rpc(&conn, &movement, name));
        }
        assert!(!skip_unreliable_rpc(&conn, &controller, "ClientChatMessage"));
        assert!(!skip_unreliable_rpc(&conn, &controller, "UnknownRpc"));
    }

    fn peer(port: u16) -> SocketAddr {
        SocketAddr::from(([127, 0, 0, 1], port))
    }

    /// Inserts a synthetic client directly (no wire handshake) with the given
    /// handshake state and packet timestamps.
    #[allow(clippy::too_many_arguments)]
    fn add_client(
        server: &mut DedicatedNetServer,
        addr: SocketAddr,
        state: HandshakeState,
        steam_id: Option<u64>,
        last_recv: f64,
        last_send: f64,
        packets_sent: u64,
    ) -> u32 {
        let id = server.next_client_id;
        server.next_client_id += 1;
        let mut c = ClientSession::new(id, addr, 0xABCD);
        c.handshake.state = state;
        c.handshake.steam_id = steam_id;
        c.conn.stats.last_recv_time = last_recv;
        c.conn.stats.last_send_time = last_send;
        c.conn.stats.packets_sent = packets_sent;
        server.addr_to_client.insert(addr, id);
        server.clients.insert(id, c);
        id
    }

    /// (a) Raw UDP: an `AwaitingJoin` client stuck in a 60 s mod load receives a
    /// real UE4 keepalive every 0.5 s, so `packets_sent` (and thus the client's
    /// `LastReceiveTime`) keeps advancing. Nothing is emitted before the first
    /// packet ever sent (`packets_sent == 0` guards handshake ordering).
    #[test]
    fn keepalive_emitted_during_long_awaiting_join_load_raw_udp() {
        let mut server = DedicatedNetServer::new(HandshakeConfig::default());
        // Never sent anything yet: no keepalive may disrupt the first packet.
        let fresh = add_client(
            &mut server,
            peer(41001),
            HandshakeState::AwaitingJoin,
            Some(76561198000000001),
            10.0,
            10.0,
            0,
        );
        let out = server.tick_replicate(0.033, 20.0).unwrap();
        assert!(out.is_empty(), "no keepalive before first handshake packet: {out:?}");
        assert_eq!(server.clients[&fresh].conn.stats.packets_sent, 0);
        server.clients.remove(&fresh);
        server.addr_to_client.remove(&peer(41001));

        let cid = add_client(
            &mut server,
            peer(41002),
            HandshakeState::AwaitingJoin,
            Some(76561198000000001),
            10.0,
            10.0,
            1,
        );
        // 60 s load, ticked every 0.5 s: one keepalive per tick.
        for i in 1..=120u64 {
            let now = 10.0 + 0.5 * i as f64;
            let out = server.tick_replicate(0.5, now).unwrap();
            assert_eq!(out.len(), 1, "expected one keepalive at t={now}: {out:?}");
            assert_eq!(out[0].0, peer(41002));
            assert_eq!(server.clients[&cid].conn.stats.packets_sent, 1 + i);
            assert_eq!(server.clients[&cid].conn.stats.last_send_time, now);
        }
        // Between intervals: nothing.
        let out = server.tick_replicate(0.2, 70.2).unwrap();
        assert!(out.is_empty(), "no keepalive before 0.5 s elapsed: {out:?}");
    }

    /// (a, SNS) The same keepalive, SNS-wrapped, reaches an SNS peer as a data
    /// frame carrying the UE4 keepalive payload.
    #[test]
    fn keepalive_emitted_during_long_awaiting_join_load_sns() {
        let mut server = DedicatedNetServer::new(HandshakeConfig::default());
        let addr = peer(41003);
        let cid = add_client(
            &mut server,
            addr,
            HandshakeState::AwaitingJoin,
            Some(76561198000000001),
            5.0,
            5.0,
            3,
        );
        server.sns.insert_test_session(addr, 5.0);

        let out = server.tick_replicate(0.6, 5.6).unwrap();
        assert_eq!(out.len(), 1, "one SNS-wrapped keepalive expected: {out:?}");
        assert_eq!(out[0].0, addr);
        assert_eq!(out[0].1[0], 0x80, "SNS data-frame marker: {:02x?}", &out[0].1[..4]);
        assert_eq!(server.clients[&cid].conn.stats.packets_sent, 4);
        assert_eq!(server.clients[&cid].conn.stats.last_send_time, 5.6);

        // Next interval emits again (60 s load would repeat this every 0.5 s).
        let out = server.tick_replicate(0.5, 6.1).unwrap();
        assert_eq!(out.len(), 1);
        assert_eq!(server.clients[&cid].conn.stats.packets_sent, 5);
    }

    /// (b) A joined client silent > 45 s is pruned with `PlayerDisconnected`,
    /// removed from `clients`, `addr_to_client`, and SNS.
    #[test]
    fn joined_client_silent_over_45s_is_pruned() {
        let mut server = DedicatedNetServer::new(HandshakeConfig::default());
        let addr = peer(41004);
        let cid = add_client(
            &mut server,
            addr,
            HandshakeState::Joined,
            Some(76561198090749127),
            100.0,
            100.0,
            9,
        );
        server.sns.insert_test_session(addr, 100.0);

        // 44 s of silence: still alive.
        assert!(server.prune_timed_out_clients(144.0).is_empty());
        assert!(server.clients.contains_key(&cid));

        let events = server.prune_timed_out_clients(146.0);
        assert_eq!(events.len(), 1);
        match &events[0] {
            ServerEvent::PlayerDisconnected { connection_id, reason } => {
                assert_eq!(*connection_id, cid);
                assert!(reason.contains("timed out"), "reason: {reason}");
            }
            other => panic!("expected PlayerDisconnected, got {other:?}"),
        }
        assert!(!server.clients.contains_key(&cid));
        assert!(!server.addr_to_client.contains_key(&addr));
        assert!(server.sns.session(&addr).is_none());
    }

    /// (c) A handshaking client gets the generous 180 s window: alive at 120 s
    /// of silence, pruned past 180 s. A client that never recorded receive
    /// activity (`last_recv_time == 0.0`) is never pruned.
    #[test]
    fn handshaking_client_uses_180s_timeout_and_zero_activity_never_pruned() {
        let mut server = DedicatedNetServer::new(HandshakeConfig::default());
        let cid = add_client(
            &mut server,
            peer(41005),
            HandshakeState::AwaitingJoin,
            Some(76561198000000002),
            100.0,
            100.0,
            2,
        );
        let synthetic = add_client(
            &mut server,
            peer(41006),
            HandshakeState::AwaitingJoin,
            None,
            0.0,
            0.0,
            0,
        );

        assert!(server.prune_timed_out_clients(220.0).is_empty(), "120 s silent must survive");
        assert!(server.clients.contains_key(&cid));

        let events = server.prune_timed_out_clients(281.0);
        assert_eq!(events.len(), 1, "only the timed-out handshaking client prunes");
        assert!(matches!(
            &events[0],
            ServerEvent::PlayerDisconnected { connection_id, .. } if *connection_id == cid
        ));
        assert!(!server.clients.contains_key(&cid));
        // Never-recorded activity: untouched even at absurd times.
        assert!(server.prune_timed_out_clients(999_999.0).is_empty());
        assert!(server.clients.contains_key(&synthetic));
    }

    /// Drives one raw-UDP client through Hello -> Login -> Join, returning the
    /// events emitted by the Join packet.
    fn drive_join(
        server: &mut DedicatedNetServer,
        addr: SocketAddr,
        steam_id: u64,
        name: &str,
        t: f64,
    ) -> Vec<ServerEvent> {
        let mut cc = NetConnection::new();
        let feed = |cc: &mut NetConnection, server: &mut DedicatedNetServer, at: f64| {
            let mut evs = Vec::new();
            for (_pid, pkt) in cc.flush_net(at) {
                let (replies, e) = server.on_udp_packet(addr, &pkt, at + 0.02).unwrap();
                evs.extend(e);
                for (_to, r) in replies {
                    let _ = cc.received_packet(&r, at + 0.04);
                }
            }
            evs
        };

        cc.send_bunch(
            ControlMessage::Hello {
                is_little_endian: 1,
                client_info: String::new(),
                remote_network_version: server.config.network_version,
                remote_network_features: server.config.network_features,
                checksum_guid: Guid::ZERO,
                client_checksum: 0,
            }
            .to_bunch(true),
        )
        .unwrap();
        let _ = feed(&mut cc, server, t);

        cc.send_bunch(
            ControlMessage::Login {
                client_response: "ok".into(),
                request_url: format!("TheIsland?Name={name}"),
                unique_id: UniqueNetIdRepl::steam(steam_id),
                flags: 0,
            }
            .to_bunch(false),
        )
        .unwrap();
        let _ = feed(&mut cc, server, t + 1.0);

        cc.send_bunch(ControlMessage::Netspeed { net_speed: 65_000 }.to_bunch(false))
            .unwrap();
        cc.send_bunch(ControlMessage::Join { join_token: 77 }.to_bunch(false))
            .unwrap();
        feed(&mut cc, server, t + 2.0)
    }

    /// (d) Reconnecting with the same SteamID evicts the stale older connection:
    /// `PlayerDisconnected` (superseded) precedes `PlayerJoined`, and the old
    /// client/SNS session are gone.
    #[test]
    fn duplicate_steam_id_reconnect_evicts_stale_connection_first() {
        let mut server = DedicatedNetServer::new(HandshakeConfig::default());
        let steam = 76561198090749127u64;
        let first_addr = peer(41010);
        let second_addr = peer(41011);

        let evs1 = drive_join(&mut server, first_addr, steam, "Ghost", 10.0);
        let old_cid = match evs1.as_slice() {
            [ServerEvent::PlayerJoined { connection_id, .. }] => *connection_id,
            other => panic!("expected single PlayerJoined, got {other:?}"),
        };
        server.sns.insert_test_session(first_addr, 12.0);

        let evs2 = drive_join(&mut server, second_addr, steam, "Back", 20.0);
        assert_eq!(evs2.len(), 2, "expected disconnect-then-join, got {evs2:?}");
        match &evs2[0] {
            ServerEvent::PlayerDisconnected { connection_id, reason } => {
                assert_eq!(*connection_id, old_cid);
                assert_eq!(reason, &format!("superseded by reconnect (cid={})", match &evs2[1] {
                    ServerEvent::PlayerJoined { connection_id, .. } => *connection_id,
                    other => panic!("expected PlayerJoined second, got {other:?}"),
                }));
            }
            other => panic!("expected PlayerDisconnected first, got {other:?}"),
        }
        let new_cid = match &evs2[1] {
            ServerEvent::PlayerJoined { connection_id, steam_id, .. } => {
                assert_eq!(*steam_id, steam);
                *connection_id
            }
            other => panic!("expected PlayerJoined second, got {other:?}"),
        };
        assert_ne!(new_cid, old_cid);
        assert!(!server.clients.contains_key(&old_cid), "stale client must be evicted");
        assert!(!server.addr_to_client.contains_key(&first_addr));
        assert!(server.sns.session(&first_addr).is_none(), "stale SNS session must be removed");
        assert!(server.clients.contains_key(&new_cid));
    }

    /// Drains the client's queued bunches into wire packets and returns
    /// their total byte size (packet framing included).
    fn drain_wire_bytes(server: &mut DedicatedNetServer, cid: u32, t: f64) -> usize {
        server
            .clients
            .get_mut(&cid)
            .expect("client present")
            .conn
            .flush_net(t)
            .iter()
            .map(|(_, pkt)| pkt.len())
            .sum()
    }

    #[test]
    fn placed_world_settings_opens_with_only_the_runtime_gravity_delta() {
        use crate::{actor_channel::ContentBlockHeader, bitstream::BitReader};
        use ark_package::level::WorldSettingsExport;

        let mut server = DedicatedNetServer::new(HandshakeConfig::default());
        let reg = server.register_stock_ark_classes();
        let world = server.spawn_world_singletons(&reg, "Test", 1, 0., 0., false).unwrap();
        let fallback = world.world_settings;
        let mut cooked = WorldSettingsExport {
            path: "/Game/Maps/TestMap.TestMap:PersistentLevel.Settings".into(),
            class_path: "/Script/WrongPackage.PrimalWorldSettings".into(),
            package_guid: [7; 16],
            time_dilation: 0.75,
            matinee_time_dilation: 0.5,
            gravity_z: 0.0,
        };
        assert_eq!(server.bind_placed_world_settings(fallback, &cooked), None);
        assert!(server.actors.contains_key(&fallback));
        cooked.class_path = "/Script/ShooterGame.PrimalWorldSettings".into();
        let guid = server.bind_placed_world_settings(fallback, &cooked).unwrap();
        assert_eq!(server.actors.len(), 3);
        assert!(!server.actors.contains_key(&fallback));
        assert!(server.actors[&guid].meta.always_relevant);

        let cid = add_client(&mut server, peer(41008), HandshakeState::Joined, None, 0., 0., 0);
        server.replicate_actor_for_client(cid, guid, 1.0).unwrap();
        let packets = server.clients.get_mut(&cid).unwrap().conn.flush_net(1.0);
        let mut client = NetConnection::new();
        let bunches: Vec<_> = packets.iter().flat_map(|(_, bytes)| {
            client.received_packet(bytes, 1.1).unwrap().delivered_bunches
        }).collect();
        let [bunch] = bunches.as_slice() else { panic!("expected one open bunch") };
        assert!(bunch.open && bunch.has_guids);
        let mut reader = BitReader::new(&bunch.data, bunch.num_bits).unwrap();
        let mut pm = PackageMapClient::new();
        let mut cache = NetGuidCache::new();
        pm.read_export_block(&mut reader, &mut cache).unwrap();
        let spawn = ActorSpawnHeader::read_from(&mut reader, &mut pm, &mut cache).unwrap();
        assert_eq!(spawn.actor_guid, guid);
        assert_eq!(spawn.archetype_guid, NetworkGuid::INVALID);
        assert_eq!(cache.full_path(guid).unwrap(), cooked.path.replace(':', "."));
        let header = ContentBlockHeader::read_from(&mut reader, guid, &mut pm, &mut cache).unwrap();
        assert!(header.is_actor && header.has_rep_layout);
        let bits = reader.read_int_packed().unwrap() as usize;
        assert_eq!(reader.bits_left(), bits);
        let layout = &server.layouts["WorldSettings"];
        let mut values = layout.default_values();
        let delta = layout.receive_properties(&mut reader, &mut values, &mut pm, &mut cache).unwrap();
        assert_eq!(delta.changed_properties, ["WorldGravityZ"]);
        assert_eq!(layout.get_by_name(&values, "WorldGravityZ"), Some(&PropValue::Float(-980.0)));
        assert!(reader.at_end());
    }

    #[test]
    fn channel_reopen_resends_unchanged_inventory_against_a_fresh_baseline() {
        fn opening(cached: bool, active: bool) -> Vec<(i32, Vec<u8>)> {
            let mut server = DedicatedNetServer::new(HandshakeConfig::default());
            let reg = server.register_stock_ark_classes();
            let cid = add_client(&mut server, peer(41022), HandshakeState::Joined, None, 10., 10., 1);
            let pawn = server.spawn_actor("ShooterCharacter", reg.shooter_character_archetype,
                "Pawn", Vec3::ZERO, Rotator::ZERO).unwrap();
            let inv = server.attach_subobject(pawn, "PrimalInventoryComponent",
                reg.inventory_component_class, "PrimalInventory1", true).unwrap();
            assert!(server.set_subobject_property(pawn, inv, "bIsActive", PropValue::Bool(active)));
            if cached {
                let values = server.actors[&pawn].subobjects[0].properties.clone();
                server.clients.get_mut(&cid).unwrap().subobject_rep_states.insert(inv, RepState { values });
            }
            server.replicate_actor_for_client(cid, pawn, 11.).unwrap();
            server.clients.get_mut(&cid).unwrap().conn.flush_net(11.)
        }
        let fresh = opening(false, true);
        assert_ne!(fresh, opening(false, false));
        assert_eq!(fresh, opening(true, true));
    }

    /// Stage 147-B: post-load singleton + HUD re-assertion opens missing
    /// singleton channels, re-sends state on already-open ones (shadow reset
    /// beats the diff no-op), keeps the live GameState values intact, and
    /// queues a fresh `ClientSetHUDAndInitUIScenes`.
    #[test]
    fn inventory_path_requires_an_open_parent_and_exact_inventory_component() {
        let mut server = DedicatedNetServer::new(HandshakeConfig::default());
        let reg = server.register_stock_ark_classes();
        let cid = add_client(&mut server, peer(41021), HandshakeState::Joined, None, 10.0, 10.0, 1);
        let pawn = server.spawn_actor("ShooterCharacter", reg.shooter_character_archetype,
            "Pawn", Vec3::ZERO, Rotator::ZERO).unwrap();
        let inv = server.attach_subobject(pawn, "PrimalInventoryComponent",
            reg.inventory_component_class, "PrimalInventory1", true).unwrap();
        let path = |name: &str| {
            let mut writer = crate::bitstream::BitWriter::new();
            writer.write_u32(pawn.0);
            writer.write_fstring(name);
            writer.into_bytes()
        };
        let resolve = |s: &DedicatedNetServer, bytes: &[u8]| {
            resolve_inventory_path(bytes, &s.clients[&cid], &s.actors, &s.guid_cache)
        };
        let mut bytes = path("PrimalInventory1");
        assert_eq!(resolve(&server, &bytes), None);
        server.replicate_actor_for_client(cid, pawn, 11.0).unwrap();
        assert_eq!(resolve(&server, &bytes), Some(inv));
        assert_eq!(resolve(&server, &path("Other")), None);
        bytes.push(0);
        assert_eq!(resolve(&server, &bytes), None);
    }

    #[test]
    fn reassert_world_singletons_and_hud_opens_and_resends_singletons_and_hud() {
        let mut server = DedicatedNetServer::new(HandshakeConfig::default());
        let reg = server.register_stock_ark_classes();
        let cid = add_client(
            &mut server,
            peer(41020),
            HandshakeState::Joined,
            Some(76561198000014720),
            10.0,
            10.0,
            1,
        );
        let world = server
            .spawn_world_singletons(&reg, "ReassertSession", 3, 45_000.0, 999.0, false)
            .expect("spawn world singletons");
        // No world singletons replicated yet (`world: None`): their channels
        // must be opened by the re-assert, not assumed present.
        let guids = server
            .spawn_post_join_player(
                &reg,
                None,
                &PostJoinPlayerConfig {
                    connection_id: cid,
                    steam_id: 76561198000014720,
                    player_id: 14720,
                    player_name: "ReassertTester".into(),
                    tribe_name: String::new(),
                    targeting_team: 50_000,
                    spawn_location: Vec3::new(10.0, 20.0, 96.0),
                    spawn_rotation: Rotator::ZERO,
                    max_health: 100.0,
                    current_health: 100.0,
                    max_inventory_weight: 200.0,
                    base_character_level: 1,
                    include_unique_id: true,
                },
            )
            .expect("spawn post-join player");
        assert!(
            !server.clients[&cid].actor_channels.contains_key(&world.game_state),
            "precondition: no GameState channel before re-assert"
        );
        drain_wire_bytes(&mut server, cid, 11.0);
        assert!(!server.clients[&cid].conn.has_pending_data(), "precondition: wire drained");

        // Path 1: channels not yet open on this client -> open + replicate.
        server
            .reassert_world_singletons_and_hud(
                cid,
                guids.player_controller,
                guids.character,
                reg.shooter_hud_class,
                &world,
            )
            .expect("reassert with unopened singleton channels");
        for guid in [world.world_settings, world.day_cycle_manager, world.game_state] {
            let channel = server.clients[&cid]
                .actor_channels
                .get(&guid)
                .unwrap_or_else(|| panic!("singleton {guid:?} channel must be opened by re-assert"));
            assert!(channel.opened, "singleton {guid:?} channel must be opened");
        }
        assert!(
            server.clients[&cid].conn.has_pending_data(),
            "re-assert must queue the HUD re-send (and singleton bunches)"
        );
        // Live GameState values survive the re-assert untouched.
        let gs = &server.actors[&world.game_state];
        let gs_layout = &server.layouts[&gs.class_name];
        assert_eq!(
            gs_layout.get_by_name(&gs.properties, "MatchState"),
            Some(&PropValue::Name(NetName::Dynamic { name: "InProgress".into(), number: 0 }))
        );
        assert_eq!(gs_layout.get_by_name(&gs.properties, "bIsDediServer"), Some(&PropValue::Bool(true)));
        assert_eq!(gs_layout.get_by_name(&gs.properties, "DayNumber"), Some(&PropValue::Int32(3)));
        drain_wire_bytes(&mut server, cid, 12.0);

        // Control: a bare replicate of the already-open, unchanged GameState
        // diffs to a no-op and queues nothing.
        server.replicate_actor_for_client(cid, world.game_state, 12.0).expect("bare replicate");
        assert!(
            !server.clients[&cid].conn.has_pending_data(),
            "unchanged GameState must diff to a no-op without the dirty reset"
        );

        // Path 2: channels already open -> dirty reset forces a real re-send.
        // Measure against a HUD-only control (same RPCs re-assert sends, no
        // singleton state): re-assert must move strictly more wire bytes.
        server
            .send_client_rpc(cid, guids.player_controller, "ClientRestart", &[PropValue::Object(guids.character)])
            .expect("control ClientRestart");
        server
            .send_client_rpc(
                cid,
                guids.player_controller,
                "ClientSetHUDAndInitUIScenes",
                &[PropValue::Object(reg.shooter_hud_class)],
            )
            .expect("control HUD RPC");
        let control_bytes = drain_wire_bytes(&mut server, cid, 13.0);

        server
            .reassert_world_singletons_and_hud(
                cid,
                guids.player_controller,
                guids.character,
                reg.shooter_hud_class,
                &world,
            )
            .expect("reassert with already-open singleton channels");
        let reassert_bytes = drain_wire_bytes(&mut server, cid, 14.0);
        assert!(
            reassert_bytes > control_bytes,
            "open-channel re-assert must re-send singleton state beyond the HUD/restart RPCs \
             (reassert={reassert_bytes}B vs control={control_bytes}B)"
        );
        for guid in [world.world_settings, world.day_cycle_manager, world.game_state] {
            assert!(
                server.clients[&cid].actor_channels[&guid].opened,
                "singleton {guid:?} channel stays opened after re-assert"
            );
        }

        // Unknown client fails loud instead of silently queuing nothing.
        let err = server
            .reassert_world_singletons_and_hud(999_999, guids.player_controller, guids.character, reg.shooter_hud_class, &world)
            .expect_err("unknown cid must error");
        assert!(err.contains("999999"), "error names the client: {err}");
    }

    #[test]
    fn world_containers_never_replicate_before_player_controller_channel_opens() {
        let mut server = DedicatedNetServer::new(HandshakeConfig::default());
        let reg = server.register_stock_ark_classes();
        let world = server
            .spawn_world_singletons(&reg, "TheIsland", 1, 43200.0, 100.0, true)
            .expect("world singletons");

        // Spawn a high-priority bAlwaysRelevant supply crate BEFORE the client joins.
        let crate_guid = server
            .spawn_actor(
                "PrimalStructureItemContainer_SupplyCrate",
                reg.primal_structure_class,
                "SupplyCrate_Level15_C_1",
                Vec3::new(1000.0, 2000.0, 500.0),
                Rotator::ZERO,
            )
            .expect("spawn supply crate");
        if let Some(a) = server.actors.get_mut(&crate_guid) {
            a.meta.always_relevant = true;
            a.meta.net_priority = 50.0;
        }

        // Client joins; before PlayerController is even spawned, tick_replicate must NOT
        // replicate the supply crate (which would trip UE4's `Client had no PlayerController
        // when received a PrimalInventoryComponent!` assertion).
        let evs = drive_join(&mut server, peer(41099), 76561198090749199, "CrateSafe", 10.0);
        let cid = match evs.as_slice() {
            [ServerEvent::PlayerJoined { connection_id, .. }] => *connection_id,
            other => panic!("expected PlayerJoined, got {other:?}"),
        };
        let _ = server.tick_replicate(0.05, 13.0).expect("tick before PC");
        assert!(
            !server.clients[&cid].actor_channels.contains_key(&crate_guid),
            "supply crate must NOT open before ShooterPlayerController exists"
        );

        // Spawn the client's post-join PlayerController + Pawn.
        let guids = server
            .spawn_post_join_player(
                &reg,
                Some(world),
                &PostJoinPlayerConfig {
                    connection_id: cid,
                    steam_id: 76561198090749199,
                    player_id: 99,
                    player_name: "CrateSafe".into(),
                    tribe_name: String::new(),
                    targeting_team: 50_099,
                    spawn_location: Vec3::new(0.0, 0.0, 100.0),
                    spawn_rotation: Rotator::ZERO,
                    max_health: 100.0,
                    current_health: 100.0,
                    max_inventory_weight: 200.0,
                    base_character_level: 1,
                    include_unique_id: false,
                },
            )
            .expect("spawn player");
        assert!(
            server.clients[&cid].actor_channels.contains_key(&guids.player_controller),
            "ShooterPlayerController channel is open"
        );
        // Next tick (now that PC channel is open) replicates the supply crate safely.
        let _ = server.tick_replicate(0.05, 13.2).expect("tick after PC open");
        assert!(
            server.clients[&cid].actor_channels.contains_key(&crate_guid),
            "supply crate replicates safely once ShooterPlayerController is open"
        );
    }
}

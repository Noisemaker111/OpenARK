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
use ark_server_net::replayout::{
    ClassNetCache, LifetimeCondition, PropType, PropValue, RepLayout, RpcFunctionDef, func_flags,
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
use std::collections::{BTreeMap, HashMap, VecDeque};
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
    },
    ServerRequestRespawn {
        connection_id: u32,
    },
}

/// Per-connection state updated by stock post-`NMT_Join` inbound RPCs
/// (`ServerAcknowledgePossession`, `ServerUpdateCamera`, `ServerNotifyLoadedWorld`,
/// `ServerShortTimeout`, `ServerMoveDual`, `ServerMoveOld`, `ServerCheat`/`ServerExec`).
#[derive(Clone, Debug, Default)]
pub struct ConnectionRpcState {
    pub acknowledged_pawn: Option<NetworkGuid>,
    pub camera_location: Option<NetVec3>,
    pub camera_pitch_and_yaw: i32,
    pub loaded_world_package: Option<String>,
    pub short_timeouts: u64,
    pub server_move_count: u64,
    pub server_move_dual_count: u64,
    pub server_move_old_count: u64,
    pub exec_commands: Vec<String>,
}

/// Shared map of per-connection RPC state populated by `RpcRouter` handlers.
pub type ClientRpcStateMap = HashMap<u32, ConnectionRpcState>;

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
        udp.net.gns.server_steam_id = a2s_state.server_steam_id;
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
            Guid([0x5041_574E, 0x0001_0001, 0x0000_0001, 0xA8C0_0001]),
        ).2;
        let archetype_player_controller = udp.net.guid_cache.register_class_and_archetype(
            "/Game/PrimalEarth/CoreBlueprints/PlayerControllerBlueprint",
            "PlayerControllerBlueprint_C",
            Guid([0x5043_4250, 0x0001_0002, 0x0000_0001, 0xA8C0_0002]),
        ).2;
        let archetype_dino = udp.net.guid_cache.register_class_and_archetype(
            "/Game/PrimalEarth/Dinos/Dodo/Dodo_Character_BP",
            "Dodo_Character_BP_C",
            Guid([0x4449_4E4F, 0x0001_0003, 0x0000_0001, 0xA8C0_0003]),
        ).2;
        let archetype_structure = stock_guids.primal_structure_archetype;
        let archetype_game_state = stock_guids.shooter_game_state_archetype;

        // Spawn real stock UE 4.5 / ARK world singletons (`AWorldSettings`, `ADayCycleManager`,
        // `AShooterGameState`).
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
        self.udp
            .net
            .spawn_post_join_player(&self.stock_guids, Some(self.world_singletons), cfg)
    }

    /// Drains incoming UDP packets and propagates inbound controller RPC updates without running
    /// actor replication yet, so `PlayerJoined` spawns player channels before world actors.
    pub fn poll_incoming(&mut self, now_secs: f64) -> Result<Vec<ServerEvent>, String> {
        let events = self.udp.poll_incoming(now_secs)?;
        self.sync_client_rpc_state();
        Ok(events)
    }

    /// Runs one replication tick and flushes all outgoing UDP packets.
    pub fn tick_and_flush(&mut self, dt: f64, now_secs: f64) -> Result<(), String> {
        self.udp.tick_and_flush(dt, now_secs)
    }

    /// Polls incoming UDP game packets, runs one replication tick, and synchronizes per-connection
    /// camera/possession/loaded-world RPC updates into `DedicatedNetServer::clients`.
    pub fn poll_and_tick(&mut self, dt: f64, now_secs: f64) -> Result<Vec<ServerEvent>, String> {
        let events = self.poll_incoming(now_secs)?;
        self.tick_and_flush(dt, now_secs)?;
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
        let day_time = ((43_200.0 + world_time_secs * 30.0) % 86_400.0) as f32;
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
    let cache = ClassNetCache::with_stock_indices(
        "Dino_Character_BP_C",
        PRIMAL_DINO_CHARACTER.fields_base,
        PRIMAL_DINO_CHARACTER.max_field_index,
        Vec::new(),
    );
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

    {
        let st = Arc::clone(&client_rpc_state);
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
                }
                Ok(())
            },
        );
    }

    {
        let st = Arc::clone(&client_rpc_state);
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
                q.lock().unwrap().push_back(PendingRpc::ServerChat {
                    connection_id: ctx.connection_id,
                    message: msg,
                });
                Ok(())
            },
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

        assert_eq!(
            srv.udp.net.config.game_mode,
            "/Game/PrimalEarth/CoreBlueprints/TestGameMode.TestGameMode_C"
        );
        assert_eq!(
            srv.udp.net.guid_cache.full_path(srv.archetype_player_controller).as_deref(),
            Some("/Game/PrimalEarth/CoreBlueprints/PlayerControllerBlueprint.Default__PlayerControllerBlueprint_C")
        );
        assert_eq!(
            srv.udp.net.guid_cache.full_path(srv.archetype_player_pawn).as_deref(),
            Some("/Game/PrimalEarth/CoreBlueprints/PlayerPawnTest_Male.Default__PlayerPawnTest_Male_C")
        );
        assert_eq!(
            srv.udp.net.guid_cache.full_path(srv.archetype_dino).as_deref(),
            Some("/Game/PrimalEarth/Dinos/Dodo/Dodo_Character_BP.Default__Dodo_Character_BP_C")
        );
        // Spawn a nearby wild dino before the player joins to verify player core channels open first.
        let dino_guid = srv
            .udp
            .net
            .spawn_actor(
                "PrimalDinoCharacter",
                srv.archetype_dino,
                "Dodo_0",
                Vec3::new(100.0, 100.0, 96.0),
                Rotator::ZERO,
            )
            .expect("spawn wild dino");
        let _ = dino_guid;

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
                controller_archetype: Some(srv.archetype_player_controller),
                character_archetype: Some(srv.archetype_player_pawn),
            })
            .expect("spawn_stock_post_join_player");

        // Flush initial actor channel opens so PC and Character channels exist before world dinos.
        t += 0.05;
        let _ = srv.udp.net.tick_replicate(0.05, t).unwrap();
        let pc_ch_idx = srv.udp.net.clients[&cid].actor_channels[&guids.player_controller].ch_index;
        let char_ch_idx = srv.udp.net.clients[&cid].actor_channels[&guids.character].ch_index;
        let dino_ch_idx = srv.udp.net.clients[&cid].actor_channels[&dino_guid].ch_index;
        assert!(
            pc_ch_idx < char_ch_idx && char_ch_idx < dino_ch_idx,
            "expected PlayerController ({pc_ch_idx}) < ShooterCharacter ({char_ch_idx}) < wild dino ({dino_ch_idx})"
        );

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
                    .build_subobject_rpc_bunch(
                        &mv_cache,
                        guids.movement_component,
                        srv.stock_guids.movement_component_class,
                        false,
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
        assert_eq!(srv.udp.net.clients[&cid].acknowledged_pawn_guid, Some(guids.character));

        let pending = srv.drain_rpcs();
        assert!(
            pending
                .iter()
                .any(|r| matches!(r, PendingRpc::ServerMove { connection_id, .. } if *connection_id == cid)),
            "expected queued ServerMove from CharacterMovementComponent subobject RPC"
        );
        srv.a2s.stop();
    }
}

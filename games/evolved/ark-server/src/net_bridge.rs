//! Live network bridge wiring `ark-server-net` (`UdpGameServer`, `A2sUdpServer`, `RconServer`,
//! `RepLayout`, `ClassNetCache`, and `RpcRouter`) to the authoritative server runtime.

use ark_mods_runtime::vfs::MountedMod;
use ark_movement::math::Vec3 as MoveVec3;
use ark_movement::server_move::ServerMoveInput;
use ark_movement::types::CompressedFlags;
use ark_server_net::a2s::{ARK_A2S_BUILD_VERSION, A2sState, A2sUdpServer};
use ark_server_net::bitstream::{Guid, RepMovement, Rotator as NetRotator, Vec3 as NetVec3, VectorQuantize};
use ark_server_net::control::HandshakeConfig;
use ark_server_net::netguid::NetworkGuid;
use ark_server_net::rcon::RconServer;
use ark_server_net::replayout::{
    ClassNetCache, LifetimeCondition, PropType, PropValue, RepLayout, RpcFunctionDef, func_flags,
};
use ark_server_net::server::{ServerEvent, UdpGameServer};
use std::collections::{BTreeMap, VecDeque};
use std::net::SocketAddr;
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
    pub archetype_player_pawn: NetworkGuid,
    pub archetype_player_controller: NetworkGuid,
    pub archetype_dino: NetworkGuid,
    pub archetype_structure: NetworkGuid,
    pub archetype_game_state: NetworkGuid,
    pub game_state_guid: NetworkGuid,
}

impl NetworkRuntime {
    /// Binds real UDP game port, UDP A2S query port, and optional TCP Source RCON port,
    /// registers core UE 4.5 / ARK replicated classes and RPC routes, and publishes A2S rules.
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
                let g = m
                    .identity
                    .map(|id| Guid(id.guid))
                    .unwrap_or(Guid::ZERO);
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
            active_event: Some("None".into()),
            ..HandshakeConfig::default()
        };

        let game_bind = format!("{bind_ip}:{game_port}");
        let mut udp = UdpGameServer::bind(&game_bind, handshake_cfg)
            .map_err(|e| format!("bind UDP game port {game_bind}: {e}"))?;
        let game_addr = udp
            .local_addr()
            .map_err(|e| format!("game socket local_addr: {e}"))?;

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
        register_core_ark_net_classes(&mut udp, Arc::clone(&rpc_queue));

        let archetype_player_pawn = udp.net.guid_cache.register_static_path(
            "/Game/PrimalEarth/CoreBlueprints/PlayerPawnTest_Male.PlayerPawnTest_Male_C",
            Guid([0x5041_574E, 0x0001_0001, 0x0000_0001, 0xA8C0_0001]),
        );
        let archetype_player_controller = udp.net.guid_cache.register_static_path(
            "/Script/ShooterGame.ShooterPlayerController",
            Guid([0x4354_524C, 0x0001_0002, 0x0000_0001, 0xA8C0_0002]),
        );
        let archetype_dino = udp.net.guid_cache.register_static_path(
            "/Game/PrimalEarth/CoreBlueprints/Dino_Character_BP.Dino_Character_BP_C",
            Guid([0x4449_4E4F, 0x0001_0003, 0x0000_0001, 0xA8C0_0003]),
        );
        let archetype_structure = udp.net.guid_cache.register_static_path(
            "/Game/PrimalEarth/CoreBlueprints/StructureBP_Base.StructureBP_Base_C",
            Guid([0x5354_5255, 0x0001_0004, 0x0000_0001, 0xA8C0_0004]),
        );
        let archetype_game_state = udp.net.guid_cache.register_static_path(
            "/Script/ShooterGame.ShooterGameState",
            Guid([0x4753_5441, 0x0001_0005, 0x0000_0001, 0xA8C0_0005]),
        );

        let game_state_guid = udp.net.spawn_actor(
            "ShooterGameState",
            archetype_game_state,
            "ShooterGameState_0",
            NetVec3::ZERO,
            NetRotator::ZERO,
        )?;
        if let Some(gs) = udp.net.actors.get_mut(&game_state_guid) {
            gs.meta.always_relevant = true;
            gs.properties[0] = PropValue::Float(0.0); // NetworkTime
            gs.properties[1] = PropValue::Int32(1); // DayNumber
            gs.properties[2] = PropValue::Float(43_200.0); // DayTime (12:00)
        }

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
            archetype_player_pawn,
            archetype_player_controller,
            archetype_dino,
            archetype_structure,
            archetype_game_state,
            game_state_guid,
        })
    }

    /// Polls incoming UDP game packets and runs one replication tick.
    pub fn poll_and_tick(&mut self, dt: f64, now_secs: f64) -> Result<Vec<ServerEvent>, String> {
        self.udp.poll_and_tick(dt, now_secs)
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

    /// Updates replicated `ShooterGameState` properties (network time & day clock).
    pub fn update_game_state(&mut self, world_time_secs: f64) {
        if let Some(gs) = self.udp.net.actors.get_mut(&self.game_state_guid) {
            gs.properties[0] = PropValue::Float(world_time_secs as f32);
            gs.properties[2] = PropValue::Float(((43_200.0 + world_time_secs * 30.0) % 86_400.0) as f32);
        }
    }

    /// Updates a replicated actor's location & movement state.
    pub fn sync_actor_transform(
        &mut self,
        guid: NetworkGuid,
        loc: [f32; 3],
        vel: [f32; 3],
        rot: [f32; 3],
    ) {
        if let Some(actor) = self.udp.net.actors.get_mut(&guid) {
            actor.meta.location = NetVec3::new(loc[0], loc[1], loc[2]);
            actor.rotation = NetRotator {
                pitch: rot[0],
                yaw: rot[1],
                roll: rot[2],
            };
            if let Some(PropValue::RepMovement(rm)) = actor.properties.get_mut(2) {
                *rm = RepMovement {
                    location: actor.meta.location,
                    rotation: actor.rotation,
                    linear_velocity: NetVec3::new(vel[0], vel[1], vel[2]),
                    angular_velocity: NetVec3::ZERO,
                    simulated_physic_sleep: false,
                    rep_physics: false,
                    ..RepMovement::default()
                };
            }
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

/// Builds core UE 4.5 / ARK `RepLayout`s and `ClassNetCache`s for replicated world actors.
pub fn build_player_pawn_net_class() -> (RepLayout, ClassNetCache) {
    let mut b = RepLayout::builder("PlayerPawnTest_Male_C");
    b.add("Role", PropType::Enum { max_value: 4 }, LifetimeCondition::None, None);
    b.add("RemoteRole", PropType::Enum { max_value: 4 }, LifetimeCondition::None, None);
    b.add("ReplicatedMovement", PropType::RepMovement, LifetimeCondition::None, None);
    b.add("Health", PropType::Float, LifetimeCondition::None, None);
    b.add("PlayerName", PropType::Str, LifetimeCondition::None, None);
    let layout = b.build();

    let rpcs = vec![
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
        RpcFunctionDef {
            name: "ClientAckGoodMove".into(),
            flags: func_flags::NET | func_flags::NET_CLIENT,
            params: vec![("TimeStamp".into(), PropType::Float)],
        },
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
    ];
    let cache = ClassNetCache::new("PlayerPawnTest_Male_C", 0, rpcs);
    (layout, cache)
}

pub fn build_player_controller_net_class() -> (RepLayout, ClassNetCache) {
    let mut b = RepLayout::builder("ShooterPlayerController");
    b.add("Role", PropType::Enum { max_value: 4 }, LifetimeCondition::None, None);
    b.add("RemoteRole", PropType::Enum { max_value: 4 }, LifetimeCondition::None, None);
    b.add("Pawn", PropType::Object, LifetimeCondition::OwnerOnly, None);
    b.add("PlayerName", PropType::Str, LifetimeCondition::OwnerOnly, None);
    let layout = b.build();

    let rpcs = vec![
        RpcFunctionDef {
            name: "ServerChatMessage".into(),
            flags: func_flags::NET | func_flags::NET_SERVER | func_flags::NET_RELIABLE,
            params: vec![("Message".into(), PropType::Str)],
        },
        RpcFunctionDef {
            name: "ServerRequestRespawn".into(),
            flags: func_flags::NET | func_flags::NET_SERVER | func_flags::NET_RELIABLE,
            params: vec![],
        },
    ];
    let cache = ClassNetCache::new("ShooterPlayerController", 0, rpcs);
    (layout, cache)
}

pub fn build_dino_net_class() -> (RepLayout, ClassNetCache) {
    let mut b = RepLayout::builder("Dino_Character_BP_C");
    b.add("Role", PropType::Enum { max_value: 4 }, LifetimeCondition::None, None);
    b.add("RemoteRole", PropType::Enum { max_value: 4 }, LifetimeCondition::None, None);
    b.add("ReplicatedMovement", PropType::RepMovement, LifetimeCondition::None, None);
    b.add("Health", PropType::Float, LifetimeCondition::None, None);
    b.add("TargetingTeam", PropType::Int32, LifetimeCondition::None, None);
    let layout = b.build();
    let cache = ClassNetCache::new("Dino_Character_BP_C", 0, Vec::new());
    (layout, cache)
}

pub fn build_structure_net_class() -> (RepLayout, ClassNetCache) {
    let mut b = RepLayout::builder("PrimalStructure");
    b.add("Role", PropType::Enum { max_value: 4 }, LifetimeCondition::None, None);
    b.add("RemoteRole", PropType::Enum { max_value: 4 }, LifetimeCondition::None, None);
    b.add("Health", PropType::Float, LifetimeCondition::None, None);
    b.add("TargetingTeam", PropType::Int32, LifetimeCondition::None, None);
    let layout = b.build();
    let cache = ClassNetCache::new("PrimalStructure", 0, Vec::new());
    (layout, cache)
}

pub fn build_game_state_net_class() -> (RepLayout, ClassNetCache) {
    let mut b = RepLayout::builder("ShooterGameState");
    b.add("NetworkTime", PropType::Float, LifetimeCondition::None, None);
    b.add("DayNumber", PropType::Int32, LifetimeCondition::None, None);
    b.add("DayTime", PropType::Float, LifetimeCondition::None, None);
    let layout = b.build();
    let cache = ClassNetCache::new("ShooterGameState", 0, Vec::new());
    (layout, cache)
}

fn register_core_ark_net_classes(
    udp: &mut UdpGameServer,
    rpc_queue: Arc<Mutex<VecDeque<PendingRpc>>>,
) {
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

    let q_move = Arc::clone(&rpc_queue);
    udp.net
        .rpc_router
        .register("PlayerPawnTest_Male_C", "ServerMove", move |ctx, args| {
            if args.len() < 7 {
                return Err(format!("ServerMove expected 7 args, got {}", args.len()));
            }
            let timestamp = match args[0] {
                PropValue::Float(v) => v,
                _ => 0.0,
            };
            let in_accel = match args[1] {
                PropValue::Vector(v) => MoveVec3::new(v.x, v.y, v.z),
                _ => MoveVec3::ZERO,
            };
            let client_loc = match args[2] {
                PropValue::Vector(v) => MoveVec3::new(v.x, v.y, v.z),
                _ => MoveVec3::ZERO,
            };
            let flags = match args[3] {
                PropValue::Byte(b) => CompressedFlags(b),
                _ => CompressedFlags(0),
            };
            let client_roll = match args[4] {
                PropValue::Byte(b) => b,
                _ => 0,
            };
            let view = match args[5] {
                PropValue::UInt32(v) => v,
                _ => 0,
            };
            let client_movement_mode = match args[6] {
                PropValue::Byte(b) => b,
                _ => 1,
            };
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

    let q_respawn = Arc::clone(&rpc_queue);
    udp.net
        .rpc_router
        .register("ShooterPlayerController", "ServerRequestRespawn", move |ctx, _args| {
            q_respawn
                .lock()
                .unwrap()
                .push_back(PendingRpc::ServerRequestRespawn {
                    connection_id: ctx.connection_id,
                });
            Ok(())
        });
}

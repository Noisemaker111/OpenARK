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
use crate::actor_channel::{ActorBunchBlock, ActorChannel, ActorSpawnHeader};
use crate::bitstream::{Rotator, Vec3};
use crate::control::{
    ARK_PROJECT_ID, ControlMessage, HandshakeConfig, HandshakeDriver, HandshakeEvent, HandshakeState,
};
use crate::netguid::{NetGuidCache, NetworkGuid, PackageMapClient};
use crate::packet::{
    ARK_BUILD_ID, Bunch, CONTROL_CHANNEL_INDEX, ChannelType, NetConnection, parse_ark_preconnect,
};
use crate::relevancy::{NetActorMeta, RelevancyScheduler, Viewer};
use crate::replayout::{ClassNetCache, PropValue, RepLayout, ReplicationFlags, RpcContext, RpcRouter};
use crate::rcon::format_ark_list_players;
use std::collections::HashMap;
use std::net::{SocketAddr, UdpSocket};

/// Replicated world actor owned by the dedicated server.
#[derive(Clone, Debug)]
pub struct ReplicatedActor {
    pub guid: NetworkGuid,
    pub archetype_guid: NetworkGuid,
    pub class_name: String,
    pub meta: NetActorMeta,
    pub rotation: Rotator,
    pub properties: Vec<PropValue>,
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
    pub channel_to_actor: HashMap<u32, NetworkGuid>,
    next_actor_channel: u32,
    pub joined_at_secs: Option<f64>,
    pub player_controller_guid: Option<NetworkGuid>,
    /// True when this peer initiated with ARK's 156-byte raw-UDP pre-connection packet
    /// (`UIpNetDriver::TickDispatch`), enabling strict stock BuildId/ProjectID validation.
    pub strict_ark_hello: bool,
}

impl ClientSession {
    fn new(id: u32, addr: SocketAddr, nonce: u64) -> Self {
        Self {
            id,
            addr,
            conn: NetConnection::new(),
            handshake: HandshakeDriver::new(id as i32, nonce),
            package_map: PackageMapClient::new(),
            viewer: Viewer::new(id, Vec3::ZERO, Vec3::new(1.0, 0.0, 0.0)),
            actor_channels: HashMap::new(),
            channel_to_actor: HashMap::new(),
            next_actor_channel: 2, // 0 = Control, 1 = Voice/reserved, 2+ = Actor channels
            joined_at_secs: None,
            player_controller_guid: None,
            strict_ark_hello: false,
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
            channel_to_actor: HashMap::new(),
            next_actor_channel: 2,
            joined_at_secs: None,
            player_controller_guid: None,
            strict_ark_hello: true,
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

/// Full UE 4.5 / ARK dedicated server network state machine.
pub struct DedicatedNetServer {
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
}

impl DedicatedNetServer {
    pub fn new(config: HandshakeConfig) -> Self {
        Self {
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
        }
    }

    pub fn register_class(&mut self, layout: RepLayout, net_cache: ClassNetCache) {
        let name = layout.class_name.clone();
        self.layouts.insert(name.clone(), layout);
        self.net_caches.insert(name, net_cache);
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
        let properties = layout.default_values();
        let meta = NetActorMeta::new(guid, location);
        self.actors.insert(
            guid,
            ReplicatedActor {
                guid,
                archetype_guid,
                class_name: class_name.to_string(),
                meta,
                rotation,
                properties,
            },
        );
        Ok(guid)
    }

    pub fn joined_player_count(&self) -> usize {
        self.clients
            .values()
            .filter(|c| c.handshake.state == HandshakeState::Joined)
            .count()
    }

    /// Feeds one incoming UDP datagram from `peer`, processes control messages / RPCs / ACKs,
    /// and returns `(outgoing_packets, server_events)`.
    #[allow(clippy::type_complexity)]
    pub fn on_udp_packet(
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
            if let Some(&id) = self.addr_to_client.get(&peer) {
                if let Some(c) = self.clients.get_mut(&id) {
                    c.conn.using_per_packet_tiny_token = using_tiny;
                }
            } else {
                let id = self.next_client_id;
                self.next_client_id += 1;
                let nonce = (id as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ now_secs.to_bits();
                self.addr_to_client.insert(peer, id);
                self.clients
                    .insert(id, ClientSession::new_ark_preconnect(id, peer, nonce, using_tiny));
            }
            return Ok((Vec::new(), Vec::new()));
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
            client.conn.received_packet_without_ack(raw, now_secs)?
        };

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

        for bunch in recv_res.delivered_bunches {
            if bunch.ch_index == CONTROL_CHANNEL_INDEX && bunch.ch_type == ChannelType::Control {
                let msgs = ControlMessage::decode_bunch(&bunch)?;
                for msg in msgs {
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
                                let client = self.clients.get_mut(&client_id).unwrap();
                                client.conn.send_bunch(reply.to_bunch(false))?;
                            }
                            HandshakeEvent::UpdateNetSpeed(speed) => {
                                let client = self.clients.get_mut(&client_id).unwrap();
                                client.conn.current_net_speed = speed;
                            }
                            HandshakeEvent::SpawnPlayerController {
                                steam_id,
                                player_name,
                                join_token,
                                ..
                            } => {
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
                self.handle_incoming_actor_bunch(client_id, &bunch, &mut events)?;
            }
        }

        // Flush control replies / ACKs in exact stock `UNetConnection::ReceivedPacket` order:
        // 1. Control messages flush BEFORE `SendAck(packet_id)` (so RECV[0] carries Challenge or
        //    rejection without ACK(0), and ACK(0) rides on RECV[1]).
        // 2. On disconnect, emit the rejection control packet first, then close Control Channel 0
        //    as a second packet (`bClose=1, bReliable=1, num_bits=0`).
        let mut out_packets = Vec::new();
        if let Some(reason) = disconnect_reason {
            {
                let client = self.clients.get_mut(&client_id).unwrap();
                for (_pid, pkt) in client.conn.flush_net(now_secs) {
                    out_packets.push((peer, pkt));
                }
                let _ = client.conn.close_channel(CONTROL_CHANNEL_INDEX, false);
                for (_pid, pkt) in client.conn.flush_net(now_secs) {
                    out_packets.push((peer, pkt));
                }
            }
            self.clients.remove(&client_id);
            self.addr_to_client.remove(&peer);
            self.scheduler.remove_connection(client_id);
            events.push(ServerEvent::PlayerDisconnected { connection_id: client_id, reason });
        } else if had_control_reply {
            let client = self.clients.get_mut(&client_id).unwrap();
            for (_pid, pkt) in client.conn.flush_net(now_secs) {
                out_packets.push((peer, pkt));
            }
            client.conn.queue_ack(recv_res.packet_id);
        } else {
            let client = self.clients.get_mut(&client_id).unwrap();
            client.conn.queue_ack(recv_res.packet_id);
            for (_pid, pkt) in client.conn.flush_net(now_secs) {
                out_packets.push((peer, pkt));
            }
        }

        Ok((out_packets, events))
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
        let class_name = match self.actors.get(&actor_guid) {
            Some(a) => a.class_name.clone(),
            None => return Ok(()),
        };
        let layout = self
            .layouts
            .get(&class_name)
            .ok_or_else(|| format!("missing RepLayout for {class_name}"))?
            .clone();
        let net_cache = self
            .net_caches
            .get(&class_name)
            .ok_or_else(|| format!("missing ClassNetCache for {class_name}"))?
            .clone();

        let mut scratch_props = self.actors.get(&actor_guid).unwrap().properties.clone();
        let decoded = {
            let client = self.clients.get_mut(&client_id).unwrap();
            ActorChannel::process_bunch(
                bunch,
                actor_guid,
                &layout,
                &net_cache,
                &mut scratch_props,
                &mut client.package_map,
                &mut self.guid_cache,
            )?
        };

        for block in decoded.blocks {
            if let ActorBunchBlock::Rpc { target_guid, rpc } = block {
                let ctx = RpcContext { connection_id: client_id, actor_guid, target_guid };
                self.rpc_router.dispatch(&class_name, &ctx, &rpc)?;
                events.push(ServerEvent::RpcReceived {
                    connection_id: client_id,
                    actor_guid,
                    function_name: rpc.function_name,
                });
            }
        }
        Ok(())
    }

    /// Sends a Server -> Client RPC on `actor_guid` to `connection_id`.
    pub fn send_client_rpc(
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
            .ok_or_else(|| format!("missing RepLayout {}", actor.class_name))?
            .clone();
        let net_cache = self
            .net_caches
            .get(&actor.class_name)
            .ok_or_else(|| format!("missing ClassNetCache {}", actor.class_name))?
            .clone();

        let client = self
            .clients
            .get_mut(&connection_id)
            .ok_or_else(|| format!("client {connection_id} not found"))?;
        let ch = client.alloc_actor_channel(actor_guid, &layout).clone();
        let (bunch, _exports) =
            ch.build_rpc_bunch(&net_cache, actor_guid, func_name, args, &mut client.package_map, &self.guid_cache)?;
        client.conn.send_bunch(bunch)
    }

    /// Runs one server replication tick (`UNetDriver::ServerReplicateActors`) for every joined
    /// client, returning all outgoing UDP packets `(peer_addr, bytes)`.
    pub fn tick_replicate(&mut self, dt: f64, now_secs: f64) -> Result<Vec<(SocketAddr, Vec<u8>)>, String> {
        self.sim_time = now_secs;
        let actor_metas: Vec<NetActorMeta> = self.actors.values().map(|a| a.meta.clone()).collect();
        let client_ids: Vec<u32> = self.clients.keys().copied().collect();
        let mut outgoing = Vec::new();

        for cid in client_ids {
            let (is_joined, viewer, open_guids, bit_budget, peer) = {
                let c = self.clients.get_mut(&cid).unwrap();
                c.conn.tick_bandwidth(dt);
                let budget = ((c.conn.current_net_speed as f64 * 8.0 * dt).max(512.0) as i64)
                    .saturating_sub(c.conn.queued_bits.max(0));
                let open: Vec<NetworkGuid> = c.actor_channels.keys().copied().collect();
                (c.handshake.state == HandshakeState::Joined, c.viewer, open, budget, c.addr)
            };

            if is_joined {
                let plan = self.scheduler.schedule_connection(
                    &viewer,
                    &actor_metas,
                    &open_guids,
                    now_secs,
                    bit_budget,
                    256,
                );

                // Close channels that became irrelevant.
                for irr_guid in plan.become_irrelevant {
                    let c = self.clients.get_mut(&cid).unwrap();
                    if let Some(ch) = c.actor_channels.remove(&irr_guid) {
                        c.channel_to_actor.remove(&ch.ch_index);
                        let _ = c.conn.close_channel(ch.ch_index, false);
                    }
                }

                // Replicate prioritized actors within bandwidth budget.
                let mut pending_exports: Vec<NetworkGuid> = Vec::new();
                for pa in plan.replicate_now {
                    let Some(actor) = self.actors.get(&pa.actor_guid) else { continue };
                    let Some(layout) = self.layouts.get(&actor.class_name) else { continue };
                    let spawn = ActorSpawnHeader::dynamic(
                        actor.guid,
                        actor.archetype_guid,
                        actor.meta.location,
                        actor.rotation,
                    );
                    let flags = ReplicationFlags {
                        net_initial: false,
                        net_owner: actor.meta.owner_connection == Some(cid),
                        net_simulated: actor.meta.owner_connection != Some(cid),
                        rep_physics: false,
                        replay: false,
                    };

                    let c = self.clients.get_mut(&cid).unwrap();
                    // Split borrow via index lookup: ensure channel exists, then replicate.
                    if !c.actor_channels.contains_key(&actor.guid) {
                        c.alloc_actor_channel(actor.guid, layout);
                    }
                    let ch = c.actor_channels.get_mut(&actor.guid).unwrap();
                    if let Some((bunch, exports)) = ch.replicate_properties(
                        &spawn,
                        layout,
                        &actor.properties,
                        flags,
                        &mut c.package_map,
                        &self.guid_cache,
                    )? {
                        pending_exports.extend(exports);
                        c.conn.send_bunch(bunch)?;
                        self.scheduler.record_replicated(cid, actor.guid, now_secs);
                    }
                }

                let c = self.clients.get_mut(&cid).unwrap();
                let flushed = c.conn.flush_net(now_secs);
                if let Some(&(first_pid, _)) = flushed.first()
                    && !pending_exports.is_empty()
                {
                    c.package_map.record_packet_exports(first_pid, pending_exports);
                }
                for (_pid, pkt) in flushed {
                    outgoing.push((peer, pkt));
                }
            } else {
                // Only flush handshaking clients when they have queued data/resends or after the
                // stock keepalive interval (~0.5s), so passive ACKs piggyback on the next control
                // reply (matching stock `UNetConnection::Tick` where `ACK(0)` rides on `RECV[1]`).
                let c = self.clients.get_mut(&cid).unwrap();
                if c.conn.has_pending_data() || (now_secs - c.conn.stats.last_send_time) >= 0.5 {
                    for (_pid, pkt) in c.conn.flush_net(now_secs) {
                        outgoing.push((peer, pkt));
                    }
                }
            }
        }

        Ok(outgoing)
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
        let mut buf = [0u8; 4096];
        let mut events = Vec::new();
        loop {
            match self.socket.recv_from(&mut buf) {
                Ok((n, peer)) => {
                    let (replies, evs) = self.net.on_udp_packet(peer, &buf[..n], now_secs)?;
                    events.extend(evs);
                    for (to, pkt) in replies {
                        let _ = self.socket.send_to(&pkt, to);
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                // Windows Winsock returns WSAECONNRESET (10054) on unconnected UDP sockets
                // when an earlier send_to hit a peer port that has since closed (ICMP unreachable).
                Err(e) if e.kind() == std::io::ErrorKind::ConnectionReset => continue,
                Err(e) => return Err(format!("UDP recv_from error: {e}")),
            }
        }
        let out = self.net.tick_replicate(dt, now_secs)?;
        for (to, pkt) in out {
            let _ = self.socket.send_to(&pkt, to);
        }
        Ok(events)
    }
}

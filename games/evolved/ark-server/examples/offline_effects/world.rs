//! Drain the join snapshot through the normal relevancy scheduler. Advance
//! packet time only. No client socket, world ticks or recorded actor state.
use super::{BootedServer, ClientSession, DecodedRpc, NetworkGuid, PLAYER, RpcContext, RpcDirection};
use ark_server_net::bitstream::Vec3;
use ark_server_net::control::HandshakeState;

pub fn replay(
    server: &mut BootedServer,
    mut receive: impl FnMut(&mut ClientSession, u64, Vec<Vec<u8>>) -> Result<(), String>,
) -> Result<(), String> {
    // on_player_joined has already called sync_nearby_world_actors. Keep
    // those GUIDs separate from what actually makes it onto the wire.
    let net = server.network.as_mut().unwrap();
    let controller = net.player_guids[&PLAYER].player_controller;
    let pos = server.gameplay.players[&PLAYER].movement.location;
    let session = net.udp.net.clients.get_mut(&PLAYER).unwrap();
    session.handshake.state = HandshakeState::Joined;
    session.viewer.location = Vec3::new(pos.x, pos.y, pos.z);
    let handled = net.udp.net.rpc_router.dispatch(
        "ShooterPlayerController",
        &RpcContext {
            connection_id: PLAYER,
            actor_guid: controller,
            target_guid: NetworkGuid::INVALID,
        },
        &DecodedRpc {
            function_name: "ServerReceivedPlayerControllerAck".into(),
            field_net_index: 98,
            reliable: true,
            direction: RpcDirection::Server,
            args: vec![],
        },
    )?;
    net.sync_client_rpc_state();
    if !handled || !net.udp.net.clients[&PLAYER].viewer.client_received_actor_ack {
        return Err("controller acknowledgement did not open world relevancy".into());
    }
    for guid in net.world_to_net_guid.values() {
        println!("nearby {}", guid.0);
    }
    let driver = &mut net.udp.net;
    let dt = server.launch.tick_hz.recip();
    for frame in 1..=1024 {
        let now = f64::from(frame) * dt;
        let packets = driver.tick_replicate(dt, now)?;
        let session = driver.clients.get_mut(&PLAYER).unwrap();
        receive(
            session,
            (now * 1000.0).round() as u64,
            packets.into_iter().map(|(_, bytes)| bytes).collect(),
        )?;
        if session.conn.queued_bunches_len() == 0
            && driver.actors.values().all(|actor| {
                !actor.meta.is_relevant_for(&session.viewer)
                    || actor.meta.is_dormant_for(false)
                    || session.actor_channels.get(&actor.guid).is_some_and(|ch| ch.opened)
            })
        {
            println!("world drained {frame}");
            return Ok(());
        }
    }
    Err("world replication did not drain".into())
}

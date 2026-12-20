//! Drain the join snapshot and recorded streaming requests through the normal
//! relevancy scheduler, advancing packet time without ticking the world.
use super::{BootedServer, ClientSession, DecodedRpc, NetworkGuid, PLAYER, PropValue, RpcContext, RpcDirection};
use ark_server_net::bitstream::{NetName, Vec3};
use ark_server_net::control::HandshakeState;

fn dispatch_controller(server: &BootedServer, name: &str, args: Vec<PropValue>) -> Result<(), String> {
    let net = server.network.as_ref().unwrap();
    let controller = net.player_guids[&PLAYER].player_controller;
    let class = &net.udp.net.actors[&controller].class_name;
    let index = net.udp.net.net_caches.get(class)
        .and_then(|cache| cache.index_of(name))
        .ok_or_else(|| format!("missing controller RPC {class}::{name}"))?;
    let handled = net.udp.net.rpc_router.dispatch(
        class,
        &RpcContext { connection_id: PLAYER, actor_guid: controller, target_guid: NetworkGuid::INVALID },
        &DecodedRpc { function_name: name.into(), field_net_index: index, reliable: true, direction: RpcDirection::Server, args },
    )?;
    if !handled {
        return Err(format!("unhandled controller RPC {class}::{name}"));
    }
    Ok(())
}

pub fn replay(
    server: &mut BootedServer,
    rows: std::str::Lines<'_>,
    mut receive: impl FnMut(&mut ClientSession, u64, Vec<Vec<u8>>) -> Result<(), String>,
) -> Result<(), String> {
    let updates = rows.map(|row| {
        let mut parts = row.split_ascii_whitespace();
        let ms = parts.next().and_then(|s| s.parse::<u64>().ok()).ok_or("invalid visibility timestamp")?;
        let visible = match parts.next() {
            Some("0") => false,
            Some("1") => true,
            _ => return Err("invalid level visibility flag"),
        };
        // WireValue records both serialized FName fields as `{name}_{number}`.
        // Number zero denotes the plain name, including any literal suffix it has.
        let (name, number) = parts.next().and_then(|p| p.rsplit_once('_'))
            .filter(|(p, _)| p.starts_with('/')).ok_or("invalid recorded level package")?;
        let number = number.parse::<i32>().ok().filter(|&n| n >= 0)
            .ok_or("invalid recorded level FName number")?;
        if parts.next().is_some() {
            return Err("unexpected level visibility field");
        }
        Ok((ms, visible, name, number))
    }).collect::<Result<Vec<_>, _>>()?;
    if !updates.is_sorted_by_key(|&(ms, ..)| ms) {
        return Err("level visibility requests are out of order".into());
    }
    // on_player_joined has already called sync_nearby_world_actors. Keep
    // those GUIDs separate from what actually makes it onto the wire.
    let pos = server.gameplay.players[&PLAYER].movement.location;
    let session = server.network.as_mut().unwrap().udp.net.clients.get_mut(&PLAYER).unwrap();
    session.handshake.state = HandshakeState::Joined;
    session.viewer.location = Vec3::new(pos.x, pos.y, pos.z);
    dispatch_controller(server, "ServerReceivedPlayerControllerAck", vec![])?;
    let net = server.network.as_mut().unwrap();
    net.sync_client_rpc_state();
    if !net.udp.net.clients[&PLAYER].viewer.client_received_actor_ack {
        return Err("controller acknowledgement did not open world relevancy".into());
    }
    for guid in net.world_to_net_guid.values() {
        println!("nearby {}", guid.0);
    }
    let dt = server.launch.tick_hz.recip();
    let mut applied = 0;
    for frame in 1..=1024 {
        let now = f64::from(frame) * dt;
        let millis = (now * 1000.0).round() as u64;
        while let Some(&(ms, visible, name, number)) = updates.get(applied).filter(|&&(ms, ..)| ms <= millis) {
            dispatch_controller(server, "ServerUpdateLevelVisibility", vec![
                PropValue::Name(NetName::Dynamic { name: name.into(), number }),
                PropValue::Bool(visible),
            ])?;
            server.debug_drain_rpc_batch(ms as f64 / 1000.0, false)?;
            let package = if number == 0 { name.to_ascii_lowercase() } else {
                format!("{}_{}", name.to_ascii_lowercase(), number - 1)
            };
            let client = &server.network.as_ref().unwrap().udp.net.clients[&PLAYER];
            if client.streamed_level_is_visible(&package) != visible {
                return Err(format!("server did not apply visibility for {package}"));
            }
            applied += 1;
        }
        let net = server.network.as_mut().unwrap();
        let driver = &mut net.udp.net;
        let packets = driver.tick_replicate(dt, now)?;
        let session = driver.clients.get_mut(&PLAYER).unwrap();
        receive(
            session,
            millis,
            packets.into_iter().map(|(_, bytes)| bytes).collect(),
        )?;
        if applied == updates.len() && session.conn.queued_bunches_len() == 0
            && driver.actors.values().all(|actor| {
                !session.has_initialized_level_for(&actor.meta)
                    || !actor.meta.is_relevant_for(&session.viewer)
                    || actor.meta.is_dormant_for(false)
                    || session.actor_channels.get(&actor.guid).is_some_and(|ch| ch.opened)
            })
        {
            println!("opening-levels {applied}");
            println!("world drained {frame}");
            return Ok(());
        }
    }
    Err("world replication did not drain".into())
}

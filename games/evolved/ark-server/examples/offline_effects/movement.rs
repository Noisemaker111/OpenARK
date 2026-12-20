//! Route decoded survivor movement through the server, keeping input routing,
//! handler receipts and emitted packets independently observable.
use super::{BootedServer, DecodedRpc, NetworkGuid, PLAYER, PropValue, RpcContext, RpcDirection};
use ark_server::net_bridge::PendingRpc;
use ark_server_net::bitstream::{NetName, Vec3};
use std::str::FromStr;

struct Fields<'a>(std::slice::Iter<'a, &'a str>);

impl Fields<'_> {
    fn take<T: FromStr>(&mut self) -> Result<T, String> {
        self.0
            .next()
            .and_then(|v| v.parse().ok())
            .ok_or_else(|| "invalid move field".into())
    }

    fn vector(&mut self) -> Result<Vec3, String> {
        let v = Vec3::new(self.take()?, self.take()?, self.take()?);
        if !v.x.is_finite() || !v.y.is_finite() || !v.z.is_finite() {
            return Err("nonfinite move".into());
        }
        Ok(v)
    }

    fn sample(&mut self, args: &mut Vec<PropValue>, current: bool) -> Result<(), String> {
        args.push(PropValue::Float(self.take()?));
        args.push(PropValue::Vector(self.vector()?));
        if current {
            args.push(PropValue::Vector(self.vector()?));
        }
        args.push(PropValue::Byte(self.take()?));
        if current {
            args.push(PropValue::Byte(self.take()?));
        }
        args.push(PropValue::UInt32(self.take()?));
        if current {
            args.push(PropValue::Object(NetworkGuid(self.take()?)));
            args.push(PropValue::Name(NetName::Hardcoded(0)));
            args.push(PropValue::Byte(self.take()?));
        }
        Ok(())
    }
}

pub fn spawn(server: &mut BootedServer, fields: &[&str]) -> Result<(), String> {
    let mut fields = Fields(fields.iter());
    server.gameplay.debug_record_structure_contacts();
    if server.physics.scene.body_count() == 0 && let Some(content) = server.launch.content_dir.as_deref() {
        // With a pinned cache the map scene is attached below, after boot.
        server.gameplay.prepare_foundations(&server.world, content);
    }
    let foundations = server.gameplay.foundation_count();
    let foundation_gaps = server.gameplay.foundation_gaps().iter()
        .map(|(reason, count)| format!("{reason:?}:{count}"))
        .collect::<Vec<_>>()
        .join(",");
    // Live servers tick status between possession and the first input.
    // Resolve the restored load before computing the first speed limit.
    let id=server.gameplay.players[&PLAYER].world_pawn_id;
    server.gameplay.tick_player_status(&server.world,id,server.launch.tick_hz.recip() as f32);
    let player = &mut server.gameplay.players.get_mut(&PLAYER).unwrap();
    let speed = player.effective_max_walk_speed();
    let weight = ark_gameplay::status::Stat::Weight.index();
    let movement = &mut player.movement;
    let loc = fields.vector()?;
    let vel = fields.vector()?;
    let before_first_move: u64 = fields.take()?;
    if before_first_move > 0 {
        let connection = &mut server.network.as_mut().unwrap().udp.net.clients.get_mut(&PLAYER).unwrap().conn;
        connection.tick_bandwidth(before_first_move as f64 / 1000.0);
    }
    let mut args = std::env::args_os().skip(1);
    let path = match args.next() {
        Some(flag) if flag=="--movement" => Some(args.nth(1).ok_or("missing map collision source")?),
        other => other,
    };
    if let Some(path) = path {
        let path = std::path::Path::new(&path);
        if !path.is_dir() {
            server.physics.attach_replay_physics(path)?;
            if let Some(net) = server.network.as_ref() {
                server.physics.apply_foliage_visibility(&net.foliage_visibility_actors);
            }
        }
        let bodies = server.physics.scene.body_count();
        if bodies == 0 {
            return Err("empty collision cache".into());
        }
        // Never silently substitute a flat floor when the map has a hole.
        server.physics.fallback_floor_z = None;
        println!("geometry {bodies}");
    } else {
        // A fixed plane at world Z=0 deeply embeds a survivor below sea level.
        server.physics.fallback_floor_z =
            Some(loc.z - movement.capsule.half_height - ark_movement::math::AVG_FLOOR_DIST);
    }
    movement.location = ark_movement::Vec3::new(loc.x, loc.y, loc.z);
    movement.velocity = ark_movement::Vec3::new(vel.x, vel.y, vel.z);
    use ark_movement::CollisionQuery;
    let overlap = server.physics.overlap_capsule(movement.location, movement.capsule);
    println!(r#"survivor-state {{"halfHeight":{},"radius":{},"speed":{speed},"weight":{},"capacity":{},"inventoryWeight":{},"overlap":{overlap},"foundations":{foundations},"foundationGaps":{{{foundation_gaps}}}}}"#,
        movement.capsule.half_height,movement.capsule.radius,player.status.current_values[weight],
        player.status.max_values[weight],player.inventory.total_weight());
    Ok(())
}

fn pending(server: &BootedServer) -> String {
    let adjustment = &server.gameplay.players[&PLAYER].prediction.pending_adjustment;
    let replicate = ark_server::runtime::replicate_movement_to_simulated_clients();
    let Some(name) = ark_server::runtime::client_adjustment_rpc(adjustment, replicate) else {
        return "null".into();
    };
    let base = server.debug_movement_base_name(adjustment.new_base)
        .map_or_else(|| "null".to_owned(), |name| format!("{name:?}"));
    format!(
        r#"{{"name":"{name}","timestamp":{},"base":{base},"bone":{},"hasBase":{},"relative":{}}}"#,
        adjustment.time_stamp,
        adjustment.new_base_bone_name.0,
        adjustment.new_base.is_some(),
        adjustment.base_relative_position,
    )
}

/// Mode transitions from the last simulated move of the pass, as short tags.
fn events(list: &[ark_movement::MovementEvent]) -> String {
    use ark_movement::MovementEvent::*;
    let v = |v: ark_movement::Vec3| format!("[{:.3},{:.3},{:.3}]", v.x, v.y, v.z);
    let describe = |h: &ark_movement::HitResult| format!(
        "at {} impact {} n {} impact n {} t {:.4} {:?} base {:?}{}",
        v(h.location), v(h.impact_point), v(h.normal), v(h.impact_normal), h.time, h.actor_kind, h.base_id,
        if h.start_penetrating { " penetrating" } else { "" }
    );
    list.iter()
        .map(|e| match e {
            Landed { hit, impact_velocity_z } => format!(r#""landed vz {impact_velocity_z:.1} {}""#, describe(hit)),
            SweepHit { stage, hit } => format!(r#""{stage} hit {}""#, describe(hit)),
            WalkedOffLedge { location, .. } => format!(r#""off ledge {}""#, v(*location)),
            EnteredWater { surface_z } => format!(r#""enter water {surface_z:.1}""#),
            ExitedWater { surface_z: Some(surface_z) } => format!(r#""exit water {surface_z:.1}""#),
            ExitedWater { surface_z: None } => r#""exit water""#.into(),
            WaterJumped => r#""water jump""#.into(),
            SwimmingBumped { actor } => format!(r#""swim bump {actor}""#),
            SwimmingPushed { actor } => format!(r#""swim push {actor}""#),
            JumpApexReached { .. } => r#""apex""#.into(),
            BadFloorPenetrationDestroy { count, .. } => format!(r#""bad floor {count}""#),
        })
        .collect::<Vec<_>>()
        .join(",")
}

pub fn process(server: &mut BootedServer, fields: &mut Vec<&str>, time: u64, previous: &mut u64) -> Result<bool, String> {
    // A batch shares one world clock and one bandwidth tick. For captured
    // game frames even the last packet can precede the game thread sample.
    // Keep the original capture clock on the individual sample receipts.
    let credit = if let [.., "dispatch", _, "credit", value] = fields.as_slice() {
        let bytes = value.parse::<i32>().map_err(|_| "invalid frame byte balance")?;
        fields.truncate(fields.len()-2);
        Some(i64::from(bytes)*8)
    } else {
        None
    };
    let (pass, replicate) = if let [.., action @ ("defer" | "dispatch"), end] = fields.as_slice() {
        let pass = end.parse::<u64>().map_err(|_| "bad movement pass")?;
        let replicate = *action == "dispatch";
        fields.truncate(fields.len() - 2);
        (pass, replicate)
    } else {
        (time, true)
    };
    if pass < time {
        return Err("movement pass precedes input".into());
    }
    if let [.., "ack", id] = fields.as_slice() {
        let id = id.parse::<i32>().map_err(|_| "bad movement packet")?;
        server.network.as_mut().unwrap().udp.net.clients.get_mut(&PLAYER).unwrap().conn.queue_ack(id);
        fields.truncate(fields.len() - 2);
    }
    let before = server.gameplay.players[&PLAYER].server_moves_processed;
    server.gameplay.players.get_mut(&PLAYER).unwrap().last_position_check = None;
    route(server, fields, pass.checked_sub(*previous).ok_or("move order")?)?;
    *previous = pass;
    server.debug_drain_rpc_batch(pass as f64 / 1000.0, false)?;
    // A movement-only replay lacks the rest of the level replication
    // traffic. Restore the measured pre-replication connection balance.
    if let Some(bits) = credit {
        server.network.as_mut().unwrap().udp.net.clients.get_mut(&PLAYER).unwrap().conn.queued_bits = bits;
    }
    let adjustment = pending(server);
    let conn = &server.network.as_ref().unwrap().udp.net.clients[&PLAYER].conn;
    let ready = conn.is_net_ready(false);
    let queued_bits = conn.queued_bits;
    let bunches = conn.queued_bunches_len();
    if replicate {
        server.debug_send_movement_replies();
    }
    let conn = &server.network.as_ref().unwrap().udp.net.clients[&PLAYER].conn;
    let enqueued = conn.queued_bunches_len() - bunches;
    let check = server.gameplay.players[&PLAYER].last_position_check.map_or_else(|| "null".to_string(),
        |(timestamp, error)| format!(r#"{{"timestamp":{timestamp},"errorSquared":{error}}}"#));
    let contacts = server.gameplay.debug_take_structure_contacts().into_iter()
        .filter_map(|id| server.world.objects().class_of(id).map(|name| {
            let class = server.world.names().resolve(name);
            format!("{:?}", format!("{class}#{}", id.index))
        }))
        .collect::<Vec<_>>()
        .join(",");
    let player = &server.gameplay.players[&PLAYER];
    let m = &player.movement;
    let v = m.velocity;
    let l = m.location;
    println!(
        r#"pass {{"ms":{pass},"positionCheck":{check},"pending":{adjustment},"replicate":{replicate},"queuedBits":{queued_bits},"ready":{ready},"enqueued":{enqueued},"remaining":{},"location":[{},{},{}],"velocity":[{},{},{}],"penetrating":{},"mode":{},"events":[{}],"structureContacts":[{contacts}],"water":{}}}"#,
        pending(server),l.x,l.y,l.z,v.x,v.y,v.z,m.current_floor.hit_result.start_penetrating,m.movement_mode as u8,
        events(&m.events),
        // Water volume under the capsule centre and the immersion depth IsSubmerged compares.
        ark_movement::CollisionQuery::water_volume_at(&server.physics, l, m.capsule).map_or_else(|| "null".into(),
            |w| format!(r#"{{"surface":{},"depth":{}}}"#, w.surface_z, m.immersion_depth(&server.physics)))
    );
    if fields[1] == "ServerSetRunning" {
        println!("running {}", player.is_running);
    }
    println!("processed {}", player.server_moves_processed - before);
    Ok(replicate)
}

fn route(server: &mut BootedServer, fields: &[&str], dt: u64) -> Result<(), String> {
    let name = fields[1];
    let mut input = Fields(fields[2..].iter());
    let mut args = Vec::with_capacity(13);
    let running = name == "ServerSetRunning";
    match name {
        "ServerSetRunning" => args.push(PropValue::Bool(input.take()?)),
        "ServerMoveOnlyRotation" => {
            args.push(PropValue::Float(input.take()?));
            args.push(PropValue::Byte(input.take()?));
            args.push(PropValue::UInt32(input.take()?));
        }
        "ServerMoveOld" => {
            args.push(PropValue::Float(input.take()?));
            args.push(PropValue::Vector(input.vector()?));
            args.push(PropValue::Byte(input.take()?));
        }
        _ => {
            if name == "ServerMoveDual" {
                input.sample(&mut args, false)?;
            }
            input.sample(&mut args, true)?;
        }
    }
    if input.0.next().is_some() {
        return Err("unexpected move data".into());
    }
    server.world.clock_mut().advance(dt as f32 / 1000.0);
    let net = server.network.as_mut().unwrap();
    if dt > 0 {
        net.udp.net.clients.get_mut(&PLAYER).unwrap().conn.tick_bandwidth(dt as f64 / 1000.0);
    }
    let player = net.player_guids[&PLAYER];
    let class = if running {
        "ShooterCharacter"
    } else {
        "CharacterMovementComponent"
    };
    let cache = net.udp.net.net_caches.get(class).ok_or("missing movement class")?;
    let index = cache.index_of(name).ok_or_else(|| format!("unregistered {name}"))?;
    let definition = cache.get_by_index(index).ok_or("missing movement definition")?;
    let handled = net.udp.net.rpc_router.dispatch(
        class,
        &RpcContext {
            connection_id: PLAYER,
            actor_guid: player.character,
            target_guid: if running {
                NetworkGuid::INVALID
            } else {
                player.movement_component
            },
        },
        &DecodedRpc {
            function_name: name.to_owned(),
            field_net_index: index,
            reliable: definition.is_reliable(),
            direction: RpcDirection::Server,
            args,
        },
    )?;
    if !handled {
        return Err(format!("unrouted {name}"));
    }
    // Inspect without draining or editing the production queue.
    let queue = net.rpc_queue.lock().unwrap();
    if running {
        return match queue.front() {
            Some(PendingRpc::ServerSetRunning {
                connection_id: PLAYER,
                actor_guid,
                ..
            }) if *actor_guid == player.character && queue.len() == 1 => Ok(()),
            _ => Err("missing sprint route".into()),
        };
    }
    for rpc in queue.iter() {
        let m = match rpc {
            PendingRpc::ServerMoveOnlyRotation {
                connection_id: PLAYER, actor_guid, timestamp, client_roll, view,
            } if *actor_guid == player.character && queue.len() == 1 => {
                println!("rotation [{timestamp},{client_roll},{view}]");
                continue;
            }
            PendingRpc::ServerMove {
                connection_id: PLAYER,
                actor_guid,
                input,
                client_base,
            } if *actor_guid == player.character => (*input, *client_base),
            PendingRpc::ServerMoveOld {
                connection_id: PLAYER,
                actor_guid,
                input,
            } if *actor_guid == player.character => {
                // The old input has no view field. Report only its wire fields.
                let a = input.old_accel;
                println!(
                    "sample [{},{},{},{},{},null,0,0,0,null]",
                    input.old_timestamp, a.x, a.y, a.z, input.old_move_flags.0
                );
                continue;
            }
            _ => return Err("unexpected movement route".into()),
        };
        let (m, client_base) = m;
        let a = m.in_accel;
        let l = m.client_loc;
        let loc = if l == ark_movement::SKIP_CLIENT_ERROR_CHECK_LOC {
            "null".to_owned()
        } else {
            format!("[{},{},{}]", l.x, l.y, l.z)
        };
        println!(
            "sample [{},{},{},{},{},{},{},{},{},{}]",
            m.timestamp,
            a.x,
            a.y,
            a.z,
            m.compressed_flags.0,
            m.view,
            m.client_roll,
            client_base.0,
            m.client_movement_mode,
            loc
        );
    }
    Ok(())
}

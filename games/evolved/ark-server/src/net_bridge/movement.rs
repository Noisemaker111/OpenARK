//! Position-bearing and recovered CharacterMovementComponent requests.
//! Decode the common fields once for the ordinary and rotation-bearing forms.
use super::{ClientRpcStateMap, MoveVec3, PendingRpc, UdpGameServer};
use ark_movement::{CompressedFlags, ServerMoveDualInput, ServerMoveInput, ServerMoveOldInput};
use ark_server_net::replayout::PropValue;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

fn current(args: &[PropValue]) -> Result<ServerMoveInput, String> {
    use PropValue::*;
    let [
        Float(timestamp),
        Vector(accel),
        Vector(loc),
        Byte(flags),
        Byte(roll),
        UInt32(view),
        Object(base),
        Name(_),
        Byte(mode),
    ] = args
    else {
        return Err("invalid ServerMove fields".into());
    };
    Ok(ServerMoveInput {
        timestamp: *timestamp,
        in_accel: MoveVec3::new(accel.x, accel.y, accel.z),
        client_loc: MoveVec3::new(loc.x, loc.y, loc.z),
        compressed_flags: CompressedFlags(*flags),
        client_roll: *roll,
        view: *view,
        client_movement_base: base.is_valid().then_some(u64::from(base.0)),
        client_movement_mode: *mode,
    })
}

fn dual(args: &[PropValue]) -> Result<ServerMoveDualInput, String> {
    use PropValue::*;
    let [Float(t), Vector(accel), Byte(flags), UInt32(view), rest @ ..] = args else {
        return Err("invalid pending ServerMoveDual fields".into());
    };
    Ok(ServerMoveDualInput {
        time_stamp0: *t,
        in_accel0: MoveVec3::new(accel.x, accel.y, accel.z),
        pending_flags: CompressedFlags(*flags),
        view0: *view,
        current: current(rest)?,
    })
}

pub(super) fn register(
    udp: &mut UdpGameServer,
    queue: &Arc<Mutex<VecDeque<PendingRpc>>>,
    states: &Arc<Mutex<ClientRpcStateMap>>,
) {
    for (name, paired, rotated) in [
        ("ServerMove", false, false),
        ("ServerMoveDual", true, false),
        ("ServerMoveWithRotation", false, true),
        ("ServerMoveDualWithRotation", true, true),
    ] {
        let queue = Arc::clone(queue);
        let states = Arc::clone(states);
        udp.net
            .rpc_router
            .register("CharacterMovementComponent", name, move |ctx, args| {
                use PropValue::Rotator;
                let (fields, rotation) = match (paired, rotated, args) {
                    (true, true, [fields @ .., Rotator(_), Rotator(r)]) => (fields, Some(*r)),
                    (false, true, [fields @ .., Rotator(r)]) => (fields, Some(*r)),
                    (_, false, fields) => (fields, None),
                    _ => return Err(format!("missing rotation on {name}")),
                };
                let (pending, input) = if paired {
                    let pair = dual(fields)?;
                    (Some(pair.pending_move()), pair.current)
                } else {
                    (None, current(fields)?)
                };
                {
                    let mut states = states.lock().unwrap();
                    let entry = states.entry(ctx.connection_id).or_default();
                    match (paired, rotated) {
                        (false, false) => entry.server_move_count += 1,
                        (true, false) => entry.server_move_dual_count += 1,
                        (false, true) => entry.server_move_with_rotation_count += 1,
                        (true, true) => entry.server_move_dual_with_rotation_count += 1,
                    }
                    if let Some(r) = rotation {
                        entry.last_client_roll = input.client_roll;
                        entry.last_view = input.view;
                        entry.camera_pitch_and_yaw = input.view as i32;
                        entry.last_rotation = Some(r);
                    }
                }
                // Keep the pair contiguous, including on the ridden pawn's channel.
                let mut queue = queue.lock().unwrap();
                for sample in pending.into_iter().chain([input]) {
                    queue.push_back(PendingRpc::ServerMove {
                        connection_id: ctx.connection_id,
                        actor_guid: ctx.actor_guid,
                        input: sample,
                    });
                }
                Ok(())
            });
    }
    for name in ["ServerMoveOld", "ServerMoveOldWithRotation"] {
        let queue = Arc::clone(queue);
        let states = Arc::clone(states);
        udp.net
            .rpc_router
            .register("CharacterMovementComponent", name, move |ctx, args| {
                use PropValue::*;
                let [Float(t), Vector(accel), Byte(flags), tail @ ..] = args else {
                    return Err(format!("invalid fields for {name}"));
                };
                {
                    let mut states = states.lock().unwrap();
                    let entry = states.entry(ctx.connection_id).or_default();
                    match (name, tail) {
                        ("ServerMoveOld", []) => entry.server_move_old_count += 1,
                        ("ServerMoveOldWithRotation", [Rotator(r)]) => {
                            entry.server_move_old_with_rotation_count += 1;
                            entry.last_rotation = Some(*r);
                        }
                        _ => return Err(format!("invalid rotation for {name}")),
                    }
                }
                queue.lock().unwrap().push_back(PendingRpc::ServerMoveOld {
                    connection_id: ctx.connection_id,
                    actor_guid: ctx.actor_guid,
                    input: ServerMoveOldInput {
                        old_timestamp: *t,
                        old_accel: MoveVec3::new(accel.x, accel.y, accel.z),
                        old_move_flags: CompressedFlags(*flags),
                    },
                });
                Ok(())
            });
    }
}

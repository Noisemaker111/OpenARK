//! Position-bearing and recovered CharacterMovementComponent requests.
//! Decode the common fields once for the ordinary and rotation-bearing forms.
use super::{ClientRpcStateMap, MoveVec3, PendingRpc, UdpGameServer};
use ark_movement::{BoneName, CompressedFlags, ServerMoveDualInput, ServerMoveInput, ServerMoveOldInput};
use ark_server_net::bitstream::NetName;
use ark_server_net::netguid::NetworkGuid;
use ark_server_net::replayout::PropValue;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex, OnceLock};

/// Process-wide bone `FName` table, like the engine's global name table. Hardcoded names
/// keep their index (`NAME_None == 0`); other names get the indices above `1 << 31`.
fn bone_names() -> &'static Mutex<Vec<NetName>> {
    static NAMES: OnceLock<Mutex<Vec<NetName>>> = OnceLock::new();
    NAMES.get_or_init(|| Mutex::new(Vec::new()))
}

const DYNAMIC_BONE: u32 = 1 << 31;

/// `ClientBaseBoneName` as the movement component's `FName`.
pub(crate) fn intern_bone(name: &NetName) -> BoneName {
    match name {
        NetName::Hardcoded(index) if *index < DYNAMIC_BONE => BoneName(*index),
        other => {
            let mut names = bone_names().lock().unwrap();
            let index = names.iter().position(|n| n == other).unwrap_or_else(|| {
                names.push(other.clone());
                names.len() - 1
            });
            BoneName(DYNAMIC_BONE | index as u32)
        }
    }
}

/// The wire `FName` of an interned bone (`NewBaseBoneName`).
pub(crate) fn bone_net_name(bone: BoneName) -> NetName {
    if bone.0 & DYNAMIC_BONE == 0 {
        return NetName::Hardcoded(bone.0);
    }
    bone_names().lock().unwrap()[(bone.0 & !DYNAMIC_BONE) as usize].clone()
}

/// The decoded sample and its `ClientMovementBase` reference. The base stays a wire
/// reference until the dispatcher resolves it.
fn current(args: &[PropValue]) -> Result<(ServerMoveInput, NetworkGuid), String> {
    use PropValue::*;
    let [
        Float(timestamp),
        Vector(accel),
        Vector(loc),
        Byte(flags),
        Byte(roll),
        UInt32(view),
        Object(base),
        Name(bone),
        Byte(mode),
    ] = args
    else {
        return Err("invalid ServerMove fields".into());
    };
    Ok((ServerMoveInput {
        timestamp: *timestamp,
        in_accel: MoveVec3::new(accel.x, accel.y, accel.z),
        client_loc: MoveVec3::new(loc.x, loc.y, loc.z),
        compressed_flags: CompressedFlags(*flags),
        client_roll: *roll,
        view: *view,
        client_movement_base: None,
        client_base_bone_name: intern_bone(bone),
        client_movement_mode: *mode,
    }, *base))
}

fn dual(args: &[PropValue]) -> Result<(ServerMoveDualInput, NetworkGuid), String> {
    use PropValue::*;
    let [Float(t), Vector(accel), Byte(flags), UInt32(view), rest @ ..] = args else {
        return Err("invalid pending ServerMoveDual fields".into());
    };
    let (current, base) = current(rest)?;
    Ok((ServerMoveDualInput {
        time_stamp0: *t,
        in_accel0: MoveVec3::new(accel.x, accel.y, accel.z),
        pending_flags: CompressedFlags(*flags),
        view0: *view,
        current,
    }, base))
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
                let (pending, input, client_base) = if paired {
                    let (pair, base) = dual(fields)?;
                    (Some(pair.pending_move()), pair.current, base)
                } else {
                    let (input, base) = current(fields)?;
                    (None, input, base)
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
                        client_base,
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

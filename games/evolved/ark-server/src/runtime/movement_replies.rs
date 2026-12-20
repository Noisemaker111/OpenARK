//! ASE ServerMoveHandleClientError (0x24da3ca, 0x24da53a) updates a
//! single pending adjustment per movement component. ServerReplicateActors
//! (0x25ffa2d) calls SendClientAdjustment, which clears it at 0x24daf6a.
//! Simulate every sample, including recovered and paired moves. Only the
//! reply is deferred to the end of the batch feeding the next network tick.
use super::{BootedServer, ClientAdjustment, NetName, NetVec3, NetworkGuid, NetworkRuntime, PendingRpc, PropValue};

impl BootedServer {
    pub(super) fn process_rpc_batch(&mut self, rpcs: Vec<PendingRpc>, now: f64) -> Result<(), String> {
        self.dispatch_rpc_batch(rpcs, now)?;
        self.update_swimming_states();
        self.send_movement_replies();
        Ok(())
    }

    pub(super) fn dispatch_rpc_batch(&mut self, rpcs: Vec<PendingRpc>, now: f64) -> Result<(), String> {
        self.finish_weapon_switches(now);
        for rpc in rpcs {
            self.dispatch_pending_rpc(rpc, now)?;
        }
        Ok(())
    }

    fn update_swimming_states(&mut self) {
        for player in self.gameplay.players.values_mut() {
            if player.mounted_dino_guid.is_none() {
                player.movement.update_swimming_state(&self.physics);
            }
        }
    }

    /// Complete a replay pass after inspecting the dispatched moves. This
    /// runs the production sender without dispatching a second empty batch.
    #[doc(hidden)]
    pub fn debug_send_movement_replies(&mut self) {
        self.update_swimming_states();
        self.send_movement_replies();
    }

    fn send_movement_replies(&mut self) {
        let Some(net) = &mut self.network else { return };
        for (&cid, player) in &mut self.gameplay.players {
            if let Some(reply) = player.prediction.pending_adjustment.take()
                && let Some(guids) = net.player_guids.get(&cid).copied()
                && player.mounted_dino_guid.is_none()
            {
                let mode = player
                    .movement
                    .movement_mode
                    .pack_network(player.movement.custom_movement_mode);
                send(net, cid, guids.character, guids.movement_component, reply, mode);
            }
            if let Some(state) = &mut player.mounted_state
                && let Some(reply) = state.prediction.pending_adjustment.take()
                && let Some(actor) = player.mounted_dino_guid
                && let Some(component) = player
                    .mounted_dino
                    .and_then(|d| net.world_to_move_guid.get(&d).copied())
            {
                let mode = state
                    .movement
                    .movement_mode
                    .pack_network(state.movement.custom_movement_mode);
                send(net, cid, actor, component, reply, mode);
            }
        }
    }
}

/// Stock SendClientAdjustment chooses the very-short RPC only when every
/// component of the pending velocity compares equal to zero.
pub fn client_adjustment_for_wire(reply: ClientAdjustment) -> ClientAdjustment {
    match reply {
        ClientAdjustment::AdjustPosition {
            timestamp, new_loc, new_vel, new_base, base_is_relative, server_movement_mode, ..
        } if new_vel.is_zero() => ClientAdjustment::VeryShortAdjustPosition {
            timestamp, new_loc, new_base, base_is_relative, server_movement_mode,
        },
        _ => reply,
    }
}

fn send(
    net: &mut NetworkRuntime,
    cid: u32,
    actor: NetworkGuid,
    component: NetworkGuid,
    reply: ClientAdjustment,
    server_movement_mode: u8,
) {
    use PropValue::{Bool, Byte, Float, Name, Object, Vector};
    let result = match client_adjustment_for_wire(reply) {
        ClientAdjustment::AckGoodMove { timestamp } => {
            net.udp
                .net
                .send_subobject_client_rpc(cid, actor, component, "ClientAckGoodMove", &[Float(timestamp)])
        }
        ClientAdjustment::VeryShortAdjustPosition {
            timestamp,
            new_loc,
            ..
        } => net.udp.net.send_subobject_client_rpc(
            cid,
            actor,
            component,
            "ClientVeryShortAdjustPosition",
            &[
                Float(timestamp),
                Vector(NetVec3::new(new_loc.x, new_loc.y, new_loc.z)),
                Object(NetworkGuid::INVALID),
                Name(NetName::Hardcoded(0)),
                Bool(false),
                Bool(false),
                Byte(server_movement_mode),
            ],
        ),
        ClientAdjustment::AdjustPosition {
            timestamp,
            new_loc,
            new_vel,
            ..
        } => net.udp.net.send_subobject_client_rpc(
            cid,
            actor,
            component,
            "ClientAdjustPosition",
            &[
                Float(timestamp),
                Vector(NetVec3::new(new_loc.x, new_loc.y, new_loc.z)),
                Vector(NetVec3::new(new_vel.x, new_vel.y, new_vel.z)),
                Object(NetworkGuid::INVALID),
                Name(NetName::Hardcoded(0)),
                Bool(false),
                Bool(false),
                Byte(server_movement_mode),
            ],
        ),
    };
    if let Err(error) = result {
        eprintln!("movement reply for {cid} failed: {error}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ark_movement::Vec3;

    #[test]
    fn stock_very_short_adjustment_requires_exactly_zero_velocity() {
        let adjustment = |new_vel| ClientAdjustment::AdjustPosition {
            timestamp: 1.0,
            new_loc: Vec3::ZERO,
            new_vel,
            new_rotation: None,
            new_base: Some(7),
            base_is_relative: true,
            server_movement_mode: 1,
        };
        assert!(matches!(
            client_adjustment_for_wire(adjustment(Vec3::new(0.0, -0.0, 0.0))),
            ClientAdjustment::VeryShortAdjustPosition { new_base: Some(7), base_is_relative: true, .. }
        ));
        for velocity in [Vec3::new(f32::MIN_POSITIVE, 0.0, 0.0), Vec3::new(0.0, 0.1, 0.0), Vec3::new(0.0, 0.0, -0.1)] {
            let full_reply = adjustment(velocity);
            assert_eq!(client_adjustment_for_wire(full_reply), full_reply);
        }
    }
}

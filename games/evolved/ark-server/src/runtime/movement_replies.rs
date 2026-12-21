//! ASE ServerMoveHandleClientError (0x24da3ca, 0x24da53a) updates a
//! single pending adjustment per movement component. ServerReplicateActors
//! (0x25ffa2d) calls SendClientAdjustment, which clears it at 0x24daf6a.
//! Simulate every sample, including recovered and paired moves. Only the
//! reply is deferred to the end of the batch feeding the next network tick.
use super::{BootedServer, ClientAdjustment, NetVec3, NetworkGuid, NetworkRuntime, PendingRpc, PropValue};
use crate::physics_bridge::foundations::{BaseKey, Foundations};
use ark_movement::{BaseId, CharacterMovement, ServerPredictionData};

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

    /// Names the component behind a movement base for replay output: `map:<body>` for a
    /// map body, `<class>.<component>@[x,y,z]` (owner actor location) for a placed
    /// structure, so a replay can match it to the stock server's actor of that class there.
    #[doc(hidden)]
    pub fn debug_movement_base_name(&self, base: Option<BaseId>) -> Option<String> {
        Some(match self.gameplay.foundations.base_key(base?)? {
            BaseKey::MapBody(body) => format!("map:{body}"),
            BaseKey::Placed { owner, component } => {
                let objects = self.world.objects();
                let class = objects.class_of(owner)
                    .map_or_else(String::new, |name| self.world.names().resolve(name).to_string());
                let [x, y, z, ..] = objects.location_of(owner).unwrap_or_default();
                format!("{class}.{component}@[{x},{y},{z}]")
            }
        })
    }

    fn send_movement_replies(&mut self) {
        let Some(net) = &mut self.network else { return };
        let foundations = &self.gameplay.foundations;
        for (&cid, player) in &mut self.gameplay.players {
            if let Some(guids) = net.player_guids.get(&cid).copied()
                && player.mounted_dino_guid.is_none()
            {
                send_client_adjustment(
                    net, foundations, cid, guids.character, guids.movement_component,
                    &player.movement, &mut player.prediction,
                );
            }
            if let Some(state) = &mut player.mounted_state
                && let Some(actor) = player.mounted_dino_guid
                && let Some(component) = player
                    .mounted_dino
                    .and_then(|d| net.world_to_move_guid.get(&d).copied())
            {
                send_client_adjustment(
                    net, foundations, cid, actor, component, &state.movement, &mut state.prediction,
                );
            }
        }
    }
}

/// The client RPC `SendClientAdjustment` (`0x1424dae00`) would call for the pending
/// adjustment, given `ACharacter::ReplicateMovementToSimulatedClients()`: `None` while
/// `TimeStamp <= 0`; the very-short form only when every `NewVel` component equals zero.
// `!(0.0 < TimeStamp)` keeps stock's NaN behavior: a NaN timestamp sends nothing.
#[allow(clippy::neg_cmp_op_on_partial_ord)]
pub fn client_adjustment_rpc(adjustment: &ClientAdjustment, replicate_movement: bool) -> Option<&'static str> {
    if !(0.0 < adjustment.time_stamp) {
        return None;
    }
    if adjustment.ack_good_move {
        return Some("ClientAckGoodMove");
    }
    if !replicate_movement {
        return None;
    }
    let v = adjustment.new_vel;
    Some(if v.x == 0.0 && v.y == 0.0 && v.z == 0.0 {
        "ClientVeryShortAdjustPosition"
    } else {
        "ClientAdjustPosition"
    })
}

/// `ACharacter::ReplicateMovementToSimulatedClients` (`0x142a0d3b0`) is a
/// BlueprintNativeEvent; the native implementation (`ACharacter` vtable `0xbc8`, folded
/// with `IModuleInterface::SupportsAutomaticShutdown`) returns `true`.
pub fn replicate_movement_to_simulated_clients() -> bool {
    true
}

/// `NetworkGuid` the package map writes for a movement base component. Placed structure
/// components are default subobjects of their replicated actor (`<actor>.<component>`).
/// A map component with no recorded path, or a structure actor without a channel,
/// serializes as null, the way `UPackageMapClient::SerializeObject` writes an object
/// that is not supported for networking.
pub(crate) fn movement_base_guid(
    net: &mut NetworkRuntime,
    foundations: &Foundations,
    base: Option<BaseId>,
) -> NetworkGuid {
    match base.and_then(|id| foundations.base_key(id)) {
        Some(BaseKey::Placed { owner, component }) => net
            .world_to_net_guid
            .get(&owner)
            .copied()
            .map_or(NetworkGuid::INVALID, |actor| {
                net.udp.net.guid_cache.get_or_assign_dynamic(actor, component)
            }),
        Some(BaseKey::MapBody(_)) | None => NetworkGuid::INVALID,
    }
}

/// The component a client's `ClientMovementBase` reference names, as the package map
/// resolves it for `ServerMove_Implementation`: a default subobject of a replicated placed
/// structure. References the server cannot resolve (map components without a recorded
/// path) arrive as null.
pub(crate) fn resolve_client_movement_base(
    net: &NetworkRuntime,
    foundations: &Foundations,
    guid: NetworkGuid,
) -> Option<BaseId> {
    let entry = net.udp.net.guid_cache.get(guid)?;
    let owner = net.net_guid_to_world.get(&entry.outer).copied()?;
    Some(foundations.base_id(BaseKey::Placed { owner, component: entry.path_name.clone() }))
}

/// `UCharacterMovementComponent::SendClientAdjustment` (`0x1424dae00`).
// `!(0.0 < TimeStamp)` keeps stock's NaN behavior: a NaN timestamp sends nothing.
#[allow(clippy::neg_cmp_op_on_partial_ord)]
fn send_client_adjustment(
    net: &mut NetworkRuntime,
    foundations: &Foundations,
    cid: u32,
    actor: NetworkGuid,
    component: NetworkGuid,
    movement: &CharacterMovement,
    data: &mut ServerPredictionData,
) {
    use PropValue::{Bool, Byte, Float, Name, Object, Vector};
    if !movement.has_valid_data() || !(0.0 < data.pending_adjustment.time_stamp) {
        return;
    }
    let adjustment = data.pending_adjustment;
    let rpc = client_adjustment_rpc(&adjustment, replicate_movement_to_simulated_clients());
    let mode = || movement.movement_mode.pack_network(movement.custom_movement_mode);
    let result = match rpc {
        Some("ClientAckGoodMove") => net.udp.net.send_subobject_client_rpc(
            cid, actor, component, "ClientAckGoodMove", &[Float(adjustment.time_stamp)],
        ),
        Some(name) => {
            let base = movement_base_guid(net, foundations, adjustment.new_base);
            let bone = crate::net_bridge::movement::bone_net_name(adjustment.new_base_bone_name);
            let loc = adjustment.new_loc;
            let mut args = vec![Float(adjustment.time_stamp), Vector(NetVec3::new(loc.x, loc.y, loc.z))];
            if name == "ClientAdjustPosition" {
                let vel = adjustment.new_vel;
                args.push(Vector(NetVec3::new(vel.x, vel.y, vel.z)));
            }
            args.extend([
                Object(base),
                Name(bone),
                Bool(adjustment.new_base.is_some()),
                Bool(adjustment.base_relative_position),
                Byte(mode()),
            ]);
            net.udp.net.send_subobject_client_rpc(cid, actor, component, name, &args)
        }
        None => Ok(()),
    };
    if let Err(error) = result {
        eprintln!("movement reply for {cid} failed: {error}");
    }
    data.pending_adjustment.time_stamp = 0.0;
    data.pending_adjustment.ack_good_move = false;
}

#[cfg(test)]
mod tests {
    use super::*;
    use ark_movement::Vec3;

    #[test]
    fn stock_very_short_adjustment_requires_exactly_zero_velocity() {
        let adjustment = |new_vel| ClientAdjustment {
            time_stamp: 1.0,
            new_vel,
            new_base: Some(7),
            base_relative_position: true,
            movement_mode: 1,
            ..ClientAdjustment::default()
        };
        assert_eq!(
            client_adjustment_rpc(&adjustment(Vec3::new(0.0, -0.0, 0.0)), true),
            Some("ClientVeryShortAdjustPosition")
        );
        for velocity in [Vec3::new(f32::MIN_POSITIVE, 0.0, 0.0), Vec3::new(0.0, 0.1, 0.0), Vec3::new(0.0, 0.0, -0.1)] {
            assert_eq!(client_adjustment_rpc(&adjustment(velocity), true), Some("ClientAdjustPosition"));
        }
    }

    #[test]
    fn send_client_adjustment_requires_a_positive_timestamp_and_replication_for_corrections() {
        let ack = ClientAdjustment { time_stamp: 0.5, ack_good_move: true, ..ClientAdjustment::default() };
        assert_eq!(client_adjustment_rpc(&ack, false), Some("ClientAckGoodMove"));
        let correction = ClientAdjustment { time_stamp: 0.5, ..ClientAdjustment::default() };
        assert_eq!(client_adjustment_rpc(&correction, false), None);
        assert_eq!(client_adjustment_rpc(&ClientAdjustment { time_stamp: 0.0, ..ack }, true), None);
        assert_eq!(client_adjustment_rpc(&ClientAdjustment { time_stamp: -1.0, ..ack }, true), None);
    }
}

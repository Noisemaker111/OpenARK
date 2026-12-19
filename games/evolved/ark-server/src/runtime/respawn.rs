//! Respawn is one queued decision. Combat uses the connection, beds use
//! the saved survivor, and bed deadlines use the saved world's clock.
use super::*;
use crate::live_world_sync::OutboundClientEvent;
use crate::rpc_combat::CombatServerRpc;
use crate::rpc_structures::StructureServerRpc;

impl BootedServer {
    pub(super) fn respawn_survivor(
        &mut self,
        connection_id: u32,
        point: Option<i32>,
        sim_now: f64,
    ) -> Result<(), String> {
        let Some(net) = &self.network else { return Ok(()) };
        let combat_id = u64::from(connection_id.max(1));
        if !net
            .live
            .combat
            .players
            .get(&combat_id)
            .is_some_and(|s| s.combatant.dead)
        {
            return Ok(());
        }
        let Some(player) = self.gameplay.players.get(&connection_id) else {
            return Ok(());
        };
        let now = self.world.clock().world_time_seconds();
        let pid = net
            .live
            .bed_player_ids
            .get(&connection_id)
            .copied()
            .unwrap_or(player.steam_id);
        let team = player.targeting_team;
        let requested = if let Some(id) = point.filter(|&id| id > 0) {
            let Some(sid) = net.live.structures.bed_for_spawn_point(id) else {
                return Ok(());
            };
            Some(sid)
        } else {
            None
        };
        let mut candidates: Vec<(
            ark_gameplay::structures::StructureId,
            ark_gameplay::structures_full::Bed,
            [f32; 3],
        )> = net
            .live
            .structures
            .beds
            .iter()
            .filter_map(|(sid, bed)| {
                let loc = net
                    .live
                    .structure_world
                    .structures
                    .get(sid)
                    .map(|s| [s.location.x, s.location.y, s.location.z])
                    .or_else(|| {
                        net.live.structure_world_ids.get(sid).and_then(|wid| {
                            self.gameplay
                                .structures
                                .get(wid)
                                .map(|s| [s.location.x, s.location.y, s.location.z])
                        })
                    })?;
                Some((*sid, bed.clone(), loc))
            })
            .collect();
        candidates.sort_by_key(|entry| entry.0);

        let choice = resolve_bed_respawn(&candidates, pid, team, now, requested);
        if requested.is_some() && requested != choice.map(|c| c.0) {
            return Ok(());
        }
        let respawn_pos = match choice {
            Some((_, loc, _)) => [loc[0], loc[1], loc[2] + 95.0],
            None => self.resolve_grounded_spawn_point(),
        };
        let net = self.network.as_mut().unwrap();
        let before = snapshot_inventory_items(&self.gameplay, connection_id);
        let p = self.gameplay.players.get_mut(&connection_id).unwrap();
        crate::live_world_sync::deposit_death_cache(&mut self.world, &mut net.live, connection_id, p);
        let events = net
            .live
            .combat
            .dispatch(CombatServerRpc::RequestRespawn { player: combat_id }, sim_now);
        if !net.live.combat.respawned_pending.remove(&combat_id) {
            return Ok(());
        }
        net.live.spawned_death_bags.remove(&combat_id);
        net.live.outbound.extend(
            events
                .into_iter()
                .map(|e| (connection_id, OutboundClientEvent::Combat(e))),
        );
        if let Some((sid, _, _)) = choice {
            let events = net.live.structures.handle(
                StructureServerRpc::BedRespawn {
                    player_id: pid,
                    structure_id: sid,
                    player_team: team,
                    at_time: now,
                },
                &net.live.tribes,
                &mut net.live.structure_world,
                now,
            );
            net.live.outbound.extend(
                events
                    .into_iter()
                    .map(|e| (connection_id, OutboundClientEvent::Structure(e))),
            );
        }
        send_inventory_ui_delta(net, &self.gameplay, connection_id, &before, now);
        sync_player_inventory_hud(net, &self.gameplay, connection_id);
        let p = self.gameplay.players.get_mut(&connection_id).unwrap();
        p.movement.location = ark_movement::math::Vec3::new(respawn_pos[0], respawn_pos[1], respawn_pos[2]);
        p.movement.velocity = ark_movement::math::Vec3::ZERO;
        p.status.set_all_stats_to_max();
        net.sync_player_status(connection_id, &p.status, p.inventory.total_weight());
        if let Some(g) = net.player_guids.get(&connection_id).copied() {
            let _ = net.udp.net.send_subobject_client_rpc(
                connection_id,
                g.character,
                g.movement_component,
                "ClientAdjustPosition",
                &[
                    PropValue::Float(sim_now as f32),
                    PropValue::Vector(NetVec3::new(respawn_pos[0], respawn_pos[1], respawn_pos[2])),
                    PropValue::Vector(NetVec3::ZERO),
                    PropValue::Object(NetworkGuid::INVALID),
                    PropValue::Name(NetName::Hardcoded(0)),
                    PropValue::Bool(false),
                    PropValue::Bool(false),
                    PropValue::Byte(1),
                ],
            );
        }

        Ok(())
    }
}

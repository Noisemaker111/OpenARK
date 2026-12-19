//! AShooterCharacter::StartWeaponSwitch sets NextWeaponItemID before
//! checking for an existing FinishWeaponSwitch timer. The outgoing actor
//! remains current during StartUnequip, including for late trigger releases.
use super::{
    BootedServer, GameplayWorld, NetworkGuid, NetworkRuntime, clear_weapon_binding, sync_contract_loaded_on_equip,
};

#[derive(Debug, Clone, Copy)]
pub(crate) struct PendingSwitch {
    from: NetworkGuid,
    next: Option<u64>,
    due: f64,
}

pub(super) fn start(
    net: &mut NetworkRuntime,
    gameplay: &mut GameplayWorld,
    cid: u32,
    next: Option<u64>,
    now: f64,
    world_time: f64,
) {
    if let Some(s) = net.weapon_switches.get_mut(&cid) {
        s.next = next;
        return;
    }
    let Some(p) = gameplay.players.get(&cid) else { return };
    let Some(&from) = net.player_weapon_guids.get(&cid) else {
        return equip(net, gameplay, cid, next, world_time);
    };
    let path = p
        .equipped_item_id
        .and_then(|id| p.inventory.items.iter().find(|i| i.id == id))
        .and_then(|i| net.resolve_weapon_template(&i.class_name))
        .map(|(path, _)| path);
    let delay = gameplay.cdos.weapon_unequip_delay(
        path.as_deref()
            .unwrap_or("/Game/PrimalEarth/CoreBlueprints/Weapons/WeapFists"),
    );
    let pid = u64::from(cid.max(1));
    if let Some(state) = net.live.combat.players.get_mut(&pid) {
        state.firing = false;
        state.weapon.reload_ready_at = None;
    }
    if let Some(contract) = net.live.combat.weapon_contracts.get_mut(&pid) {
        contract.pending_reload_class = None;
    }
    if delay == 0.0 {
        return equip(net, gameplay, cid, next, world_time);
    }
    net.weapon_switches.insert(
        cid,
        PendingSwitch {
            from,
            next,
            due: now + f64::from(delay),
        },
    );
}

fn equip(net: &mut NetworkRuntime, gameplay: &mut GameplayWorld, cid: u32, next: Option<u64>, world_time: f64) {
    let Some(player) = gameplay.players.get(&cid) else {
        return;
    };
    // Resolve again after the timer. A moved or destroyed item cannot be
    // resurrected by the earlier equip request.
    let item = next.and_then(|id| {
        player
            .inventory
            .items
            .iter()
            .find(|i| i.id == id && !i.is_engram && !i.is_blueprint && i.quantity > 0)
    });
    if let Some(item) = item {
        let reserve = gameplay.reserve_ammo_for_weapon(cid, &item.class_name);
        if net
            .equip_player_weapon_with_ammo(cid, item, reserve, world_time)
            .is_some()
        {
            sync_contract_loaded_on_equip(net, gameplay, cid, &item.class_name);
            gameplay.players.get_mut(&cid).unwrap().equipped_item_id = next;
            return;
        }
    }
    gameplay.players.get_mut(&cid).unwrap().equipped_item_id = None;
    clear_weapon_binding(net, cid);
    net.equip_player_fists(cid, world_time);
}

impl BootedServer {
    pub(super) fn finish_weapon_switches(&mut self, now: f64) {
        let Some(net) = &mut self.network else { return };
        let mut ready: Vec<_> = net
            .weapon_switches
            .iter()
            .filter_map(|(&cid, s)| (now >= s.due).then_some(cid))
            .collect();
        ready.sort_unstable();
        for cid in ready {
            let s = net.weapon_switches.remove(&cid).unwrap();
            if net.player_weapon_guids.get(&cid) == Some(&s.from) {
                equip(
                    net,
                    &mut self.gameplay,
                    cid,
                    s.next,
                    self.world.clock().world_time_seconds(),
                );
            }
        }
    }

    /// Next server timer for the isolated input replay, in simulation seconds.
    #[doc(hidden)]
    pub fn debug_weapon_switch_deadline(&self, cid: u32) -> Option<f64> {
        Some(self.network.as_ref()?.weapon_switches.get(&cid)?.due)
    }
}

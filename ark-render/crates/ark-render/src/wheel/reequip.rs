//! After an ammo pick: put the weapon back in hand and make sure it reloads. Pure.
//!
//! ARK has no "switch ammo and keep the weapon" path. Dropping ammo on a weapon runs
//! `UPrimalItem::Used` on the server, which (for ammo with `bUseOnItemWeaponRemoveClipAmmo`)
//! calls `RemoveClipAmmo` on the weapon item: the clip goes back to the inventory and
//! `UnequipWeapon` runs unconditionally (pdbscan, 2026-12-14). So the wheel sends ARK's own drop
//! (`LocalUseItemOntoItem`), waits for that unequip to reach this client, then equips the
//! weapon item again with ARK's own item use (`UPrimalItem::LocalUse`, the hotbar path, which
//! sends `ServerRequestInventoryUseItem`). The weapon comes back with the new ammo and an empty
//! clip; if ARK's equip does not start the reload by itself, the wheel presses reload
//! (`AShooterWeapon::StartReload`, what R does). The server checks every step as usual.

/// The server's unequip must reach us within this long, or the drop did nothing.
pub const UNEQUIP_TIMEOUT_MS: u64 = 3_000;
/// The re-equip must show up within this long.
pub const EQUIP_TIMEOUT_MS: u64 = 4_000;
/// After the weapon is back, ARK's equip animation gets this long to start its own reload.
pub const RELOAD_GRACE_MS: u64 = 1_200;

/// What the client sees this frame.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Seen {
    /// `UPrimalItem*` of the weapon in hand, 0 for none.
    pub equipped_item: usize,
    /// The weapon item is still in the player's inventory.
    pub in_inventory: bool,
    /// Rounds in the clip of the weapon in hand.
    pub clip: i32,
    /// The weapon in hand is reloading (state or pending reload).
    pub reloading: bool,
}

/// What to do this frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Wait,
    /// Use the weapon item (equip it).
    Equip,
    /// Press reload on the weapon in hand.
    Reload,
    /// Finished; the text goes in the log.
    Done(&'static str),
    GiveUp(&'static str),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    AwaitUnequip,
    AwaitEquip { sent_ms: u64 },
    AwaitReload { equipped_ms: u64 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReEquip {
    pub weapon_item: usize,
    started_ms: u64,
    phase: Phase,
}

impl ReEquip {
    pub fn new(weapon_item: usize, now_ms: u64) -> Self {
        Self { weapon_item, started_ms: now_ms, phase: Phase::AwaitUnequip }
    }

    pub fn step(&mut self, now_ms: u64, seen: Seen) -> Step {
        let in_hand = seen.equipped_item != 0 && seen.equipped_item == self.weapon_item;
        match self.phase {
            Phase::AwaitUnequip if in_hand => {
                if now_ms.saturating_sub(self.started_ms) >= UNEQUIP_TIMEOUT_MS {
                    Step::GiveUp("the server kept the old ammo (weapon never left the hand)")
                } else {
                    Step::Wait
                }
            }
            Phase::AwaitUnequip if !seen.in_inventory => Step::GiveUp("the weapon left the inventory"),
            Phase::AwaitUnequip => {
                self.phase = Phase::AwaitEquip { sent_ms: now_ms };
                Step::Equip
            }
            Phase::AwaitEquip { .. } if in_hand => {
                self.phase = Phase::AwaitReload { equipped_ms: now_ms };
                Step::Wait
            }
            Phase::AwaitEquip { sent_ms } => {
                if now_ms.saturating_sub(sent_ms) >= EQUIP_TIMEOUT_MS {
                    Step::GiveUp("the weapon did not come back to the hand")
                } else {
                    Step::Wait
                }
            }
            Phase::AwaitReload { .. } if !in_hand => Step::GiveUp("the weapon was put away again"),
            Phase::AwaitReload { .. } if seen.reloading => Step::Done("back in hand, reloading"),
            Phase::AwaitReload { .. } if seen.clip > 0 => Step::Done("back in hand, loaded"),
            Phase::AwaitReload { equipped_ms } if now_ms.saturating_sub(equipped_ms) >= RELOAD_GRACE_MS => Step::Reload,
            Phase::AwaitReload { .. } => Step::Wait,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const W: usize = 0x5000;

    fn seen(equipped: usize, clip: i32, reloading: bool) -> Seen {
        Seen { equipped_item: equipped, in_inventory: true, clip, reloading }
    }

    #[test]
    fn unequip_then_equip_then_arks_own_reload_finishes() {
        let mut r = ReEquip::new(W, 0);
        assert_eq!(r.step(50, seen(W, 1, false)), Step::Wait, "server has not answered yet");
        assert_eq!(r.step(120, seen(0, 0, false)), Step::Equip, "unequipped: use the weapon item once");
        assert_eq!(r.step(130, seen(0, 0, false)), Step::Wait, "equip sent, not twice");
        assert_eq!(r.step(400, seen(W, 0, false)), Step::Wait, "back in hand, equip animation");
        assert_eq!(r.step(700, seen(W, 0, true)), Step::Done("back in hand, reloading"));
    }

    #[test]
    fn presses_reload_when_the_equip_does_not() {
        let mut r = ReEquip::new(W, 0);
        assert_eq!(r.step(100, seen(0, 0, false)), Step::Equip);
        assert_eq!(r.step(300, seen(W, 0, false)), Step::Wait);
        assert_eq!(r.step(300 + RELOAD_GRACE_MS - 1, seen(W, 0, false)), Step::Wait);
        assert_eq!(r.step(300 + RELOAD_GRACE_MS, seen(W, 0, false)), Step::Reload);
        // A clip that the server filled meanwhile counts as done.
        let mut r = ReEquip::new(W, 0);
        r.step(100, seen(0, 0, false));
        r.step(200, seen(W, 0, false));
        assert_eq!(r.step(250, seen(W, 1, false)), Step::Done("back in hand, loaded"));
    }

    #[test]
    fn gives_up_cleanly() {
        let mut r = ReEquip::new(W, 0);
        assert!(matches!(r.step(UNEQUIP_TIMEOUT_MS, seen(W, 1, false)), Step::GiveUp(_)), "drop refused");
        let mut r = ReEquip::new(W, 0);
        let gone = Seen { in_inventory: false, ..seen(0, 0, false) };
        assert!(matches!(r.step(10, gone), Step::GiveUp(_)), "weapon dropped or traded away");
        let mut r = ReEquip::new(W, 0);
        r.step(10, seen(0, 0, false));
        assert!(matches!(r.step(10 + EQUIP_TIMEOUT_MS, seen(0, 0, false)), Step::GiveUp(_)));
        let mut r = ReEquip::new(W, 0);
        r.step(10, seen(0, 0, false));
        r.step(20, seen(W, 0, false));
        assert!(matches!(r.step(30, seen(0x6000, 5, false)), Step::GiveUp(_)), "player switched to another weapon");
    }
}

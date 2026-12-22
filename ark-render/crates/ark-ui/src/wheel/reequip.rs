//! After an ammo pick: follow the seamless swap to reload, with stock-server fallback. Pure.
//!
//! Vanilla inventory drag-to-weapon hides the weapon while the inventory UI is up, runs
//! `ServerRequestInventoryUseItemWithItem` (which refunds the clip and swaps `WeaponTemplate`),
//! and on inventory close sends `ServerRequestInventoryUseItem` directly while
//! `LocalLastViewingInventoryTime` is fresh so `AShooterWeapon::OnEquip` skips the draw animation
//! (`EquipTime = 0.33 s`) and runs `StartReload`.
//!
//! With OpenARK's server guard (`livemods/src/weapons/live.rs`), `ServerRequestInventoryUseItemWithItem`
//! swaps directly to the new `AShooterWeapon` in the same server tick without ever equipping
//! `WeapFists_C`, so this watcher sees `(weapon_ptr != old_weapon_ptr || ammo_class != old_ammo_class)`
//! with `equipped_item == weapon_item` and finishes directly (`Step::SettleDirect` -> reload).
//! On a stock server without `livemods`, stock `RemoveClipAmmo` unequips to Fists; this watcher
//! falls back to `ServerRequestInventoryUseItem` while keeping `LocalLastViewingInventoryTime`
//! refreshed so `OnEquip` still skips the draw animation.

/// The server's swap or unequip must reach us within this long, or the drop did nothing.
pub const SWAP_TIMEOUT_MS: u64 = 4_000;
/// Alias kept for callers referencing the old name.
pub const UNEQUIP_TIMEOUT_MS: u64 = SWAP_TIMEOUT_MS;
/// Brief grace when `CurrentWeapon` is momentarily null during actor-channel replication under lag.
pub const NULL_WEAPON_GRACE_MS: u64 = 120;
/// The stock-server fallback re-equip must show up within this long.
pub const EQUIP_TIMEOUT_MS: u64 = 4_000;
/// After the weapon is ready, vanilla's fast `OnEquipFinished` (0.33 s) gets this long to start reload.
pub const RELOAD_GRACE_MS: u64 = 500;

/// What the client sees this frame.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Seen {
    /// `AShooterWeapon*` currently held (`CurrentWeapon`), 0 for none.
    pub weapon_ptr: usize,
    /// `WeaponAmmoItemTemplate` (`UClass*`) on the held weapon, 0 for none.
    pub ammo_class: usize,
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
    /// Direct seamless swap landed (no Fists transition): clear the skipped-equip viewmodel dip.
    SettleDirect,
    /// Stock-server fallback: use the weapon item (equip it via `ServerRequestInventoryUseItem`).
    Equip,
    /// Press reload on the weapon in hand.
    Reload,
    /// Finished; the text goes in the log.
    Done(&'static str),
    GiveUp(&'static str),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    AwaitSwap { null_since_ms: Option<u64> },
    AwaitEquip { sent_ms: u64 },
    AwaitReload { equipped_ms: u64, direct: bool },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReEquip {
    pub weapon_item: usize,
    old_weapon_ptr: usize,
    old_ammo_class: usize,
    started_ms: u64,
    phase: Phase,
}

impl ReEquip {
    pub fn new(weapon_item: usize, old_weapon_ptr: usize, old_ammo_class: usize, now_ms: u64) -> Self {
        Self {
            weapon_item,
            old_weapon_ptr,
            old_ammo_class,
            started_ms: now_ms,
            phase: Phase::AwaitSwap { null_since_ms: None },
        }
    }

    pub fn step(&mut self, now_ms: u64, seen: Seen) -> Step {
        let in_hand = seen.equipped_item != 0 && seen.equipped_item == self.weapon_item;
        let swapped_directly = in_hand
            && ((seen.weapon_ptr != 0 && seen.weapon_ptr != self.old_weapon_ptr)
                || (seen.ammo_class != 0 && self.old_ammo_class != 0 && seen.ammo_class != self.old_ammo_class));
        match self.phase {
            Phase::AwaitSwap { .. } if swapped_directly => {
                self.phase = Phase::AwaitReload { equipped_ms: now_ms, direct: true };
                Step::SettleDirect
            }
            Phase::AwaitSwap { .. } if in_hand => {
                self.phase = Phase::AwaitSwap { null_since_ms: None };
                if now_ms.saturating_sub(self.started_ms) >= SWAP_TIMEOUT_MS {
                    Step::GiveUp("the server kept the old ammo (weapon never switched)")
                } else {
                    Step::Wait
                }
            }
            Phase::AwaitSwap { .. } if !seen.in_inventory => Step::GiveUp("the weapon left the inventory"),
            Phase::AwaitSwap { null_since_ms } if seen.weapon_ptr == 0 => {
                let since = null_since_ms.unwrap_or(now_ms);
                if now_ms.saturating_sub(since) < NULL_WEAPON_GRACE_MS {
                    self.phase = Phase::AwaitSwap { null_since_ms: Some(since) };
                    Step::Wait
                } else {
                    self.phase = Phase::AwaitEquip { sent_ms: now_ms };
                    Step::Equip
                }
            }
            Phase::AwaitSwap { .. } => {
                // Stock server unequipped to Fists (or another weapon actor) -> fallback re-equip.
                self.phase = Phase::AwaitEquip { sent_ms: now_ms };
                Step::Equip
            }
            Phase::AwaitEquip { .. } if in_hand => {
                self.phase = Phase::AwaitReload { equipped_ms: now_ms, direct: false };
                Step::SettleDirect
            }
            Phase::AwaitEquip { sent_ms } => {
                if now_ms.saturating_sub(sent_ms) >= EQUIP_TIMEOUT_MS {
                    Step::GiveUp("the weapon did not come back to the hand")
                } else {
                    Step::Wait
                }
            }
            Phase::AwaitReload { .. } if !in_hand => Step::GiveUp("the weapon was put away again"),
            Phase::AwaitReload { direct, .. } if seen.reloading => {
                Step::Done(if direct { "swapped seamlessly, reloading" } else { "back in hand, reloading" })
            }
            Phase::AwaitReload { direct, .. } if seen.clip > 0 => {
                Step::Done(if direct { "swapped seamlessly, loaded" } else { "back in hand, loaded" })
            }
            Phase::AwaitReload { equipped_ms, .. } if now_ms.saturating_sub(equipped_ms) >= RELOAD_GRACE_MS => Step::Reload,
            Phase::AwaitReload { .. } => Step::Wait,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const W: usize = 0x5000;
    const OLD_WEAP: usize = 0xA001;
    const NEW_WEAP: usize = 0xA002;
    const FISTS: usize = 0xF157;
    const STONE: usize = 0x1001;
    const TRANQ: usize = 0x1002;

    fn seen(weapon_ptr: usize, ammo_class: usize, equipped: usize, clip: i32, reloading: bool) -> Seen {
        Seen { weapon_ptr, ammo_class, equipped_item: equipped, in_inventory: true, clip, reloading }
    }

    #[test]
    fn direct_seamless_swap_never_sends_equip_and_finishes_on_reload() {
        let mut r = ReEquip::new(W, OLD_WEAP, STONE, 0);
        // Even if the old weapon was mid-reload before the server answered, we wait for the new weapon.
        assert_eq!(r.step(50, seen(OLD_WEAP, STONE, W, 0, true)), Step::Wait);
        // Server swaps directly to the new weapon actor (zero Fists transition!).
        assert_eq!(r.step(120, seen(NEW_WEAP, TRANQ, W, 0, false)), Step::SettleDirect);
        assert_eq!(r.step(200, seen(NEW_WEAP, TRANQ, W, 0, false)), Step::Wait);
        assert_eq!(r.step(350, seen(NEW_WEAP, TRANQ, W, 0, true)), Step::Done("swapped seamlessly, reloading"));
    }

    #[test]
    fn brief_null_weapon_during_replication_under_lag_still_lands_directly() {
        let mut r = ReEquip::new(W, OLD_WEAP, STONE, 0);
        assert_eq!(r.step(100, seen(0, 0, 0, 0, false)), Step::Wait, "brief null actor channel waits");
        assert_eq!(r.step(140, seen(NEW_WEAP, TRANQ, W, 0, false)), Step::SettleDirect, "new weapon arrived: no extra RPC");
        assert_eq!(r.step(470, seen(NEW_WEAP, TRANQ, W, 0, true)), Step::Done("swapped seamlessly, reloading"));
    }

    #[test]
    fn stock_server_fallback_unequip_then_equip_then_reload_still_works() {
        let mut r = ReEquip::new(W, OLD_WEAP, STONE, 0);
        assert_eq!(r.step(50, seen(OLD_WEAP, STONE, W, 1, false)), Step::Wait, "server has not answered yet");
        assert_eq!(r.step(120, seen(FISTS, 0, 0, 0, false)), Step::Equip, "stock server unequipped to Fists");
        assert_eq!(r.step(130, seen(FISTS, 0, 0, 0, false)), Step::Wait, "equip sent, not twice");
        assert_eq!(r.step(400, seen(NEW_WEAP, TRANQ, W, 0, false)), Step::SettleDirect, "back in hand");
        assert_eq!(r.step(700, seen(NEW_WEAP, TRANQ, W, 0, true)), Step::Done("back in hand, reloading"));
    }

    #[test]
    fn presses_reload_when_the_equip_does_not() {
        let mut r = ReEquip::new(W, OLD_WEAP, STONE, 0);
        assert_eq!(r.step(100, seen(NEW_WEAP, TRANQ, W, 0, false)), Step::SettleDirect);
        assert_eq!(r.step(100 + RELOAD_GRACE_MS - 1, seen(NEW_WEAP, TRANQ, W, 0, false)), Step::Wait);
        assert_eq!(r.step(100 + RELOAD_GRACE_MS, seen(NEW_WEAP, TRANQ, W, 0, false)), Step::Reload);
        // A clip that the server filled meanwhile counts as done.
        let mut r = ReEquip::new(W, OLD_WEAP, STONE, 0);
        r.step(100, seen(NEW_WEAP, TRANQ, W, 0, false));
        assert_eq!(r.step(250, seen(NEW_WEAP, TRANQ, W, 1, false)), Step::Done("swapped seamlessly, loaded"));
    }

    #[test]
    fn gives_up_cleanly() {
        let mut r = ReEquip::new(W, OLD_WEAP, STONE, 0);
        assert!(matches!(r.step(SWAP_TIMEOUT_MS, seen(OLD_WEAP, STONE, W, 1, false)), Step::GiveUp(_)), "drop refused");
        let mut r = ReEquip::new(W, OLD_WEAP, STONE, 0);
        let gone = Seen { in_inventory: false, ..seen(FISTS, 0, 0, 0, false) };
        assert!(matches!(r.step(10, gone), Step::GiveUp(_)), "weapon dropped or traded away");
        let mut r = ReEquip::new(W, OLD_WEAP, STONE, 0);
        r.step(10, seen(FISTS, 0, 0, 0, false));
        assert!(matches!(r.step(10 + EQUIP_TIMEOUT_MS, seen(FISTS, 0, 0, 0, false)), Step::GiveUp(_)));
        let mut r = ReEquip::new(W, OLD_WEAP, STONE, 0);
        r.step(10, seen(NEW_WEAP, TRANQ, W, 0, false));
        assert!(matches!(r.step(30, seen(0xBEEF, 0, 0x6000, 5, false)), Step::GiveUp(_)), "player switched to another weapon");
    }
}

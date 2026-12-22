//! Seamless in-hand ammo switching on the server: pure rules and parity model.
//!
//! Stock `UPrimalItem::Used` -> `RemoveClipAmmo` -> `UnequipWeapon` calls
//! `AShooterCharacter::GiveDefaultWeapon(char, true)` whenever the weapon is currently in hand,
//! which spawns `WeapFists_C` and calls `ForceReplicateNow` (replicating empty fists to the
//! client mid-RPC). When switching ammo from the vanilla inventory menu, the weapon was already
//! unequipped behind the menu so `UnequipWeapon` was a no-op and closing the menu re-equipped the
//! new weapon template directly.
//!
//! Here, when `ServerRequestInventoryUseItemWithItem` drops an ammo item onto the player's
//! currently equipped weapon:
//! 1. We temporarily clear `weapon_item->AssociatedWeapon` before calling stock
//!    `ServerRequestInventoryUseItemWithItem`. Stock still runs every permission check,
//!    `CanUseWithItemSource`, `BPUsedOntoItem`, `RemoveClipAmmo` (refunding the full/partial clip
//!    to the inventory and zeroing `WeaponClipAmmo`), `ItemCustomClass` update, and
//!    `InitializeItem` (computing the new `WeaponTemplate`), without spawning or replicating
//!    `WeapFists_C`.
//! 2. If `WeaponTemplate` actually changed to a valid new weapon class and the item is still in
//!    the inventory and unbroken, we detach `old_weapon->AssociatedPrimalItem` and call stock
//!    `AShooterCharacter::GivePrimalItemWeapon(survivor, weapon_item)` in the same tick. That
//!    spawns the new weapon actor and calls `SetCurrentWeapon`, destroying the old weapon
//!    (clearing any reload timer, scope buff, or attachments) and replicating the new weapon
//!    directly to the client — zero fists, zero lost/duplicated ammo.
//! 3. Otherwise (stock rejected the drop, same ammo, non-ammo item, broken weapon), we restore
//!    `weapon_item->AssociatedWeapon` unchanged.

/// Facts read before calling stock `ServerRequestInventoryUseItemWithItem`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PreSwitch {
    /// Target inventory is the player's own inventory.
    pub own_inventory: bool,
    /// `CurrentWeapon` is non-null and its `AssociatedPrimalItem` is the target weapon item.
    pub weapon_is_equipped: bool,
    /// Source item declares an ammo weapon template (`AmmoSupportDragOntoWeaponItemWeaponTemplate(s)`).
    pub source_is_ammo: bool,
    /// Target weapon item's `WeaponTemplate` before the stock call.
    pub old_template: usize,
    /// We located `weapon_item->AssociatedWeapon` and verified it equals `weak_of(CurrentWeapon)`.
    pub assoc_slot_verified: bool,
}

/// Facts read immediately after stock `ServerRequestInventoryUseItemWithItem` returns.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PostSwitch {
    pub old_template: usize,
    pub new_template: usize,
    /// `CurrentWeapon` is still the old weapon actor we guarded.
    pub current_weapon_unchanged: bool,
    /// Target weapon item is still in the player's inventory.
    pub weapon_still_in_inventory: bool,
    /// Target weapon item is not broken (durability > 0 or no durability).
    pub weapon_usable: bool,
}

/// What the wrapper does right after stock `ServerRequestInventoryUseItemWithItem` returns.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PostAction {
    /// Call `AShooterCharacter::GivePrimalItemWeapon(survivor, weapon_item)` directly in this tick.
    SwapDirect,
    /// Stock did not change the weapon template (or item is gone/broken): restore `AssociatedWeapon`.
    RestoreAssoc,
}

/// True iff this RPC is dropping an ammo item onto the player's currently equipped weapon and we
/// safely verified the `AssociatedWeapon` weak-pointer slot to suppress the transient fists unequip.
pub fn should_guard_equip(p: PreSwitch) -> bool {
    p.own_inventory && p.weapon_is_equipped && p.source_is_ammo && p.old_template != 0 && p.assoc_slot_verified
}

/// Decides whether to swap the weapon actor directly in this tick or restore the saved weak ptr.
pub fn decide_post_switch(p: PostSwitch) -> PostAction {
    if p.new_template != 0
        && p.new_template != p.old_template
        && p.current_weapon_unchanged
        && p.weapon_still_in_inventory
        && p.weapon_usable
    {
        PostAction::SwapDirect
    } else {
        PostAction::RestoreAssoc
    }
}

/// Checks whether a weapon item has usable durability (`!uses_durability || durability > 0.0`).
pub fn item_is_usable(uses_durability: bool, durability: f32) -> bool {
    !uses_durability || (durability.is_finite() && durability > 0.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    const WEAP_STONE: usize = 0x1001;
    const WEAP_TRANQ: usize = 0x1002;

    fn valid_pre() -> PreSwitch {
        PreSwitch {
            own_inventory: true,
            weapon_is_equipped: true,
            source_is_ammo: true,
            old_template: WEAP_STONE,
            assoc_slot_verified: true,
        }
    }

    #[test]
    fn guards_only_equipped_ammo_swaps_in_own_inventory() {
        assert!(should_guard_equip(valid_pre()));
        assert!(!should_guard_equip(PreSwitch { own_inventory: false, ..valid_pre() }), "remote container");
        assert!(!should_guard_equip(PreSwitch { weapon_is_equipped: false, ..valid_pre() }), "unequipped weapon in bag");
        assert!(!should_guard_equip(PreSwitch { source_is_ammo: false, ..valid_pre() }), "skin, dye or scope");
        assert!(!should_guard_equip(PreSwitch { old_template: 0, ..valid_pre() }), "non-weapon item");
        assert!(!should_guard_equip(PreSwitch { assoc_slot_verified: false, ..valid_pre() }), "unverified slot");
    }

    #[test]
    fn swaps_directly_only_when_template_actually_changed_and_item_is_usable() {
        let ok = PostSwitch {
            old_template: WEAP_STONE,
            new_template: WEAP_TRANQ,
            current_weapon_unchanged: true,
            weapon_still_in_inventory: true,
            weapon_usable: true,
        };
        assert_eq!(decide_post_switch(ok), PostAction::SwapDirect);
        assert_eq!(decide_post_switch(PostSwitch { new_template: WEAP_STONE, ..ok }), PostAction::RestoreAssoc, "same ammo / rejected");
        assert_eq!(decide_post_switch(PostSwitch { new_template: 0, ..ok }), PostAction::RestoreAssoc, "cleared template");
        assert_eq!(decide_post_switch(PostSwitch { current_weapon_unchanged: false, ..ok }), PostAction::RestoreAssoc, "weapon changed elsewhere");
        assert_eq!(decide_post_switch(PostSwitch { weapon_still_in_inventory: false, ..ok }), PostAction::RestoreAssoc, "dropped/removed");
        assert_eq!(decide_post_switch(PostSwitch { weapon_usable: false, ..ok }), PostAction::RestoreAssoc, "broken weapon");
    }

    #[test]
    fn durability_gate_matches_stock_is_broken() {
        assert!(item_is_usable(false, 0.0));
        assert!(item_is_usable(true, 100.0));
        assert!(item_is_usable(true, 0.01));
        assert!(!item_is_usable(true, 0.0));
        assert!(!item_is_usable(true, -1.0));
        assert!(!item_is_usable(true, f32::NAN));
    }
}

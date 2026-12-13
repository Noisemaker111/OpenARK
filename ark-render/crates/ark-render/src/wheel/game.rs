//! The game calls behind the wheels. Every order goes through the same client function ARK's own
//! whistle keys and radial use, which sends ARK's server RPC; the server checks it as usual.
//!
//! `AShooterPlayerController::TriggerPlayerAction(int)` (pdbscan disasm, 2026-12-13): 1 Follow all
//! (`ServerCallFollow`), 2 follow the dino you look at (`TryCallFollowOne`), 3 Stay all, 4 stay one,
//! 5 Aggressive, 6 Neutral, 7 Passive, 8 Passive flee, 9 attack the target you look at
//! (`TryCallAttackTarget`), 10 flyer land. "Move here" is `APrimalCharacter::TryCallMoveTo`
//! (ARK binds it to the gamepad d-pad): it traces the crosshair and calls `ServerCallMoveTo`.
//! Ammo switches with the ammo item's `UPrimalItem::LocalUseItemOntoItem(pc, weaponItem)`, the
//! call ARK's inventory makes when you drop ammo on a weapon
//! (`ServerRequestInventoryUseItemWithItem`).

use core::ffi::c_void;
use std::sync::OnceLock;

use game_toolkit::call::GameFn;
use game_toolkit::ptr::GamePtr;

use super::ammo::StackFacts;
use crate::game::field::{
    AShooterCharacter_CurrentWeapon, AShooterCharacter_MyInventoryComponent, AShooterWeapon_AssociatedPrimalItem,
    AShooterWeapon_WeaponAmmoItemTemplate, UObjectBase_Class, UPrimalInventoryComponent_InventoryItems,
    UPrimalItem_AmmoSupportDragOntoWeaponItemWeaponTemplate, UPrimalItem_AmmoSupportDragOntoWeaponItemWeaponTemplates,
    UPrimalItem_DescriptiveNameBase, UPrimalItem_ItemIcon, UPrimalItem_ItemQuantity, UPrimalItem_SupportDragOntoItemClasses,
    UPrimalItem_bIsEngram, UPrimalItem_bIsEngram_MASK, UTexture_Resource,
};
use crate::game::slot::UPrimalItem_LocalUseItemOntoItem;
use crate::ue::{FString, read_fstring, sym};

const SYM_TRIGGER_ACTION: &str = "?TriggerPlayerAction@AShooterPlayerController@@QEAAXH@Z";
const SYM_TRY_MOVE_TO: &str = "?TryCallMoveTo@APrimalCharacter@@QEAAXXZ";
const SYM_GET_PLAYER_CHAR: &str = "?GetPlayerCharacter@AShooterPlayerController@@QEBAPEAVAShooterCharacter@@XZ";

type TriggerActionFn = unsafe extern "system" fn(*mut c_void, i32);
type TryMoveToFn = unsafe extern "system" fn(*mut c_void);
type GetPlayerCharFn = unsafe extern "system" fn(*mut c_void) -> *mut c_void;
type UseOntoFn = unsafe extern "system" fn(*mut c_void, *mut c_void, *mut c_void);

/// Biggest inventory we walk (ARK's cap is 300 slots plus engrams).
const MAX_ITEMS: i32 = 2048;
const MAX_DRAG_CLASSES: i32 = 64;

/// One middle-wheel choice.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Order {
    Ping,
    MoveTo,
    Attack,
    FollowAll,
    StayAll,
    Aggressive,
    Neutral,
    Passive,
}

impl Order {
    /// Clockwise from the top.
    pub const WHEEL: [Order; 8] = [
        Order::Ping,
        Order::MoveTo,
        Order::Attack,
        Order::FollowAll,
        Order::StayAll,
        Order::Aggressive,
        Order::Neutral,
        Order::Passive,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Order::Ping => "Ping",
            Order::MoveTo => "Move Here",
            Order::Attack => "Attack Target",
            Order::FollowAll => "Follow Me",
            Order::StayAll => "Stay",
            Order::Aggressive => "Aggressive",
            Order::Neutral => "Neutral",
            Order::Passive => "Passive",
        }
    }

    pub fn hint(self) -> &'static str {
        match self {
            Order::Ping => "mark the spot",
            Order::MoveTo | Order::Attack => "looked-at dino",
            _ => "whistle",
        }
    }

    /// `TriggerPlayerAction` index, for the orders ARK's whistle radial already has.
    pub fn player_action(self) -> Option<i32> {
        match self {
            Order::FollowAll => Some(1),
            Order::StayAll => Some(3),
            Order::Aggressive => Some(5),
            Order::Neutral => Some(6),
            Order::Passive => Some(7),
            Order::Attack => Some(9),
            Order::Ping | Order::MoveTo => None,
        }
    }
}

struct Fns {
    trigger_action: TriggerActionFn,
    try_move_to: TryMoveToFn,
    get_player_char: GetPlayerCharFn,
}

fn fns() -> Option<&'static Fns> {
    static F: OnceLock<Option<Fns>> = OnceLock::new();
    F.get_or_init(|| {
        Some(Fns {
            trigger_action: GameFn::<TriggerActionFn>::from_addr(sym(SYM_TRIGGER_ACTION)?)?.as_fn(),
            try_move_to: GameFn::<TryMoveToFn>::from_addr(sym(SYM_TRY_MOVE_TO)?)?.as_fn(),
            get_player_char: GameFn::<GetPlayerCharFn>::from_addr(sym(SYM_GET_PLAYER_CHAR)?)?.as_fn(),
        })
    })
    .as_ref()
}

/// Resolves the calls once at activation; false (and a log line) when a symbol is missing.
pub fn resolve() -> bool {
    let ok = fns().is_some();
    if !ok {
        let missing: Vec<&str> = [SYM_TRIGGER_ACTION, SYM_TRY_MOVE_TO, SYM_GET_PLAYER_CHAR]
            .into_iter()
            .filter(|n| sym(n).is_none())
            .collect();
        crate::log(&format!("wheel: not resolved {missing:?} (stale ark_symbols.bin?); wheels stay off"));
    }
    ok
}

fn obj(addr: usize) -> Option<GamePtr<u8>> {
    GamePtr::<u8>::new(addr)
}

fn player_character(pc: *mut c_void) -> Option<GamePtr<u8>> {
    let f = fns()?;
    let pc = GamePtr::<c_void>::from_ptr(pc)?;
    obj(unsafe { (f.get_player_char)(pc.as_mut_ptr()) } as usize)
}

/// Runs one dino order on the game thread. Returns false when there is no player character.
pub fn run_order(pc: *mut c_void, order: Order) -> bool {
    let (Some(f), Some(pcp)) = (fns(), GamePtr::<c_void>::from_ptr(pc)) else {
        return false;
    };
    if let Some(index) = order.player_action() {
        unsafe { (f.trigger_action)(pcp.as_mut_ptr(), index) };
        return true;
    }
    if order == Order::MoveTo {
        let Some(ch) = player_character(pc) else {
            return false;
        };
        unsafe { (f.try_move_to)(ch.as_mut_ptr().cast()) };
        return true;
    }
    false
}

fn read_tarray(base: GamePtr<u8>, off: usize, max: i32) -> Option<(usize, i32)> {
    let data: usize = base.read_at(off)?;
    let num: i32 = base.read_at(off + 8)?;
    (num > 0 && num <= max && obj(data).is_some()).then_some((data, num))
}

fn class_of(o: GamePtr<u8>) -> usize {
    o.read_at::<usize>(UObjectBase_Class).unwrap_or(0)
}

fn icon_resource(item: GamePtr<u8>) -> usize {
    item.read_at::<usize>(UPrimalItem_ItemIcon)
        .and_then(obj)
        .and_then(|tex| tex.read_at::<usize>(UTexture_Resource))
        .filter(|r| obj(*r).is_some())
        .unwrap_or(0)
}

fn drops_onto(item: GamePtr<u8>, weapon_item_class: usize) -> bool {
    let Some((data, num)) = read_tarray(item, UPrimalItem_SupportDragOntoItemClasses, MAX_DRAG_CLASSES) else {
        return false;
    };
    (0..num as usize).any(|i| obj(data + i * 8).and_then(|p| p.read_at::<usize>(0)) == Some(weapon_item_class))
}

fn names_ammo_weapon(item: GamePtr<u8>) -> bool {
    item.read_at::<usize>(UPrimalItem_AmmoSupportDragOntoWeaponItemWeaponTemplate).is_some_and(|c| c != 0)
        || read_tarray(item, UPrimalItem_AmmoSupportDragOntoWeaponItemWeaponTemplates, MAX_DRAG_CLASSES).is_some()
}

/// The equipped weapon and what the ammo wheel needs about it.
pub struct WeaponAmmo {
    pub weapon_item: usize,
    pub loaded_class: usize,
    pub stacks: Vec<StackFacts>,
}

/// Reads the equipped weapon and every inventory stack (game thread). None when nothing with
/// ammo is in hand.
pub fn scan_ammo(pc: *mut c_void) -> Option<WeaponAmmo> {
    let ch = player_character(pc)?;
    let weapon = obj(ch.read_at::<usize>(AShooterCharacter_CurrentWeapon)?)?;
    let weapon_item = obj(weapon.read_at::<usize>(AShooterWeapon_AssociatedPrimalItem)?)?;
    let weapon_item_class = class_of(weapon_item);
    let loaded_class = weapon.read_at::<usize>(AShooterWeapon_WeaponAmmoItemTemplate).unwrap_or(0);
    if weapon_item_class == 0 || loaded_class == 0 {
        return None;
    }
    let inv = obj(ch.read_at::<usize>(AShooterCharacter_MyInventoryComponent)?)?;
    let (data, num) = read_tarray(inv, UPrimalInventoryComponent_InventoryItems, MAX_ITEMS)?;
    let mut stacks = Vec::new();
    for i in 0..num as usize {
        let Some(item) = obj(data + i * 8).and_then(|p| p.read_at::<usize>(0)).and_then(obj) else {
            continue;
        };
        if item.addr() == weapon_item.addr()
            || item.read_at::<u32>(UPrimalItem_bIsEngram).is_none_or(|b| b & UPrimalItem_bIsEngram_MASK != 0)
        {
            continue;
        }
        let class = class_of(item);
        let drops = drops_onto(item, weapon_item_class);
        if class != loaded_class && !drops {
            continue;
        }
        stacks.push(StackFacts {
            item: item.addr(),
            class,
            name: GamePtr::<FString>::new(item.addr() + UPrimalItem_DescriptiveNameBase)
                .map(|p| read_fstring(p.as_ptr()))
                .unwrap_or_default(),
            quantity: item.read_at::<i32>(UPrimalItem_ItemQuantity).unwrap_or(0),
            icon_res: icon_resource(item),
            drops_onto_weapon: drops,
            has_ammo_weapon: names_ammo_weapon(item),
        });
    }
    Some(WeaponAmmo { weapon_item: weapon_item.addr(), loaded_class, stacks })
}

/// Loads `ammo_item` into `weapon_item` the way dropping it on the weapon in the inventory does.
/// Both pointers come from this frame's scan; they are re-checked to still be in the inventory.
pub fn switch_ammo(pc: *mut c_void, ammo_item: usize, weapon_item: usize) -> bool {
    let Some(now) = scan_ammo(pc) else {
        return false;
    };
    if now.weapon_item != weapon_item || !now.stacks.iter().any(|s| s.item == ammo_item) {
        return false;
    }
    let (Some(pcp), Some(ammo), Some(weapon)) = (GamePtr::<c_void>::from_ptr(pc), obj(ammo_item), obj(weapon_item)) else {
        return false;
    };
    let Some(use_onto) = ammo
        .vcall::<usize>(UPrimalItem_LocalUseItemOntoItem * 8)
        .and_then(GameFn::<UseOntoFn>::from_addr)
        .map(GameFn::as_fn)
    else {
        return false;
    };
    unsafe { use_onto(ammo.as_mut_ptr().cast(), pcp.as_mut_ptr(), weapon.as_mut_ptr().cast()) };
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wheel_orders_map_to_arks_whistle_actions() {
        assert_eq!(Order::WHEEL.len(), 8);
        assert_eq!(Order::WHEEL[0], Order::Ping, "ping sits at the top");
        let indices: Vec<Option<i32>> = Order::WHEEL.iter().map(|o| o.player_action()).collect();
        assert_eq!(indices, vec![None, None, Some(9), Some(1), Some(3), Some(5), Some(6), Some(7)]);
        for o in Order::WHEEL {
            assert!(!o.label().is_empty() && !o.hint().is_empty());
        }
    }
}

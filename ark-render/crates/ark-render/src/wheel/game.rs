//! The game calls behind the wheels. Every order goes through the same client function ARK's own
//! keys and radials use, which sends ARK's server RPC; the server checks it as usual.
//!
//! `AShooterPlayerController::TriggerPlayerAction(int)` (pdbscan disasm, 2026-12-13): 1 Follow all
//! (`ServerCallFollow`), 2 follow the dino you look at (`TryCallFollowOne`), 3 Stay all, 4 stay one,
//! 5 Aggressive, 6 Neutral, 7 Passive, 8 Passive flee, 9 attack the target you look at
//! (`TryCallAttackTarget`), 10 flyer land. "Move here" is `APrimalCharacter::TryCallMoveTo`
//! (ARK binds it to the gamepad d-pad): it traces the crosshair and calls `ServerCallMoveTo`.
//! The player side calls the controller's own key handlers (`ToggleMap`, `ToggleWeaponAccessory`,
//! `ToggleDinoNameTags`). Ammo switches with the ammo item's `UPrimalItem::LocalUseItemOntoItem(pc,
//! weaponItem)`, the call ARK's inventory makes when you drop ammo on a weapon
//! (`ServerRequestInventoryUseItemWithItem`); `reequip.rs` has what follows. The tame wheel's
//! calls are described in `tame.rs`.

use core::ffi::c_void;
use std::sync::OnceLock;

use game_toolkit::call::GameFn;
use game_toolkit::ptr::GamePtr;

use super::ammo::{LoadedAmmo, StackFacts};
use super::reequip::Seen;
use super::tame::Command;
use crate::game::field::{
    AActor_TargetingTeam, APrimalCharacter_DescriptiveName, APrimalDinoCharacter_TamedName, AShooterCharacter_CurrentWeapon,
    AShooterCharacter_LocalLastViewingInventoryTime, AShooterCharacter_MyInventoryComponent,
    AShooterPlayerController_ViewingWheelCategory, AShooterWeapon_AssociatedPrimalItem, AShooterWeapon_CurrentAmmoInClip,
    AShooterWeapon_CurrentState, AShooterWeapon_LocalInventoryViewingSkippedEquipAnimTime,
    AShooterWeapon_WeaponAmmoItemTemplate, AShooterWeapon_bPendingReload, AShooterWeapon_bPendingReload_MASK,
    FMultiUseEntry_DefaultEntryActivationTimer, FMultiUseEntry_ForComponent, FMultiUseEntry_Priority, FMultiUseEntry_UseIndex,
    FMultiUseEntry_UseString, FMultiUseEntry_WheelCategory, FMultiUseEntry_bClientSideOnly,
    FMultiUseEntry_bClientSideOnly_MASK, FMultiUseEntry_bDisableUse, FMultiUseEntry_bDisableUse_MASK,
    FMultiUseEntry_bHideFromUI, FMultiUseEntry_bHideFromUI_MASK, UClass_ClassDefaultObject, UObjectBase_Class,
    UPrimalInventoryComponent_InventoryItems, UPrimalItem_AmmoSupportDragOntoWeaponItemWeaponTemplate,
    UPrimalItem_AmmoSupportDragOntoWeaponItemWeaponTemplates, UPrimalItem_DescriptiveNameBase, UPrimalItem_ItemID,
    UPrimalItem_ItemIcon, UPrimalItem_ItemQuantity, UPrimalItem_SupportDragOntoItemClass,
    UPrimalItem_SupportDragOntoItemClasses, UPrimalItem_bIsEngram, UPrimalItem_bIsEngram_MASK,
    UPrimalItem_bSupportDragOntoOtherItem, UPrimalItem_bSupportDragOntoOtherItem_MASK, UTexture_Resource, UWorld_TimeSeconds,
};
use crate::game::size::FMultiUseEntry as MULTI_USE_ENTRY_SIZE;
use crate::game::slot::{
    AActor_GetMultiUseEntries, AShooterWeapon_StartReload, APlayerController_GetAimedUseActor,
    APlayerController_GetCurrentMultiUseWheelCategory, UPrimalItem_LocalUse, UPrimalItem_LocalUseItemOntoItem,
};
use crate::ue::{FString, TArray, read_fstring, sym};

const SYM_TRIGGER_ACTION: &str = "?TriggerPlayerAction@AShooterPlayerController@@QEAAXH@Z";
const SYM_TRY_MOVE_TO: &str = "?TryCallMoveTo@APrimalCharacter@@QEAAXXZ";
const SYM_GET_PLAYER_CHAR: &str = "?GetPlayerCharacter@AShooterPlayerController@@QEBAPEAVAShooterCharacter@@XZ";
const SYM_TOGGLE_MAP: &str = "?ToggleMap@AShooterPlayerController@@QEAAXXZ";
const SYM_TOGGLE_ACCESSORY: &str = "?ToggleWeaponAccessory@AShooterPlayerController@@QEAAXXZ";
const SYM_TOGGLE_NAME_TAGS: &str = "?ToggleDinoNameTags@AShooterPlayerController@@QEAAXXZ";
const SYM_SERVER_MULTI_USE: &str = "?ServerMultiUse@AShooterPlayerController@@QEAAXPEAVUObject@@H@Z";
const SYM_CLIENT_DO_MULTI_USE: &str = "?ClientDoMultiUse@AShooterPlayerController@@QEAAXPEAVUObject@@H@Z";
const SYM_DINO_STATIC_CLASS: &str = "?StaticClass@APrimalDinoCharacter@@SAPEAVUClass@@XZ";
const SYM_IS_A: &str = "?IsA@UObjectBaseUtility@@QEBA_NPEBVUClass@@@Z";
const SYM_DINO_ENTRY_ICON: &str = "?GetDinoEntryIcon@APrimalDinoCharacter@@QEAAPEAVUTexture@@XZ";
const SYM_FMEMORY_FREE: &str = "?Free@FMemory@@SAXPEAX@Z";
const SYM_GET_WORLD: &str = "?GetWorld@AActor@@UEBAPEAVUWorld@@XZ";
const SYM_SERVER_USE_ITEM: &str =
    "?ServerRequestInventoryUseItem@AShooterPlayerController@@QEAAXPEAVUPrimalInventoryComponent@@UFItemNetID@@@Z";

type TriggerActionFn = unsafe extern "system" fn(*mut c_void, i32);
type ObjFn = unsafe extern "system" fn(*mut c_void);
type UseOntoFn = unsafe extern "system" fn(*mut c_void, *mut c_void, *mut c_void);
type LocalUseFn = unsafe extern "system" fn(*mut c_void, *mut c_void);
type ServerUseItemFn = unsafe extern "system" fn(*mut c_void, *mut c_void, u64);
type GetWorldFn = unsafe extern "system" fn(*const c_void) -> *mut c_void;
type StartReloadFn = unsafe extern "system" fn(*mut c_void, bool);
type MultiUseFn = unsafe extern "system" fn(*mut c_void, *mut c_void, i32);
type StaticClassFn = unsafe extern "system" fn() -> *mut c_void;
type IsAFn = unsafe extern "system" fn(*const c_void, *const c_void) -> bool;
type GetEntriesFn = unsafe extern "system" fn(*mut c_void, *mut c_void, *mut TArray<u8>);
type AimedUseActorFn = unsafe extern "system" fn(*mut c_void, *mut *mut c_void, *mut i32, bool, bool) -> *mut c_void;
type CategoryFn = unsafe extern "system" fn(*mut c_void) -> i32;
type DinoEntryIconFn = unsafe extern "system" fn(*mut c_void) -> *mut c_void;
type FreeFn = unsafe extern "system" fn(*mut c_void);

/// Tames belong to a tribe or player id; wild dinos sit below this team.
const WILD_TEAM_MAX: i32 = 50_000;
/// `EWeaponState::Reloading` (`AShooterWeapon::CurrentState`).
const WEAPON_STATE_RELOADING: i32 = 2;
/// Most stock commands read from one dino.
const MAX_COMMANDS: i32 = 128;

pub use ::ark_ui::wheel::order::Order;

struct Fns {
    trigger_action: TriggerActionFn,
    try_move_to: ObjFn,
    toggle_map: ObjFn,
    toggle_accessory: ObjFn,
    toggle_name_tags: ObjFn,
    server_multi_use: MultiUseFn,
    client_do_multi_use: MultiUseFn,
    dino_class: StaticClassFn,
    is_a: IsAFn,
    free: FreeFn,
    dino_entry_icon: Option<DinoEntryIconFn>,
    get_world: Option<GetWorldFn>,
    server_use_item: Option<ServerUseItemFn>,
}

fn f<F: Copy>(name: &str) -> Option<F> {
    GameFn::<F>::from_addr(sym(name)?).map(GameFn::as_fn)
}

fn fns() -> Option<&'static Fns> {
    static F: OnceLock<Option<Fns>> = OnceLock::new();
    F.get_or_init(|| {
        Some(Fns {
            trigger_action: f(SYM_TRIGGER_ACTION)?,
            try_move_to: f(SYM_TRY_MOVE_TO)?,
            toggle_map: f(SYM_TOGGLE_MAP)?,
            toggle_accessory: f(SYM_TOGGLE_ACCESSORY)?,
            toggle_name_tags: f(SYM_TOGGLE_NAME_TAGS)?,
            server_multi_use: f(SYM_SERVER_MULTI_USE)?,
            client_do_multi_use: f(SYM_CLIENT_DO_MULTI_USE)?,
            dino_class: f(SYM_DINO_STATIC_CLASS)?,
            is_a: f(SYM_IS_A)?,
            free: f(SYM_FMEMORY_FREE)?,
            dino_entry_icon: f(SYM_DINO_ENTRY_ICON),
            get_world: f(SYM_GET_WORLD),
            server_use_item: f(SYM_SERVER_USE_ITEM),
        })
    })
    .as_ref()
}

const REQUIRED: [&str; 12] = [
    SYM_TRIGGER_ACTION,
    SYM_TRY_MOVE_TO,
    SYM_GET_PLAYER_CHAR,
    SYM_TOGGLE_MAP,
    SYM_TOGGLE_ACCESSORY,
    SYM_TOGGLE_NAME_TAGS,
    SYM_SERVER_MULTI_USE,
    SYM_CLIENT_DO_MULTI_USE,
    SYM_DINO_STATIC_CLASS,
    SYM_IS_A,
    SYM_FMEMORY_FREE,
    SYM_DINO_ENTRY_ICON,
];

/// Resolves the calls once at activation; false (and a log line) when a symbol is missing.
pub fn resolve() -> bool {
    let ok = fns().is_some();
    if !ok {
        let missing: Vec<&str> = REQUIRED.into_iter().filter(|n| sym(n).is_none()).collect();
        crate::log(&format!("wheel: not resolved {missing:?} (stale ark_symbols.bin?); wheels stay off"));
    }
    ok
}

pub(crate) fn obj(addr: usize) -> Option<GamePtr<u8>> {
    GamePtr::<u8>::new(addr)
}

/// The survivor (Block 1 handle via `ue::player_character`, never the dino
/// pawn) as a typed pointer for this module's field reads.
pub(crate) fn player_character(pc: *mut c_void) -> Option<GamePtr<u8>> {
    let survivor = crate::ue::player_character(pc)?;
    obj(survivor.ptr() as usize)
}

/// Runs one wheel order on the game thread. Returns false when there is no player character.
pub fn run_order(pc: *mut c_void, order: Order) -> bool {
    let (Some(f), Some(pcp)) = (fns(), GamePtr::<c_void>::from_ptr(pc)) else {
        return false;
    };
    let pc = pcp.as_mut_ptr();
    if let Some(index) = order.player_action() {
        unsafe { (f.trigger_action)(pc, index) };
        return true;
    }
    match order {
        Order::MoveTo => {
            let Some(ch) = player_character(pc) else {
                return false;
            };
            unsafe { (f.try_move_to)(ch.as_mut_ptr().cast()) };
        }
        Order::Map => unsafe { (f.toggle_map)(pc) },
        Order::WeaponLight => unsafe { (f.toggle_accessory)(pc) },
        Order::NameTags => unsafe { (f.toggle_name_tags)(pc) },
        _ => return false,
    }
    true
}

/// Biggest inventory we walk (ARK's cap is 300 slots plus engrams).
const MAX_ITEMS: i32 = 2048;
const MAX_DRAG_CLASSES: i32 = 64;

pub(crate) fn read_tarray(base: GamePtr<u8>, off: usize, max: i32) -> Option<(usize, i32)> {
    let data: usize = base.read_at(off)?;
    let num: i32 = base.read_at(off + 8)?;
    (num > 0 && num <= max && obj(data).is_some()).then_some((data, num))
}

pub(crate) fn class_of(o: GamePtr<u8>) -> usize {
    o.read_at::<usize>(UObjectBase_Class).unwrap_or(0)
}

fn icon_resource(item: GamePtr<u8>) -> usize {
    item.read_at::<usize>(UPrimalItem_ItemIcon)
        .and_then(obj)
        .and_then(|tex| tex.read_at::<usize>(UTexture_Resource))
        .filter(|r| obj(*r).is_some())
        .unwrap_or(0)
}

fn class_matches(weapon_item: GamePtr<u8>, weapon_item_class: usize, target_class: usize) -> bool {
    if target_class == 0 {
        return false;
    }
    if target_class == weapon_item_class {
        return true;
    }
    let Some(target) = obj(target_class) else {
        return false;
    };
    fns().is_some_and(|f| unsafe { (f.is_a)(weapon_item.as_ptr().cast(), target.as_ptr().cast()) })
}

/// Mirrors stock `UPrimalItem::CanUseWithItemSource`: requires `bSupportDragOntoOtherItem`, then
/// checks both the singular `SupportDragOntoItemClass` (used by some modded ammo) and the array
/// `SupportDragOntoItemClasses` via `IsA` so subclasses and remapped items match cleanly.
fn drops_onto(item: GamePtr<u8>, weapon_item: GamePtr<u8>, weapon_item_class: usize) -> bool {
    if item
        .read_at::<u32>(UPrimalItem_bSupportDragOntoOtherItem)
        .is_some_and(|b| b & UPrimalItem_bSupportDragOntoOtherItem_MASK == 0)
    {
        return false;
    }
    if item
        .read_at::<usize>(UPrimalItem_SupportDragOntoItemClass)
        .is_some_and(|c| class_matches(weapon_item, weapon_item_class, c))
    {
        return true;
    }
    let Some((data, num)) = read_tarray(item, UPrimalItem_SupportDragOntoItemClasses, MAX_DRAG_CLASSES) else {
        return false;
    };
    (0..num as usize).any(|i| {
        obj(data + i * 8)
            .and_then(|p| p.read_at::<usize>(0))
            .is_some_and(|c| class_matches(weapon_item, weapon_item_class, c))
    })
}

fn names_ammo_weapon(item: GamePtr<u8>) -> bool {
    item.read_at::<usize>(UPrimalItem_AmmoSupportDragOntoWeaponItemWeaponTemplate).is_some_and(|c| c != 0)
        || read_tarray(item, UPrimalItem_AmmoSupportDragOntoWeaponItemWeaponTemplates, MAX_DRAG_CLASSES).is_some()
}

/// The equipped weapon and what the ammo wheel needs about it.
pub struct WeaponAmmo {
    pub weapon_ptr: usize,
    pub weapon_item: usize,
    pub loaded: LoadedAmmo,
    pub stacks: Vec<StackFacts>,
}

/// The loaded ammo type from its class default object (name and icon), stack or no stack.
fn loaded_ammo(class: usize) -> LoadedAmmo {
    let cdo = obj(class).and_then(|c| c.read_at::<usize>(UClass_ClassDefaultObject)).and_then(obj);
    LoadedAmmo { class, name: cdo.map(|c| item_name(c.addr())).unwrap_or_default(), icon_res: cdo.map_or(0, icon_resource) }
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
        let drops = drops_onto(item, weapon_item, weapon_item_class);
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
    Some(WeaponAmmo { weapon_ptr: weapon.addr(), weapon_item: weapon_item.addr(), loaded: loaded_ammo(loaded_class), stacks })
}

/// Keeps `AShooterCharacter::LocalLastViewingInventoryTime` at `UWorld::TimeSeconds` while an
/// ammo switch is in flight so stock `AShooterWeapon::OnEquip` takes the same fast, no-draw-anim
/// path (`TimeSince(LocalLastViewingInventoryTime) <= 1.0`, `EquipTime = 0.33s` -> `StartReload`)
/// that closing the vanilla inventory menu uses.
pub fn refresh_seamless_equip_window(pc: *mut c_void) -> bool {
    let (Some(f), Some(ch)) = (fns(), player_character(pc)) else {
        return false;
    };
    let Some(get_world) = f.get_world else {
        return false;
    };
    let Some(world) = obj(unsafe { get_world(pc) } as usize) else {
        return false;
    };
    let Some(now) = world.read_at::<f64>(UWorld_TimeSeconds) else {
        return false;
    };
    ch.write_at(AShooterCharacter_LocalLastViewingInventoryTime, now);
    true
}

/// Clears `AShooterWeapon::LocalInventoryViewingSkippedEquipAnimTime` on the newly equipped weapon
/// so first-person viewmodel offset does not dip after the seamless ammo swap.
pub fn clear_equip_dip(pc: *mut c_void) {
    if let Some(weapon) = player_character(pc)
        .and_then(|ch| ch.read_at::<usize>(AShooterCharacter_CurrentWeapon))
        .and_then(obj)
    {
        weapon.write_at(AShooterWeapon_LocalInventoryViewingSkippedEquipAnimTime, -1000.0_f64);
    }
}

/// Loads `ammo_item` into `weapon_item` the way dropping it on the weapon in the inventory does.
/// Both pointers come from this frame's scan; they are re-checked to still be in the inventory.
/// Returns `(weapon_ptr, loaded_ammo_class)` of the weapon before the swap when sent.
pub fn switch_ammo(pc: *mut c_void, ammo_item: usize, weapon_item: usize) -> Option<(usize, usize)> {
    let now = scan_ammo(pc)?;
    if now.weapon_item != weapon_item || !now.stacks.iter().any(|s| s.item == ammo_item) {
        return None;
    }
    let (Some(pcp), Some(ammo), Some(weapon)) = (GamePtr::<c_void>::from_ptr(pc), obj(ammo_item), obj(weapon_item)) else {
        return None;
    };
    let Some(use_onto) = ammo
        .vcall::<usize>(UPrimalItem_LocalUseItemOntoItem * 8)
        .and_then(GameFn::<UseOntoFn>::from_addr)
        .map(GameFn::as_fn)
    else {
        return None;
    };
    refresh_seamless_equip_window(pc);
    unsafe { use_onto(ammo.as_mut_ptr().cast(), pcp.as_mut_ptr(), weapon.as_mut_ptr().cast()) };
    Some((now.weapon_ptr, now.loaded.class))
}

/// What the re-equip watcher needs this frame about `weapon_item`.
pub fn weapon_seen(pc: *mut c_void, weapon_item: usize) -> Seen {
    let Some(ch) = player_character(pc) else {
        return Seen::default();
    };
    let weapon = ch.read_at::<usize>(AShooterCharacter_CurrentWeapon).and_then(obj);
    let weapon_ptr = weapon.map_or(0, |w| w.addr());
    let ammo_class = weapon.and_then(|w| w.read_at::<usize>(AShooterWeapon_WeaponAmmoItemTemplate)).unwrap_or(0);
    let equipped_item = weapon.and_then(|w| w.read_at::<usize>(AShooterWeapon_AssociatedPrimalItem)).unwrap_or(0);
    let clip = weapon.and_then(|w| w.read_at::<i32>(AShooterWeapon_CurrentAmmoInClip)).unwrap_or(0);
    let reloading = weapon.is_some_and(|w| {
        w.read_at::<i32>(AShooterWeapon_CurrentState) == Some(WEAPON_STATE_RELOADING)
            || w.read_at::<u32>(AShooterWeapon_bPendingReload).is_some_and(|b| b & AShooterWeapon_bPendingReload_MASK != 0)
    });
    let in_inventory = inventory_items(ch).is_some_and(|items| items.contains(&weapon_item));
    Seen { weapon_ptr, ammo_class, equipped_item, in_inventory, clip, reloading }
}

fn inventory_items(ch: GamePtr<u8>) -> Option<Vec<usize>> {
    let inv = obj(ch.read_at::<usize>(AShooterCharacter_MyInventoryComponent)?)?;
    let (data, num) = read_tarray(inv, UPrimalInventoryComponent_InventoryItems, MAX_ITEMS)?;
    Some((0..num as usize).filter_map(|i| obj(data + i * 8).and_then(|p| p.read_at::<usize>(0))).collect())
}

/// Inventory items whose name holds `needle` (case-insensitive), as `(item, name)`; for the rig's
/// `wheel:equip` and `wheel:status`.
pub fn find_items(pc: *mut c_void, needle: &str) -> Vec<(usize, String)> {
    let want = needle.to_ascii_lowercase();
    let Some(items) = player_character(pc).and_then(inventory_items) else {
        return Vec::new();
    };
    items.into_iter().map(|i| (i, item_name(i))).filter(|(_, n)| n.to_ascii_lowercase().contains(&want)).collect()
}

pub fn item_name(item: usize) -> String {
    GamePtr::<FString>::new(item + UPrimalItem_DescriptiveNameBase).map(|p| read_fstring(p.as_ptr())).unwrap_or_default()
}

/// Equips `item` the way vanilla `AShooterCharacter::ClosedInventoryUI` does: sends
/// `ServerRequestInventoryUseItem(inv, item_id)` directly without calling `UPrimalItem::LocalUse`
/// (which resets `LocalLastViewingInventoryTime` to `-1000.0` and forces a full equip animation).
/// Falls back to `LocalUse` only if the RPC or inventory pointer is unavailable.
pub fn equip_item(pc: *mut c_void, item: usize) -> bool {
    let (Some(pcp), Some(it)) = (GamePtr::<c_void>::from_ptr(pc), obj(item)) else {
        return false;
    };
    refresh_seamless_equip_window(pc);
    if let (Some(f), Some(ch), Some(item_id)) = (fns(), player_character(pc), it.read_at::<u64>(UPrimalItem_ItemID))
        && let (Some(server_use), Some(inv)) =
            (f.server_use_item, ch.read_at::<usize>(AShooterCharacter_MyInventoryComponent).and_then(obj))
    {
        unsafe { server_use(pcp.as_mut_ptr(), inv.as_mut_ptr().cast(), item_id) };
        return true;
    }
    let Some(local_use) = it.vcall::<usize>(UPrimalItem_LocalUse * 8).and_then(GameFn::<LocalUseFn>::from_addr).map(GameFn::as_fn)
    else {
        return false;
    };
    unsafe { local_use(it.as_mut_ptr().cast(), pcp.as_mut_ptr()) };
    true
}

/// Presses reload on the weapon in hand (`AShooterWeapon::StartReload(false)`, what R does).
pub fn press_reload(pc: *mut c_void) -> bool {
    let Some(weapon) = player_character(pc).and_then(|ch| ch.read_at::<usize>(AShooterCharacter_CurrentWeapon)).and_then(obj) else {
        return false;
    };
    let Some(start) = weapon.vcall::<usize>(AShooterWeapon_StartReload * 8).and_then(GameFn::<StartReloadFn>::from_addr).map(GameFn::as_fn)
    else {
        return false;
    };
    unsafe { start(weapon.as_mut_ptr().cast(), false) };
    true
}

/// The tame under the crosshair, when it is one of the player's own.
#[derive(Clone, Debug, PartialEq)]
pub struct TameTarget {
    pub actor: usize,
    pub tamed_name: String,
    pub species: String,
    /// `FTexture*` of the species icon ARK's tame lists use, 0 for none.
    pub icon_res: usize,
}

/// ARK's own use target (`GetAimedUseActor`, what E and F act on).
pub fn aimed_use_actor(pc: *mut c_void) -> Option<usize> {
    let pcp = GamePtr::<u8>::from_ptr(pc.cast())?;
    let aimed = pcp.vcall::<usize>(APlayerController_GetAimedUseActor * 8).and_then(GameFn::<AimedUseActorFn>::from_addr)?.as_fn();
    let mut comp: *mut c_void = std::ptr::null_mut();
    let mut body: i32 = 0;
    obj(unsafe { aimed(pc, &mut comp, &mut body, false, false) } as usize).map(|a| a.addr())
}

/// The aimed use target when it is a dino of the player's team.
pub fn aimed_own_tame(pc: *mut c_void) -> Option<TameTarget> {
    let f = fns()?;
    let actor = obj(aimed_use_actor(pc)?)?;
    if !unsafe { (f.is_a)(actor.as_ptr().cast(), (f.dino_class)()) } {
        return None;
    }
    let team = actor.read_at::<i32>(AActor_TargetingTeam)?;
    let my_team = player_character(pc)?.read_at::<i32>(AActor_TargetingTeam)?;
    if team < WILD_TEAM_MAX || team != my_team {
        return None;
    }
    let fstr = |off: usize| GamePtr::<FString>::new(actor.addr() + off).map(|p| read_fstring(p.as_ptr())).unwrap_or_default();
    let icon_res = f
        .dino_entry_icon
        .and_then(|icon| obj(unsafe { icon(actor.as_mut_ptr().cast()) } as usize))
        .and_then(|tex| tex.read_at::<usize>(UTexture_Resource))
        .filter(|r| obj(*r).is_some())
        .unwrap_or(0);
    Some(TameTarget {
        actor: actor.addr(),
        tamed_name: fstr(APrimalDinoCharacter_TamedName),
        species: fstr(APrimalCharacter_DescriptiveName),
        icon_res,
    })
}

/// The radial category ARK shows (`ViewingWheelCategory`; -1 off the local controller).
pub fn wheel_category(pc: *mut c_void) -> i32 {
    GamePtr::<u8>::from_ptr(pc.cast())
        .and_then(|p| p.vcall::<usize>(APlayerController_GetCurrentMultiUseWheelCategory * 8))
        .and_then(GameFn::<CategoryFn>::from_addr)
        .map_or(-1, |get| unsafe { get.as_fn()(pc) })
}

/// Puts the radial category back (the tame wheel restores what it found when it closes).
pub fn set_wheel_category(pc: *mut c_void, category: i32) {
    if let Some(p) = GamePtr::<u8>::from_ptr(pc.cast()) {
        p.write_at(AShooterPlayerController_ViewingWheelCategory, category);
    }
}

/// Every stock command the dino offers this player (all categories), read from ARK's own
/// `GetMultiUseEntries`. The array and its strings come from the game's allocator and go back to it.
pub fn tame_commands(pc: *mut c_void, actor: usize) -> Vec<Command> {
    let (Some(f), Some(a)) = (fns(), obj(actor)) else {
        return Vec::new();
    };
    let Some(get) = a.vcall::<usize>(AActor_GetMultiUseEntries * 8).and_then(GameFn::<GetEntriesFn>::from_addr).map(GameFn::as_fn) else {
        return Vec::new();
    };
    let mut arr: TArray<u8> = TArray::empty();
    unsafe { get(a.as_mut_ptr().cast(), pc, &mut arr) };
    let mut out = Vec::new();
    let num = arr.num.clamp(0, MAX_COMMANDS) as usize;
    for i in 0..arr.num.max(0) as usize {
        let Some(e) = obj(arr.data as usize + i * MULTI_USE_ENTRY_SIZE) else { continue };
        let string = GamePtr::<FString>::new(e.addr() + FMultiUseEntry_UseString);
        if i < num {
            let flag = |off: usize, mask: u32| e.read_at::<u32>(off).is_some_and(|b| b & mask != 0);
            out.push(Command {
                use_index: e.read_at(FMultiUseEntry_UseIndex).unwrap_or(-1),
                label: string.map(|p| read_fstring(p.as_ptr())).unwrap_or_default(),
                priority: e.read_at(FMultiUseEntry_Priority).unwrap_or(0),
                category: e.read_at(FMultiUseEntry_WheelCategory).unwrap_or(0),
                hidden: flag(FMultiUseEntry_bHideFromUI, FMultiUseEntry_bHideFromUI_MASK),
                disabled: flag(FMultiUseEntry_bDisableUse, FMultiUseEntry_bDisableUse_MASK),
                client_only: flag(FMultiUseEntry_bClientSideOnly, FMultiUseEntry_bClientSideOnly_MASK),
                hold_to_confirm: e.read_at::<f32>(FMultiUseEntry_DefaultEntryActivationTimer).is_some_and(|t| t > 0.0),
                component: e.read_at::<usize>(FMultiUseEntry_ForComponent).unwrap_or(0),
            });
        }
        if let Some(buf) = string.and_then(|p| p.read_at::<usize>(0)).and_then(obj) {
            unsafe { (f.free)(buf.as_mut_ptr().cast()) };
        }
    }
    if let Some(data) = obj(arr.data as usize) {
        unsafe { (f.free)(data.as_mut_ptr().cast()) };
    }
    out
}

/// Runs one stock command the way ARK's radial does (`ActivateMultiUseSelection`).
pub fn run_command(pc: *mut c_void, actor: usize, cmd: &Command) -> bool {
    let (Some(f), Some(pcp)) = (fns(), GamePtr::<c_void>::from_ptr(pc)) else {
        return false;
    };
    let Some(target) = obj(if cmd.component != 0 { cmd.component } else { actor }) else {
        return false;
    };
    let call = if cmd.client_only { f.client_do_multi_use } else { f.server_multi_use };
    unsafe { call(pcp.as_mut_ptr(), target.as_mut_ptr().cast(), cmd.use_index) };
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wheel_orders_split_into_a_dino_side_and_a_player_side() {
        assert_eq!(Order::WHEEL.len(), Order::RING.count());
        let indices: Vec<Option<i32>> = Order::WHEEL[..7].iter().map(|o| o.player_action()).collect();
        assert_eq!(indices, vec![Some(1), Some(3), None, Some(9), Some(5), Some(6), Some(7)], "dino side runs ARK's whistles");
        assert!(Order::WHEEL[7..].iter().all(|o| o.player_action().is_none()), "player side sends no whistle");
        assert_eq!(Order::WHEEL[10], Order::Waypoint, "waypoint sits beside ping");
        assert_eq!(Order::WHEEL[11], Order::Ping, "ping sits top left");
        for o in Order::WHEEL {
            assert!(!o.label().is_empty());
        }
    }
}

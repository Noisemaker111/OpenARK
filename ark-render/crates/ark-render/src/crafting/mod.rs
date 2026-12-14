//! Crafting counts both sides of an open inventory: the client half of
//! `crates/livemods/src/crafting`, which moves what is missing from the other side when the
//! player asks for a craft. A station counts the player's resources too; the player's own
//! inventory counts the container they have open too (box, vault, fridge, station, dino).
//!
//! The station's crafting list works out "can craft", the craft count and the red/white cost
//! lines on this machine, from the station inventory the server replicates. Each of those goes
//! through `UPrimalInventoryComponent::GetItemTemplateQuantity` inside one of three
//! `UPrimalItem` functions (pdbscan callers): `MeetBlueprintCraftingRequirements` (greyed-out
//! state, double-click craft, `GetMaximumAdditionalCrafting` for craft X/all),
//! `GetCraftingRequirementsString` (tooltip) and `IterateCraftingRequirements` (tooltip cost
//! lines). While one of them asks about a station, the count for that station also adds what
//! the local player carries; while one asks about the player's own inventory with a container
//! open, it also adds the container's (the open container comes from the inventory screen,
//! `AShooterHUD::CurrentOpenedInventory` -> `UUI_Inventory::ViewingInventoryComp`). Nothing
//! changes for repairs or on servers that don't speak our channel (they would not move them).
use crate::game::field::{
    AController_Pawn, APrimalCharacter_MyInventoryComponent, AShooterHUD_CurrentOpenedInventory, UUI_Inventory_ViewingInventoryComp,
    UUI_Inventory_bHasRemoteInventory,
};
use crate::ue::{FString, sym};
use game_toolkit::call::{GameFn, OrigSlot, fn_addr};
use game_toolkit::ptr::{DefaultUserAddr, GamePtr, Validity};
use std::cell::Cell;
use std::sync::atomic::{AtomicUsize, Ordering::Acquire, Ordering::Release};

pub const SYM_GET_QTY: &str =
    "?GetItemTemplateQuantity@UPrimalInventoryComponent@@QEAAHV?$TSubclassOf@VUPrimalItem@@@@PEAVUPrimalItem@@_N222@Z";
/// `mov [rsp+20h],r9b; mov [rsp+18h],r8; mov [rsp+10h],rdx; mov [rsp+8],rcx`.
pub const GET_QTY_PROLOGUE: [u8; 20] = [
    0x44, 0x88, 0x4c, 0x24, 0x20, 0x4c, 0x89, 0x44, 0x24, 0x18, 0x48, 0x89, 0x54, 0x24, 0x10, 0x48, 0x89, 0x4c, 0x24, 0x08,
];
pub const SYM_MEET: &str =
    "?MeetBlueprintCraftingRequirements@UPrimalItem@@QEAA_NPEAVUPrimalInventoryComponent@@HPEAVAShooterPlayerController@@_N2@Z";
/// `mov [rsp+20h],r9; mov [rsp+18h],r8d; mov [rsp+10h],rdx; mov [rsp+8],rcx`.
pub const MEET_PROLOGUE: [u8; 20] = [
    0x4c, 0x89, 0x4c, 0x24, 0x20, 0x44, 0x89, 0x44, 0x24, 0x18, 0x48, 0x89, 0x54, 0x24, 0x10, 0x48, 0x89, 0x4c, 0x24, 0x08,
];
pub const SYM_REQ_STRING: &str =
    "?GetCraftingRequirementsString@UPrimalItem@@QEAA?AVFString@@PEAVUPrimalInventoryComponent@@@Z";
/// `mov [rsp+18h],r8; mov [rsp+10h],rdx; mov [rsp+8],rcx; push rsi; push rdi`.
pub const REQ_STRING_PROLOGUE: [u8; 17] =
    [0x4c, 0x89, 0x44, 0x24, 0x18, 0x48, 0x89, 0x54, 0x24, 0x10, 0x48, 0x89, 0x4c, 0x24, 0x08, 0x56, 0x57];
pub const SYM_ITERATE: &str =
    "?IterateCraftingRequirements@UPrimalItem@@QEAAHV?$function@$$A6AXAEAVUPrimalItem@@HH_N@Z@std@@PEAVUPrimalInventoryComponent@@@Z";
/// `mov [rsp+18h],r8; mov [rsp+10h],rdx; mov [rsp+8],rcx`.
pub const ITERATE_PROLOGUE: [u8; 15] =
    [0x4c, 0x89, 0x44, 0x24, 0x18, 0x48, 0x89, 0x54, 0x24, 0x10, 0x48, 0x89, 0x4c, 0x24, 0x08];

/// `(this, TSubclassOf, IgnoreItem, bIgnoreBlueprints, bCheckValidForCrafting, bRequireExactClassMatch, bool)`.
type GetQty = unsafe extern "system" fn(usize, usize, usize, u8, u8, u8, u8) -> i32;
/// `(this, inventory, CraftAmountOverride, ForPlayer, bIsForCraftQueueAddition, bTestFullQueue)`.
type Meet = unsafe extern "system" fn(usize, usize, i32, usize, u8, u8) -> u8;
/// `(this, hidden FString return, inventory)`.
type ReqString = unsafe extern "system" fn(usize, *mut FString, usize) -> *mut FString;
/// `(this, std::function by pointer (callee destroys it), inventory)`.
type Iterate = unsafe extern "system" fn(usize, usize, usize) -> i32;

static ORIG_QTY: OrigSlot<GetQty> = OrigSlot::new();
static ORIG_MEET: OrigSlot<Meet> = OrigSlot::new();
static ORIG_REQ_STRING: OrigSlot<ReqString> = OrigSlot::new();
static ORIG_ITERATE: OrigSlot<Iterate> = OrigSlot::new();
pub const SYM_GET_SHOOTER_HUD: &str = "?GetShooterHUD@AShooterPlayerController@@QEBAPEAVAShooterHUD@@XZ";
pub const SYM_WEAK_GET: &str = "?Get@FWeakObjectPtr@@QEBAPEAVUObject@@XZ";
type GetHud = unsafe extern "system" fn(usize) -> usize;
type WeakGet = unsafe extern "system" fn(usize) -> usize;

/// The joined player controller while the server speaks our channel (`livemods::tick`), else 0.
static LOCAL_PC: AtomicUsize = AtomicUsize::new(0);
/// The container inventory the inventory screen has open next to the player's, else 0.
static OPEN_CONTAINER: AtomicUsize = AtomicUsize::new(0);

thread_local! {
    /// `(inventory a crafting check counts for, inventory whose counts it adds)`, zeros outside one.
    static COUNTING: Cell<(usize, usize)> = const { Cell::new((0, 0)) };
}

/// Game thread, every tick: the player controller whose server moves resources for crafts
/// (`Some` only while it speaks our channel), and the container its inventory screen has open.
pub fn set_local_pc(pc: Option<usize>) {
    LOCAL_PC.store(pc.unwrap_or(0), Release);
    OPEN_CONTAINER.store(pc.map_or(0, open_container), Release);
}

/// Whose resources a crafting check on `inventory` also counts: the player's for a station, the
/// open container's for the player's own inventory, nobody's otherwise.
pub fn extra_inventory(inventory: usize, mine: usize, open: usize) -> Option<usize> {
    let ok = |p: usize| DefaultUserAddr::is_valid(p);
    if !ok(inventory) || !ok(mine) {
        None
    } else if inventory != mine {
        Some(mine)
    } else {
        (ok(open) && open != mine).then_some(open)
    }
}

/// The container inventory open next to the player's in the inventory screen, 0 when none.
fn open_container(pc: usize) -> usize {
    static FNS: std::sync::OnceLock<Option<(GetHud, WeakGet)>> = std::sync::OnceLock::new();
    let Some((get_hud, weak_get)) = *FNS.get_or_init(|| {
        let f = |name: &str| sym(name).and_then(GameFn::from_addr).map(GameFn::as_fn);
        Some((f(SYM_GET_SHOOTER_HUD)?, f(SYM_WEAK_GET)?))
    }) else {
        return 0;
    };
    let Some(ui) = GamePtr::<()>::new(pc)
        .and_then(|_| GamePtr::<()>::new(unsafe { get_hud(pc) }))
        .and_then(|hud| hud.read_at::<usize>(AShooterHUD_CurrentOpenedInventory))
        .and_then(GamePtr::<()>::new)
    else {
        return 0;
    };
    if ui.read_at::<u8>(UUI_Inventory_bHasRemoteInventory).is_none_or(|b| b == 0) {
        return 0;
    }
    let weak = ui.addr() + UUI_Inventory_ViewingInventoryComp;
    GamePtr::<()>::new(unsafe { weak_get(weak) }).map_or(0, |p| p.addr())
}

/// The count a crafting check sees: its inventory's, plus the other side's while it counts one.
pub fn combined(station_count: i32, player_count: Option<i32>) -> i32 {
    station_count.saturating_add(player_count.unwrap_or(0).max(0))
}

fn local_inventory() -> usize {
    GamePtr::<()>::new(LOCAL_PC.load(Acquire))
        .and_then(|pc| pc.read_at::<usize>(AController_Pawn))
        .and_then(GamePtr::<()>::new)
        .and_then(|pawn| pawn.read_at::<usize>(APrimalCharacter_MyInventoryComponent))
        .unwrap_or(0)
}

/// Runs a crafting check on `inventory` whose counts include the other side's.
fn counting_for<R>(inventory: usize, f: impl FnOnce() -> R) -> R {
    counting_with(inventory, local_inventory(), OPEN_CONTAINER.load(Acquire), f)
}

fn counting_with<R>(inventory: usize, mine: usize, open: usize, f: impl FnOnce() -> R) -> R {
    let Some(extra) = extra_inventory(inventory, mine, open) else {
        return f();
    };
    let prev = COUNTING.with(|s| s.replace((inventory, extra)));
    let r = f();
    COUNTING.with(|s| s.set(prev));
    r
}

pub fn install() {
    let targets: [(&str, &[u8], usize, &AtomicUsize); 4] = [
        (SYM_GET_QTY, &GET_QTY_PROLOGUE, fn_addr(get_qty_hook as GetQty), ORIG_QTY.slot()),
        (SYM_MEET, &MEET_PROLOGUE, fn_addr(meet_hook as Meet), ORIG_MEET.slot()),
        (SYM_REQ_STRING, &REQ_STRING_PROLOGUE, fn_addr(req_string_hook as ReqString), ORIG_REQ_STRING.slot()),
        (SYM_ITERATE, &ITERATE_PROLOGUE, fn_addr(iterate_hook as Iterate), ORIG_ITERATE.slot()),
    ];
    let Some(addrs) = targets.iter().map(|t| sym(t.0)).collect::<Option<Vec<usize>>>() else {
        crate::log("crafting: a crafting symbol is missing; station counts stay station-only");
        return;
    };
    // The count hook goes in last, after every caller that sets the station is hooked.
    for i in [1, 2, 3, 0] {
        let (name, prologue, hook, orig) = targets[i];
        if let Err(e) = unsafe { crate::host::hook_detour(addrs[i], prologue, hook, orig) } {
            crate::log(&format!("crafting: {name} not hooked ({e}); station counts stay station-only"));
            return;
        }
    }
    crate::log("crafting: stations count the player's resources and the player's inventory the open container's, on our servers");
}

unsafe extern "system" fn get_qty_hook(this: usize, class: usize, ignore: usize, a: u8, b: u8, c: u8, d: u8) -> i32 {
    let Some(orig) = ORIG_QTY.load() else { return 0 };
    let n = unsafe { orig(this, class, ignore, a, b, c, d) };
    let (counting, extra) = COUNTING.with(Cell::get);
    if counting != this || extra == 0 || extra == this {
        return n;
    }
    combined(n, Some(unsafe { orig(extra, class, ignore, a, b, c, d) }))
}

unsafe extern "system" fn meet_hook(this: usize, inv: usize, amount: i32, pc: usize, queue: u8, full: u8) -> u8 {
    let Some(orig) = ORIG_MEET.load() else { return 0 };
    counting_for(inv, || unsafe { orig(this, inv, amount, pc, queue, full) })
}

unsafe extern "system" fn req_string_hook(this: usize, out: *mut FString, inv: usize) -> *mut FString {
    let Some(orig) = ORIG_REQ_STRING.load() else { return out };
    counting_for(inv, || unsafe { orig(this, out, inv) })
}

unsafe extern "system" fn iterate_hook(this: usize, func: usize, inv: usize) -> i32 {
    let Some(orig) = ORIG_ITERATE.load() else { return 0 };
    counting_for(inv, || unsafe { orig(this, func, inv) })
}

#[cfg(test)]
mod tests {
    use super::*;

    const MINE: usize = 0x2000_0000;
    const SMITHY: usize = 0x3000_0000;
    const FORGE: usize = 0x4000_0000;
    const BOX: usize = 0x5000_0000;

    #[test]
    fn a_station_gets_the_players_resources() {
        assert_eq!(extra_inventory(SMITHY, MINE, 0), Some(MINE));
        assert_eq!(extra_inventory(SMITHY, MINE, BOX), Some(MINE), "a station never counts another open box");
        assert_eq!(extra_inventory(SMITHY, 0, BOX), None, "no pawn (dead, not joined, server without our channel)");
        assert_eq!(extra_inventory(0, MINE, BOX), None);
    }

    #[test]
    fn the_players_inventory_gets_the_open_containers_resources() {
        assert_eq!(extra_inventory(MINE, MINE, BOX), Some(BOX));
        assert_eq!(extra_inventory(MINE, MINE, SMITHY), Some(SMITHY), "a station open next to the player counts too");
        assert_eq!(extra_inventory(MINE, MINE, 0), None, "nothing open");
        assert_eq!(extra_inventory(MINE, MINE, MINE), None);
    }

    #[test]
    fn counts_add_both_sides() {
        assert_eq!(combined(4, Some(300)), 304);
        assert_eq!(combined(4, None), 4);
        assert_eq!(combined(i32::MAX, Some(5)), i32::MAX);
    }

    #[test]
    fn nested_checks_restore_the_outer_one() {
        let get = || COUNTING.with(Cell::get);
        // Without a joined speaking server (no local inventory) nothing is marked.
        counting_with(SMITHY, 0, BOX, || assert_eq!(get(), (0, 0)));
        counting_with(SMITHY, MINE, BOX, || {
            assert_eq!(get(), (SMITHY, MINE));
            counting_with(FORGE, MINE, BOX, || assert_eq!(get(), (FORGE, MINE)));
            // The player's own inventory inside a station check counts the open box.
            counting_with(MINE, MINE, BOX, || assert_eq!(get(), (MINE, BOX)));
            // ... and with nothing open stays as the outer check left it.
            counting_with(MINE, MINE, 0, || assert_eq!(get(), (SMITHY, MINE)));
            assert_eq!(get(), (SMITHY, MINE));
        });
        assert_eq!(get(), (0, 0));
    }
}

//! Crafting stations count the player's own resources too: the client half of
//! `crates/livemods/src/crafting.rs`, which moves what a station is missing from the crafter
//! when they ask for a craft.
//!
//! The station's crafting list works out "can craft", the craft count and the red/white cost
//! lines on this machine, from the station inventory the server replicates. Each of those goes
//! through `UPrimalInventoryComponent::GetItemTemplateQuantity` inside one of three
//! `UPrimalItem` functions (pdbscan callers): `MeetBlueprintCraftingRequirements` (greyed-out
//! state, double-click craft, `GetMaximumAdditionalCrafting` for craft X/all),
//! `GetCraftingRequirementsString` (tooltip) and `IterateCraftingRequirements` (tooltip cost
//! lines). While one of them asks about a station, the count for that station also adds what
//! the local player carries. Nothing changes in the player's own inventory, for repairs or on
//! servers that don't speak our channel (they would not move the resources).
use crate::game::field::{AController_Pawn, APrimalCharacter_MyInventoryComponent};
use crate::ue::{FString, sym};
use game_toolkit::call::{OrigSlot, fn_addr};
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
/// The joined player controller while the server speaks our channel (`livemods::tick`), else 0.
static LOCAL_PC: AtomicUsize = AtomicUsize::new(0);

thread_local! {
    /// The station inventory a crafting check is counting for, 0 outside one.
    static STATION: Cell<usize> = const { Cell::new(0) };
}

/// Game thread, every tick: the player controller whose server moves resources for crafts
/// (`Some` only while it speaks our channel).
pub fn set_local_pc(pc: Option<usize>) {
    LOCAL_PC.store(pc.unwrap_or(0), Release);
}

/// The controller currently marked for player-resource counting, if any (agent craft reads
/// it to measure the station-alone count, then restores it).
pub fn local_pc() -> Option<usize> {
    let pc = LOCAL_PC.load(Acquire);
    (pc != 0).then_some(pc)
}

/// Whose resources a crafting check counts on top of `inventory`'s: the local player's
/// inventory, unless `inventory` is that inventory or there is none.
pub fn extra_inventory(inventory: usize, mine: usize) -> Option<usize> {
    (DefaultUserAddr::is_valid(inventory) && DefaultUserAddr::is_valid(mine) && inventory != mine).then_some(mine)
}

/// The count a crafting check sees: the station's, plus the player's while it counts a station.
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

/// Runs a crafting check with `inventory` as the station whose counts include the player's.
fn counting_for<R>(inventory: usize, f: impl FnOnce() -> R) -> R {
    counting_with(inventory, local_inventory(), f)
}

fn counting_with<R>(inventory: usize, mine: usize, f: impl FnOnce() -> R) -> R {
    if extra_inventory(inventory, mine).is_none() {
        return f();
    }
    let prev = STATION.with(|s| s.replace(inventory));
    let r = f();
    STATION.with(|s| s.set(prev));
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
    crate::log("crafting: station crafting counts the player's resources too on our servers");
}

unsafe extern "system" fn get_qty_hook(this: usize, class: usize, ignore: usize, a: u8, b: u8, c: u8, d: u8) -> i32 {
    let Some(orig) = ORIG_QTY.load() else { return 0 };
    let n = unsafe { orig(this, class, ignore, a, b, c, d) };
    if STATION.with(Cell::get) != this {
        return n;
    }
    let mine = extra_inventory(this, local_inventory());
    combined(n, mine.map(|inv| unsafe { orig(inv, class, ignore, a, b, c, d) }))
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

    #[test]
    fn only_a_station_gets_the_players_resources() {
        let mine = 0x2000_0000;
        assert_eq!(extra_inventory(0x3000_0000, mine), Some(mine));
        assert_eq!(extra_inventory(mine, mine), None, "crafting in the player's own inventory");
        assert_eq!(extra_inventory(0x3000_0000, 0), None, "no pawn (dead, not joined, server without our channel)");
        assert_eq!(extra_inventory(0, mine), None);
    }

    #[test]
    fn counts_add_station_then_player() {
        assert_eq!(combined(4, Some(300)), 304);
        assert_eq!(combined(4, None), 4);
        assert_eq!(combined(i32::MAX, Some(5)), i32::MAX);
    }

    #[test]
    fn nested_checks_restore_the_outer_station() {
        let (mine, smithy, forge) = (0x2000_0000, 0x3000_0000, 0x4000_0000);
        // Without a joined speaking server (no local inventory) nothing is marked.
        counting_with(smithy, 0, || assert_eq!(STATION.with(Cell::get), 0));
        counting_with(smithy, mine, || {
            assert_eq!(STATION.with(Cell::get), smithy);
            counting_with(forge, mine, || assert_eq!(STATION.with(Cell::get), forge));
            // The player's own inventory inside a station check stays unmarked-as-station.
            counting_with(mine, mine, || assert_eq!(STATION.with(Cell::get), smithy));
            assert_eq!(STATION.with(Cell::get), smithy);
        });
        assert_eq!(STATION.with(Cell::get), 0);
    }
}

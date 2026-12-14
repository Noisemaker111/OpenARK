//! Wild dino hibernation is off: no dino is ever parked out of the world, and dinos parked by the
//! old Wave 9 build are woken back into normal (stock-stasised) actors after boot.
//!
// DEAD-END: Wave 9 wild dino dehydration (AHibernationManager on dedicated, 0.5 s/2.5 m AwakenActorsForPlayers throttle) parked dinos (Jon 12/13); -1.94 GB Gen2 / -925 MB TheIsland RSS (b7618e1).
//!
//! Why the two `-dedihibernation` branch patches stay: every map that ran Wave 9 wrote its
//! `AHibernationManager` block into the `.ark` save through `AShooterGameMode::SerializeForSaveFile`
//! (`0xe96fef`). A stock dedicated server skips that block, so loading those saves needs the same
//! branch taken. With the patches on, the manager loads the old entities, `Hibernate` refuses every
//! new dino (the stasis path then keeps the actor, exactly as stock dedicated, and as the Wave 9
//! build already did for every dino during boot), and [`on_tick`] wakes the loaded entities through
//! the engine's own `AHibernationManager::Awaken` in small batches. Once a map's set is empty its
//! saves carry an empty block.

use super::trim;
use crate::hook::Prologue;
use crate::hotswap::attach_hook;
use crate::{BIT_RAM_HIBERNATION_COMPAT, BIT_RAM_OPT, active};
use ark_server_abi::offsets::{
    GAMEMODE_HIBERNATION_MANAGER, HIBERNATION_MANAGER_AWAKEN, HIBERNATION_MANAGER_HIBERNATE,
    HIBERNATION_MANAGER_HIBERNATE_PROLOGUE, HIBERNATION_MGR_ENTITIES, INIT_GAME_DEDI_HIBERNATION_BRANCH,
    INIT_GAME_DEDI_HIBERNATION_NOP, INIT_GAME_DEDI_HIBERNATION_ORIG, SERIALIZE_DEDI_HIBERNATION_BRANCH,
    SERIALIZE_DEDI_HIBERNATION_NOP, SERIALIZE_DEDI_HIBERNATION_ORIG,
};
use game_toolkit::call::{GameFn, OrigSlot, fn_addr};
use game_toolkit::patch::patch_bytes;
use game_toolkit::ptr::GamePtr;
use std::cell::RefCell;
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

/// Entities woken per `ram::on_tick` call (every 32 frames, ~3.75 Hz at 120 Hz): ~480 dinos/s, so
/// Gen2's 55k parked dinos are back in ~2 min without a multi-second spawn stall on a live map.
pub const WAKE_BATCH: usize = 128;

/// `TSet<FHibernationEntity*>` element stride and `Num` / `NumFreeIndices` offsets inside the set.
const TSET_STRIDE: usize = 16;
const TSET_NUM: usize = 0x08;
const TSET_NUM_FREE: usize = 0x34;

type HibernateFn = extern "C" fn(usize, usize) -> bool;
type AwakenFn = extern "C" fn(usize, usize, bool) -> bool;

static HIBERNATE_ORIG: OrigSlot<HibernateFn> = OrigSlot::new();
static BRANCHES_PATCHED: AtomicBool = AtomicBool::new(false);
static BOOT_READY: AtomicBool = AtomicBool::new(false);
static STAT_REFUSED: AtomicU64 = AtomicU64::new(0);
static STAT_WOKEN: AtomicU64 = AtomicU64::new(0);
static STAT_WAKE_FAILED: AtomicU64 = AtomicU64::new(0);
static LOGGED_DONE: AtomicBool = AtomicBool::new(false);

thread_local! {
    /// Entities whose `Awaken` returned false; skipped so one bad entity never blocks the rest.
    static FAILED: RefCell<HashSet<usize>> = RefCell::new(HashSet::new());
}

/// Set once boot finished (or on hot-swap into a booted server); waking never runs during `LoadWorld`.
pub fn mark_boot_ready() {
    BOOT_READY.store(true, Ordering::Release);
}

fn cmdline_has_prevent_hibernation() -> bool {
    std::fs::read("/proc/self/cmdline")
        .ok()
        .is_some_and(|b| b.windows(18).any(|w| w.eq_ignore_ascii_case(b"preventhibernation")))
}

/// The save-compat branch patches follow the same gate the Wave 9 build used, so a map loads its
/// save the same way it wrote it.
fn save_compat_patches_wanted() -> bool {
    active(BIT_RAM_OPT)
        && active(BIT_RAM_HIBERNATION_COMPAT)
        && !cmdline_has_prevent_hibernation()
        && !std::env::var("ARKFIX_NO_DINO_DEHYDRATE").ok().is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
}

/// What `AHibernationManager::Hibernate` answers for any dino: always "not hibernated".
#[inline]
pub fn hibernate_allowed() -> bool {
    false
}

/// Picks the next batch of entity pointers to wake.
#[inline]
pub fn next_wake_batch(entities: &[usize], cap: usize) -> &[usize] {
    &entities[..entities.len().min(cap)]
}

extern "C" fn hook_hibernate(mgr: usize, actor: usize) -> bool {
    if hibernate_allowed()
        && let Some(orig) = HIBERNATE_ORIG.load()
    {
        return orig(mgr, actor);
    }
    STAT_REFUSED.fetch_add(1, Ordering::Relaxed);
    false
}

/// Flips one 6-byte branch between `orig` and `patched`, refusing unknown bytes.
unsafe fn patch_branch_6(addr: usize, orig: &[u8; 6], patched: &[u8; 6], enable: bool) -> Result<(), String> {
    let cur: [u8; 6] = GamePtr::<u8>::new(addr).and_then(|p| p.read_at(0)).ok_or("unreadable branch address")?;
    let (expected, target) = if enable { (orig, patched) } else { (patched, orig) };
    if &cur == target {
        return Ok(());
    }
    if &cur != expected {
        return Err("branch bytes do not match expected Linux v361.7 bytes".into());
    }
    unsafe { patch_bytes(addr, target) }.map(|_| ()).map_err(|e| format!("{e:?}"))
}

unsafe fn set_save_compat_patches(enable: bool) -> Result<(), String> {
    unsafe {
        patch_branch_6(INIT_GAME_DEDI_HIBERNATION_BRANCH, &INIT_GAME_DEDI_HIBERNATION_ORIG, &INIT_GAME_DEDI_HIBERNATION_NOP, enable)?;
        patch_branch_6(SERIALIZE_DEDI_HIBERNATION_BRANCH, &SERIALIZE_DEDI_HIBERNATION_ORIG, &SERIALIZE_DEDI_HIBERNATION_NOP, enable)?;
    }
    BRANCHES_PATCHED.store(enable, Ordering::Release);
    Ok(())
}

pub fn activate() -> u32 {
    let mut ok = 0u32;
    let hook = fn_addr(hook_hibernate as HibernateFn);
    match unsafe {
        attach_hook(HIBERNATION_MANAGER_HIBERNATE, &Prologue(HIBERNATION_MANAGER_HIBERNATE_PROLOGUE), hook, HIBERNATE_ORIG.slot())
    } {
        Ok(()) => {
            ok += 1;
            eprintln!("arkfix: AHibernationManager::Hibernate refuses every dino (no parking)");
        }
        Err(e) => eprintln!("arkfix: skipped AHibernationManager::Hibernate refusal: {e}"),
    }
    if save_compat_patches_wanted() {
        match unsafe { set_save_compat_patches(true) } {
            Ok(()) => {
                ok += 1;
                eprintln!("arkfix: ram/hibernation keeps the dedicated hibernation save block readable (old saves load; parked dinos get woken)");
            }
            Err(e) => eprintln!("arkfix: skipped ram/hibernation save-compat patches: {e}"),
        }
    }
    ok
}

pub fn deactivate() {
    if BRANCHES_PATCHED.load(Ordering::Acquire) {
        let _ = unsafe { set_save_compat_patches(false) };
    }
}

/// `GameMode->HibernationManager`, when present.
fn manager(gm: usize) -> Option<GamePtr<u8>> {
    let mgr: usize = GamePtr::<u8>::new(gm)?.read_at(GAMEMODE_HIBERNATION_MANAGER)?;
    GamePtr::new(mgr)
}

/// Walks `mgr->Entities` (`TSet<FHibernationEntity*>` at `+0x4c0`) into `out`, skipping `skip`.
fn collect_entities(mgr: GamePtr<u8>, out: &mut Vec<usize>, cap: usize, skip: &HashSet<usize>) {
    let tset = mgr.addr() + HIBERNATION_MGR_ENTITIES;
    let Some(set) = GamePtr::<u8>::new(tset) else { return };
    let (Some(data), Some(num)) = (set.read_at::<usize>(0).and_then(GamePtr::<u8>::new), set.read_at::<i32>(TSET_NUM)) else {
        return;
    };
    if !(1..=5_000_000).contains(&num) {
        return;
    }
    for i in 0..num as usize {
        if out.len() >= cap {
            return;
        }
        if !unsafe { trim::tset_slot_allocated(tset, i) } {
            continue;
        }
        if let Some(ent) = data.read_at::<usize>(i * TSET_STRIDE).and_then(GamePtr::<u8>::new)
            && !skip.contains(&ent.addr())
        {
            out.push(ent.addr());
        }
    }
}

/// Live count of parked entities (`Num - NumFreeIndices`).
pub fn parked_count(gm: usize) -> i64 {
    let Some(set) = manager(gm).and_then(|m| GamePtr::<u8>::new(m.addr() + HIBERNATION_MGR_ENTITIES)) else {
        return 0;
    };
    let num = set.read_at::<i32>(TSET_NUM).unwrap_or(0);
    let free = set.read_at::<i32>(TSET_NUM_FREE).unwrap_or(0);
    i64::from((num - free).max(0))
}

/// Wakes up to [`WAKE_BATCH`] parked dinos through `AHibernationManager::Awaken(entity, false)`, the
/// call the Wave 9 `dino_check` round-trip proved restores class, level, stats, colors and zone
/// weights. Runs on the game thread from `ram::on_tick`.
pub fn on_tick(gm: usize) {
    if !BOOT_READY.load(Ordering::Acquire) {
        return;
    }
    let Some(mgr) = manager(gm) else { return };
    let mut ents = Vec::with_capacity(WAKE_BATCH);
    FAILED.with(|f| collect_entities(mgr, &mut ents, WAKE_BATCH, &f.borrow()));
    if ents.is_empty() {
        if STAT_WOKEN.load(Ordering::Relaxed) > 0 && !LOGGED_DONE.swap(true, Ordering::AcqRel) {
            eprintln!("arkfix: ram/hibernation woke all parked dinos ({})", stats_line());
        }
        return;
    }
    let Some(awaken) = GameFn::<AwakenFn>::from_addr(HIBERNATION_MANAGER_AWAKEN).map(GameFn::as_fn) else { return };
    for &ent in next_wake_batch(&ents, WAKE_BATCH) {
        if awaken(mgr.addr(), ent, false) {
            let n = STAT_WOKEN.fetch_add(1, Ordering::Relaxed) + 1;
            if n % 10_000 == 0 {
                eprintln!("arkfix: ram/hibernation woke {n} parked dinos so far");
            }
        } else {
            STAT_WAKE_FAILED.fetch_add(1, Ordering::Relaxed);
            FAILED.with(|f| f.borrow_mut().insert(ent));
        }
    }
}

pub fn stats_line() -> String {
    format!(
        "woken={} wake_failed={} refused={} save_compat_patched={}",
        STAT_WOKEN.load(Ordering::Relaxed),
        STAT_WAKE_FAILED.load(Ordering::Relaxed),
        STAT_REFUSED.load(Ordering::Relaxed),
        BRANCHES_PATCHED.load(Ordering::Relaxed),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hibernation_is_always_refused() {
        assert!(!hibernate_allowed());
        assert!(!hook_hibernate(0, 0), "refuses without touching the manager or calling the original");
    }

    #[test]
    fn wake_batches_are_bounded_and_drain_everything() {
        let all: Vec<usize> = (0..1000).map(|i| 0x10_0000 + i * 64).collect();
        assert_eq!(next_wake_batch(&all, WAKE_BATCH).len(), WAKE_BATCH);
        assert_eq!(next_wake_batch(&all[..5], WAKE_BATCH), &all[..5]);
        assert!(next_wake_batch(&[], WAKE_BATCH).is_empty());
        // 55,323 Gen2 dinos drain in ceil(55323/128) = 433 ticks (~2 min at ~3.75 Hz).
        assert_eq!(55_323usize.div_ceil(WAKE_BATCH), 433);
    }

    #[test]
    fn no_manager_means_nothing_parked_and_no_wake() {
        assert_eq!(parked_count(0), 0);
        mark_boot_ready();
        on_tick(0);
        assert_eq!(STAT_WOKEN.load(Ordering::Relaxed), 0);
    }
}

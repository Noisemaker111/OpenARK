//! BIT_PREFETCH (Stage 88): hides the game thread's first-touch cache misses with software
//! prefetch. The tick loops prefetch each tick function's target (actor or component header) a few
//! ticks ahead; before `FTimerManager::Tick`, the timers about to run get their delegate and object
//! prefetched. Only reads and prefetch hints (ark_server_abi::prefetch): the same work runs in the
//! same order, nothing a player could notice can change.
use crate::tick_lists::{DirectTick, TickFunction};
use crate::{BIT_PREFETCH, active_gt_fast};
use ark_server_abi::prefetch;

/// Stage 1 distance (tick function lines), as far as the loops' existing tick-function prefetch.
const FAR: usize = 8;
/// Stage 2 distance (target lines): stage 1 brought this tick function in four ticks ago.
const NEAR: usize = 4;

/// True when this frame runs with BIT_PREFETCH (read once per loop, not per tick).
#[inline(always)]
pub(crate) fn on() -> bool {
    active_gt_fast(BIT_PREFETCH)
}

/// Both pipeline stages for the tick at `i` of a batch of tick functions.
#[inline(always)]
pub(crate) fn ticks_ahead(batch: &[*mut TickFunction], i: usize) {
    if let Some(&tf) = batch.get(i + FAR) {
        prefetch::tick_fn(tf as usize);
    }
    if let Some(&tf) = batch.get(i + NEAR) {
        // SAFETY: batch entries are registered tick functions this loop is about to run.
        unsafe { prefetch::tick_target(tf as usize) };
    }
}

/// [`ticks_ahead`] for a group's direct-dispatch list.
#[inline(always)]
pub(crate) fn direct_ahead(batch: &[DirectTick], i: usize) {
    if let Some(t) = batch.get(i + FAR) {
        prefetch::tick_fn(t.func as usize);
    }
    if let Some(t) = batch.get(i + NEAR) {
        // SAFETY: as in ticks_ahead.
        unsafe { prefetch::tick_target(t.func as usize) };
    }
}

/// Before `FTimerManager::Tick(mgr, delta)` on the game thread: prefetch the due timers.
#[inline]
pub(crate) fn due_timers(mgr: usize, delta: f32) {
    if mgr != 0 && on() {
        // SAFETY: called from the Tick hook with the engine's own manager, before Tick runs.
        unsafe { prefetch::due_timers(mgr, delta) };
    }
}

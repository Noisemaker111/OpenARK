//! Exact-time adaptive `AMatineeActorManager::Tick` (0x26b3be0) preserving 1.000x world & day clocks.
use crate::{BIT_ADAPTIVE_MATINEE, active};
use ark_server_abi::offsets::{COMBAT_RADIUS_CM, MATINEE_MANAGER_LIST_DATA, MATINEE_MANAGER_LIST_NUM};
use ark_server_abi::ue::FVector;
use ark_server_abi::world::actor_root_location;
use std::cell::RefCell;
use std::sync::atomic::{AtomicUsize, Ordering};

pub(crate) static MATINEE_MANAGER_TICK_ORIG: AtomicUsize = AtomicUsize::new(0);

/// Default stride for managed Matinees when no player is within `COMBAT_RADIUS_CM` (150 m):
/// 120 Hz -> 15 Hz with exact accumulated `DeltaSeconds` (so `DayCycleManager` keeps 1.0000x time).
pub const MANAGED_MATINEE_STRIDE: u16 = 8;
pub const MANAGED_MATINEE_MAX_ACCUM_DT: f32 = 0.20;
pub const MANAGED_MATINEE_MAX_SINGLE_DT: f32 = 0.25;

#[derive(Default)]
pub struct MatineeAccum {
    accum_dt: f32,
    skipped: u16,
}

impl MatineeAccum {
    /// Steps the exact-time accumulator. Returns `Some(eff_dt)` when the manager should tick,
    /// or `None` when this frame should be skipped (accumulating `delta` with zero time loss).
    #[inline]
    pub fn step(&mut self, delta: f32, enabled: bool, near_player: bool) -> Option<f32> {
        let next_dt = self.accum_dt + delta;
        if !enabled || near_player {
            self.accum_dt = 0.0;
            self.skipped = 0;
            return Some(next_dt.min(MANAGED_MATINEE_MAX_SINGLE_DT));
        }
        let next_skipped = self.skipped.saturating_add(1);
        if next_skipped >= MANAGED_MATINEE_STRIDE || next_dt >= MANAGED_MATINEE_MAX_ACCUM_DT {
            self.accum_dt = 0.0;
            self.skipped = 0;
            Some(next_dt.min(MANAGED_MATINEE_MAX_SINGLE_DT))
        } else {
            self.accum_dt = next_dt;
            self.skipped = next_skipped;
            None
        }
    }
}

thread_local! {
    static MATINEE_MGR_ACCUM: RefCell<(MatineeAccum, Vec<FVector>)> =
        RefCell::new((MatineeAccum::default(), Vec::with_capacity(32)));
}

#[inline]
unsafe fn any_managed_matinee_near_viewer(mgr: usize, viewers: &[FVector]) -> bool {
    if viewers.is_empty() {
        return false;
    }
    let data = unsafe { *((mgr + MATINEE_MANAGER_LIST_DATA) as *const *const usize) };
    let num = unsafe { *((mgr + MATINEE_MANAGER_LIST_NUM) as *const i32) };
    if data.is_null() || num <= 0 || num > 4096 {
        return false;
    }
    let r2 = COMBAT_RADIUS_CM * COMBAT_RADIUS_CM;
    for i in 0..(num as usize) {
        let m = unsafe { *data.add(i) };
        if m >= 0x10000
            && let Some(at) = actor_root_location(m)
        {
            for v in viewers {
                let dx = at.x - v.x;
                let dy = at.y - v.y;
                if dx * dx + dy * dy < r2 {
                    return true;
                }
            }
        }
    }
    false
}

/// Hook for `AMatineeActorManager::Tick(float DeltaSeconds)` (0x26b3be0).
/// On skipped frames, clears `MatineesToTick.Num` (+0x478) so queued pointers do not pile up,
/// then on the due frame runs `original(mgr, accum_dt)` so every managed Matinee (including
/// `DayCycleManager`) integrates 100% exact elapsed time.
pub(crate) extern "C" fn matinee_manager_tick(mgr: usize, delta: f32) {
    let original: extern "C" fn(usize, f32) =
        unsafe { std::mem::transmute(MATINEE_MANAGER_TICK_ORIG.load(Ordering::Relaxed)) };
    if mgr < 0x10000 {
        original(mgr, delta);
        return;
    }
    let enabled = active(BIT_ADAPTIVE_MATINEE);
    let eff = MATINEE_MGR_ACCUM.with(|cell| {
        let mut st = cell.borrow_mut();
        let near = if enabled {
            crate::stasis::fill_active_viewer_positions(&mut st.1);
            unsafe { any_managed_matinee_near_viewer(mgr, &st.1) }
        } else {
            false
        };
        st.0.step(delta, enabled, near)
    });
    match eff {
        Some(dt) => original(mgr, dt),
        None => unsafe {
            *((mgr + MATINEE_MANAGER_LIST_NUM) as *mut i32) = 0;
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matinee_accum_conserves_exact_day_clock_and_flushes_on_disable_or_near() {
        let mut acc = MatineeAccum::default();
        let dt = 1.0 / 120.0;
        let mut total = 0.0f32;
        let mut runs = 0u32;
        for f in 0..1200u32 {
            // Flip near_player and enabled mid-stream to verify zero time loss across transitions.
            let enabled = !(400..450).contains(&f);
            let near = (700..720).contains(&f);
            if let Some(d) = acc.step(dt, enabled, near) {
                assert!(d <= MANAGED_MATINEE_MAX_SINGLE_DT + 1e-6);
                total += d;
                runs += 1;
            }
        }
        // Final flush
        if let Some(d) = acc.step(0.0, false, false) {
            total += d;
        }
        let expected = 1200.0 * dt;
        assert!((total - expected).abs() < 1e-4, "total={total} expected={expected}");
        assert!(runs < 300, "expected <300 runs out of 1200 frames, got {runs}");
    }
}

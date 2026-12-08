//! Wave 14 active-CPU wins: idle RCON `select()` throttling (`BIT_THROTTLE_RCON`) and stock-30Hz
//! rate normalization for high-tick-rate world maintenance loops (`BIT_THROTTLE_WORLD_LOOPS`).
use crate::{BIT_THROTTLE_RCON, BIT_THROTTLE_WORLD_LOOPS, active_gt_fast};
use ark_server_abi::hash::FastPtrMap;
use ark_server_abi::offsets::{
    FUNC_NATIVE, NAME_PERF_THROTTLED_TICK_SLOT, OBJ_CLASS, RCON_ACTIVE_CONNS_NUM, STRUCT_SCRIPT,
    UFUNCTION_FLAGS, UOBJECT_FIND_FUNCTION_CHECKED,
};
use ark_server_abi::ue::gframe_counter;
use std::cell::{Cell, RefCell};
use std::sync::atomic::{AtomicUsize, Ordering};

pub(crate) static RCON_TICK_ORIG: AtomicUsize = AtomicUsize::new(0);
pub(crate) static UPDATE_ZONE_ORIG: AtomicUsize = AtomicUsize::new(0);
pub(crate) static TAG_FRIENDLY_ORIG: AtomicUsize = AtomicUsize::new(0);
pub(crate) static THROTTLED_TICK_ORIG: AtomicUsize = AtomicUsize::new(0);
pub(crate) static PERF_THROTTLED_TICK_ORIG: AtomicUsize = AtomicUsize::new(0);

/// Idle RCON listen-socket poll stride at 120 Hz (10 Hz = ~100 ms accept latency; active
/// connections always tick at full 120 Hz with 0 ms added latency).
pub const RCON_IDLE_STRIDE: u64 = 12;

/// Stock ARK dedicated server tick period (30 Hz = 1/30 s).
const STOCK_TICK_DT: f32 = 1.0 / 30.0;

thread_local! {
    /// True while inside `AShooterGameMode::Tick` so `ANPCZoneManager::UpdateZone` only
    /// rate-normalizes the engine's 120 Hz per-tick zone loop and never throttles direct calls
    /// from `livemods/spawns`.
    static IN_GAME_MODE_TICK: Cell<bool> = const { Cell::new(false) };
    /// Latest game-thread frame delta (seconds) recorded at `AShooterGameMode::Tick` entry.
    static LAST_GM_DELTA: Cell<f32> = const { Cell::new(1.0 / 120.0) };
    static UPDATE_ZONE_SEQ: Cell<u64> = const { Cell::new(0) };
    static TAG_FRIENDLY_SEQ: Cell<u64> = const { Cell::new(0) };
    static THROTTLED_TICK_SEQ: Cell<u64> = const { Cell::new(0) };
    static PERF_THROTTLED_SEQ: Cell<u64> = const { Cell::new(0) };
    /// Per-`UClass*` cache for `AActor::PerformanceThrottledTick`:
    /// `0` = empty non-native `BlueprintImplementableEvent` stub (no-op), `1` = has script/native body.
    static PERF_TICK_CLASS_CACHE: RefCell<FastPtrMap<u8>> = RefCell::new(FastPtrMap::new(1024));
}

#[inline]
pub(crate) fn enter_game_mode_tick(delta: f32) {
    IN_GAME_MODE_TICK.with(|c| c.set(true));
    if delta.is_finite() && delta > 0.0 {
        LAST_GM_DELTA.with(|c| c.set(delta));
    }
}

#[inline]
pub(crate) fn exit_game_mode_tick() {
    IN_GAME_MODE_TICK.with(|c| c.set(false));
}

/// Returns `true` when `URCONServer::Tick` should run on `frame` given `active_conns` connected
/// RCON clients. Active clients always tick at full rate; idle listen-only polling runs at 10 Hz.
#[inline]
pub fn rcon_should_tick(active_conns: i32, frame: u64) -> bool {
    active_conns > 0 || (frame % RCON_IDLE_STRIDE) == 0
}

/// Linear stride normalizing a once-per-frame 30 Hz maintenance loop (e.g. `UpdateZone`,
/// `TagFriendlyStructures`, `ThrottledTick`) back to exact stock 30 Hz cadence at high tick rates.
#[inline]
pub fn stock_30hz_stride(delta_s: f32) -> u64 {
    if !delta_s.is_finite() || delta_s <= 0.0 || delta_s >= STOCK_TICK_DT * 0.75 {
        return 1;
    }
    ((STOCK_TICK_DT / delta_s).round() as u64).clamp(1, 8)
}

/// Quadratic stride normalizing `AShooterGameState::Tick`'s `PerformanceThrottledTick` loop,
/// which computes `count = max(1, (int)(10.0f / DeltaSeconds))` per frame — causing calls/sec
/// to scale as `(1/dt)^2` (16x stock rate at 120 Hz: 144,000/s vs 9,000/s at 30 Hz).
#[inline]
pub fn perf_throttled_stride(delta_s: f32) -> u64 {
    let lin = stock_30hz_stride(delta_s);
    lin.saturating_mul(lin).clamp(1, 32)
}

pub(crate) extern "C" fn fast_rcon_tick(rcon: usize, gm: usize) {
    let original: extern "C" fn(usize, usize) = unsafe { std::mem::transmute(RCON_TICK_ORIG.load(Ordering::Relaxed)) };
    if rcon >= 0x10000 && active_gt_fast(BIT_THROTTLE_RCON) {
        let active_conns = unsafe { *((rcon + RCON_ACTIVE_CONNS_NUM) as *const i32) };
        if !rcon_should_tick(active_conns, gframe_counter()) {
            return;
        }
    }
    original(rcon, gm);
}

pub(crate) extern "C" fn fast_update_zone(zone: usize) -> u8 {
    let original: extern "C" fn(usize) -> u8 = unsafe { std::mem::transmute(UPDATE_ZONE_ORIG.load(Ordering::Relaxed)) };
    if active_gt_fast(BIT_THROTTLE_WORLD_LOOPS) && IN_GAME_MODE_TICK.with(|c| c.get()) {
        let stride = stock_30hz_stride(LAST_GM_DELTA.with(|c| c.get()));
        if stride > 1 {
            let seq = UPDATE_ZONE_SEQ.with(|c| {
                let n = c.get();
                c.set(n.wrapping_add(1));
                n
            });
            if (seq % stride) != 0 {
                return 0;
            }
        }
    }
    original(zone)
}

pub(crate) extern "C" fn fast_tag_friendly_structures(ch: usize) {
    let original: extern "C" fn(usize) = unsafe { std::mem::transmute(TAG_FRIENDLY_ORIG.load(Ordering::Relaxed)) };
    if active_gt_fast(BIT_THROTTLE_WORLD_LOOPS) {
        let stride = stock_30hz_stride(LAST_GM_DELTA.with(|c| c.get()));
        if stride > 1 {
            let seq = TAG_FRIENDLY_SEQ.with(|c| {
                let n = c.get();
                c.set(n.wrapping_add(1));
                n
            });
            if (seq % stride) != 0 {
                return;
            }
        }
    }
    original(ch);
}

pub(crate) extern "C" fn fast_throttled_tick(actor: usize) {
    let original: extern "C" fn(usize) = unsafe { std::mem::transmute(THROTTLED_TICK_ORIG.load(Ordering::Relaxed)) };
    if active_gt_fast(BIT_THROTTLED_TICK_GUARD()) {
        let stride = stock_30hz_stride(LAST_GM_DELTA.with(|c| c.get()));
        if stride > 1 {
            let seq = THROTTLED_TICK_SEQ.with(|c| {
                let n = c.get();
                c.set(n.wrapping_add(1));
                n
            });
            if (seq % stride) != 0 {
                return;
            }
        }
    }
    original(actor);
}

#[inline(always)]
#[allow(non_snake_case)]
fn BIT_THROTTLED_TICK_GUARD() -> u64 {
    BIT_THROTTLE_WORLD_LOOPS
}

#[inline]
unsafe fn class_has_perf_throttled_impl(actor: usize, cls: usize) -> bool {
    PERF_TICK_CLASS_CACHE.with(|cell| {
        if let Some(v) = cell.borrow().get(cls) {
            return v != 0;
        }
        let fname = unsafe { *(NAME_PERF_THROTTLED_TICK_SLOT as *const u64) };
        let find_fn: extern "C" fn(usize, u64) -> usize = unsafe { std::mem::transmute(UOBJECT_FIND_FUNCTION_CHECKED) };
        let func = find_fn(actor, fname);
        let has_impl = if func < 0x10000 {
            false
        } else {
            let flags = unsafe { *((func + UFUNCTION_FLAGS) as *const u32) };
            let script_num = unsafe { *((func + STRUCT_SCRIPT + 8) as *const i32) };
            (flags & FUNC_NATIVE) != 0 || script_num > 0
        };
        cell.borrow_mut().insert(cls, u8::from(has_impl));
        has_impl
    })
}

pub(crate) extern "C" fn fast_perf_throttled_tick(actor: usize) {
    let original: extern "C" fn(usize) = unsafe { std::mem::transmute(PERF_THROTTLED_TICK_ORIG.load(Ordering::Relaxed)) };
    if actor >= 0x10000 && active_gt_fast(BIT_THROTTLE_WORLD_LOOPS) {
        let cls = unsafe { *((actor + OBJ_CLASS) as *const usize) };
        if cls >= 0x10000 && !unsafe { class_has_perf_throttled_impl(actor, cls) } {
            return;
        }
        let stride = perf_throttled_stride(LAST_GM_DELTA.with(|c| c.get()));
        if stride > 1 {
            let seq = PERF_THROTTLED_SEQ.with(|c| {
                let n = c.get();
                c.set(n.wrapping_add(1));
                n
            });
            if (seq % stride) != 0 {
                return;
            }
        }
    }
    original(actor);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rcon_active_always_runs_idle_runs_at_10hz() {
        for f in 0..36 {
            assert!(rcon_should_tick(1, f));
            assert!(rcon_should_tick(3, f));
        }
        let idle_runs: usize = (0..120).filter(|&f| rcon_should_tick(0, f)).count();
        assert_eq!(idle_runs, 10);
    }

    #[test]
    fn stock_30hz_and_perf_throttled_strides_match_stock_rate() {
        // At 30 Hz (dt=0.0333s), no throttling.
        assert_eq!(stock_30hz_stride(1.0 / 30.0), 1);
        assert_eq!(perf_throttled_stride(1.0 / 30.0), 1);
        // At 60 Hz (dt=0.0167s), linear=2, quadratic=4.
        assert_eq!(stock_30hz_stride(1.0 / 60.0), 2);
        assert_eq!(perf_throttled_stride(1.0 / 60.0), 4);
        // At 120 Hz (dt=0.00833s), linear=4 (30/s), quadratic=16 (9,000/s instead of 144,000/s).
        assert_eq!(stock_30hz_stride(1.0 / 120.0), 4);
        assert_eq!(perf_throttled_stride(1.0 / 120.0), 16);
        // Degenerate / laggy frames stay at 1.
        assert_eq!(stock_30hz_stride(0.1), 1);
        assert_eq!(stock_30hz_stride(0.0), 1);
        assert_eq!(stock_30hz_stride(f32::NAN), 1);
    }
}

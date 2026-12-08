//! Wave 14/15 active-CPU wins: idle RCON `select()` throttling (`BIT_THROTTLE_RCON`) and
//! lock-free, TLS-free stock-30Hz rate normalization for high-tick-rate world maintenance loops
//! (`BIT_THROTTLE_WORLD_LOOPS`).
use crate::gt_cell::GtLazyCell;
use crate::{BIT_THROTTLE_RCON, BIT_THROTTLE_WORLD_LOOPS, BIT_WAVE19_OPT, BIT_WORLD_TICK_OPT, active_gt_fast};
use ark_server_abi::hash::FastPtrMap;
use ark_server_abi::offsets::{
    FUNC_NATIVE, NAME_PERF_THROTTLED_TICK_SLOT, OBJ_CLASS, RCON_ACTIVE_CONNS_NUM, STRUCT_SCRIPT,
    UFUNCTION_FLAGS, UOBJECT_FIND_FUNCTION_CHECKED,
};
use ark_server_abi::ue::gframe_counter;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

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

/// Plain static atomics updated strictly on the game thread (single RIP-relative load/store,
/// zero `__tls_get_addr@PLT` overhead across 144,000 calls/s in `PerformanceThrottledTick`).
static IN_GAME_MODE_TICK: AtomicBool = AtomicBool::new(false);
static STOCK_STRIDE_CACHE: AtomicU64 = AtomicU64::new(4);
static PERF_STRIDE_CACHE: AtomicU64 = AtomicU64::new(16);
static UPDATE_ZONE_SEQ: AtomicU64 = AtomicU64::new(0);
static TAG_FRIENDLY_SEQ: AtomicU64 = AtomicU64::new(0);
static THROTTLED_TICK_SEQ: AtomicU64 = AtomicU64::new(0);
static PERF_THROTTLED_SEQ: AtomicU64 = AtomicU64::new(0);

/// Per-`UClass*` cache for `AActor::PerformanceThrottledTick`:
/// `0` = empty non-native `BlueprintImplementableEvent` stub (no-op), `1` = has script/native body.
static PERF_TICK_CLASS_CACHE: GtLazyCell<FastPtrMap<u8>> = GtLazyCell::new();

#[inline]
pub(crate) fn enter_game_mode_tick(delta: f32) {
    IN_GAME_MODE_TICK.store(true, Ordering::Relaxed);
    if delta.is_finite() && delta > 0.0 {
        STOCK_STRIDE_CACHE.store(stock_30hz_stride(delta), Ordering::Relaxed);
        PERF_STRIDE_CACHE.store(perf_throttled_stride(delta), Ordering::Relaxed);
    }
}

#[inline]
pub(crate) fn exit_game_mode_tick() {
    IN_GAME_MODE_TICK.store(false, Ordering::Relaxed);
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

#[inline(always)]
fn next_seq(slot: &AtomicU64) -> u64 {
    let n = slot.load(Ordering::Relaxed);
    slot.store(n.wrapping_add(1), Ordering::Relaxed);
    n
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
    if active_gt_fast(BIT_THROTTLE_WORLD_LOOPS)
        && !active_gt_fast(BIT_WAVE19_OPT)
        && IN_GAME_MODE_TICK.load(Ordering::Relaxed)
    {
        let stride = STOCK_STRIDE_CACHE.load(Ordering::Relaxed);
        if stride > 1 && (next_seq(&UPDATE_ZONE_SEQ) % stride) != 0 {
            return 0;
        }
    }
    original(zone)
}

pub(crate) extern "C" fn fast_tag_friendly_structures(ch: usize) {
    let original: extern "C" fn(usize) = unsafe { std::mem::transmute(TAG_FRIENDLY_ORIG.load(Ordering::Relaxed)) };
    if active_gt_fast(BIT_THROTTLE_WORLD_LOOPS) && !active_gt_fast(BIT_WAVE19_OPT) {
        let stride = STOCK_STRIDE_CACHE.load(Ordering::Relaxed);
        if stride > 1 && (next_seq(&TAG_FRIENDLY_SEQ) % stride) != 0 {
            return;
        }
    }
    original(ch);
}

pub(crate) extern "C" fn fast_throttled_tick(actor: usize) {
    let original: extern "C" fn(usize) = unsafe { std::mem::transmute(THROTTLED_TICK_ORIG.load(Ordering::Relaxed)) };
    if active_gt_fast(BIT_THROTTLE_WORLD_LOOPS) && !active_gt_fast(BIT_WORLD_TICK_OPT) {
        let stride = STOCK_STRIDE_CACHE.load(Ordering::Relaxed);
        if stride > 1 && (next_seq(&THROTTLED_TICK_SEQ) % stride) != 0 {
            return;
        }
    }
    original(actor);
}

#[inline]
unsafe fn class_has_perf_throttled_impl(actor: usize, cls: usize) -> bool {
    let cache = unsafe { PERF_TICK_CLASS_CACHE.get_or_init(|| FastPtrMap::new(1024)) };
    if let Some(v) = cache.get(cls) {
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
    cache.insert(cls, u8::from(has_impl));
    has_impl
}

pub(crate) extern "C" fn fast_perf_throttled_tick(actor: usize) {
    let original: extern "C" fn(usize) = unsafe { std::mem::transmute(PERF_THROTTLED_TICK_ORIG.load(Ordering::Relaxed)) };
    if actor >= 0x10000 && active_gt_fast(BIT_THROTTLE_WORLD_LOOPS) {
        // When Wave 17 (`BIT_WORLD_TICK_OPT`) already normalizes `AShooterGameState::Tick` to stock
        // 30 Hz, the caller loop runs at exact stock 9,000/s — don't double-throttle real impls.
        if !active_gt_fast(BIT_WORLD_TICK_OPT) {
            let stride = PERF_STRIDE_CACHE.load(Ordering::Relaxed);
            if stride > 1 && (next_seq(&PERF_THROTTLED_SEQ) % stride) != 0 {
                return;
            }
        }
        let cls = unsafe { *((actor + OBJ_CLASS) as *const usize) };
        if cls >= 0x10000 && !unsafe { class_has_perf_throttled_impl(actor, cls) } {
            return;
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

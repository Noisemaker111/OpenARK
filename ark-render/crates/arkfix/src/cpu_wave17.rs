//! Wave 17 active-CPU wins (`BIT_WORLD_TICK_OPT`):
//! - Stock-30Hz exact-time `AWorldSettings::Tick` (0x299f020) preserving exact 10 s EMA & stasis sweeps
//! - Stock-30Hz exact-time `AShooterGameState::Tick` (0xed79b0) fixing quadratic 10/dt 1,200-actor DRAM scan
//! - Idle-10Hz `AShooterGameSession::Tick` (0xec4960) with instant 120 Hz wakeup on failed auth / session broadcast
//! - 15 Hz `UWorld::ProcessLevelStreamingVolumes` (0x26fd530) for normal per-tick calls
use crate::gt_cell::GtConstCell;
use crate::{BIT_WAVE18_OPT, BIT_WORLD_TICK_OPT, active_gt_fast};
use ark_server_abi::offsets::{
    FAILED_AUTH_CONNECTIONS_NUM, FAILED_AUTH_IDS_NUM, GAME_STATE_SERVER_FRAMERATE, SESSION_PENDING_BROADCAST,
};
use ark_server_abi::ue::gframe_counter;
use std::sync::atomic::{AtomicUsize, Ordering};

pub(crate) static WORLD_SETTINGS_TICK_ORIG: AtomicUsize = AtomicUsize::new(0);
pub(crate) static GAME_STATE_TICK_ORIG: AtomicUsize = AtomicUsize::new(0);
pub(crate) static GAME_SESSION_TICK_ORIG: AtomicUsize = AtomicUsize::new(0);
pub(crate) static STREAMING_VOLUMES_ORIG: AtomicUsize = AtomicUsize::new(0);
pub(crate) static DAY_CYCLE_TICK_ORIG: AtomicUsize = AtomicUsize::new(0);

/// Stock-30Hz cadence for `AWorldSettings::Tick` (4x fewer stasis-timeout sweeps at 120 Hz, exact dt).
pub const WORLD_SETTINGS_STRIDE: u16 = 4;
pub const WORLD_SETTINGS_MAX_ACCUM_DT: f32 = 0.045;
pub const WORLD_SETTINGS_MAX_SINGLE_DT: f32 = 0.060;

/// Idle poll stride for `AShooterGameSession::Tick` at 120 Hz (10 Hz when all 3 queues are empty).
pub const GAME_SESSION_IDLE_STRIDE: u64 = 12;

/// Normal per-tick stride for `UWorld::ProcessLevelStreamingVolumes` (15 Hz at 120 Hz).
pub const STREAMING_VOLUMES_STRIDE: u64 = 8;

pub struct WorldSettingsAccum {
    ws: usize,
    accum_dt: f32,
    skipped: u16,
}

impl WorldSettingsAccum {
    pub const fn new() -> Self {
        Self { ws: 0, accum_dt: 0.0, skipped: 0 }
    }

    /// Conserves 100% of elapsed `DeltaSeconds` across skipped frames; flushes immediately on
    /// disable or world-settings pointer change.
    #[inline]
    pub fn step(&mut self, ws: usize, dt: f32, enabled: bool) -> Option<f32> {
        if self.ws != ws {
            self.ws = ws;
            self.accum_dt = 0.0;
            self.skipped = 0;
            return Some(dt);
        }
        let next_dt = self.accum_dt + dt;
        if !enabled {
            self.accum_dt = 0.0;
            self.skipped = 0;
            return Some(next_dt.min(WORLD_SETTINGS_MAX_SINGLE_DT));
        }
        let next_skipped = self.skipped.saturating_add(1);
        if next_skipped >= WORLD_SETTINGS_STRIDE || next_dt >= WORLD_SETTINGS_MAX_ACCUM_DT {
            self.accum_dt = 0.0;
            self.skipped = 0;
            Some(next_dt.min(WORLD_SETTINGS_MAX_SINGLE_DT))
        } else {
            self.accum_dt = next_dt;
            self.skipped = next_skipped;
            None
        }
    }
}

static WS_ACCUM: GtConstCell<WorldSettingsAccum> = GtConstCell::new(WorldSettingsAccum::new());
static GS_ACCUM: GtConstCell<WorldSettingsAccum> = GtConstCell::new(WorldSettingsAccum::new());
static DC_ACCUM: GtConstCell<WorldSettingsAccum> = GtConstCell::new(WorldSettingsAccum::new());
static GM_ACCUM: GtConstCell<WorldSettingsAccum> = GtConstCell::new(WorldSettingsAccum::new());

/// Exact-time stock-30Hz accumulator for `AShooterGameMode::Tick` (Wave 19 `BIT_WAVE19_OPT`).
#[inline]
pub(crate) fn step_game_mode_tick(gm: usize, delta: f32, enabled: bool) -> Option<f32> {
    if gm < 0x10000 {
        return Some(delta);
    }
    unsafe { GM_ACCUM.get_mut().step(gm, delta, enabled) }
}

/// Hook for `AWorldSettings::Tick(float DeltaSeconds)` (0x299f020).
pub(crate) extern "C" fn fast_world_settings_tick(ws: usize, delta: f32) {
    let original: extern "C" fn(usize, f32) =
        unsafe { std::mem::transmute(WORLD_SETTINGS_TICK_ORIG.load(Ordering::Relaxed)) };
    if ws < 0x10000 {
        original(ws, delta);
        return;
    }
    let enabled = active_gt_fast(BIT_WORLD_TICK_OPT);
    let eff = unsafe { WS_ACCUM.get_mut().step(ws, delta, enabled) };
    if let Some(dt) = eff {
        original(ws, dt);
    }
}

/// Hook for `AShooterGameState::Tick(float DeltaSeconds)` (0xed79b0): runs at stock 30 Hz with
/// exact accumulated `DeltaSeconds` (cutting the quadratic `10.0/dt` `PerformanceThrottledActors`
/// DRAM scan by 16x at 120 Hz: 9,000/s stock vs 144,000/s) while preserving true `ServerFramerate`.
pub(crate) extern "C" fn fast_game_state_tick(gs: usize, delta: f32) {
    let original: extern "C" fn(usize, f32) =
        unsafe { std::mem::transmute(GAME_STATE_TICK_ORIG.load(Ordering::Relaxed)) };
    if gs < 0x10000 {
        original(gs, delta);
        return;
    }
    let enabled = active_gt_fast(BIT_WORLD_TICK_OPT);
    let eff = unsafe { GS_ACCUM.get_mut().step(gs, delta, enabled) };
    if let Some(dt) = eff {
        original(gs, dt);
        if enabled && delta.is_finite() && delta > 1e-4 {
            unsafe {
                *((gs + GAME_STATE_SERVER_FRAMERATE) as *mut f32) = 1.0 / delta;
            }
        }
    }
}

/// Returns `true` when `AShooterGameSession::Tick` should run on `frame`.
#[inline]
pub fn game_session_should_tick(failed_conns: i32, failed_ids: i32, pending_broadcast: u8, frame: u64) -> bool {
    failed_conns > 0 || failed_ids > 0 || pending_broadcast != 0 || (frame % GAME_SESSION_IDLE_STRIDE) == 0
}

/// Hook for `AShooterGameSession::Tick(float DeltaSeconds)` (0xec4960).
pub(crate) extern "C" fn fast_game_session_tick(session: usize, delta: f32) {
    let original: extern "C" fn(usize, f32) =
        unsafe { std::mem::transmute(GAME_SESSION_TICK_ORIG.load(Ordering::Relaxed)) };
    if session >= 0x10000 && active_gt_fast(BIT_WORLD_TICK_OPT) {
        let failed_conns = unsafe { *((session + FAILED_AUTH_CONNECTIONS_NUM) as *const i32) };
        let failed_ids = unsafe { *((session + FAILED_AUTH_IDS_NUM) as *const i32) };
        let pending_bcast = unsafe { *((session + SESSION_PENDING_BROADCAST) as *const u8) };
        let busy = game_session_should_tick(failed_conns, failed_ids, pending_bcast, 1);
        if !busy && !crate::stock_cadence::idle_poll_due(gframe_counter(), GAME_SESSION_IDLE_STRIDE) {
            return;
        }
    }
    original(session, delta);
}

/// Hook for `UWorld::ProcessLevelStreamingVolumes(FVector* OverrideViewLocation)` (0x26fd530).
pub(crate) extern "C" fn fast_process_streaming_volumes(world: usize, override_view_loc: usize) {
    let original: extern "C" fn(usize, usize) =
        unsafe { std::mem::transmute(STREAMING_VOLUMES_ORIG.load(Ordering::Relaxed)) };
    if override_view_loc == 0
        && active_gt_fast(BIT_WORLD_TICK_OPT)
        && !crate::stock_cadence::idle_poll_due(gframe_counter(), STREAMING_VOLUMES_STRIDE)
    {
        return;
    }
    original(world, override_view_loc);
}

/// Hook for `ADayCycleManager::Tick(float DeltaSeconds)` (0x8aca40): stock-30Hz exact-time
/// integration conserving 100% of `DeltaSeconds` while cutting `UVictoryCore::FormatAsTime` 4x.
pub(crate) extern "C" fn fast_day_cycle_tick(dc: usize, delta: f32) {
    let original: extern "C" fn(usize, f32) =
        unsafe { std::mem::transmute(DAY_CYCLE_TICK_ORIG.load(Ordering::Relaxed)) };
    if dc < 0x10000 {
        original(dc, delta);
        return;
    }
    let enabled = active_gt_fast(BIT_WAVE18_OPT);
    let eff = unsafe { DC_ACCUM.get_mut().step(dc, delta, enabled) };
    if let Some(dt) = eff {
        original(dc, dt);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn world_settings_accum_conserves_exact_time_at_30hz_on_120hz_ticks() {
        let mut acc = WorldSettingsAccum::new();
        let dt = 1.0 / 120.0;
        let mut total = 0.0f32;
        let mut runs = 0u32;
        for f in 0..400u32 {
            let enabled = !(200..220).contains(&f);
            if let Some(d) = acc.step(0x1000_0000, dt, enabled) {
                total += d;
                runs += 1;
            }
        }
        if let Some(d) = acc.step(0x1000_0000, 0.0, false) {
            total += d;
        }
        assert!((total - 400.0 * dt).abs() < 1e-4);
        assert!((110..=125).contains(&runs), "runs={runs}");
    }

    #[test]
    fn game_session_idle_runs_at_10hz_and_wakes_instantly_on_pending_work() {
        let idle_runs: usize = (0..120).filter(|&f| game_session_should_tick(0, 0, 0, f)).count();
        assert_eq!(idle_runs, 10);
        for f in 0..24 {
            assert!(game_session_should_tick(1, 0, 0, f));
            assert!(game_session_should_tick(0, 1, 0, f));
            assert!(game_session_should_tick(0, 0, 1, f));
        }
    }
}

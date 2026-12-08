//! Wave 12 CPU optimizations: decoupled 30 Hz rigid-body `FPhysScene::TickPhysScene` and
//! 25 ms idle poll cadence for background `OnlineAsyncTaskManager` / `FMessageBus` threads.
use crate::gt_cell::GtConstCell;
use crate::tick_exec::release_graph_event;
use crate::{BIT_IDLE_EVENT_POLL, BIT_PHYSX_30HZ, BIT_WAVE18_OPT, BIT_WAVE22_OPT, active, active_gt_fast};
use ark_server_abi::offsets::{
    PHYS_SCENE_COMPLETION_END, PHYS_SCENE_FRAME_TIME, PHYS_SCENE_MAX_DELTA, PHYS_SCENE_RUNNING_SYNC,
};
use ark_server_abi::ue::gframe_counter;
use std::cell::Cell;
use std::sync::atomic::{AtomicUsize, Ordering};

pub(crate) static PHYS_TICK_SCENE_ORIG: AtomicUsize = AtomicUsize::new(0);
pub(crate) static PHYS_END_FRAME_ORIG: AtomicUsize = AtomicUsize::new(0);
pub(crate) static FEVENT_WAIT_ORIG: AtomicUsize = AtomicUsize::new(0);

/// Run rigid-body `PxScene::simulate` at 30 Hz (stride 4 at 120 Hz server tick, matching stock
/// ARK's 30 Hz physics step) while keeping Scene Queries (`CharacterMovement`, `hitreg`) at 120 Hz.
pub const PHYSX_SYNC_STRIDE: u16 = 4;
/// Wave 22: when `Sc::Scene` has 0 active dynamic rigid bodies (`active_tot == active_kin`) and
/// the 0.5 s post-dynamic grace window has elapsed, step kinematic-only `PST_Sync` at 5 Hz
/// (stride 24) or completely idle (`active_tot == 0`) at 2 Hz (stride 60) with single-step dt cap.
/// Any waking dynamic rigid body (ragdoll, boulder, destructible) immediately increments
/// `Sc::Scene::mActiveBodies.mSize > mActiveKinematicBodyCount` (verified in `NpRigidDynamic::wakeUp`)
/// and wakes `PST_Sync` back to full stock 30 Hz on frame 0 (0 ms latency).
pub const PHYSX_SYNC_KIN_ONLY_STRIDE: u16 = 24;
pub const PHYSX_SYNC_IDLE_STRIDE: u16 = 60;
pub const PHYSX_SYNC_DYN_GRACE_FRAMES: u64 = 60;
pub const PHYSX_SYNC_IDLE_STEP_DT: f32 = 1.0 / 30.0;
pub const PHYSX_SYNC_MAX_ACCUM_DT: f32 = 0.045;
pub const PHYSX_SYNC_MAX_SINGLE_DT: f32 = 0.060;

/// Minimum wait timeout (ms) for idle background poll threads (`OnlineA-skSteam`, `FMessag-.Router`).
/// `Trigger()` still wakes these threads in <0.01 ms on real work; only empty-queue polling slows
/// from ~1,000 Hz to 40 Hz.
pub const BACKGROUND_POLL_WAIT_MS: u32 = 25;
pub const BACKGROUND_POLL_WAIT_WAVE18_MS: u32 = 100;

#[derive(Default)]
pub struct PhysSyncAccum {
    accum_dt: f32,
    skipped: u16,
    hot_until_frame: u64,
    pub skipped_this_frame: bool,
}

impl PhysSyncAccum {
    /// Steps the exact-time PhysX sync accumulator. Returns `Some(eff_dt)` when `PST_Sync` should
    /// simulate this frame, or `None` when this frame can skip `simulate`/`EndFrame`.
    #[cfg(test)]
    #[inline]
    pub fn step(&mut self, dt: f32, max_dt: f32, enabled: bool) -> Option<f32> {
        self.step_dynamic(dt, max_dt, enabled, false, 1, 0, 0)
    }

    /// Wave 22 dynamic-aware `PST_Sync` step: keeps exact 30 Hz whenever any dynamic rigid body
    /// is awake (`active_tot > active_kin`) or within `PHYSX_SYNC_DYN_GRACE_FRAMES`, and steps
    /// kinematic-only / zero-active scenes at 5 Hz / 2 Hz with instant frame-0 dynamic wakeup.
    #[inline]
    pub fn step_dynamic(
        &mut self,
        dt: f32,
        max_dt: f32,
        enabled: bool,
        dynamic_aware: bool,
        active_tot: u32,
        active_kin: u32,
        frame: u64,
    ) -> Option<f32> {
        let cap = if max_dt.is_finite() && max_dt > 0.005 {
            max_dt.min(PHYSX_SYNC_MAX_SINGLE_DT)
        } else {
            PHYSX_SYNC_MAX_SINGLE_DT
        };
        let next_dt = self.accum_dt + dt;
        if !enabled {
            self.accum_dt = 0.0;
            self.skipped = 0;
            self.skipped_this_frame = false;
            return Some(next_dt.min(cap));
        }
        let active_dyn = active_tot.saturating_sub(active_kin);
        if dynamic_aware && active_dyn > 0 {
            let was_idle = frame > self.hot_until_frame;
            self.hot_until_frame = frame.saturating_add(PHYSX_SYNC_DYN_GRACE_FRAMES);
            if was_idle {
                // Instant frame-0 wakeup on new ragdoll / boulder / dynamic rigid body!
                self.accum_dt = 0.0;
                self.skipped = 0;
                self.skipped_this_frame = false;
                return Some(dt.min(cap));
            }
        }
        let next_skipped = self.skipped.saturating_add(1);
        if dynamic_aware && active_dyn == 0 && frame > self.hot_until_frame {
            let target_stride = if active_kin > 0 {
                PHYSX_SYNC_KIN_ONLY_STRIDE
            } else {
                PHYSX_SYNC_IDLE_STRIDE
            };
            if next_skipped >= target_stride {
                self.accum_dt = 0.0;
                self.skipped = 0;
                self.skipped_this_frame = false;
                Some(next_dt.min(PHYSX_SYNC_IDLE_STEP_DT).min(cap))
            } else {
                self.accum_dt = next_dt.min(PHYSX_SYNC_IDLE_STEP_DT);
                self.skipped = next_skipped;
                self.skipped_this_frame = true;
                None
            }
        } else if next_skipped >= PHYSX_SYNC_STRIDE || next_dt >= PHYSX_SYNC_MAX_ACCUM_DT || next_dt >= cap * 0.9 {
            self.accum_dt = 0.0;
            self.skipped = 0;
            self.skipped_this_frame = false;
            Some(next_dt.min(cap))
        } else {
            self.accum_dt = next_dt;
            self.skipped = next_skipped;
            self.skipped_this_frame = true;
            None
        }
    }
}

static PHYS_SYNC_ACCUM: GtConstCell<PhysSyncAccum> = GtConstCell::new(PhysSyncAccum {
    accum_dt: 0.0,
    skipped: 0,
    hot_until_frame: 0,
    skipped_this_frame: false,
});

thread_local! {
    // 0 = unknown, 1 = normal thread, 2 = background polling thread (OnlineA-skSteam / FMessag-.Router)
    static THREAD_POLL_KIND: Cell<u8> = const { Cell::new(0) };
}

static PHYS_SYNC_SCENE_CACHE: GtConstCell<(u32, usize)> = GtConstCell::new((u32::MAX, 0));

/// Hook for `FPhysScene::TickPhysScene(uint32 SceneType, FGraphEventRef& InOutCompletionEvent)` (0x2c79ab0).
pub(crate) extern "C" fn phys_tick_scene(phys_scene: usize, scene_type: u32, completion_ev: *mut usize) {
    let original: extern "C" fn(usize, u32, *mut usize) =
        unsafe { std::mem::transmute(PHYS_TICK_SCENE_ORIG.load(Ordering::Relaxed)) };
    if scene_type != 0 || phys_scene < 0x10000 {
        original(phys_scene, scene_type, completion_ev);
        return;
    }
    unsafe {
        if *((phys_scene + PHYS_SCENE_RUNNING_SYNC) as *const u8) != 0 {
            original(phys_scene, scene_type, completion_ev);
            return;
        }
        let enabled = active_gt_fast(BIT_PHYSX_30HZ);
        let wave22 = enabled && active_gt_fast(BIT_WAVE22_OPT);
        let (active_tot, active_kin) = if wave22 {
            let scene_idx = *((phys_scene + 0x20) as *const u32);
            let cache = PHYS_SYNC_SCENE_CACHE.get_mut();
            let px_scene = if cache.0 == scene_idx && cache.1 >= 0x10000 {
                cache.1
            } else {
                let p = crate::physx::lookup_px_scene(scene_idx);
                if p >= 0x10000 {
                    *cache = (scene_idx, p);
                }
                p
            };
            if px_scene >= 0x10000 {
                let sc = px_scene + 0x20;
                (*((sc + 0x28) as *const u32), *((sc + 0x30) as *const u32))
            } else {
                (1, 0)
            }
        } else {
            (1, 0)
        };
        let dt = *((phys_scene + PHYS_SCENE_FRAME_TIME) as *const f32);
        let max_dt = *((phys_scene + PHYS_SCENE_MAX_DELTA) as *const f32);
        let eff = PHYS_SYNC_ACCUM
            .get_mut()
            .step_dynamic(dt, max_dt, enabled, wave22, active_tot, active_kin, gframe_counter());
        match eff {
            Some(eff_dt) => {
                *((phys_scene + PHYS_SCENE_FRAME_TIME) as *mut f32) = eff_dt;
                original(phys_scene, scene_type, completion_ev);
            }
            None => {
                if !completion_ev.is_null() {
                    let ev = *completion_ev;
                    if ev != 0 {
                        *completion_ev = 0;
                        release_graph_event(ev);
                    }
                }
            }
        }
    }
}

/// Hook for `FPhysScene::EndFrame()` (0x2c76b90): skips `ProcessPhysScene` and
/// `DispatchPhysNotifications` on frames where `PST_Sync` was skipped by `phys_tick_scene`.
pub(crate) extern "C" fn phys_end_frame(phys_scene: usize) {
    let original: extern "C" fn(usize) = unsafe { std::mem::transmute(PHYS_END_FRAME_ORIG.load(Ordering::Relaxed)) };
    if phys_scene >= 0x10000 {
        let skipped = unsafe {
            let st = PHYS_SYNC_ACCUM.get_mut();
            let s = st.skipped_this_frame;
            st.skipped_this_frame = false;
            s
        };
        if skipped && unsafe { *((phys_scene + PHYS_SCENE_RUNNING_SYNC) as *const u8) } == 0 {
            unsafe {
                let ev_ptr = (phys_scene + PHYS_SCENE_COMPLETION_END) as *mut usize;
                let ev = *ev_ptr;
                if ev != 0 {
                    *ev_ptr = 0;
                    release_graph_event(ev);
                }
            }
            return;
        }
    }
    original(phys_scene);
}

#[inline]
pub fn classify_poll_thread_name(comm: &str) -> bool {
    let trimmed = comm.trim();
    trimmed.starts_with("OnlineA") || trimmed.starts_with("FMessag")
}

#[cold]
fn detect_poll_thread() -> u8 {
    let is_bg = std::fs::read_to_string("/proc/thread-self/comm")
        .ok()
        .is_some_and(|s| classify_poll_thread_name(&s));
    if is_bg { 2 } else { 1 }
}

/// Hook for `FEventPThread::Wait(uint32 WaitTimeMs, bool bIgnoreThreadIdleStats)` (0x1b10d40).
/// Widens 1-10 ms empty-queue poll timeouts on `OnlineA-skSteam` & `FMessag-.Router` to 25 ms
/// without adding latency to real `Trigger()` wakeups.
pub(crate) extern "C" fn fevent_wait(event: usize, mut wait_ms: u32, ignore_idle: u8) -> u8 {
    if (1..=10).contains(&wait_ms) && active(BIT_IDLE_EVENT_POLL) {
        let kind = THREAD_POLL_KIND.with(|c| {
            let k = c.get();
            if k != 0 {
                return k;
            }
            let d = detect_poll_thread();
            c.set(d);
            d
        });
        if kind == 2 {
            wait_ms = if active(BIT_WAVE18_OPT) {
                BACKGROUND_POLL_WAIT_WAVE18_MS
            } else {
                BACKGROUND_POLL_WAIT_MS
            };
        }
    }
    let original: extern "C" fn(usize, u32, u8) -> u8 =
        unsafe { std::mem::transmute(FEVENT_WAIT_ORIG.load(Ordering::Relaxed)) };
    original(event, wait_ms, ignore_idle)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phys_sync_accum_conserves_exact_time_and_runs_at_30hz_on_120hz_ticks() {
        let mut acc = PhysSyncAccum::default();
        let dt = 1.0 / 120.0;
        let mut total = 0.0f32;
        let mut runs = 0u32;
        for f in 0..400u32 {
            let enabled = !(200..220).contains(&f);
            if let Some(d) = acc.step(dt, 0.06, enabled) {
                assert!(!acc.skipped_this_frame);
                total += d;
                runs += 1;
            } else {
                assert!(acc.skipped_this_frame);
            }
        }
        if let Some(d) = acc.step(0.0, 0.06, false) {
            total += d;
        }
        let expected = 400.0 * dt;
        assert!((total - expected).abs() < 1e-4, "total={total} expected={expected}");
        // 380 enabled frames @ stride 4 = 95 runs + 20 disabled frames = ~115 runs.
        assert!((110..=125).contains(&runs), "unexpected runs={runs}");
    }

    #[test]
    fn poll_thread_classifier_only_matches_online_and_message_bus() {
        assert!(classify_poll_thread_name("OnlineA-skSteam\n"));
        assert!(classify_poll_thread_name("FMessag-.Router\n"));
        assert!(!classify_poll_thread_name("ShooterGameServ\n"));
        assert!(!classify_poll_thread_name("TaskGraphNP 0\n"));
    }

    #[test]
    fn wave22_dynamic_phys_sync_steps_at_2hz_idle_5hz_kin_and_wakes_frame0_on_dynamic_body() {
        let mut acc = PhysSyncAccum::default();
        let dt = 1.0 / 120.0;
        // 120 idle frames (active_tot=0, active_kin=0) -> exactly 2 runs (2 Hz).
        let mut idle_runs = 0u32;
        for f in 1..=120u64 {
            if let Some(d) = acc.step_dynamic(dt, 0.06, true, true, 0, 0, f) {
                assert!(d <= PHYSX_SYNC_IDLE_STEP_DT + 1e-6);
                idle_runs += 1;
            }
        }
        assert_eq!(idle_runs, 2, "expected 2 Hz when active_tot == 0");

        // 120 kinematic-only frames (active_tot=12, active_kin=12) -> exactly 5 runs (5 Hz).
        let mut kin_runs = 0u32;
        for f in 121..=240u64 {
            if let Some(d) = acc.step_dynamic(dt, 0.06, true, true, 12, 12, f) {
                assert!(d <= PHYSX_SYNC_IDLE_STEP_DT + 1e-6);
                kin_runs += 1;
            }
        }
        assert_eq!(kin_runs, 5, "expected 5 Hz when only kinematics active");

        // Frame 241: a dynamic rigid body (ragdoll/boulder) wakes up -> MUST fire on frame 241 immediately!
        let wake = acc.step_dynamic(dt, 0.06, true, true, 13, 12, 241);
        assert!(wake.is_some(), "dynamic rigid body must wake PST_Sync on frame 0 with 0 ms latency");
        assert!(!acc.skipped_this_frame);

        // Next 60 grace frames even after dynamic sleeps -> stays at full stock 30 Hz (15 runs).
        let mut grace_runs = 0u32;
        for f in 242..=301u64 {
            if acc.step_dynamic(dt, 0.06, true, true, 0, 0, f).is_some() {
                grace_runs += 1;
            }
        }
        assert_eq!(grace_runs, 15, "expected 30 Hz during 60-frame dynamic settle grace window");
    }
}

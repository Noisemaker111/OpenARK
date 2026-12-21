//! Lock-free camera snapshot: `visfix` publishes the primary game view's frustum from the render
//! thread every frame, and the game thread reads it (~15 ns) to rank map sublevels for streaming
//! prefetch (`loadfix::stream_file::prefetch`). It only orders downloads; it never changes what the
//! game simulates or draws.
//!
// DEAD-END: unseen-actor skips skipped behavior (Jon 12/13); +26.5% RTX 3070 FPS (9df5a1e) but far/offscreen dinos froze until near: skeletal/skinned/cloth/IK anim, SimulatedProxy + idle Authority movement, particles, stencil, dino HUD, unseen tex mips, shadow-frustum capture.
//!
//! Disable the snapshot with `-noarkvisoracle` / `-noarkcpufix` or `ARK_OPT_DISABLE=vis_oracle`.

pub mod math;

use std::cell::UnsafeCell;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering, fence};

use crate::vis_oracle::math::{MAX_CAMERA_PLANE_GROUPS, PlaneGroup, frustum_intersect_sphere_box};

/// Conservative margin (UU = cm) added to bounding radius when testing frustum intersection on the
/// game thread to absorb one frame of camera rotation.
pub const FRUSTUM_SAFETY_MARGIN_UU: f32 = 40.0;

/// Lock-free snapshot of the current frame's camera frustum.
#[derive(Clone, Copy)]
pub struct VisibilitySnapshot {
    pub valid: bool,
    pub view_origin: [f32; 3],
    pub view_groups: [PlaneGroup; MAX_CAMERA_PLANE_GROUPS],
    pub num_view_groups: usize,
    pub world_time: f64,
    pub camera_cut: bool,
    pub frame_gen: u64,
}

impl VisibilitySnapshot {
    pub const EMPTY: Self = Self {
        valid: false,
        view_origin: [0.0; 3],
        view_groups: [PlaneGroup::ZERO; MAX_CAMERA_PLANE_GROUPS],
        num_view_groups: 0,
        world_time: 0.0,
        camera_cut: false,
        frame_gen: 0,
    };

    /// Tests whether world bounds `(origin, radius, extent)` intersect the camera frustum
    /// (padded by `FRUSTUM_SAFETY_MARGIN_UU`). An empty snapshot counts everything as in view.
    #[inline]
    pub fn in_camera_frustum(&self, origin: [f32; 3], radius: f32, extent: [f32; 3]) -> bool {
        if !self.valid || self.num_view_groups == 0 {
            return true;
        }
        let padded_r = radius + FRUSTUM_SAFETY_MARGIN_UU;
        let padded_e = [
            extent[0] + FRUSTUM_SAFETY_MARGIN_UU,
            extent[1] + FRUSTUM_SAFETY_MARGIN_UU,
            extent[2] + FRUSTUM_SAFETY_MARGIN_UU,
        ];
        frustum_intersect_sphere_box(&self.view_groups[..self.num_view_groups], origin, padded_r, padded_e)
    }
}

/// Seqlock holding the live `VisibilitySnapshot`. The render thread is the sole writer; the game
/// thread reads with zero locks.
struct SnapshotSeqlock {
    seq: AtomicU64,
    data: UnsafeCell<VisibilitySnapshot>,
}
unsafe impl Sync for SnapshotSeqlock {}

impl SnapshotSeqlock {
    const fn new() -> Self {
        Self { seq: AtomicU64::new(0), data: UnsafeCell::new(VisibilitySnapshot::EMPTY) }
    }

    #[inline]
    fn write_with(&self, f: impl FnOnce(&mut VisibilitySnapshot)) {
        let s = self.seq.load(Ordering::Relaxed);
        self.seq.store(s.wrapping_add(1), Ordering::Release);
        fence(Ordering::AcqRel);
        unsafe { f(&mut *self.data.get()) };
        fence(Ordering::Release);
        self.seq.store(s.wrapping_add(2), Ordering::Release);
    }

    #[inline]
    fn read(&self) -> VisibilitySnapshot {
        for _ in 0..8 {
            let s1 = self.seq.load(Ordering::Acquire);
            if (s1 & 1) != 0 {
                core::hint::spin_loop();
                continue;
            }
            let snap = unsafe { *self.data.get() };
            fence(Ordering::Acquire);
            let s2 = self.seq.load(Ordering::Acquire);
            if s1 == s2 {
                return snap;
            }
        }
        VisibilitySnapshot::EMPTY
    }
}

static SNAPSHOT: SnapshotSeqlock = SnapshotSeqlock::new();
static INSTALLED: AtomicBool = AtomicBool::new(false);

/// Lock-free read of the latest published camera snapshot (~15 ns).
#[inline]
pub fn latest_snapshot() -> VisibilitySnapshot {
    SNAPSHOT.read()
}

/// Publishes the primary game view's camera frustum, origin and world time from
/// `visfix::frustum::hook_frustum_cull` (no extra frustum math).
pub fn publish_camera_view(view_origin: [f32; 3], groups: &[PlaneGroup], world_time: f64, camera_cut: bool) {
    if !INSTALLED.load(Ordering::Relaxed) || !crate::opt_registry::is_enabled(crate::opt_registry::ids::VIS_ORACLE) {
        if SNAPSHOT.read().valid {
            SNAPSHOT.write_with(|s| *s = VisibilitySnapshot::EMPTY);
        }
        return;
    }
    if groups.is_empty() {
        return;
    }
    let n = groups.len().min(MAX_CAMERA_PLANE_GROUPS);
    SNAPSHOT.write_with(|s| {
        s.valid = true;
        s.view_origin = view_origin;
        s.view_groups[..n].copy_from_slice(&groups[..n]);
        s.num_view_groups = n;
        s.world_time = world_time;
        s.camera_cut = camera_cut;
        s.frame_gen = s.frame_gen.wrapping_add(1);
    });
}

pub fn install() {
    if !crate::in_shootergame() || crate::has_switch("-noarkcpufix") || crate::has_switch("-noarkvisoracle") {
        crate::log("vis_oracle: camera snapshot disabled by -noarkvisoracle/-noarkcpufix");
        return;
    }
    if !INSTALLED.swap(true, Ordering::AcqRel) {
        crate::log("vis_oracle: camera snapshot for streaming prefetch active (no gameplay hooks)");
    }
}

pub fn on_deactivate() {
    INSTALLED.store(false, Ordering::Release);
    SNAPSHOT.write_with(|s| *s = VisibilitySnapshot::EMPTY);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vis_oracle::math::frustum_intersect_sphere_box_scalar;

    /// Axis-aligned camera frustum looking along `+X` from the origin: inside when
    /// `x in [10, 5000]`, `|y| <= x`, `|z| <= x` (UE4 outward-normal convention).
    fn make_forward_x_snapshot(world_time: f64) -> VisibilitySnapshot {
        let inv_s2 = std::f32::consts::FRAC_1_SQRT_2;
        let g0 = PlaneGroup::from_planes(&[
            [-1.0, 0.0, 0.0, -10.0],
            [1.0, 0.0, 0.0, 5000.0],
            [-inv_s2, inv_s2, 0.0, 0.0],
            [-inv_s2, -inv_s2, 0.0, 0.0],
        ]);
        let g1 = PlaneGroup::from_planes(&[[-inv_s2, 0.0, inv_s2, 0.0], [-inv_s2, 0.0, -inv_s2, 0.0]]);
        let mut s = VisibilitySnapshot::EMPTY;
        s.valid = true;
        s.view_groups[0] = g0;
        s.view_groups[1] = g1;
        s.num_view_groups = 2;
        s.world_time = world_time;
        s
    }

    #[test]
    fn camera_frustum_includes_front_and_excludes_behind() {
        let snap = make_forward_x_snapshot(1.0);
        assert!(snap.in_camera_frustum([1000.0, 0.0, 0.0], 80.0, [50.0; 3]));
        assert!(!snap.in_camera_frustum([-1000.0, 0.0, 0.0], 80.0, [50.0; 3]));
        assert!(VisibilitySnapshot::EMPTY.in_camera_frustum([-1000.0, 0.0, 0.0], 1.0, [1.0; 3]), "empty = all in view");
    }

    #[test]
    fn sse2_and_scalar_frustum_tests_match_across_1000_trials() {
        let mut seed: u64 = 0x1234_5678_9abc_def0;
        let mut next_f = || -> f32 {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (((seed >> 33) as u32) as f32 / (u32::MAX as f32)) * 2.0 - 1.0
        };
        let snap = make_forward_x_snapshot(50.0);
        for _ in 0..1000 {
            let origin = [next_f() * 6000.0, next_f() * 6000.0, next_f() * 6000.0];
            let extent = [next_f().abs() * 300.0 + 1.0, next_f().abs() * 300.0 + 1.0, next_f().abs() * 300.0 + 1.0];
            let radius = (extent[0] * extent[0] + extent[1] * extent[1] + extent[2] * extent[2]).sqrt();
            let groups = &snap.view_groups[..snap.num_view_groups];
            let sse = frustum_intersect_sphere_box(groups, origin, radius, extent);
            let sca = frustum_intersect_sphere_box_scalar(groups, origin, radius, extent);
            assert_eq!(sse, sca, "mismatch at origin={origin:?} radius={radius} extent={extent:?}");
        }
    }

    #[test]
    fn snapshot_publishes_only_while_installed_and_enabled() {
        use crate::opt_registry::{self, ids};
        let _lock = opt_registry::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let snap = make_forward_x_snapshot(12.0);
        let groups = &snap.view_groups[..snap.num_view_groups];

        INSTALLED.store(true, Ordering::Release);
        publish_camera_view([1.0, 2.0, 3.0], groups, 12.0, false);
        let got = latest_snapshot();
        assert!(got.valid && got.view_origin == [1.0, 2.0, 3.0] && got.num_view_groups == 2);

        assert!(opt_registry::set_enabled_live(ids::VIS_ORACLE, false));
        publish_camera_view([1.0, 2.0, 3.0], groups, 13.0, false);
        assert!(!latest_snapshot().valid, "disabled vis_oracle clears the snapshot");
        assert!(opt_registry::set_enabled_live(ids::VIS_ORACLE, true));

        on_deactivate();
        publish_camera_view([1.0, 2.0, 3.0], groups, 14.0, false);
        assert!(!latest_snapshot().valid, "deactivated payload publishes nothing");
    }

    /// The module must never again carry a game-behavior hook: no detours, no vtable patches.
    #[test]
    fn module_installs_no_gameplay_hooks() {
        let src = include_str!("mod.rs");
        for banned in ["hook_detour", "hook_vtable", "TickComponent", "LostDeltaTime"] {
            let hits = src.matches(banned).count();
            // Each name appears exactly once: in this test's own list.
            assert_eq!(hits, 1, "{banned} found in vis_oracle/mod.rs");
        }
    }
}

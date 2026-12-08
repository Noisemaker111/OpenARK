//! Wave 19 active-CPU wins (`BIT_WAVE19_OPT`):
//! - `UWorld::Tick` 272-level `ActiveRuntimeMovieScenePlayers` scan guard at `0x26ffccb`:
//!   probes all levels at 4 Hz (every 32 frames) when idle, returning `0` in ~3 ns on 31/32 frames
//!   and switching automatically to full 120 Hz whenever any level has an active movie scene player.
//! - Stock-30Hz exact-time accumulator for `AShooterGameMode::Tick` (`0xe7e1e0`), cutting 4x
//!   over-ticked world maintenance (`UPrimalGameData::TickedWorld`, `TickLoginLocks`, `UpdateTribeWars`,
//!   `TestGameMode_C` Blueprint tick) while keeping `save::tick`, `ram::on_tick`, and `livemods` live.
use crate::{BIT_WAVE19_OPT, active_gt_fast};
use ark_server_abi::offsets::{LEVEL_ACTIVE_MOVIE_PLAYERS_NUM, WORLD_LEVELS_DATA, WORLD_LEVELS_NUM};
use ark_server_abi::ue::gframe_counter;
use std::sync::atomic::{AtomicBool, Ordering};

/// `mov 0x278(%r12), %eax` inside `UWorld::Tick` (8 bytes, immediately before `test %eax,%eax; jle 0x26ffd50`).
pub(crate) const MOVIE_SCENE_SITE_ADDR: usize = 0x26ffccb;
pub(crate) const MOVIE_SCENE_SITE_BYTES: [u8; 8] = [0x41, 0x8b, 0x84, 0x24, 0x78, 0x02, 0x00, 0x00];
const MOVIE_SCENE_RESUME_ADDR: usize = 0x26ffcd3;

/// Probe all `World->Levels` every 32 frames (~4 Hz at 120 Hz) when no movie scene player is active.
pub const MOVIE_SCENE_PROBE_MASK: u64 = 31;

static MOVIE_SCENE_ACTIVE: AtomicBool = AtomicBool::new(false);

/// Pure decision function for the `UWorld::Tick` 272-level `ActiveRuntimeMovieScenePlayers` scan.
/// Returns `0` to skip the engine's loop, or `levels_num` to let it run.
#[inline]
pub fn movie_scene_scan_decision(
    enabled: bool,
    levels_num: i32,
    frame: u64,
    was_active: bool,
    probe_any_active: impl FnOnce() -> bool,
) -> (i32, bool) {
    if !enabled || levels_num <= 0 {
        return (levels_num.max(0), was_active);
    }
    if was_active || (frame & MOVIE_SCENE_PROBE_MASK) == 0 {
        let active = probe_any_active();
        (if active { levels_num } else { 0 }, active)
    } else {
        (0, false)
    }
}

extern "C" fn guard_movie_scene_levels(world: usize) -> i32 {
    if world < 0x10000 {
        return 0;
    }
    let levels_num = unsafe { *((world + WORLD_LEVELS_NUM) as *const i32) };
    let enabled = active_gt_fast(BIT_WAVE19_OPT);
    let was_active = MOVIE_SCENE_ACTIVE.load(Ordering::Relaxed);
    let (ret, now_active) = movie_scene_scan_decision(enabled, levels_num, gframe_counter(), was_active, || unsafe {
        let data = *((world + WORLD_LEVELS_DATA) as *const *const usize);
        if data.is_null() {
            return false;
        }
        for i in 0..(levels_num as usize) {
            let lvl = *data.add(i);
            if lvl >= 0x10000 && *((lvl + LEVEL_ACTIVE_MOVIE_PLAYERS_NUM) as *const i32) > 0 {
                return true;
            }
        }
        false
    });
    if now_active != was_active {
        MOVIE_SCENE_ACTIVE.store(now_active, Ordering::Relaxed);
    }
    ret
}

// Entered by a 5-byte rel32 jump over `mov 0x278(%r12), %eax` (8 bytes) right after `call 0x29602b0`.
// System V ABI guarantees no caller-saved GPRs or XMM regs are live here, and `%rsp` is 16-byte aligned.
std::arch::global_asm!(
    ".global arkfix_movie_scene_stub",
    "arkfix_movie_scene_stub:",
    "mov rdi, r12",
    "call {guard}@PLT",
    "jmp qword ptr [rip + 3f]",
    ".p2align 3",
    "3:",
    ".quad {resume}",
    guard = sym guard_movie_scene_levels,
    resume = const MOVIE_SCENE_RESUME_ADDR,
);

unsafe extern "C" {
    fn arkfix_movie_scene_stub();
}

pub(crate) fn install_movie_scene_guard() -> Result<(), String> {
    unsafe {
        crate::hotswap::attach_hook_replace(
            MOVIE_SCENE_SITE_ADDR,
            &MOVIE_SCENE_SITE_BYTES,
            arkfix_movie_scene_stub as *const () as usize,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn movie_scene_guard_skips_31_of_32_frames_when_idle_and_runs_full_rate_when_active() {
        let mut probes = 0u32;
        let mut active = false;
        let mut ran = 0u32;
        for f in 0..128u64 {
            let (n, next_active) = movie_scene_scan_decision(true, 272, f, active, || {
                probes += 1;
                false
            });
            active = next_active;
            if n > 0 {
                ran += 1;
            }
        }
        assert_eq!(probes, 4, "expected 4 probes over 128 frames");
        assert_eq!(ran, 0, "expected 0 engine scans when no movie scene player active");

        // When a cutscene activates on probe frame 32, every subsequent frame runs at full 120 Hz.
        let (n, active) = movie_scene_scan_decision(true, 272, 32, false, || true);
        assert_eq!((n, active), (272, true));
        let (n2, active2) = movie_scene_scan_decision(true, 272, 33, active, || true);
        assert_eq!((n2, active2), (272, true));
        // When the cutscene finishes, immediately returns to idle skip mode.
        let (n3, active3) = movie_scene_scan_decision(true, 272, 34, active2, || false);
        assert_eq!((n3, active3), (0, false));
        // Disabled -> passes through raw count without probing.
        let (n4, _) = movie_scene_scan_decision(false, 272, 35, false, || panic!("must not probe"));
        assert_eq!(n4, 272);
    }
}

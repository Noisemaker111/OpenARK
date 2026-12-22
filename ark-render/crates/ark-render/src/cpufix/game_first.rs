//! The game's threads go first while you play.
//!
//! ARK runs at the same priority as every other program. A frame passes through three threads that wait for each other
//! many times, so when builds fill the processor each of those hand-overs can wait its turn behind them, and the frame
//! takes far longer than any one thread's work. While ARK is the window in front, this lifts the whole process one step
//! (`ABOVE_NORMAL`); behind another window it is an ordinary program again. No other program's priority is touched, and
//! the game does the same work.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};

use windows_sys::Win32::System::Threading::{ABOVE_NORMAL_PRIORITY_CLASS, GetCurrentProcess, GetPriorityClass, NORMAL_PRIORITY_CLASS, SetPriorityClass};

use crate::opt_registry::{self, ids};

/// Ticks between looks at which window is in front.
const EVERY: u32 = 16;

static TICKS: AtomicU32 = AtomicU32::new(0);
static LIFTED: AtomicBool = AtomicBool::new(false);

/// What to set the process to, if anything: only ever between the two classes, and only when we own the change.
fn change(now: u32, want: bool, lifted: bool) -> Option<u32> {
    match (want, lifted) {
        (true, false) if now == NORMAL_PRIORITY_CLASS => Some(ABOVE_NORMAL_PRIORITY_CLASS),
        (false, true) if now == ABOVE_NORMAL_PRIORITY_CLASS => Some(NORMAL_PRIORITY_CLASS),
        _ => None,
    }
}

pub fn on_game_tick() {
    if TICKS.fetch_add(1, Relaxed) % EVERY != 0 {
        return;
    }
    let want = opt_registry::is_enabled(ids::CPUFIX_GAME_FIRST) && (crate::ue::win::ark_has_focus() || crate::quietwindow::pretend_screen());
    // SAFETY: the current process' pseudo handle needs no closing.
    let me = unsafe { GetCurrentProcess() };
    let now = unsafe { GetPriorityClass(me) };
    let Some(class) = change(now, want, LIFTED.load(Relaxed)) else { return };
    if unsafe { SetPriorityClass(me, class) } != 0 {
        LIFTED.store(want, Relaxed);
        crate::log(&format!("cpufix: the game's threads {}", if want { "go first" } else { "take turns again" }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lifts_once_puts_back_only_its_own_and_leaves_other_choices_alone() {
        const HIGH: u32 = windows_sys::Win32::System::Threading::HIGH_PRIORITY_CLASS;
        assert_eq!(change(NORMAL_PRIORITY_CLASS, true, false), Some(ABOVE_NORMAL_PRIORITY_CLASS));
        assert_eq!(change(ABOVE_NORMAL_PRIORITY_CLASS, true, true), None);
        assert_eq!(change(ABOVE_NORMAL_PRIORITY_CLASS, false, true), Some(NORMAL_PRIORITY_CLASS));
        // Somebody chose another priority by hand.
        assert_eq!(change(ABOVE_NORMAL_PRIORITY_CLASS, false, false), None);
        assert_eq!(change(HIGH, true, false), None);
        assert_eq!(change(HIGH, false, true), None);
    }
}

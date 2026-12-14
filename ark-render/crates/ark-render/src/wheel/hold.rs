//! Tap-or-hold timing for one trigger key, and slice picking from the wheel's virtual cursor.
//! Pure (no game memory), so both rules are unit-tested.

/// Holding a trigger this long opens its wheel; a shorter press is a tap (ping / reload).
pub const HOLD_OPEN_MS: u64 = 200;

/// What a trigger press turned into.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HoldEvent {
    /// Released before [`HOLD_OPEN_MS`]: do the key's normal job.
    Tap,
    /// Held past [`HOLD_OPEN_MS`]: open the wheel now.
    Open,
    /// Released while its wheel was open: confirm the hovered slice.
    Release,
}

/// Press timing for one trigger. `poll` runs every frame with the live key state; `release`
/// runs on the key-up message when one exists (the poll sees releases too).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HoldTimer {
    down_at_ms: Option<u64>,
    opened: bool,
}

impl HoldTimer {
    pub fn is_down(&self) -> bool {
        self.down_at_ms.is_some()
    }

    pub fn is_open(&self) -> bool {
        self.opened
    }

    /// Key went down. Repeats while held are ignored.
    pub fn press(&mut self, now_ms: u64) {
        if self.down_at_ms.is_none() {
            self.down_at_ms = Some(now_ms);
            self.opened = false;
        }
    }

    /// Key went up: a tap, the release that confirms an open wheel, or nothing (never pressed).
    pub fn release(&mut self) -> Option<HoldEvent> {
        self.down_at_ms.take()?;
        let was_open = std::mem::take(&mut self.opened);
        Some(if was_open { HoldEvent::Release } else { HoldEvent::Tap })
    }

    /// Every frame: opens once the hold passes [`HOLD_OPEN_MS`] (only while `may_open`; a long
    /// press that could not open stays a tap), or reports the release when the key is up.
    pub fn poll(&mut self, now_ms: u64, still_down: bool, may_open: bool) -> Option<HoldEvent> {
        let t0 = self.down_at_ms?;
        if !still_down {
            return self.release();
        }
        if may_open && !self.opened && now_ms.saturating_sub(t0) >= HOLD_OPEN_MS {
            self.opened = true;
            return Some(HoldEvent::Open);
        }
        None
    }

    /// The wheel closed some other way (click, Esc, focus loss): stay quiet until the next press.
    pub fn cancel(&mut self) {
        *self = Self::default();
    }

    /// The wheel closed but the key is still held: its release must not count as a tap.
    pub fn swallow_release(&mut self) {
        if self.down_at_ms.is_some() {
            self.opened = true;
        }
    }
}

/// Slice under the cursor offset `(dx, dy)` from the wheel centre (screen pixels, y down).
/// Slice 0 is centred straight up and the rest follow clockwise. Inside `dead_zone` nothing is
/// picked, so opening and releasing without moving the mouse does nothing.
pub fn slice_at(dx: f32, dy: f32, count: usize, dead_zone: f32) -> Option<usize> {
    if count == 0 || !dx.is_finite() || !dy.is_finite() || dx.hypot(dy) < dead_zone {
        return None;
    }
    let tau = std::f32::consts::TAU;
    let span = tau / count as f32;
    let angle = dx.atan2(-dy).rem_euclid(tau);
    Some(((angle + span * 0.5) / span) as usize % count)
}

/// Centre angle of slice `i` (radians clockwise from straight up).
pub fn slice_angle(i: usize, count: usize) -> f32 {
    std::f32::consts::TAU * i as f32 / count.max(1) as f32
}

/// Adds a raw mouse movement to the virtual cursor and keeps it inside `max_r`.
pub fn move_cursor(cursor: [f32; 2], delta: [f32; 2], max_r: f32) -> [f32; 2] {
    let x = cursor[0] + delta[0];
    let y = cursor[1] + delta[1];
    let r = x.hypot(y);
    if r > max_r && r > 0.0 {
        [x * max_r / r, y * max_r / r]
    } else {
        [x, y]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quick_press_is_a_tap_and_long_press_opens_once() {
        let mut t = HoldTimer::default();
        t.press(1000);
        assert_eq!(t.poll(1100, true, true), None);
        assert_eq!(t.poll(1150, false, true), Some(HoldEvent::Tap));
        assert!(!t.is_down());

        t.press(2000);
        t.press(2050); // key repeat does not restart the clock
        assert_eq!(t.poll(2199, true, true), None);
        assert_eq!(t.poll(2200, true, true), Some(HoldEvent::Open));
        assert_eq!(t.poll(2900, true, true), None, "opens once");
        assert!(t.is_open());
        assert_eq!(t.release(), Some(HoldEvent::Release));
        assert_eq!(t.poll(3000, false, true), None, "release reported once");
    }

    #[test]
    fn release_message_and_poll_agree_and_cancel_is_silent() {
        let mut t = HoldTimer::default();
        assert_eq!(t.release(), None, "no press, no event");
        t.press(0);
        assert_eq!(t.release(), Some(HoldEvent::Tap));
        assert_eq!(t.poll(10, false, true), None);

        t.press(0);
        assert_eq!(t.poll(300, true, true), Some(HoldEvent::Open));
        t.cancel();
        assert_eq!(t.poll(400, false, true), None, "cancelled wheel: no tap, no confirm");

        t.press(0);
        assert_eq!(t.poll(250, true, true), Some(HoldEvent::Open));
        t.swallow_release();
        assert_eq!(t.release(), Some(HoldEvent::Release), "closed by click: the release never taps");

        // Blocked (inventory open, no ammo choice): a long press never opens and stays a tap.
        t.press(0);
        assert_eq!(t.poll(900, true, false), None);
        assert_eq!(t.poll(950, false, false), Some(HoldEvent::Tap));
    }

    #[test]
    fn slices_start_at_top_and_go_clockwise() {
        assert_eq!(slice_at(0.0, -100.0, 8, 20.0), Some(0));
        assert_eq!(slice_at(100.0, -100.0, 8, 20.0), Some(1));
        assert_eq!(slice_at(100.0, 0.0, 8, 20.0), Some(2));
        assert_eq!(slice_at(0.0, 100.0, 8, 20.0), Some(4));
        assert_eq!(slice_at(-100.0, 0.0, 8, 20.0), Some(6));
        assert_eq!(slice_at(-100.0, -101.0, 8, 20.0), Some(7));
        // Just left of straight up still belongs to slice 0 (it is centred on the top).
        assert_eq!(slice_at(-10.0, -100.0, 8, 20.0), Some(0));
        assert_eq!(slice_at(5.0, 5.0, 8, 20.0), None, "dead zone");
        assert_eq!(slice_at(0.0, -100.0, 0, 20.0), None);
        assert_eq!(slice_at(f32::NAN, 1.0, 4, 0.0), None);
        // Two slices: top half and bottom half.
        assert_eq!(slice_at(100.0, -1.0, 2, 10.0), Some(0));
        assert_eq!(slice_at(-100.0, -1.0, 2, 10.0), Some(0));
        assert_eq!(slice_at(-100.0, 1.0, 2, 10.0), Some(1));
        assert_eq!(slice_at(0.0, 100.0, 2, 10.0), Some(1));
    }

    #[test]
    fn every_slice_centre_picks_itself() {
        for n in 2..=10 {
            for i in 0..n {
                let a = slice_angle(i, n);
                assert_eq!(slice_at(a.sin() * 100.0, -a.cos() * 100.0, n, 10.0), Some(i), "{i}/{n}");
            }
        }
    }

    #[test]
    fn cursor_is_clamped_to_the_rim() {
        assert_eq!(move_cursor([0.0, 0.0], [3.0, 4.0], 10.0), [3.0, 4.0]);
        let c = move_cursor([0.0, 0.0], [300.0, 400.0], 10.0);
        assert!((c[0] - 6.0).abs() < 1e-4 && (c[1] - 8.0).abs() < 1e-4);
        let back = move_cursor(c, [-6.0, -8.0], 10.0);
        assert!(back[0].abs() < 1e-4 && back[1].abs() < 1e-4, "moving back re-centres at once");
    }
}

//! Tap-or-hold timing for one trigger key, and slice picking from the wheel's virtual cursor.
//! Pure (no game memory), so both rules are unit-tested.

/// Holding R this long opens the ammo wheel; a shorter press is a tap (reload).
pub const HOLD_OPEN_MS: u64 = 200;
/// Holding the ping key (middle mouse) this long opens the command wheel; a shorter press is a
/// quick click (ping what you're looking at — dino with knockout panel or ground; never a
/// waypoint). Jon's own clicks run up to ~250 ms (his log: the wheel opened 15-46 ms past a 200 ms
/// threshold and closed untouched), so 350 ms leaves a full 100 ms of margin and still opens
/// before a deliberate hold feels slow.
pub const MIDDLE_HOLD_OPEN_MS: u64 = 350;

/// What a trigger press turned into.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HoldEvent {
    /// Released before the timer's threshold: do the key's normal job.
    Tap,
    /// Held past the timer's threshold: open the wheel now.
    Open,
    /// Released while its wheel was open: confirm the hovered slice.
    Release,
}

/// Press timing for one trigger. `poll` runs every frame with the live key state; `release`
/// runs on the key-up message when one exists (the poll sees releases too).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HoldTimer {
    down_at_ms: Option<u64>,
    opened: bool,
    open_ms: u64,
}

impl Default for HoldTimer {
    fn default() -> Self {
        Self::new(HOLD_OPEN_MS)
    }
}

impl HoldTimer {
    /// A timer that opens after `open_ms` of holding.
    pub const fn new(open_ms: u64) -> Self {
        Self { down_at_ms: None, opened: false, open_ms }
    }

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

    /// Every frame: opens once the hold passes the threshold (only while `may_open`; a long press
    /// that could not open stays a tap), or reports the release when the key is up. A release
    /// that lands between two frames reads as a tap even past the threshold: the wheel never
    /// showed, so the player got a click.
    pub fn poll(&mut self, now_ms: u64, still_down: bool, may_open: bool) -> Option<HoldEvent> {
        let t0 = self.down_at_ms?;
        if !still_down {
            return self.release();
        }
        if may_open && !self.opened && now_ms.saturating_sub(t0) >= self.open_ms {
            self.opened = true;
            return Some(HoldEvent::Open);
        }
        None
    }

    /// The wheel closed some other way (click, Esc, focus loss): stay quiet until the next press.
    pub fn cancel(&mut self) {
        *self = Self::new(self.open_ms);
    }

    /// The wheel closed but the key is still held: its release must not count as a tap.
    pub fn swallow_release(&mut self) {
        if self.down_at_ms.is_some() {
            self.opened = true;
        }
    }
}

/// How a wheel's slices sit on the ring. Angles are radians clockwise from straight up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ring {
    /// `n` equal slices, slice 0 centred straight up, the rest clockwise.
    Full(usize),
    /// Two sides split by a vertical line: slices `0..right` share the right half (top to
    /// bottom), slices `right..right + left` share the left half (bottom to top).
    Halves { right: usize, left: usize },
}

impl Ring {
    pub fn count(self) -> usize {
        match self {
            Ring::Full(n) => n,
            Ring::Halves { right, left } => right + left,
        }
    }

    /// Centre angle and angular width of slice `i`.
    pub fn slice(self, i: usize) -> (f32, f32) {
        let pi = std::f32::consts::PI;
        match self {
            Ring::Full(n) => {
                let span = 2.0 * pi / n.max(1) as f32;
                (span * i as f32, span)
            }
            Ring::Halves { right, .. } if i < right => {
                let span = pi / right as f32;
                (span * (i as f32 + 0.5), span)
            }
            Ring::Halves { right, left } => {
                let span = pi / left.max(1) as f32;
                (pi + span * ((i - right) as f32 + 0.5), span)
            }
        }
    }

    /// Slice under the cursor offset `(dx, dy)` from the centre (screen pixels, y down). Inside
    /// `dead_zone` nothing is picked, so opening and releasing without moving does nothing.
    pub fn pick(self, dx: f32, dy: f32, dead_zone: f32) -> Option<usize> {
        if self.count() == 0 || !dx.is_finite() || !dy.is_finite() || dx.hypot(dy) < dead_zone {
            return None;
        }
        let pi = std::f32::consts::PI;
        let angle = dx.atan2(-dy).rem_euclid(2.0 * pi);
        match self {
            Ring::Full(n) => Some(slice_at(dx, dy, n, dead_zone)?.min(n - 1)),
            Ring::Halves { right, left } => {
                let (side_n, from, base) = if angle < pi { (right, 0.0, 0) } else { (left, pi, right) };
                (side_n > 0).then(|| base + (((angle - from) / (pi / side_n as f32)) as usize).min(side_n - 1))
            }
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
#[cfg(test)]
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
    fn halves_put_the_first_side_right_and_every_centre_picks_itself() {
        let r = Ring::Halves { right: 7, left: 4 };
        assert_eq!(r.count(), 11);
        assert_eq!(r.pick(1.0, -100.0, 10.0), Some(0), "just right of the top seam: first right slice");
        assert_eq!(r.pick(-1.0, -100.0, 10.0), Some(10), "just left of the top seam: last left slice");
        assert_eq!(r.pick(1.0, 100.0, 10.0), Some(6), "just right of the bottom seam");
        assert_eq!(r.pick(-1.0, 100.0, 10.0), Some(7), "just left of the bottom seam: first left slice");
        assert_eq!(r.pick(1.0, 1.0, 10.0), None, "dead zone");
        for ring in [r, Ring::Halves { right: 1, left: 3 }, Ring::Full(5), Ring::Full(2)] {
            let mut total = 0.0;
            for i in 0..ring.count() {
                let (a, span) = ring.slice(i);
                total += span;
                assert_eq!(ring.pick(a.sin() * 100.0, -a.cos() * 100.0, 10.0), Some(i), "{ring:?} slice {i}");
            }
            assert!((total - std::f32::consts::TAU).abs() < 1e-4, "{ring:?} covers the ring once");
        }
        assert_eq!(Ring::Halves { right: 3, left: 0 }.pick(-100.0, 0.0, 10.0), None, "empty side picks nothing");
        assert_eq!(Ring::Full(8).slice(2).0, slice_angle(2, 8));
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

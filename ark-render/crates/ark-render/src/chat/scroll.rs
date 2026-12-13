//! Chat scroll model, anchored to the bottom.
//!
//! ARK's chat box scrolls by child index and re-scrolls on every message, so it jumps to the
//! bottom while you read history and sometimes stops following new lines. Here the offset is
//! pixels *above the newest line*: 0 means stuck to the bottom. New lines keep a stuck view at the
//! bottom (sliding in smoothly) and leave a scrolled view exactly where it was, counting them as
//! unseen for the "N new" pill. Trimming old lines off the top never moves the view.

/// How quickly the shown offset eases toward its target (per second; ~95% in 0.17 s).
const EASE_PER_S: f32 = 18.0;
/// Below this distance the animation snaps to its target.
const SNAP_PX: f32 = 0.25;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Scroll {
    /// Offset drawn this frame (eases toward `target`).
    pub shown: f32,
    /// Offset the player asked for, in pixels above the bottom.
    pub target: f32,
    /// Lines that arrived while scrolled up.
    pub unseen: u32,
    max: f32,
}

impl Scroll {
    /// True when the view follows new lines.
    pub fn stuck(&self) -> bool {
        self.target <= SNAP_PX
    }

    pub fn max(&self) -> f32 {
        self.max
    }

    /// Updates the scrollable range from the content and viewport heights.
    pub fn set_extent(&mut self, content_h: f32, view_h: f32) {
        self.max = (content_h - view_h).max(0.0);
        self.target = self.target.clamp(0.0, self.max);
        self.shown = self.shown.clamp(0.0, self.max.max(self.shown.min(view_h)));
        if self.stuck() {
            self.unseen = 0;
        }
    }

    /// `added_h` pixels of new rows (`lines` messages) arrived at the bottom.
    pub fn on_added(&mut self, added_h: f32, lines: u32) {
        if self.stuck() {
            // Stay at the bottom; the new rows slide up from below.
            self.shown += added_h;
        } else {
            self.target += added_h;
            self.shown += added_h;
            self.unseen = self.unseen.saturating_add(lines);
        }
    }

    /// Positive `px` scrolls up into history, negative back toward the newest line.
    pub fn scroll_by(&mut self, px: f32) {
        self.target = (self.target + px).clamp(0.0, self.max);
        if self.stuck() {
            self.target = 0.0;
            self.unseen = 0;
        }
    }

    pub fn jump_bottom(&mut self) {
        self.target = 0.0;
        self.unseen = 0;
    }

    pub fn jump_top(&mut self) {
        self.target = self.max;
    }

    /// Advances the easing by `dt` seconds. Returns true while still moving.
    pub fn tick(&mut self, dt: f32) -> bool {
        let dt = dt.clamp(0.0, 0.25);
        let k = 1.0 - (-dt * EASE_PER_S).exp();
        self.shown += (self.target - self.shown) * k;
        if (self.target - self.shown).abs() < SNAP_PX {
            self.shown = self.target;
        }
        self.shown != self.target
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settle(s: &mut Scroll) {
        for _ in 0..200 {
            if !s.tick(1.0 / 60.0) {
                break;
            }
        }
    }

    #[test]
    fn stuck_view_follows_new_lines_with_a_slide() {
        let mut s = Scroll::default();
        s.set_extent(1000.0, 300.0);
        assert!(s.stuck());
        s.on_added(40.0, 1);
        s.set_extent(1040.0, 300.0);
        assert_eq!(s.target, 0.0, "still stuck to the bottom");
        assert_eq!(s.shown, 40.0, "new row starts below and slides in");
        assert_eq!(s.unseen, 0);
        settle(&mut s);
        assert_eq!(s.shown, 0.0);
    }

    #[test]
    fn scrolled_view_stays_put_and_counts_unseen() {
        let mut s = Scroll::default();
        s.set_extent(1000.0, 300.0);
        s.scroll_by(200.0);
        settle(&mut s);
        assert!(!s.stuck());
        for _ in 0..3 {
            s.on_added(20.0, 1);
        }
        s.set_extent(1060.0, 300.0);
        assert_eq!(s.target, 260.0, "the same content stays on screen");
        assert_eq!(s.shown, 260.0, "no visible jump");
        assert_eq!(s.unseen, 3);
        s.jump_bottom();
        assert_eq!(s.unseen, 0);
        settle(&mut s);
        assert_eq!(s.shown, 0.0);
    }

    #[test]
    fn scrolling_clamps_and_reaching_bottom_clears_unseen() {
        let mut s = Scroll::default();
        s.set_extent(500.0, 300.0);
        s.scroll_by(10_000.0);
        assert_eq!(s.target, 200.0);
        s.on_added(10.0, 2);
        assert_eq!(s.unseen, 2);
        s.scroll_by(-10_000.0);
        assert!(s.stuck());
        assert_eq!(s.unseen, 0);
        s.jump_top();
        assert_eq!(s.target, 200.0);
    }

    #[test]
    fn short_content_cannot_scroll_and_trimming_clamps() {
        let mut s = Scroll::default();
        s.set_extent(100.0, 300.0);
        s.scroll_by(50.0);
        assert!(s.stuck(), "nothing to scroll when content fits");
        s.set_extent(1000.0, 300.0);
        s.scroll_by(700.0);
        s.set_extent(600.0, 300.0);
        assert_eq!(s.target, 300.0, "history trimmed under a top-scrolled view clamps");
    }

    #[test]
    fn easing_is_smooth_and_frame_rate_independent() {
        let mut a = Scroll::default();
        let mut b = Scroll::default();
        for s in [&mut a, &mut b] {
            s.set_extent(1000.0, 100.0);
            s.scroll_by(300.0);
        }
        for _ in 0..6 {
            a.tick(1.0 / 60.0);
        }
        for _ in 0..3 {
            b.tick(1.0 / 30.0);
        }
        assert!((a.shown - b.shown).abs() < 0.5, "{} vs {}", a.shown, b.shown);
        assert!(a.shown > 100.0 && a.shown < 300.0);
        assert!(!a.tick(0.0) || a.shown < 300.0);
    }
}

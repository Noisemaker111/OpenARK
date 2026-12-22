//! Watches a game's frames while its threads are being sampled, and says when to let go of it.
//!
//! The game is first watched untouched. From then on sampling ends at the first frame, or part of one, that takes longer
//! than anything seen untouched, when frames get slower as a whole, or when a thread was held too long.

/// A thread may be held at most this long, in milliseconds.
pub const MAX_HELD_MS: f64 = 1.0;
/// Frames watched untouched before the first sample.
pub const UNTOUCHED: usize = 90;
/// Frames the running middle is taken over.
const RECENT: usize = 20;

#[derive(Default)]
pub struct Pace {
    last: Option<(u64, f64)>,
    whole: bool,
    untouched: Vec<f64>,
    during: Vec<f64>,
}

pub fn middle(v: &[f64]) -> f64 {
    let mut v = v.to_vec();
    v.sort_by(f64::total_cmp);
    v.get(v.len() / 2).copied().unwrap_or(f64::NAN)
}
pub fn slowest(v: &[f64]) -> f64 {
    v.iter().copied().fold(0.0, f64::max)
}

impl Pace {
    /// Takes in the game's frame number at `now` (milliseconds). `Err` says why sampling must end, or must not start.
    pub fn see(&mut self, frame: u64, now: f64, sampling: bool) -> Result<(), String> {
        let Some((number, since)) = self.last else {
            self.last = Some((frame, now));
            return Ok(());
        };
        let took = now - since;
        let limit = if sampling { self.limit() } else { 100.0 };
        if took > limit {
            return Err(format!("a frame took over {limit:.0} ms{}", if sampling { "" } else { " before anything was sampled" }));
        }
        if frame == number {
            return Ok(());
        }
        self.last = Some((frame, now));
        // The first number was read part way through a frame, so that frame has no length.
        if std::mem::replace(&mut self.whole, true) {
            if sampling { &mut self.during } else { &mut self.untouched }.push(took / (frame - number).max(1) as f64);
        }
        if sampling && self.during.len() >= RECENT {
            let (now, before) = (middle(&self.during[self.during.len() - RECENT..]), middle(&self.untouched));
            if now > before * 1.25 + 1.0 {
                return Err(format!("frames went from {before:.1} to {now:.1} ms"));
            }
        }
        Ok(())
    }
    /// The longest a frame may take while sampling: a little over the slowest one seen untouched.
    pub fn limit(&self) -> f64 {
        slowest(&self.untouched) * 1.25 + 2.0
    }
    pub fn ready(&self) -> bool {
        self.untouched.len() >= UNTOUCHED
    }
    pub fn held(ms: f64) -> Result<(), String> {
        if ms > MAX_HELD_MS { Err(format!("a thread was held for {ms:.2} ms")) } else { Ok(()) }
    }
    pub fn report(&self) -> String {
        let of = |v: &[f64]| format!("{} frames, middle {:.1} ms, slowest {:.1} ms", v.len(), middle(v), slowest(v));
        format!("untouched: {}; while sampled: {}", of(&self.untouched), of(&self.during))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Plays frames of these lengths, looked at every millisecond, and says after how many ms it gave up, and why.
    fn play(p: &mut Pace, from: (u64, f64), frames: &[f64], sampling: bool) -> Result<(u64, f64), (f64, String)> {
        let (mut number, mut start) = from;
        for f in frames {
            let mut t = start;
            while t < start + f {
                p.see(number, t, sampling).map_err(|why| (t - from.1, why))?;
                t += 1.0;
            }
            (number, start) = (number + 1, start + f);
        }
        p.see(number, start, sampling).map_err(|why| (start - from.1, why))?;
        Ok((number, start))
    }
    fn watched() -> (Pace, (u64, f64)) {
        let mut p = Pace::default();
        let frames: Vec<f64> = (0..100).map(|i| if i % 10 == 0 { 24.0 } else { 16.0 }).collect();
        let at = play(&mut p, (7, 0.0), &frames, false).unwrap();
        assert!(p.ready());
        (p, at)
    }

    #[test]
    fn steady_frames_are_left_alone() {
        let (mut p, at) = watched();
        play(&mut p, at, &[16.0, 17.0, 24.0, 16.0].repeat(50), true).unwrap();
    }
    #[test]
    fn a_spike_or_a_stopped_game_ends_it_before_the_frame_does() {
        let (mut p, at) = watched();
        let (after, why) = play(&mut p, at, &[16.0, 5000.0], true).unwrap_err();
        assert!(after < 16.0 + 35.0, "{after} {why}");
    }
    #[test]
    fn a_general_slowdown_ends_it() {
        let (mut p, at) = watched();
        let (after, why) = play(&mut p, at, &[23.0; 200], true).unwrap_err();
        assert!(after < 23.0 * 25.0 && why.contains("frames went"), "{after} {why}");
    }
    #[test]
    fn a_game_that_already_freezes_is_not_sampled() {
        assert!(play(&mut Pace::default(), (0, 0.0), &[16.0, 150.0], false).is_err());
    }
    #[test]
    fn a_long_hold_ends_it() {
        assert!(Pace::held(0.05).is_ok() && Pace::held(1.5).is_err());
    }
}

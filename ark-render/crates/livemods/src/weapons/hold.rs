//! Shots and reloads the server could not do yet, held per weapon in the order they came.
//!
//! The player's game runs a weapon on its own clock and sends each shot and reload as it
//! happens; they reach the server half a round trip later, and not always evenly. A shot the
//! player fired the moment their reload ended can land a frame before the server's own reload
//! timer fills the clip; a shot right after a sprint can land while the server still has the
//! player running. Stock ARK drops those without a word. Each one is the same request the
//! server's rules allow a moment later, so it waits here and runs again every frame, through the
//! game's own code, until the rules allow it or `MAX_HOLD_MS` passes. Later requests for the same
//! weapon queue behind it, so the order the player made them in is kept.

use std::collections::{HashMap, VecDeque};

/// How long a request waits for the server's rules. Covers a round trip of jitter, the server's
/// frame, and the sprint cooldown seen half a round trip late; a request that still fails then
/// was not a timing difference and is refused for good.
pub const MAX_HOLD_MS: u64 = 400;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Try {
    /// The game did it.
    Taken,
    /// Not yet.
    Refused,
    /// The weapon is gone.
    Gone,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Fate<T> {
    /// Done late, after `waited_ms`.
    Taken { item: T, waited_ms: u64 },
    /// Still refused after `MAX_HOLD_MS`: refused for good.
    Expired { item: T, waited_ms: u64 },
    /// Its weapon was destroyed while it waited.
    Gone { item: T },
}

struct Entry<T> {
    item: T,
    since_ms: u64,
}

pub struct Lines<T> {
    by_weapon: HashMap<usize, VecDeque<Entry<T>>>,
}

impl<T> Default for Lines<T> {
    fn default() -> Self {
        Self { by_weapon: HashMap::new() }
    }
}

impl<T> Lines<T> {
    /// Requests are waiting for this weapon (any stable per-weapon key): a new one must queue behind them.
    pub fn busy(&self, weapon: usize) -> bool {
        self.by_weapon.get(&weapon).is_some_and(|q| !q.is_empty())
    }

    pub fn len(&self) -> usize {
        self.by_weapon.values().map(VecDeque::len).sum()
    }

    pub fn push(&mut self, weapon: usize, item: T, now_ms: u64) {
        self.by_weapon.entry(weapon).or_default().push_back(Entry { item, since_ms: now_ms });
    }

    /// Tries each weapon's oldest request, then the next while they go through.
    pub fn pump(&mut self, now_ms: u64, mut attempt: impl FnMut(usize, &T) -> Try) -> Vec<Fate<T>> {
        let mut out = Vec::new();
        for (&weapon, q) in self.by_weapon.iter_mut() {
            while let Some(front) = q.front() {
                let waited_ms = now_ms.saturating_sub(front.since_ms);
                match attempt(weapon, &front.item) {
                    Try::Taken => out.push(Fate::Taken { item: q.pop_front().unwrap().item, waited_ms }),
                    Try::Gone => {
                        out.extend(q.drain(..).map(|e| Fate::Gone { item: e.item }));
                    }
                    Try::Refused if waited_ms >= MAX_HOLD_MS => out.push(Fate::Expired { item: q.pop_front().unwrap().item, waited_ms }),
                    Try::Refused => break,
                }
            }
        }
        self.by_weapon.retain(|_, q| !q.is_empty());
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn held_shot_goes_through_once_the_rules_allow_it() {
        let mut l = Lines::default();
        l.push(1, "fire", 0);
        assert!(l.busy(1) && !l.busy(2));
        assert_eq!(l.pump(16, |_, _| Try::Refused), vec![]);
        assert_eq!(l.pump(33, |_, _| Try::Taken), vec![Fate::Taken { item: "fire", waited_ms: 33 }]);
        assert!(!l.busy(1) && l.len() == 0);
    }

    #[test]
    fn order_is_kept_and_an_expired_head_lets_the_next_through() {
        let mut l = Lines::default();
        l.push(1, "reload", 0);
        l.push(1, "fire", 10);
        let mut seen = vec![];
        assert_eq!(l.pump(100, |_, i| { seen.push(*i); Try::Refused }), vec![]);
        assert_eq!(seen, vec!["reload"], "the shot waits behind the reload");
        let f = l.pump(MAX_HOLD_MS, |_, i| if *i == "fire" { Try::Taken } else { Try::Refused });
        assert_eq!(f, vec![Fate::Expired { item: "reload", waited_ms: MAX_HOLD_MS }, Fate::Taken { item: "fire", waited_ms: MAX_HOLD_MS - 10 }]);
    }

    #[test]
    fn gone_weapon_drops_its_whole_line_only() {
        let mut l = Lines::default();
        l.push(1, "a", 0);
        l.push(1, "b", 0);
        l.push(2, "c", 0);
        let mut f = l.pump(5, |w, _| if w == 1 { Try::Gone } else { Try::Refused });
        f.sort_by_key(|x| format!("{x:?}"));
        assert_eq!(f, vec![Fate::Gone { item: "a" }, Fate::Gone { item: "b" }]);
        assert!(l.busy(2) && !l.busy(1));
    }
}

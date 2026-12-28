//! Which explorer notes the player already has, asked of ARK itself: the same question the game's
//! own note screen asks, answered from the local player's `PerMapExplorerNoteUnlocks`.

use crate::map::atlas::MapAtlas;
use crate::ue::sym;
use game_toolkit::call::GameFn;
use std::collections::HashSet;
use std::time::{Duration, Instant};

/// `static bool UPrimalGameData::LocalIsPerMapExplorerNoteUnlocked(int)`.
const SYM_HAS_NOTE: &str = "?LocalIsPerMapExplorerNoteUnlocked@UPrimalGameData@@SA_NH@Z";
/// A note picked up is dimmed within this long.
const REFRESH: Duration = Duration::from_secs(1);

#[derive(Default)]
pub struct KnownNotes {
    pub have: HashSet<i32>,
    asked: Option<Instant>,
}

impl KnownNotes {
    /// Asks again when due, on the game thread. `showing`: whether any map marks notes now.
    pub fn refresh(&mut self, atlas: &MapAtlas, showing: bool, now: Instant) {
        if !showing || self.asked.is_some_and(|at| now.duration_since(at) < REFRESH) {
            return;
        }
        self.asked = Some(now);
        type HasNote = unsafe extern "system" fn(i32) -> bool;
        let Some(has_note) = sym(SYM_HAS_NOTE).and_then(GameFn::<HasNote>::from_addr) else { return };
        // SAFETY: the symbol names exactly this function; it reads the local player and may run
        // whenever the HUD draws.
        self.ask(atlas, |n| unsafe { (has_note.as_fn())(n) });
    }

    fn ask(&mut self, atlas: &MapAtlas, has_note: impl Fn(i32) -> bool) {
        self.have = atlas.resources.iter().flat_map(|r| &r.hotspots).filter_map(|h| h.note).filter(|&n| has_note(n)).collect();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::map::atlas::{ResourceHotspot, builtin_fallback_atlas};

    #[test]
    fn only_the_notes_the_game_says_the_player_has_are_known() {
        let mut atlas = builtin_fallback_atlas("TheIsland");
        let spot = |note| ResourceHotspot { lat: 1.0, lon: 1.0, count: 1, radius_deg: 0.1, below: false, note };
        atlas.resources[0].hotspots = vec![spot(Some(4)), spot(Some(9)), spot(None)];
        let mut known = KnownNotes::default();
        known.ask(&atlas, |n| n == 9);
        assert_eq!(known.have, HashSet::from([9]));
        // A character without it, after a respawn or on another server, has it no longer.
        known.ask(&atlas, |_| false);
        assert!(known.have.is_empty());
    }
}

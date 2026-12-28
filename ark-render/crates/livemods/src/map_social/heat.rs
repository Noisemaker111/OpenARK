//! Where the live wild dinos are, counted for the map's heatmap (`mapheat`, wire contract:
//! `ark_contracts::map_heat`). The world is walked only while someone is asking, a slice per tick,
//! and one finished walk answers everyone for `FRESH`.

use ark_contracts::map_heat::{ALL, CELL_CM, HeatCell, HeatData, SpeciesCount};
use std::collections::{BTreeMap, HashMap};

/// Counts one walk's wild dinos: `species` are `(name, class path)`, `dinos` `(species index, x, y)`.
pub fn aggregate(kinds: &[(String, String)], dinos: &[(u16, f32, f32)], selected: &str) -> HeatData {
    let mut totals: HashMap<&str, (u32, &str)> = HashMap::new();
    let mut cells: BTreeMap<(i16, i16), u32> = BTreeMap::new();
    for &(species, x, y) in dinos {
        let Some((name, path)) = kinds.get(usize::from(species)) else { continue };
        totals.entry(name).or_insert((0, path)).0 += 1;
        if selected == ALL || selected == name {
            // `as` saturates, far beyond any ARK map's edge.
            let at = ((y / CELL_CM).floor() as i16, (x / CELL_CM).floor() as i16);
            *cells.entry(at).or_default() += 1;
        }
    }
    let mut species: Vec<SpeciesCount> =
        totals.into_iter().map(|(name, (count, path))| SpeciesCount { name: name.to_string(), count, path: path.to_string() }).collect();
    species.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.name.cmp(&b.name)));
    HeatData {
        selected: selected.to_string(),
        species,
        cells: cells.into_iter().map(|((iy, ix), count)| HeatCell { ix, iy, count }).collect(),
    }
}

#[cfg(target_os = "linux")]
pub use live::{request, tick};

#[cfg(target_os = "linux")]
mod live {
    use super::*;
    use crate::map_social::tames::short_species_name;
    use crate::players::{self, Player};
    use ark_contracts::map_heat::{clean_species, encode};
    use ark_server_abi::offsets::WILD_TEAM_MAX;
    use ark_server_abi::reflect;
    use ark_server_abi::ue::{fstring_non_empty, is_valid_uobj};
    use ark_server_abi::world::{actor_location_arr, actor_root_location, for_each_actor_slice, game_world, get_world_from_actor, object_asset_path};
    use std::cell::RefCell;
    use std::collections::HashSet;
    use std::time::{Duration, Instant};

    /// A finished walk answers requests for this long.
    const FRESH: Duration = Duration::from_secs(10);
    const ACTORS_PER_TICK: usize = 16_384;

    #[derive(Default)]
    struct Walk {
        kinds: Vec<(String, String)>,
        dinos: Vec<(u16, f32, f32)>,
        /// `UClass*` -> index into `kinds`.
        classes: HashMap<usize, u16>,
    }

    impl Walk {
        fn visit(&mut self, a: usize) {
            if !unsafe { is_valid_uobj(a) } || !reflect::is_a(a, "PrimalDinoCharacter") {
                return;
            }
            if reflect::get_bool(a, "bIsDead") == Some(true) || reflect::get_bool(a, "bPendingKillPending") == Some(true) {
                return;
            }
            let tamed = reflect::get::<i32>(a, "TargetingTeam").is_some_and(|t| t >= WILD_TEAM_MAX)
                || ["TamerString", "TribeName"]
                    .iter()
                    .any(|f| reflect::offset(a, f).is_some_and(|o| unsafe { fstring_non_empty(a + o) }));
            if tamed {
                return;
            }
            let Some(pos) = actor_root_location(a)
                .map(|v| [v.x, v.y, v.z])
                .or_else(|| actor_location_arr(a))
                .filter(|p| p.iter().all(|c| c.is_finite() && c.abs() < 1e7) && p.iter().any(|&c| c != 0.0))
            else {
                return;
            };
            let cls = reflect::obj_class(a);
            let species = match self.classes.get(&cls) {
                Some(&i) => i,
                None => {
                    let name = reflect::get_fstring(a, "DescriptiveName")
                        .map(|s| clean_species(&s))
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| clean_species(&short_species_name(&reflect::class_name(a))));
                    let i = self.kinds.iter().position(|k| k.0 == name).unwrap_or_else(|| {
                        self.kinds.push((name, object_asset_path(cls).unwrap_or_default()));
                        self.kinds.len() - 1
                    }) as u16;
                    self.classes.insert(cls, i);
                    i
                }
            };
            self.dinos.push((species, pos[0], pos[1]));
        }
    }

    #[derive(Default)]
    struct Live {
        /// Players waiting for an answer, and the species each asked for.
        waiting: HashMap<Player, String>,
        cursor: Option<(usize, usize)>,
        building: Walk,
        last: Walk,
        taken: Option<Instant>,
        seq: u32,
    }

    thread_local! {
        static LIVE: RefCell<Live> = RefCell::new(Live::default());
    }

    /// A player's map asked where the wild dinos are; `tick` answers.
    pub fn request(p: Player, selected: String) {
        LIVE.with(|cell| cell.borrow_mut().waiting.insert(p, selected));
    }

    /// Runs on livemods' 100 ms pass. Idle unless someone is waiting.
    pub fn tick(gm: usize, capable: &HashSet<Player>, now: Instant) {
        LIVE.with(|cell| {
            let mut l = cell.borrow_mut();
            l.waiting.retain(|p, _| capable.contains(p));
            if l.waiting.is_empty() {
                // Nobody left to answer: drop a half-finished walk, its classes may unload.
                if l.cursor.take().is_some() {
                    l.building = Walk::default();
                }
                return;
            }
            if l.cursor.is_some() || l.taken.is_none_or(|t| now.duration_since(t) >= FRESH) {
                let world = if unsafe { is_valid_uobj(gm) } { unsafe { get_world_from_actor(gm) } } else { game_world() };
                let cursor = l.cursor.unwrap_or((0, 0));
                let building = &mut l.building;
                l.cursor = for_each_actor_slice(world, cursor, ACTORS_PER_TICK, |a| building.visit(a));
                if l.cursor.is_some() {
                    return;
                }
                l.last = std::mem::take(&mut l.building);
                l.taken = Some(now);
            }
            for (p, selected) in std::mem::take(&mut l.waiting) {
                l.seq = l.seq.wrapping_add(1);
                let data = aggregate(&l.last.kinds, &l.last.dinos, &selected);
                for m in encode(l.seq, &data) {
                    players::send(p, &m);
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_real_dinos_per_square_for_the_species_asked() {
        let names = [("Ankylosaurus".to_string(), "/Game/A.A_C".to_string()), ("Dodo".to_string(), String::new())];
        let dinos = [
            (0, 100.0, 100.0),
            (0, 9_999.0, 50.0),
            (0, -1.0, 50.0),
            (1, 100.0, 100.0),
            (1, 25_000.0, 100.0),
            (1, 25_100.0, 100.0),
        ];
        let anky = aggregate(&names, &dinos, "Ankylosaurus");
        assert_eq!(anky.selected_total(), 3);
        assert_eq!(anky.cells, vec![HeatCell { ix: -1, iy: 0, count: 1 }, HeatCell { ix: 0, iy: 0, count: 2 }]);
        // Every species stays listed with its total, most numerous first.
        assert_eq!(anky.species[0], SpeciesCount { name: "Ankylosaurus".into(), count: 3, path: "/Game/A.A_C".into() });
        assert_eq!(anky.species[1], SpeciesCount { name: "Dodo".into(), count: 3, path: String::new() });
        let all = aggregate(&names, &dinos, ALL);
        assert_eq!(all.cells.iter().map(|c| c.count).sum::<u32>(), 6);
        let gone = aggregate(&names, &dinos, "Rex");
        assert!(gone.cells.is_empty() && gone.selected_total() == 0);
    }
}

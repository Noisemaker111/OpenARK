//! Streams each map viewer's tribe tames (species, name, level, gender, status, position) over
//! `maptames` (wire contract: `ark_contracts::map_tames`). A client only has nearby dinos
//! replicated, so the server walks its actors in slices (a full pass every ~2 s) and sends each
//! viewer only what changed since the last pass. Cryo'd dinos are items, not actors, so they
//! never appear.
use ark_contracts::map_tames::{WireSpecies, WireTame, encode_deletes, encode_reset, encode_species, encode_upserts};
use std::collections::{HashMap, HashSet};

/// A tame moves on the map once it has gone this far (3 m); any other change sends at once.
pub const MOVE_EPSILON_UU: f32 = 300.0;

/// One live tame read on the server.
#[derive(Clone, Debug, PartialEq)]
pub struct TameSnap {
    pub id: u64,
    pub species_path: String,
    pub species_name: String,
    pub level: u16,
    pub flags: u8,
    pub pos: [f32; 3],
    pub name: String,
}

/// What one viewer's client already holds, so each pass sends only the difference.
#[derive(Default)]
pub struct ViewerTames {
    species: HashMap<String, u16>,
    sent: HashMap<u64, WireTame>,
}

impl ViewerTames {
    /// Wire messages that bring the client from what it holds to `cur`.
    /// `full` starts over with a `reset` (new viewer, rejoin, or a livemods reload).
    pub fn update(&mut self, cur: &[TameSnap], full: bool) -> Vec<String> {
        let mut out = Vec::new();
        if full {
            *self = Self::default();
            out.push(encode_reset());
        }
        let mut new_species = Vec::new();
        let mut ups = Vec::new();
        let mut seen = HashSet::with_capacity(cur.len());
        for t in cur {
            if !seen.insert(t.id) {
                continue;
            }
            let next_idx = u16::try_from(self.species.len()).unwrap_or(u16::MAX);
            let species = *self.species.entry(t.species_path.clone()).or_insert_with(|| {
                new_species.push(WireSpecies { idx: next_idx, path: t.species_path.clone(), name: t.species_name.clone() });
                next_idx
            });
            let wire = WireTame { id: t.id, species, level: t.level, flags: t.flags, pos: t.pos, name: t.name.clone() };
            if self.sent.get(&t.id).is_none_or(|prev| tame_changed(prev, &wire)) {
                self.sent.insert(t.id, wire.clone());
                ups.push(wire);
            }
        }
        let mut gone: Vec<u64> = self.sent.keys().filter(|id| !seen.contains(id)).copied().collect();
        gone.sort_unstable();
        for id in &gone {
            self.sent.remove(id);
        }
        out.extend(encode_species(&new_species));
        out.extend(encode_upserts(&ups));
        out.extend(encode_deletes(&gone));
        out
    }
}

fn tame_changed(prev: &WireTame, cur: &WireTame) -> bool {
    if prev.species != cur.species || prev.level != cur.level || prev.flags != cur.flags || prev.name != cur.name {
        return true;
    }
    let d2: f32 = prev.pos.iter().zip(cur.pos.iter()).map(|(a, b)| (a - b) * (a - b)).sum();
    d2 > MOVE_EPSILON_UU * MOVE_EPSILON_UU
}

/// `Raptor_Character_BP_C` -> `Raptor`, for species whose blueprint has no `DescriptiveName`.
pub fn short_species_name(class_name: &str) -> String {
    let base = class_name.trim_end_matches("_C");
    let base = base.split("_Character").next().unwrap_or(base);
    base.trim_end_matches("_BP").replace('_', " ")
}

#[cfg(target_os = "linux")]
pub use live::{sync_player, tick};

#[cfg(target_os = "linux")]
mod live {
    use super::*;
    use crate::players::{self, Player};
    use ark_contracts::map_tames::{Aggression, FLAG_BABY, FLAG_FEMALE, FLAG_FOLLOWING, FLAG_RIDDEN, FLAG_WANDERING, pack_flags};
    use ark_server_abi::offsets::WILD_TEAM_MAX;
    use ark_server_abi::reflect;
    use ark_server_abi::ue::{WeakPtr, is_valid_uobj, weak_get};
    use ark_server_abi::world::{actor_location_arr, actor_root_location, for_each_actor_slice, game_world, object_asset_path};
    use std::cell::RefCell;
    use std::time::{Duration, Instant};

    /// A new pass over the world's actors starts at most this often.
    const PASS_INTERVAL: Duration = Duration::from_secs(2);
    /// Actors visited per 100 ms livemods tick, so even a 100k-actor world finishes a pass in
    /// under a second without one long frame.
    const ACTORS_PER_TICK: usize = 16_384;

    #[derive(Default)]
    struct Live {
        viewers: HashMap<Player, ViewerTames>,
        cursor: Option<(usize, usize)>,
        pass_started: Option<Instant>,
        teams: HashSet<i32>,
        building: HashMap<i32, Vec<TameSnap>>,
        last_pass: HashMap<i32, Vec<TameSnap>>,
        /// `UClass*` -> (blueprint class path, species name); cleared every pass so unloaded mod classes never linger.
        classes: HashMap<usize, (String, String)>,
    }

    thread_local! {
        static LIVE: RefCell<Live> = RefCell::new(Live::default());
    }

    fn weak_valid(obj: usize, field: &'static str) -> bool {
        reflect::get::<WeakPtr>(obj, field).is_some_and(|w| unsafe { is_valid_uobj(weak_get(&w)) })
    }

    fn level_of(dino: usize) -> u16 {
        let Some(sc) = reflect::get::<usize>(dino, "MyCharacterStatusComponent").filter(|&s| unsafe { is_valid_uobj(s) }) else {
            return 1;
        };
        let base = reflect::get::<i32>(sc, "BaseCharacterLevel").unwrap_or(1);
        let extra = i32::from(reflect::get::<u16>(sc, "ExtraCharacterLevel").unwrap_or(0));
        u16::try_from((base + extra).max(1)).unwrap_or(u16::MAX)
    }

    fn snapshot(a: usize, team_wanted: &HashSet<i32>, classes: &mut HashMap<usize, (String, String)>) -> Option<(i32, TameSnap)> {
        if !unsafe { is_valid_uobj(a) } || !reflect::is_a(a, "PrimalDinoCharacter") {
            return None;
        }
        let team = reflect::get::<i32>(a, "TargetingTeam")?;
        if team < WILD_TEAM_MAX || !team_wanted.contains(&team) {
            return None;
        }
        if reflect::get_bool(a, "bIsDead") == Some(true) || reflect::get_bool(a, "bPendingKillPending") == Some(true) {
            return None;
        }
        let pos = actor_root_location(a)
            .map(|v| [v.x, v.y, v.z])
            .or_else(|| actor_location_arr(a))
            .filter(|p| p.iter().all(|c| c.is_finite()) && p.iter().any(|&c| c != 0.0))?;
        let cls = reflect::obj_class(a);
        let (species_path, species_name) = classes
            .entry(cls)
            .or_insert_with(|| {
                let name = reflect::get_fstring(a, "DescriptiveName")
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| short_species_name(&reflect::class_name(a)));
                (object_asset_path(cls).unwrap_or_default(), name)
            })
            .clone();
        let id1 = u64::from(reflect::get::<u32>(a, "DinoID1").unwrap_or(0));
        let id2 = u64::from(reflect::get::<u32>(a, "DinoID2").unwrap_or(0));
        let id = if id1 == 0 && id2 == 0 { a as u64 } else { (id1 << 32) | id2 };
        let mut bits = 0u8;
        for (field, flag) in [("bIsFemale", FLAG_FEMALE), ("bEnableTamedWandering", FLAG_WANDERING), ("bIsBaby", FLAG_BABY)] {
            if reflect::get_bool(a, field) == Some(true) {
                bits |= flag;
            }
        }
        if weak_valid(a, "TamedFollowTarget") {
            bits |= FLAG_FOLLOWING;
        }
        if weak_valid(a, "Rider") {
            bits |= FLAG_RIDDEN;
        }
        let aggression = Aggression::from_level(reflect::get::<i32>(a, "TamedAggressionLevel").unwrap_or(1));
        let name = reflect::get_fstring(a, "TamedName").map(|s| s.trim().to_string()).unwrap_or_default();
        let flags = pack_flags(bits, aggression);
        Some((team, TameSnap { id, species_path, species_name, level: level_of(a), flags, pos, name }))
    }

    fn send_all(p: Player, msgs: Vec<String>) {
        for m in msgs {
            players::send(p, &m);
        }
    }

    /// Sends a newly capable client (`hello` / rejoin) its tribe's tames from the last finished pass.
    pub fn sync_player(p: Player) {
        LIVE.with(|cell| {
            let mut l = cell.borrow_mut();
            let team = players::tribe_id(p);
            let mut vt = ViewerTames::default();
            let msgs = vt.update(l.last_pass.get(&team).map_or(&[][..], Vec::as_slice), true);
            l.viewers.insert(p, vt);
            send_all(p, msgs);
        });
    }

    /// Runs on livemods' 100 ms pass: advances the sliced actor walk and, when a pass finishes,
    /// sends every map viewer the changes to their tribe's tames. Idle when nobody can view.
    pub fn tick(gm: usize, capable: &HashSet<Player>, now: Instant) {
        LIVE.with(|cell| {
            let mut l = cell.borrow_mut();
            if capable.is_empty() {
                *l = Live::default();
                return;
            }
            l.viewers.retain(|p, _| capable.contains(p));
            let cursor = match l.cursor {
                Some(c) => c,
                None if l.pass_started.is_some_and(|t| now.duration_since(t) < PASS_INTERVAL) => return,
                None => {
                    l.pass_started = Some(now);
                    l.teams = capable.iter().map(|&p| players::tribe_id(p)).filter(|&t| t >= WILD_TEAM_MAX).collect();
                    l.building.clear();
                    l.classes.clear();
                    (0, 0)
                }
            };
            let world = if unsafe { is_valid_uobj(gm) } { unsafe { ark_server_abi::world::get_world_from_actor(gm) } } else { game_world() };
            let Live { teams, building, classes, .. } = &mut *l;
            let next = for_each_actor_slice(world, cursor, ACTORS_PER_TICK, |a| {
                if let Some((team, snap)) = snapshot(a, teams, classes) {
                    building.entry(team).or_default().push(snap);
                }
            });
            l.cursor = next;
            if next.is_some() {
                return;
            }
            l.last_pass = std::mem::take(&mut l.building);
            for &p in capable {
                let team = players::tribe_id(p);
                let Live { viewers, last_pass, .. } = &mut *l;
                let full = !viewers.contains_key(&p);
                let msgs = viewers.entry(p).or_default().update(last_pass.get(&team).map_or(&[][..], Vec::as_slice), full);
                send_all(p, msgs);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ark_contracts::map_tames::{TamesMsg, decode};

    fn snap(id: u64, species: &str, x: f32) -> TameSnap {
        TameSnap {
            id,
            species_path: format!("/Game/Dinos/{species}/{species}_Character_BP.{species}_Character_BP_C"),
            species_name: species.to_string(),
            level: 120,
            flags: 1,
            pos: [x, 0.0, 0.0],
            name: format!("{species} {id}"),
        }
    }

    fn decoded(msgs: &[String]) -> Vec<TamesMsg> {
        msgs.iter().map(|m| decode(m.strip_prefix("maptames ").unwrap()).unwrap()).collect()
    }

    #[test]
    fn first_update_sends_species_then_every_tame_and_repeats_send_nothing() {
        let mut vt = ViewerTames::default();
        let cur = vec![snap(1, "Raptor", 0.0), snap(2, "Rex", 10.0), snap(3, "Raptor", 20.0)];
        let msgs = decoded(&vt.update(&cur, true));
        assert_eq!(msgs[0], TamesMsg::Reset);
        let TamesMsg::Species(sp) = &msgs[1] else { panic!("{msgs:?}") };
        assert_eq!(sp.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), vec!["Raptor", "Rex"]);
        let TamesMsg::Upsert(ups) = &msgs[2] else { panic!() };
        assert_eq!(ups.iter().map(|t| (t.id, t.species)).collect::<Vec<_>>(), vec![(1, 0), (2, 1), (3, 0)]);
        assert_eq!(msgs.len(), 3);
        assert!(vt.update(&cur, false).is_empty(), "nothing changed, nothing sent");
    }

    #[test]
    fn small_moves_wait_big_moves_renames_and_deaths_send_once() {
        let mut vt = ViewerTames::default();
        vt.update(&[snap(1, "Raptor", 0.0), snap(2, "Rex", 0.0)], true);
        // 2 m drift stays quiet; drift accumulates against what was sent, so 4 m total goes out.
        assert!(vt.update(&[snap(1, "Raptor", 200.0), snap(2, "Rex", 0.0)], false).is_empty());
        let msgs = decoded(&vt.update(&[snap(1, "Raptor", 400.0), snap(2, "Rex", 0.0)], false));
        let [TamesMsg::Upsert(ups)] = msgs.as_slice() else { panic!("{msgs:?}") };
        assert_eq!((ups[0].id, ups[0].pos[0]), (1, 400.0));
        let mut renamed = snap(2, "Rex", 0.0);
        renamed.name = "Big Red".into();
        let msgs = decoded(&vt.update(&[renamed.clone(), snap(1, "Raptor", 400.0)], false));
        let [TamesMsg::Upsert(ups)] = msgs.as_slice() else { panic!("{msgs:?}") };
        assert_eq!(ups[0].name, "Big Red");
        // Raptor 1 died (or was cryo'd): one delete, and a new species arrives with its table row first.
        let msgs = decoded(&vt.update(&[renamed, snap(9, "Argentavis", 5.0)], false));
        assert!(matches!(&msgs[0], TamesMsg::Species(sp) if sp[0].idx == 2 && sp[0].name == "Argentavis"));
        assert!(matches!(&msgs[1], TamesMsg::Upsert(u) if u.len() == 1 && u[0].id == 9 && u[0].species == 2));
        assert_eq!(msgs[2], TamesMsg::Delete(vec![1]));
    }

    #[test]
    fn full_resync_resets_and_duplicate_ids_count_once() {
        let mut vt = ViewerTames::default();
        vt.update(&[snap(1, "Raptor", 0.0)], true);
        let msgs = decoded(&vt.update(&[snap(1, "Raptor", 0.0), snap(1, "Raptor", 0.0)], true));
        assert_eq!(msgs[0], TamesMsg::Reset);
        assert!(matches!(&msgs[2], TamesMsg::Upsert(u) if u.len() == 1));
        assert_eq!(decoded(&vt.update(&[], true)), vec![TamesMsg::Reset]);
        assert_eq!(short_species_name("Raptor_Character_BP_C"), "Raptor");
        assert_eq!(short_species_name("Bigfoot_Character_BP_Aggressive_C"), "Bigfoot");
        assert_eq!(short_species_name("Dodo_Character_BP_C"), "Dodo");
        assert_eq!(short_species_name("Spino_Character_BP_C"), "Spino");
        assert_eq!(short_species_name("Pela_Ice_C"), "Pela Ice");
    }
}

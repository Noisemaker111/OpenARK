//! The player's tribe tames as the server streams them (`maptames`, wire contract
//! `ark_contracts::map_tames`): a species table plus upserts/deletes applied in order.

use ark_contracts::map_tames::{FLAG_FEMALE, TamesMsg, decode, status_label};
use std::collections::HashMap;
use std::sync::Arc;

/// One tame ready to draw: its species is already resolved from the table.
#[derive(Clone, Debug, PartialEq)]
pub struct MapTame {
    pub id: u64,
    /// Blueprint class path used to find ARK's species icon (`map::species_icon`).
    pub species_path: Arc<str>,
    pub species_name: Arc<str>,
    pub level: u16,
    pub flags: u8,
    pub world: [f32; 3],
    /// Tamed name; empty when the player never named it.
    pub name: String,
}

impl MapTame {
    pub fn female(&self) -> bool {
        self.flags & FLAG_FEMALE != 0
    }

    pub fn display_name(&self) -> &str {
        if self.name.is_empty() { &self.species_name } else { &self.name }
    }

    /// Hover line, e.g. `Blue - Lvl 150 Raptor`.
    pub fn title(&self) -> String {
        format!("{} - Lvl {} {}", self.display_name(), self.level, self.species_name)
    }

    pub fn status(&self) -> String {
        status_label(self.flags)
    }
}

#[derive(Default)]
pub struct TameRoster {
    species: HashMap<u16, (Arc<str>, Arc<str>)>,
    /// Sorted by id so drawing order (and which icon a cluster shows) stays stable.
    tames: Vec<MapTame>,
}

impl TameRoster {
    pub fn tames(&self) -> &[MapTame] {
        &self.tames
    }

    /// Applies one `maptames` argument. Returns false for a message it does not understand.
    pub fn on_message(&mut self, arg: &str) -> bool {
        let Some(msg) = decode(arg) else { return false };
        match msg {
            TamesMsg::Reset => *self = Self::default(),
            TamesMsg::Species(rows) => {
                for s in rows {
                    self.species.insert(s.idx, (Arc::from(s.path.as_str()), Arc::from(s.name.as_str())));
                }
            }
            TamesMsg::Upsert(list) => {
                for t in list {
                    let (species_path, species_name) =
                        self.species.get(&t.species).cloned().unwrap_or_else(|| (Arc::from(""), Arc::from("Creature")));
                    let tame = MapTame {
                        id: t.id,
                        species_path,
                        species_name,
                        level: t.level,
                        flags: t.flags,
                        world: t.pos,
                        name: t.name,
                    };
                    match self.tames.binary_search_by_key(&t.id, |m| m.id) {
                        Ok(i) => self.tames[i] = tame,
                        Err(i) => self.tames.insert(i, tame),
                    }
                }
            }
            TamesMsg::Delete(ids) => self.tames.retain(|m| !ids.contains(&m.id)),
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ark_contracts::map_tames::{
        Aggression, FLAG_FOLLOWING, WireSpecies, WireTame, encode_deletes, encode_reset, encode_species, encode_upserts,
        pack_flags,
    };

    fn feed(r: &mut TameRoster, msgs: Vec<String>) {
        for m in msgs {
            assert!(r.on_message(m.strip_prefix("maptames ").unwrap()), "{m}");
        }
    }

    fn wire(id: u64, species: u16, name: &str, x: f32) -> WireTame {
        let flags = pack_flags(FLAG_FEMALE | FLAG_FOLLOWING, Aggression::Passive);
        WireTame { id, species, level: 224, flags, pos: [x, 2.0, 3.0], name: name.into() }
    }

    #[test]
    fn server_stream_builds_a_sorted_roster_with_species_and_titles() {
        let mut r = TameRoster::default();
        let raptor = "/Game/PrimalEarth/Dinos/Raptor/Raptor_Character_BP.Raptor_Character_BP_C";
        feed(&mut r, vec![encode_reset()]);
        feed(&mut r, encode_species(&[WireSpecies { idx: 0, path: raptor.into(), name: "Raptor".into() }]));
        feed(&mut r, encode_upserts(&[wire(9, 0, "Blue", 1.0), wire(4, 0, "", 2.0)]));
        let ids: Vec<u64> = r.tames().iter().map(|t| t.id).collect();
        assert_eq!(ids, vec![4, 9]);
        assert_eq!(&*r.tames()[1].species_path, raptor);
        assert_eq!(r.tames()[1].title(), "Blue - Lvl 224 Raptor");
        assert_eq!(r.tames()[0].display_name(), "Raptor", "unnamed tames show their species");
        assert!(r.tames()[0].female());
        assert_eq!(r.tames()[0].status(), "Following · Passive");

        // Moves replace in place, deletes remove, reset clears species and tames.
        feed(&mut r, encode_upserts(&[wire(9, 0, "Blue", 500.0)]));
        assert_eq!((r.tames().len(), r.tames()[1].world[0]), (2, 500.0));
        feed(&mut r, encode_deletes(&[4]));
        assert_eq!(r.tames().iter().map(|t| t.id).collect::<Vec<_>>(), vec![9]);
        feed(&mut r, vec![encode_reset()]);
        assert!(r.tames().is_empty());
        // A tame whose species row never arrived still draws, as a generic creature.
        feed(&mut r, encode_upserts(&[wire(1, 7, "", 0.0)]));
        assert_eq!((&*r.tames()[0].species_name, &*r.tames()[0].species_path), ("Creature", ""));
        assert!(!r.on_message("nonsense"));
    }
}

//! `maptames` wire contract: the server streams each player's tribe tames (species, name, level,
//! gender, status, position) to their map. A client only has nearby dinos replicated, so far tames
//! come from here. One verb, four message kinds (each one RPC, at most `MAX_WIRE_LEN` bytes):
//!
//! - `maptames reset` forgets every tame and species (first message of a full sync).
//! - `maptames sp <idx>|<class path>|<species name>;...` adds species-table rows that `up` refers to.
//! - `maptames up <id>|<sp>|<level>|<flags>|<x>|<y>|<z>|<name>;...` adds or replaces tames.
//! - `maptames del <id>,<id>,...` removes tames (died, cryo'd, transferred, tribe changed).
//!
//! `id` is `DinoID1 << 32 | DinoID2`; positions are whole Unreal units; an empty name means "use the
//! species name". The class path is the blueprint class (`/Game/.../Raptor_Character_BP.Raptor_Character_BP_C`)
//! the client uses to find ARK's own species icon.

use crate::map_social::{MAX_WIRE_LEN, clean_wire_name};

pub const VERB: &str = "maptames";
pub const MAX_NAME_CHARS: usize = 32;

pub const FLAG_FEMALE: u8 = 1 << 0;
pub const FLAG_FOLLOWING: u8 = 1 << 1;
pub const FLAG_WANDERING: u8 = 1 << 2;
pub const FLAG_RIDDEN: u8 = 1 << 3;
pub const FLAG_BABY: u8 = 1 << 4;
/// Bits 5..6 carry `APrimalDinoCharacter::TamedAggressionLevel` (0 passive .. 3 attack my target).
const AGGRO_SHIFT: u8 = 5;
const AGGRO_MASK: u8 = 0b11 << AGGRO_SHIFT;

/// ARK's tamed aggression setting (`TamedAggressionLevel`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Aggression {
    Passive,
    Neutral,
    Aggressive,
    AttackTarget,
}

impl Aggression {
    pub fn from_level(level: i32) -> Self {
        match level {
            i32::MIN..=0 => Self::Passive,
            1 => Self::Neutral,
            2 => Self::Aggressive,
            _ => Self::AttackTarget,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Passive => "Passive",
            Self::Neutral => "Neutral",
            Self::Aggressive => "Aggressive",
            Self::AttackTarget => "Attack My Target",
        }
    }
}

/// Packs the status bits and aggression into one wire byte.
pub fn pack_flags(bits: u8, aggression: Aggression) -> u8 {
    (bits & !AGGRO_MASK) | ((aggression as u8) << AGGRO_SHIFT)
}

/// One tame as sent on the wire. `species` indexes the per-viewer species table.
#[derive(Clone, Debug, PartialEq)]
pub struct WireTame {
    pub id: u64,
    pub species: u16,
    pub level: u16,
    pub flags: u8,
    pub pos: [f32; 3],
    pub name: String,
}

impl WireTame {
    pub fn has(&self, flag: u8) -> bool {
        self.flags & flag != 0
    }

    pub fn aggression(&self) -> Aggression {
        aggression_of(self.flags)
    }
}

pub fn aggression_of(flags: u8) -> Aggression {
    Aggression::from_level(i32::from((flags & AGGRO_MASK) >> AGGRO_SHIFT))
}

/// Short status line for a tame: what it is doing, then its aggression.
pub fn status_label(flags: u8) -> String {
    let doing = if flags & FLAG_RIDDEN != 0 {
        "Ridden"
    } else if flags & FLAG_FOLLOWING != 0 {
        "Following"
    } else if flags & FLAG_WANDERING != 0 {
        "Wandering"
    } else {
        "Staying"
    };
    format!("{doing} · {}", aggression_of(flags).label())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WireSpecies {
    pub idx: u16,
    pub path: String,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq)]
pub enum TamesMsg {
    Reset,
    Species(Vec<WireSpecies>),
    Upsert(Vec<WireTame>),
    Delete(Vec<u64>),
}

pub fn encode_reset() -> String {
    format!("{VERB} reset")
}

pub fn encode_species(rows: &[WireSpecies]) -> Vec<String> {
    let entries = rows.iter().map(|s| format!("{}|{}|{}", s.idx, clean_field(&s.path), clean_field(&s.name)));
    chunk("sp", ';', entries)
}

pub fn encode_upserts(tames: &[WireTame]) -> Vec<String> {
    let entries = tames.iter().map(|t| {
        format!(
            "{}|{}|{}|{}|{:.0}|{:.0}|{:.0}|{}",
            t.id,
            t.species,
            t.level,
            t.flags,
            t.pos[0],
            t.pos[1],
            t.pos[2],
            clean_wire_name(&t.name, MAX_NAME_CHARS)
        )
    });
    chunk("up", ';', entries)
}

pub fn encode_deletes(ids: &[u64]) -> Vec<String> {
    chunk("del", ',', ids.iter().map(u64::to_string))
}

fn clean_field(s: &str) -> String {
    clean_wire_name(s, 240)
}

/// Packs entries into as few `maptames <kind> a<sep>b...` messages as fit in `MAX_WIRE_LEN`.
fn chunk(kind: &str, sep: char, entries: impl Iterator<Item = String>) -> Vec<String> {
    let head = format!("{VERB} {kind} ");
    let mut out = Vec::new();
    let mut cur = head.clone();
    for e in entries {
        if cur.len() > head.len() && cur.len() + 1 + e.len() > MAX_WIRE_LEN {
            out.push(std::mem::replace(&mut cur, head.clone()));
        }
        if cur.len() > head.len() {
            cur.push(sep);
        }
        cur.push_str(&e);
    }
    if cur.len() > head.len() {
        out.push(cur);
    }
    out
}

/// Decodes the argument of a `maptames` message (the text after the verb). Malformed entries
/// are skipped; an unknown kind returns `None`.
pub fn decode(arg: &str) -> Option<TamesMsg> {
    let arg = arg.trim();
    let (kind, rest) = arg.split_once(' ').unwrap_or((arg, ""));
    let entries = |sep: char| rest.split(sep).map(str::trim).filter(|e| !e.is_empty());
    match kind {
        "reset" => Some(TamesMsg::Reset),
        "sp" => Some(TamesMsg::Species(entries(';').filter_map(decode_species).collect())),
        "up" => Some(TamesMsg::Upsert(entries(';').filter_map(decode_tame).collect())),
        "del" => Some(TamesMsg::Delete(entries(',').filter_map(|e| e.parse().ok()).collect())),
        _ => None,
    }
}

fn decode_species(e: &str) -> Option<WireSpecies> {
    let mut c = e.splitn(3, '|');
    let idx = c.next()?.parse().ok()?;
    let path = c.next()?.to_string();
    let name = c.next().unwrap_or("").to_string();
    Some(WireSpecies { idx, path, name })
}

fn decode_tame(e: &str) -> Option<WireTame> {
    let mut c = e.splitn(8, '|');
    let id = c.next()?.parse().ok()?;
    let species = c.next()?.parse().ok()?;
    let level = c.next()?.parse().ok()?;
    let flags = c.next()?.parse().ok()?;
    let x: f32 = c.next()?.parse().ok()?;
    let y: f32 = c.next()?.parse().ok()?;
    let z: f32 = c.next()?.parse().ok()?;
    if ![x, y, z].iter().all(|v| v.is_finite()) {
        return None;
    }
    let name = c.next().unwrap_or("").to_string();
    Some(WireTame { id, species, level, flags, pos: [x, y, z], name })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tame(id: u64, name: &str) -> WireTame {
        WireTame {
            id,
            species: 3,
            level: 150,
            flags: pack_flags(FLAG_FEMALE | FLAG_FOLLOWING, Aggression::Aggressive),
            pos: [-12345.6, 98765.4, -300.0],
            name: name.to_string(),
        }
    }

    #[test]
    fn every_message_kind_round_trips() {
        assert_eq!(decode("reset"), Some(TamesMsg::Reset));
        let sp = vec![WireSpecies {
            idx: 3,
            path: "/Game/PrimalEarth/Dinos/Raptor/Raptor_Character_BP.Raptor_Character_BP_C".into(),
            name: "Raptor".into(),
        }];
        let msgs = encode_species(&sp);
        assert_eq!(msgs.len(), 1);
        assert_eq!(decode(msgs[0].strip_prefix("maptames ").unwrap()), Some(TamesMsg::Species(sp)));

        let up = encode_upserts(&[tame(7 << 32 | 9, "Blue|;Girl")]);
        let Some(TamesMsg::Upsert(got)) = decode(up[0].strip_prefix("maptames ").unwrap()) else { panic!() };
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].id, 7 << 32 | 9);
        assert_eq!(got[0].name, "BlueGirl");
        assert_eq!(got[0].pos, [-12346.0, 98765.0, -300.0]);
        assert!(got[0].has(FLAG_FEMALE) && got[0].has(FLAG_FOLLOWING) && !got[0].has(FLAG_WANDERING));
        assert_eq!(got[0].aggression(), Aggression::Aggressive);
        assert_eq!(status_label(got[0].flags), "Following · Aggressive");

        let del = encode_deletes(&[1, 2, u64::MAX]);
        assert_eq!(decode(del[0].strip_prefix("maptames ").unwrap()), Some(TamesMsg::Delete(vec![1, 2, u64::MAX])));
        assert_eq!(decode("bogus 1"), None);
    }

    #[test]
    fn big_tribes_split_into_messages_that_fit_and_lose_nothing() {
        let tames: Vec<WireTame> = (0..400).map(|i| tame(i, &format!("Tame number {i} with a long name"))).collect();
        let msgs = encode_upserts(&tames);
        assert!(msgs.len() > 10);
        let mut ids = Vec::new();
        for m in &msgs {
            assert!(m.len() <= MAX_WIRE_LEN, "{} > {MAX_WIRE_LEN}", m.len());
            let Some(TamesMsg::Upsert(got)) = decode(m.strip_prefix("maptames ").unwrap()) else { panic!() };
            ids.extend(got.iter().map(|t| t.id));
        }
        assert_eq!(ids, (0..400).collect::<Vec<_>>());
        assert!(encode_upserts(&[]).is_empty());
        assert!(encode_deletes(&[]).is_empty());
    }

    #[test]
    fn malformed_entries_are_skipped_not_fatal() {
        let Some(TamesMsg::Upsert(got)) = decode("up 1|0|5|0|1|2|3|A;junk;2|0|5|0|NaN|2|3|B;3|0|5|0|1|2|3") else {
            panic!()
        };
        assert_eq!(got.iter().map(|t| t.id).collect::<Vec<_>>(), vec![1, 3]);
        assert_eq!(got[1].name, "");
        assert_eq!(Aggression::from_level(-1), Aggression::Passive);
        assert_eq!(Aggression::from_level(9), Aggression::AttackTarget);
    }
}

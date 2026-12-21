//! `shrink` wire contract and the Shrink Gate's identity (Jon, Dec 20 2026: "gates but instead of a
//! door its a 10x shrinkifier ... the gate just goes on a regular frame. have it be higher up in the
//! engrams tier").
//!
//! The Shrink Gate is ARK's own Metal Dinosaur Gate engram, which this cluster hides because
//! Structures Plus replaces it (`SPLUS_REPLACED_VANILLA_ENGRAMS`). The server un-hides that one
//! engram at a higher level and point cost, our client renames it, and every `Gate_Metal_C` placed
//! after the feature first ran on a map is a shrink gate. No new cooked content: a player without
//! our client still sees a Metal Dinosaur Gate and can join as before.
//!
//! Actor scale doesn't replicate in UE4, so the server (crates/livemods/src/shrink_gate.rs) shrinks
//! a pawn on its side and tells every DLL client which pawns are shrunk; the client
//! (crates/ark-render/src/shrink_gate.rs) applies the same scale to its copies.
//!
//! Messages (one verb, each at most `MAX_WIRE_LEN` bytes):
//! - `shrink gate <level>|<points>`: the server runs the Shrink Gate; rename it and show its engram.
//! - `shrink reset`: the full list of shrunk pawns follows (`set` chunks); forget the old one.
//! - `shrink set <key>=<scale>;...`: these pawns are shrunk to this world scale.
//!
//! `<key>` is `p<LinkedPlayerDataID>` for a survivor or `d<DinoID1 << 32 | DinoID2>` for a tame;
//! `<scale>` is the uniform world scale to show (the pawn's own scale times [`SHRINK_FACTOR`]).

use crate::map_social::MAX_WIRE_LEN;

pub const VERB: &str = "shrink";
/// Walking through a Shrink Gate makes a pawn 10x smaller (Jon: "a 10x shrinkifier").
pub const SHRINK_FACTOR: f32 = 0.1;
/// The engram that becomes the Shrink Gate (vanilla Metal Dinosaur Gate, hidden for S+).
pub const ENGRAM_CLASS: &str = "EngramEntry_MetalGate_C";
/// The item that engram crafts.
pub const ITEM_CLASS: &str = "PrimalItemStructure_MetalGate_C";
/// The structure that item places (snaps into a dinosaur gateway like any gate).
pub const STRUCTURE_CLASS: &str = "Gate_Metal_C";
/// "Higher up in the engrams tier" (Jon): a product choice, not a stock number. The server sets
/// these in its `OverrideEngramEntries` entry (`UPrimalEngramEntry::GetRequiredLevel` and
/// `GetRequiredEngramPoints` read that entry first).
pub const DEFAULT_LEVEL: i32 = 75;
pub const DEFAULT_POINTS: i32 = 35;
pub const DISPLAY_NAME: &str = "Shrink Gate";
pub const DESCRIPTION: &str = "Snaps into a dinosaur gateway like any gate. Anyone who walks all the way through it, \
survivor or tame, ridden or following, comes out 10x smaller. Walk back through to grow back.";

/// One shrunk pawn, as both sides name it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum PawnKey {
    /// `AShooterCharacter::LinkedPlayerDataID`.
    Player(u64),
    /// `APrimalDinoCharacter::DinoID1 << 32 | DinoID2`.
    Dino(u64),
}

impl PawnKey {
    pub fn dino(id1: u32, id2: u32) -> Self {
        Self::Dino((u64::from(id1) << 32) | u64::from(id2))
    }

    pub fn wire(self) -> String {
        match self {
            Self::Player(id) => format!("p{id}"),
            Self::Dino(id) => format!("d{id}"),
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        let s = s.trim();
        let (kind, id) = s.split_at_checked(1)?;
        let id: u64 = id.parse().ok()?;
        if id == 0 {
            return None;
        }
        match kind {
            "p" => Some(Self::Player(id)),
            "d" => Some(Self::Dino(id)),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum ShrinkMsg {
    Gate { level: i32, points: i32 },
    Reset,
    Set(Vec<(PawnKey, f32)>),
}

pub fn encode_gate(level: i32, points: i32) -> String {
    format!("{VERB} gate {level}|{points}")
}

/// `reset` then as many `set` chunks as the list needs.
pub fn encode_full(entries: &[(PawnKey, f32)]) -> Vec<String> {
    let mut out = vec![format!("{VERB} reset")];
    let head = format!("{VERB} set ");
    let mut cur = String::new();
    for (k, s) in entries {
        if !s.is_finite() || *s <= 0.0 {
            continue;
        }
        let item = format!("{}={:.4}", k.wire(), s);
        if !cur.is_empty() && head.len() + cur.len() + 1 + item.len() > MAX_WIRE_LEN {
            out.push(format!("{head}{cur}"));
            cur.clear();
        }
        if !cur.is_empty() {
            cur.push(';');
        }
        cur.push_str(&item);
    }
    if !cur.is_empty() {
        out.push(format!("{head}{cur}"));
    }
    out
}

/// Decodes what follows `shrink ` (the client's livemods router strips the verb).
pub fn decode(arg: &str) -> Option<ShrinkMsg> {
    let (kind, rest) = arg.trim().split_once(' ').unwrap_or((arg.trim(), ""));
    match kind {
        "gate" => {
            let (l, p) = rest.split_once('|')?;
            Some(ShrinkMsg::Gate { level: l.trim().parse().ok()?, points: p.trim().parse().ok()? })
        }
        "reset" => Some(ShrinkMsg::Reset),
        "set" => {
            let mut v = Vec::new();
            for part in rest.split(';').filter(|p| !p.trim().is_empty()) {
                let (k, s) = part.split_once('=')?;
                let s: f32 = s.trim().parse().ok()?;
                if !s.is_finite() || s <= 0.0 {
                    return None;
                }
                v.push((PawnKey::parse(k)?, s));
            }
            Some(ShrinkMsg::Set(v))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_round_trip_and_reject_junk() {
        for k in [PawnKey::Player(7), PawnKey::dino(0xdead_beef, 42), PawnKey::Dino(u64::MAX)] {
            assert_eq!(PawnKey::parse(&k.wire()), Some(k));
        }
        assert_eq!(PawnKey::dino(1, 2), PawnKey::Dino((1 << 32) | 2));
        for bad in ["", "p", "x5", "p0", "d-1", "pabc"] {
            assert_eq!(PawnKey::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn full_list_resets_then_chunks_under_the_wire_limit() {
        let many: Vec<(PawnKey, f32)> = (1..=200u64).map(|i| (PawnKey::Dino(u64::MAX - i), 0.1)).collect();
        let msgs = encode_full(&many);
        assert_eq!(msgs[0], "shrink reset");
        assert!(msgs.len() > 2, "200 tames need several chunks");
        let mut back = Vec::new();
        for m in &msgs {
            assert!(m.len() <= MAX_WIRE_LEN, "{} bytes", m.len());
            match decode(m.strip_prefix("shrink ").unwrap()).unwrap() {
                ShrinkMsg::Reset => assert!(back.is_empty()),
                ShrinkMsg::Set(v) => back.extend(v),
                other => panic!("{other:?}"),
            }
        }
        assert_eq!(back.len(), 200);
        assert!(back.iter().all(|(_, s)| (*s - 0.1).abs() < 1e-6));
        assert_eq!(encode_full(&[]), vec!["shrink reset".to_string()]);
    }

    #[test]
    fn gate_announce_and_bad_sets_decode() {
        assert_eq!(decode("gate 75|35"), Some(ShrinkMsg::Gate { level: 75, points: 35 }));
        assert_eq!(encode_gate(75, 35), "shrink gate 75|35");
        assert_eq!(decode("set p5=0.1000;d9=0.0500"), Some(ShrinkMsg::Set(vec![(PawnKey::Player(5), 0.1), (PawnKey::Dino(9), 0.05)])));
        assert_eq!(decode("set p5=0"), None);
        assert_eq!(decode("set p5=NaN"), None);
        assert_eq!(decode("set"), Some(ShrinkMsg::Set(vec![])));
        assert_eq!(decode("grow p5"), None);
    }
}

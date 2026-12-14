//! Every dino in a world save, by its `DinoID1:DinoID2` (the pair ARK keeps for a dino across
//! saves, the same `ids` the livemods witness log writes), with class, name, tamer and location.
//! Answers "is that dino still in this save?" without a hand-written Python parser (rows D5, D19,
//! D20: one worker wrote arkobj.py and shipped it to the host in a heredoc six times).
use crate::value::{Value, decode};
use crate::Save;

#[derive(Clone, Debug, PartialEq)]
pub struct Dino {
    /// `DinoID1:DinoID2`.
    pub ids: String,
    pub class: String,
    /// `TamedName` (empty for wild dinos and unnamed tames).
    pub name: String,
    /// `TamerString` (tribe or player that tamed it; empty when wild).
    pub tamer: String,
    pub team: i64,
    pub location: Option<[f32; 3]>,
}

fn prop<'a>(save: &'a Save, o: &'a crate::Object, name: &str) -> Option<Value> {
    o.properties.iter().find(|p| save.name(p.name) == name).map(|p| decode(save, p))
}

fn int(v: Option<Value>) -> Option<i64> {
    match v? {
        Value::Int(i) => Some(i),
        Value::UInt(u) => i64::try_from(u).ok(),
        _ => None,
    }
}

fn text(v: Option<Value>) -> String {
    match v {
        Some(Value::Str(s) | Value::Name(s)) => s,
        _ => String::new(),
    }
}

/// Every object with both `DinoID1` and `DinoID2` (dino characters, wild and tamed).
pub fn dinos(save: &Save) -> Vec<Dino> {
    let mut out = Vec::new();
    for o in &save.objects {
        let (Some(a), Some(b)) = (int(prop(save, o, "DinoID1")), int(prop(save, o, "DinoID2"))) else { continue };
        out.push(Dino {
            ids: format!("{}:{}", a as u32, b as u32),
            class: save.name(o.class),
            name: text(prop(save, o, "TamedName")),
            tamer: text(prop(save, o, "TamerString")),
            team: int(prop(save, o, "TargetingTeam")).unwrap_or(0),
            location: o.location.map(|l| [l[0], l[1], l[2]]),
        });
    }
    out
}

/// True when `d` matches a filter: `a:b` ids, or text found in its class, name or tamer (any case).
pub fn matches(d: &Dino, filter: &str) -> bool {
    if filter.contains(':') && filter.split(':').all(|p| p.parse::<u32>().is_ok()) {
        return d.ids == filter;
    }
    let f = filter.to_ascii_lowercase();
    [&d.class, &d.name, &d.tamer].iter().any(|s| s.to_ascii_lowercase().contains(&f))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{NameRef, Property, Tag};

    #[test]
    fn finds_dinos_by_their_id_pair_and_reads_name_tamer_team() {
        let mut save = crate::tests::sample();
        let base = save.names.len() as i32;
        for n in ["DinoID1", "UInt32Property", "DinoID2", "TamedName", "TamerString", "TargetingTeam", "IntProperty"] {
            save.names.push(ue_archive::ArkStr::new(n));
        }
        let n = |i: i32| NameRef { index: base + i + 1, instance: 0 };
        let str_val = |s: &str| {
            let mut v = (s.len() as i32 + 1).to_le_bytes().to_vec();
            v.extend_from_slice(s.as_bytes());
            v.push(0);
            v
        };
        let props = &mut save.objects[0].properties;
        props.push(Property { name: n(0), ty: n(1), size: 4, index: 0, tag: Tag::None, value: 47_132_398u32.to_le_bytes().to_vec() });
        props.push(Property { name: n(2), ty: n(1), size: 4, index: 0, tag: Tag::None, value: 27_363_712u32.to_le_bytes().to_vec() });
        let name_ty = NameRef { index: 17, instance: 0 }; // StrProperty in the sample's name table
        props.push(Property { name: n(3), ty: name_ty, size: 7, index: 0, tag: Tag::None, value: str_val("Rexy") });
        props.push(Property { name: n(4), ty: name_ty, size: 8, index: 0, tag: Tag::None, value: str_val("Humans") });
        props.push(Property { name: n(5), ty: n(6), size: 4, index: 0, tag: Tag::None, value: 1_103_873_111i32.to_le_bytes().to_vec() });
        let found = dinos(&save);
        assert_eq!(found.len(), 1, "only the object with both ids is a dino");
        let d = &found[0];
        assert_eq!(d.ids, "47132398:27363712");
        assert_eq!((d.name.as_str(), d.tamer.as_str(), d.team), ("Rexy", "Humans", 1_103_873_111));
        assert_eq!(d.location, Some([1.0, 2.0, 3.0]));
        assert!(matches(d, "47132398:27363712") && !matches(d, "1:2"));
        assert!(matches(d, "dodo") && matches(d, "humans"));
    }
}

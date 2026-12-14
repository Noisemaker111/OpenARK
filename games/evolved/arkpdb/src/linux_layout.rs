//! Linux offsets for the server map. The Linux server has no debug info, and the Windows server
//! PDB's layouts are not Linux's: platform `#if`s and the compiler move fields (`AActor` is 8 bytes
//! shorter on Linux from +0x88 on). The Linux server's own reflection data
//! (`ark_contracts::type_layout`, written by `openark map linux`) holds the real offset of every
//! property of every native class and struct, so:
//! - a PDB field with a property of the same name (case-insensitive, as `FName`s are) takes the
//!   property's offset: [`How::Reflected`];
//! - a field between two such anchors that moved by the same number of bits moved by that much too:
//!   [`How::Between`]. The class's start (0 without a base, else the end of a base that has a Linux
//!   size) and its end (the Linux size) count as anchors;
//! - any other field has no Linux offset. A wrong offset is worse than none: the map leaves it out,
//!   so code that needs it fails to build instead of reading the wrong bytes.
use crate::types::Types;
use ark_contracts::type_layout::{Prop, Struct};
use pdb::TypeData;
use std::collections::HashMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum How {
    Reflected,
    Between,
}

/// A field's Linux place: the byte, and for a bitfield the bit inside that byte.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Placed {
    pub byte: u64,
    pub bit: Option<u8>,
    pub how: How,
}

/// One PDB field as [`place`] sees it: name, Windows position in bits, whether it is a bitfield.
pub struct Win<'a> {
    pub name: &'a str,
    pub bit: u64,
    pub bitfield: bool,
}

/// A class or struct the Linux server reflects.
pub struct LinuxType {
    pub path: String,
    pub size: u64,
    /// Parallel to [`Types::fields`].
    pub fields: Vec<Option<Placed>>,
}

/// The Linux place of each field (same order as `fields`): `start` is the shift in bits at the
/// class's start, `end` its (Windows, Linux) size in bytes.
pub fn place(fields: &[Win], props: &[Prop], start: Option<i64>, end: Option<(u64, u64)>) -> Vec<Option<Placed>> {
    let by_name: HashMap<String, &Prop> = props.iter().map(|p| (p.name.to_ascii_lowercase(), p)).collect();
    let linux_bit = |f: &Win| -> Option<i64> {
        let p = by_name.get(&f.name.to_ascii_lowercase())?;
        Some(p.bit().map_or(i64::from(p.offset) * 8, |b| b as i64))
    };
    let mut order: Vec<usize> = (0..fields.len()).collect();
    order.sort_by_key(|&i| fields[i].bit);
    let shift: Vec<Option<i64>> = order.iter().map(|&i| linux_bit(&fields[i]).map(|l| l - fields[i].bit as i64)).collect();
    let end = end.map(|(win, linux)| (linux as i64 - win as i64) * 8);
    let mut out = vec![None; fields.len()];
    for (k, &i) in order.iter().enumerate() {
        let (moved, how) = match shift[k] {
            Some(s) => (Some(s), How::Reflected),
            None => {
                let before = shift[..k].iter().rev().find_map(|s| *s).or(start);
                let after = shift[k + 1..].iter().find_map(|s| *s).or(end);
                (before.filter(|b| Some(*b) == after), How::Between)
            }
        };
        let Some(m) = moved else { continue };
        let Ok(bit) = u64::try_from(fields[i].bit as i64 + m) else { continue };
        out[i] = Some(Placed { byte: bit / 8, bit: (fields[i].bitfield || bit % 8 != 0).then_some((bit % 8) as u8), how });
    }
    out
}

/// The PDB class a reflected class or struct is: `Actor` is `AActor` or `UActor`, `Vector` is
/// `FVector`.
fn pdb_name<'t>(t: &'t Types, s: &Struct) -> Option<(&'t String, pdb::TypeIndex)> {
    let n = s.name();
    let candidates = if s.kind == "Class" { [format!("A{n}"), format!("U{n}")] } else { [format!("F{n}"), n.to_string()] };
    candidates.iter().find_map(|c| t.defs().get_key_value(c).filter(|(_, i)| matches!(t.get(**i), Some(TypeData::Class(_)))).map(|(k, i)| (k, *i)))
}

/// Every PDB class the Linux server reflects, by its PDB name.
pub fn lay(t: &Types, layouts: &[Struct]) -> HashMap<String, LinuxType> {
    let mut found: HashMap<String, (pdb::TypeIndex, &Struct)> = HashMap::new();
    for s in layouts {
        if let Some((name, idx)) = pdb_name(t, s) {
            found.entry(name.clone()).or_insert((idx, s));
        }
    }
    let size_of = |name: &str| found.get(name).map(|(idx, s)| (t.size(*idx).unwrap_or(0), u64::from(s.size)));
    let mut out = HashMap::new();
    for (name, (idx, s)) in &found {
        let pdb_fields = t.fields(*idx);
        let wins: Vec<Win> = pdb_fields
            .iter()
            .map(|f| {
                let bits = t.bitfield_info(f.ty);
                Win { name: &f.name, bit: f.offset * 8 + bits.map_or(0, |(pos, _)| u64::from(pos)), bitfield: bits.is_some() }
            })
            .collect();
        let bases = t.bases(*idx);
        let start = match bases.as_slice() {
            [] => Some(0),
            [(_, b)] => size_of(&t.name(*b)).map(|(win, linux)| (linux as i64 - win as i64) * 8),
            _ => None,
        };
        let fields = place(&wins, &s.props, start, size_of(name));
        out.insert(name.clone(), LinuxType { path: s.path.clone(), size: u64::from(s.size), fields });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn prop(name: &str, offset: u32, bool: Option<[u8; 4]>) -> Prop {
        Prop { name: name.into(), class: "X".into(), offset, size: 4, dim: 1, bool }
    }
    fn win(name: &str, byte: u64, pos: Option<u64>) -> Win<'_> {
        Win { name, bit: byte * 8 + pos.unwrap_or(0), bitfield: pos.is_some() }
    }

    /// `AActor` as the Windows server PDB and the Linux server's reflection have it: Windows has
    /// 8 bytes at +0x88 that Linux does not, so from there on everything is 8 lower on Linux.
    #[test]
    fn fields_take_reflected_offsets_and_unreflected_ones_between_equal_shifts_follow_them() {
        let fields = [
            win("bHidden", 0x80, Some(0)),
            win("CustomTimeDilation", 0x84, None),
            win("bWindowsOnly", 0x88, Some(0)),
            win("Threshold", 0x8c, None),
            win("bReplicateInstigator", 0x90, Some(0)),
            win("bStasised", 0x90, Some(6)),
            win("bPendingNetUpdate", 0x90, Some(8)),
            win("Owner", 0x98, None),
            win("Tail", 0x470, None),
        ];
        let props = [
            prop("bHidden", 0x80, Some([1, 0, 1, 1])),
            prop("customtimedilation", 0x84, None),
            prop("bReplicateInstigator", 0x88, Some([1, 0, 1, 1])),
            prop("Owner", 0x90, None),
        ];
        let p = place(&fields, &props, Some(0), Some((0x478, 0x470)));
        let r = |byte, bit| Some(Placed { byte, bit, how: How::Reflected });
        let b = |byte, bit| Some(Placed { byte, bit, how: How::Between });
        assert_eq!(p[0], r(0x80, Some(0)));
        assert_eq!(p[1], r(0x84, None), "names match case-insensitively, as FNames do");
        assert_eq!(p[2], None, "between a shift of 0 and one of -8: unknown");
        assert_eq!(p[3], None);
        assert_eq!(p[4], r(0x88, Some(0)));
        assert_eq!(p[5], b(0x88, Some(6)));
        assert_eq!(p[6], b(0x89, Some(0)), "bit 8 of the word is bit 0 of its second byte");
        assert_eq!(p[7], r(0x90, None));
        assert_eq!(p[8], b(0x468, None), "after the last property, the size's shift agrees");
        // Without the size, nothing after the last property is known.
        assert_eq!(place(&fields, &props, Some(0), None)[8], None);
    }
}

//! Typed views of property values, for reading a world (stats, diffs) without changing how it is
//! stored: every value stays the bytes the server wrote.
use ue_archive::Reader;
use crate::{Property, Save, Tag};

#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Bool(bool),
    Int(i64),
    UInt(u64),
    Float(f64),
    Str(String),
    Name(String),
    /// Enum type and value name, or a plain byte.
    Enum(String, String),
    Byte(u8),
    /// An object in this save by index, or a path outside it.
    Object(ObjRef),
    /// Struct type; its bytes stay raw (native structs) or nested properties.
    Struct(String),
    /// Element type and element count.
    Array(String, usize),
    Raw(usize),
}

#[derive(Clone, Debug, PartialEq)]
pub enum ObjRef {
    Index(i32),
    Path(String),
}

/// The value of `p` as its type says, or `Raw` when the bytes do not fit the type.
pub fn decode(save: &Save, p: &Property) -> Value {
    let ty = save.name(p.ty);
    let v = &p.value;
    let mut r = Reader::new(v);
    let int = |n: usize| -> Option<i64> {
        (v.len() == n).then(|| {
            let mut b = [0u8; 8];
            b[..n].copy_from_slice(v);
            let raw = i64::from_le_bytes(b);
            let shift = 64 - 8 * n as u32;
            (raw << shift) >> shift
        })
    };
    let uint = |n: usize| -> Option<u64> {
        (v.len() == n).then(|| {
            let mut b = [0u8; 8];
            b[..n].copy_from_slice(v);
            u64::from_le_bytes(b)
        })
    };
    let out = match (ty.as_str(), &p.tag) {
        ("BoolProperty", Tag::Bool(b)) => Some(Value::Bool(*b != 0)),
        ("ByteProperty", Tag::Byte(e)) => {
            let enum_name = save.name(*e);
            if enum_name == "None" { v.first().map(|&b| Value::Byte(b)) } else { r.name().ok().map(|n| Value::Enum(enum_name, save.name(n))) }
        }
        ("Int8Property", _) => int(1).map(Value::Int),
        ("Int16Property", _) => int(2).map(Value::Int),
        ("IntProperty", _) => int(4).map(Value::Int),
        ("Int64Property", _) => int(8).map(Value::Int),
        ("UInt16Property", _) => uint(2).map(Value::UInt),
        ("UInt32Property", _) => uint(4).map(Value::UInt),
        ("UInt64Property", _) => uint(8).map(Value::UInt),
        ("FloatProperty", _) => (v.len() == 4).then(|| Value::Float(f64::from(f32::from_le_bytes([v[0], v[1], v[2], v[3]])))),
        ("DoubleProperty", _) => (v.len() == 8).then(|| Value::Float(f64::from_le_bytes(v[..8].try_into().expect("8 bytes")))),
        ("StrProperty", _) => r.string().ok().map(|s| Value::Str(s.to_string_lossy())),
        ("NameProperty", _) => r.name().ok().map(|n| Value::Name(save.name(n))),
        ("ObjectProperty", _) => match v.len() {
            4 => r.i32().ok().map(|i| Value::Object(ObjRef::Index(i))),
            _ => match r.i32() {
                Ok(0) => r.i32().ok().map(|i| Value::Object(ObjRef::Index(i))),
                Ok(1) => r.name().ok().map(|n| Value::Object(ObjRef::Path(save.name(n)))),
                _ => None,
            },
        },
        ("StructProperty", Tag::Struct(t)) => Some(Value::Struct(save.name(*t))),
        ("ArrayProperty", Tag::Array(t)) => r.i32().ok().and_then(|n| usize::try_from(n).ok()).map(|n| Value::Array(save.name(*t), n)),
        _ => None,
    };
    out.unwrap_or(Value::Raw(v.len()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_each_tag_kind_of_the_sample() {
        let save = crate::tests::sample();
        let props = &save.objects[0].properties;
        let got: Vec<Value> = props.iter().map(|p| decode(&save, p)).collect();
        assert_eq!(got[0], Value::Float(100.0));
        assert_eq!(got[1], Value::Bool(true));
        assert_eq!(got[2], Value::Byte(7));
        assert_eq!(got[3], Value::Struct("Vector".into()));
        assert_eq!(got[4], Value::Array("ObjectProperty".into(), 1));
        assert_eq!(got[5], Value::Str("Bob".into()));
    }
}

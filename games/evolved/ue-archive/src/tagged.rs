//! The tagged-property stream UE 4.5 writes for an object's or a struct's properties
//! (`UStruct::SerializeTaggedProperties`), shared by world saves and cooked packages. Each property
//! is an `FPropertyTag` (ASE server `operator<<(FArchive&, FPropertyTag&)` at 0x1f73980): name, type,
//! value size, static-array index, then one field by type: the struct's name (`StructProperty`),
//! the value itself as one byte (`BoolProperty`, which writes no value bytes), the enum's name
//! (`ByteProperty`), or the element type (`ArrayProperty`, from UE4 version 282, so every ASE
//! package and save). `Size` value bytes follow. A property named `None` ends the stream. ASE's
//! versions predate struct and property GUIDs in the tag (UE4 versions 441 and 503).
use crate::{ArkStr, NameRef, Reader, Writer};

/// One property as its tag wrote it, with its value bytes.
#[derive(Clone, Debug, PartialEq)]
pub struct Property {
    pub name: NameRef,
    pub ty: NameRef,
    /// Value bytes after the tag (`BoolProperty`: 0, its value is in the tag).
    pub size: i32,
    /// Static array index.
    pub index: i32,
    pub tag: Tag,
    pub value: Vec<u8>,
}

/// The type-specific part of a property tag.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tag {
    None,
    Bool(u8),
    /// The enum's name (`None` for a plain byte).
    Byte(NameRef),
    Struct(NameRef),
    /// The element type.
    Array(NameRef),
}

/// The tag field a property type carries.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TagKind {
    None,
    Bool,
    Byte,
    Struct,
    Array,
}

impl TagKind {
    /// What the engine reads after `ArrayIndex` for a property of type `ty` (FName compare, so any case).
    pub fn of(ty: &ArkStr) -> TagKind {
        [("BoolProperty", TagKind::Bool), ("ByteProperty", TagKind::Byte), ("StructProperty", TagKind::Struct), ("ArrayProperty", TagKind::Array)]
            .into_iter()
            .find(|(t, _)| ty.eq_ignore_ascii_case(t))
            .map_or(TagKind::None, |(_, k)| k)
    }
}

/// Reads properties up to the `None` that ends them; returns them and that name as written.
/// `text` resolves a name reference to its table entry; `is_none` is the format's end rule.
pub fn read<'n>(r: &mut Reader, text: impl Fn(NameRef) -> Option<&'n ArkStr>, is_none: impl Fn(NameRef) -> bool) -> Result<(Vec<Property>, NameRef), String> {
    let mut out = Vec::new();
    loop {
        let at = r.pos();
        let name = r.name()?;
        if is_none(name) {
            return Ok((out, name));
        }
        let ty = r.name()?;
        let size = r.i32()?;
        let index = r.i32()?;
        let ty_text = text(ty).ok_or_else(|| format!("property at {at}: type name {} outside the name table", ty.index))?;
        let tag = match TagKind::of(ty_text) {
            TagKind::None => Tag::None,
            TagKind::Bool => Tag::Bool(r.u8()?),
            TagKind::Byte => Tag::Byte(r.name()?),
            TagKind::Struct => Tag::Struct(r.name()?),
            TagKind::Array => Tag::Array(r.name()?),
        };
        let n = usize::try_from(size).map_err(|_| format!("property at {at}: size {size}"))?;
        let value = r.bytes(n).map_err(|e| format!("property at {at}: {e}"))?.to_vec();
        out.push(Property { name, ty, size, index, tag, value });
    }
}

/// Writes one tag (its `size` as given) without the value bytes.
pub fn write_tag(w: &mut Writer, name: NameRef, ty: NameRef, size: i32, index: i32, tag: Tag) {
    w.name(name);
    w.name(ty);
    w.i32(size);
    w.i32(index);
    match tag {
        Tag::None => {}
        Tag::Bool(b) => w.u8(b),
        Tag::Byte(n) | Tag::Struct(n) | Tag::Array(n) => w.name(n),
    }
}

/// Writes `props` and the `end` name; a read written back is the identical bytes.
pub fn write(w: &mut Writer, props: &[Property], end: NameRef) {
    for p in props {
        write_tag(w, p.name, p.ty, p.size, p.index, p.tag);
        w.bytes(&p.value);
    }
    w.name(end);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_tag_kind_round_trips_and_none_ends_the_stream() {
        let names: Vec<ArkStr> = ["None", "Health", "FloatProperty", "bAlive", "boolproperty", "Color", "ByteProperty", "EColor", "Loc", "StructProperty", "Vector", "Items", "ArrayProperty", "ObjectProperty"].map(ArkStr::from_str).to_vec();
        let n = |index| NameRef { index, instance: 0 };
        let props = vec![
            Property { name: n(1), ty: n(2), size: 4, index: 0, tag: Tag::None, value: 100f32.to_le_bytes().to_vec() },
            // FName compares ignore case, so the engine reads the bool byte for this type too.
            Property { name: n(3), ty: n(4), size: 0, index: 2, tag: Tag::Bool(1), value: vec![] },
            Property { name: n(5), ty: n(6), size: 8, index: 0, tag: Tag::Byte(n(7)), value: vec![7, 0, 0, 0, 0, 0, 0, 0] },
            Property { name: n(8), ty: n(9), size: 12, index: 0, tag: Tag::Struct(n(10)), value: vec![0; 12] },
            Property { name: n(11), ty: n(12), size: 8, index: 0, tag: Tag::Array(n(13)), value: vec![1, 0, 0, 0, 0xfe, 0xff, 0xff, 0xff] },
        ];
        let end = NameRef { index: 0, instance: 3 };
        let mut w = Writer::default();
        write(&mut w, &props, end);
        w.bytes(b"tail");
        let text = |r: NameRef| usize::try_from(r.index).ok().and_then(|i| names.get(i));
        let mut r = Reader::new(w.as_slice());
        let (got, got_end) = read(&mut r, text, |r| text(r).is_some_and(|s| s.eq_ignore_ascii_case("None"))).unwrap();
        assert_eq!((got, got_end), (props, end));
        assert_eq!(r.pos(), w.len() - 4);
        let mut r = Reader::new(&w.as_slice()[..20]);
        assert!(read(&mut r, text, |_| false).is_err(), "a value running past the end is an error");
    }
}

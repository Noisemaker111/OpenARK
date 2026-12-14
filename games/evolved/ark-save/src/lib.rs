//! ASE world saves (`.ark`, version 9, as `AShooterGameMode::SaveWorld` writes them) read and written
//! byte for byte (Stage 88): the first module of the native Rust server (it loads and saves the
//! world in the stock format, so a stock server can take the world back at any time) and the
//! world-snapshot reader the 1:1 proofs diff with.
//!
//! Layout, as measured on TheIsland (Dec 14, 39.4 MB, 60,307 objects, 1,933 names):
//! `[header 26 B][data files][embedded data][data-file object map][object headers]`
//! `[hibernation section][name table][properties block]`; the header holds the hibernation, name
//! table and properties offsets. Each object header points into the properties block; an object's
//! tagged properties end with the name `None`, and the bytes after it up to the next object's
//! properties are the class's own extra data, kept as written. The hibernation section is kept as
//! written (dedicated servers write a fixed class table there; its fields are not decoded yet).

pub mod diff;
mod io;
pub mod value;

pub use io::{ArkStr, NameRef};
use io::{Reader, Writer};

/// One `UPROPERTY` as tagged-property serialization wrote it.
#[derive(Clone, Debug, PartialEq)]
pub struct Property {
    pub name: NameRef,
    pub ty: NameRef,
    /// Value bytes after the tag (for `BoolProperty` 0: its value is in the tag).
    pub size: i32,
    /// Static array index.
    pub index: i32,
    pub tag: Tag,
    pub value: Vec<u8>,
}

/// The type-specific part of a property tag.
#[derive(Clone, Debug, PartialEq)]
pub enum Tag {
    None,
    Bool(u8),
    /// The enum's name (`None` for a plain byte).
    Byte(NameRef),
    Struct(NameRef),
    /// The element type.
    Array(NameRef),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Object {
    pub guid: [u8; 16],
    pub class: NameRef,
    pub is_item: i32,
    /// The object's name, then its outers' names.
    pub names: Vec<NameRef>,
    pub from_data_file: i32,
    pub data_file_index: i32,
    /// `x y z pitch yaw roll` when the object is an actor with a location.
    pub location: Option<[f32; 6]>,
    /// Offset of this object's properties in the properties block, as read.
    pub properties_offset: i32,
    pub trailing: i32,
    pub properties: Vec<Property>,
    /// Bytes after the `None` that ends the properties (class-specific extra data).
    pub extra: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Embedded {
    pub path: ArkStr,
    /// Parts, each a list of blobs (blob sizes are stored in 32-bit words).
    pub parts: Vec<Vec<Vec<u8>>>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ObjectMapEntry {
    pub level: i32,
    pub names: Vec<ArkStr>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Save {
    pub version: i16,
    pub header_zero: i32,
    pub game_time: f32,
    pub save_count: i32,
    pub data_files: Vec<ArkStr>,
    pub embedded: Vec<Embedded>,
    pub object_map: Vec<ObjectMapEntry>,
    pub objects: Vec<Object>,
    pub hibernation: Vec<u8>,
    pub names: Vec<ArkStr>,
}

/// Version this module reads and writes (ASE's last world format).
pub const VERSION: i16 = 9;
const HEADER_LEN: usize = 26;

impl Save {
    /// The name a reference points at (`index` is 1-based; `instance` N > 0 is the `_N-1` suffix).
    pub fn name(&self, r: NameRef) -> String {
        let base = usize::try_from(r.index - 1).ok().and_then(|i| self.names.get(i)).map_or_else(|| format!("?{}", r.index), ArkStr::to_string_lossy);
        if r.instance > 0 { format!("{base}_{}", r.instance - 1) } else { base }
    }

    fn is_none(names: &[ArkStr], r: NameRef) -> bool {
        r.instance == 0 && usize::try_from(r.index - 1).ok().and_then(|i| names.get(i)).is_some_and(|s| s.is_ascii("None"))
    }
}

/// Reads a version-9 world save.
pub fn read(bytes: &[u8]) -> Result<Save, String> {
    let mut r = Reader::new(bytes);
    let version = r.i16()?;
    if version != VERSION {
        return Err(format!("save version {version}; this reader knows {VERSION}"));
    }
    let hib_off = r.i32()? as usize;
    let header_zero = r.i32()?;
    let names_off = r.i32()? as usize;
    let props_off = r.i32()? as usize;
    let game_time = r.f32()?;
    let save_count = r.i32()?;
    if !(hib_off <= names_off && names_off <= props_off && props_off <= bytes.len()) {
        return Err(format!("offsets out of order: hibernation {hib_off}, names {names_off}, properties {props_off}, file {}", bytes.len()));
    }
    let names = {
        let mut n = Reader::at(bytes, names_off);
        let count = n.count()?;
        let v = (0..count).map(|_| n.string()).collect::<Result<Vec<_>, _>>()?;
        if n.pos() != props_off {
            return Err(format!("name table ends at {}, properties start at {props_off}", n.pos()));
        }
        v
    };
    let data_files = (0..r.count()?).map(|_| r.string()).collect::<Result<Vec<_>, _>>()?;
    let mut embedded = Vec::new();
    for _ in 0..r.count()? {
        let path = r.string()?;
        let mut parts = Vec::new();
        for _ in 0..r.count()? {
            let mut blobs = Vec::new();
            for _ in 0..r.count()? {
                let words = r.count()?;
                blobs.push(r.bytes(words * 4)?.to_vec());
            }
            parts.push(blobs);
        }
        embedded.push(Embedded { path, parts });
    }
    let mut object_map = Vec::new();
    for _ in 0..r.count()? {
        let level = r.i32()?;
        let names = (0..r.count()?).map(|_| r.string()).collect::<Result<Vec<_>, _>>()?;
        object_map.push(ObjectMapEntry { level, names });
    }
    let count = r.count()?;
    let mut objects = Vec::with_capacity(count);
    for _ in 0..count {
        let guid: [u8; 16] = r.bytes(16)?.try_into().map_err(|_| "guid")?;
        let class = r.name()?;
        let is_item = r.i32()?;
        let names = (0..r.count()?).map(|_| r.name()).collect::<Result<Vec<_>, _>>()?;
        let from_data_file = r.i32()?;
        let data_file_index = r.i32()?;
        let location = match r.i32()? {
            0 => None,
            1 => Some([r.f32()?, r.f32()?, r.f32()?, r.f32()?, r.f32()?, r.f32()?]),
            x => return Err(format!("object {}: has-location flag {x}", objects.len())),
        };
        let properties_offset = r.i32()?;
        let trailing = r.i32()?;
        objects.push(Object { guid, class, is_item, names, from_data_file, data_file_index, location, properties_offset, trailing, properties: Vec::new(), extra: Vec::new() });
    }
    if r.pos() != hib_off {
        return Err(format!("object headers end at {}, hibernation starts at {hib_off}", r.pos()));
    }
    let hibernation = bytes[hib_off..names_off].to_vec();
    // Properties: each object's run ends where the next object's begins (offsets ascend).
    let block = &bytes[props_off..];
    for i in 0..objects.len() {
        let start = usize::try_from(objects[i].properties_offset).map_err(|_| format!("object {i}: negative properties offset"))?;
        let end = match objects.get(i + 1) {
            Some(n) => usize::try_from(n.properties_offset).map_err(|_| format!("object {}: negative properties offset", i + 1))?,
            None => block.len(),
        };
        if start > end || end > block.len() {
            return Err(format!("object {i}: properties {start}..{end} outside the {} B block", block.len()));
        }
        let mut p = Reader::new(&block[start..end]);
        let props = read_properties(&mut p, &names).map_err(|e| format!("object {i} ({}): {e}", objects[i].class.index))?;
        objects[i].extra = block[start + p.pos()..end].to_vec();
        objects[i].properties = props;
    }
    Ok(Save { version, header_zero, game_time, save_count, data_files, embedded, object_map, objects, hibernation, names })
}

fn read_properties(r: &mut Reader, names: &[ArkStr]) -> Result<Vec<Property>, String> {
    let mut out = Vec::new();
    loop {
        let name = r.name()?;
        if Save::is_none(names, name) {
            return Ok(out);
        }
        let ty = r.name()?;
        let size = r.i32()?;
        let index = r.i32()?;
        let ty_name = usize::try_from(ty.index - 1).ok().and_then(|i| names.get(i)).ok_or_else(|| format!("property type name {} outside the table", ty.index))?;
        let tag = if ty_name.is_ascii("BoolProperty") {
            Tag::Bool(r.u8()?)
        } else if ty_name.is_ascii("ByteProperty") {
            Tag::Byte(r.name()?)
        } else if ty_name.is_ascii("StructProperty") {
            Tag::Struct(r.name()?)
        } else if ty_name.is_ascii("ArrayProperty") {
            Tag::Array(r.name()?)
        } else {
            Tag::None
        };
        let n = usize::try_from(size).map_err(|_| format!("property size {size}"))?;
        let value = r.bytes(n)?.to_vec();
        out.push(Property { name, ty, size, index, tag, value });
    }
}

/// Writes the save; an unmodified read writes back the identical bytes.
pub fn write(s: &Save) -> Vec<u8> {
    let none = s.names.iter().position(|n| n.is_ascii("None")).map_or(NameRef { index: 0, instance: 0 }, |i| NameRef { index: i as i32 + 1, instance: 0 });
    // The properties block first: its offsets go into the object headers.
    let mut props = Writer::default();
    let mut offsets = Vec::with_capacity(s.objects.len());
    for o in &s.objects {
        offsets.push(props.len() as i32);
        for p in &o.properties {
            props.name(p.name);
            props.name(p.ty);
            props.i32(p.size);
            props.i32(p.index);
            match p.tag {
                Tag::None => {}
                Tag::Bool(b) => props.u8(b),
                Tag::Byte(n) | Tag::Struct(n) | Tag::Array(n) => props.name(n),
            }
            props.bytes(&p.value);
        }
        props.name(none);
        props.bytes(&o.extra);
    }
    let mut w = Writer::default();
    w.i16(s.version);
    w.i32(0); // hibernation offset, patched below
    w.i32(s.header_zero);
    w.i32(0); // name table offset
    w.i32(0); // properties offset
    w.f32(s.game_time);
    w.i32(s.save_count);
    debug_assert_eq!(w.len(), HEADER_LEN);
    w.count(s.data_files.len());
    for f in &s.data_files {
        w.string(f);
    }
    w.count(s.embedded.len());
    for e in &s.embedded {
        w.string(&e.path);
        w.count(e.parts.len());
        for part in &e.parts {
            w.count(part.len());
            for blob in part {
                w.count(blob.len() / 4);
                w.bytes(blob);
            }
        }
    }
    w.count(s.object_map.len());
    for m in &s.object_map {
        w.i32(m.level);
        w.count(m.names.len());
        for n in &m.names {
            w.string(n);
        }
    }
    w.count(s.objects.len());
    for (o, off) in s.objects.iter().zip(&offsets) {
        w.bytes(&o.guid);
        w.name(o.class);
        w.i32(o.is_item);
        w.count(o.names.len());
        for n in &o.names {
            w.name(*n);
        }
        w.i32(o.from_data_file);
        w.i32(o.data_file_index);
        match o.location {
            None => w.i32(0),
            Some(l) => {
                w.i32(1);
                for v in l {
                    w.f32(v);
                }
            }
        }
        w.i32(*off);
        w.i32(o.trailing);
    }
    let hib_off = w.len();
    w.bytes(&s.hibernation);
    let names_off = w.len();
    w.count(s.names.len());
    for n in &s.names {
        w.string(n);
    }
    let props_off = w.len();
    w.bytes(props.as_slice());
    let mut out = w.into_vec();
    out[2..6].copy_from_slice(&(hib_off as i32).to_le_bytes());
    out[10..14].copy_from_slice(&(names_off as i32).to_le_bytes());
    out[14..18].copy_from_slice(&(props_off as i32).to_le_bytes());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &str) -> ArkStr {
        ArkStr::from_str(v)
    }

    /// A small save with every section and tag kind, built by hand.
    pub(crate) fn sample() -> Save {
        let names = ["None", "Dodo_Character_BP_C", "Dodo_Character_BP_C", "Health", "FloatProperty", "bIsFemale", "BoolProperty", "Colors", "ByteProperty", "Loc", "StructProperty", "Vector", "Items", "ArrayProperty", "ObjectProperty", "Name", "StrProperty"];
        let n = |i: usize| NameRef { index: i as i32 + 1, instance: 0 };
        let props = vec![
            Property { name: n(3), ty: n(4), size: 4, index: 0, tag: Tag::None, value: 100f32.to_le_bytes().to_vec() },
            Property { name: n(5), ty: n(6), size: 0, index: 0, tag: Tag::Bool(1), value: vec![] },
            Property { name: n(7), ty: n(8), size: 1, index: 2, tag: Tag::Byte(n(0)), value: vec![7] },
            Property { name: n(9), ty: n(10), size: 12, index: 0, tag: Tag::Struct(n(11)), value: [1f32, 2.0, 3.0].iter().flat_map(|f| f.to_le_bytes()).collect() },
            Property { name: n(12), ty: n(13), size: 12, index: 0, tag: Tag::Array(n(14)), value: [1i32, 0, 5].iter().flat_map(|i| i.to_le_bytes()).collect() },
            Property { name: n(15), ty: n(16), size: 9, index: 0, tag: Tag::None, value: { let mut v = 5i32.to_le_bytes().to_vec(); v.extend_from_slice(b"Bob\0\0"); v } },
        ];
        let obj = |props: Vec<Property>, extra: Vec<u8>, loc: Option<[f32; 6]>| Object {
            guid: [3; 16],
            class: n(1),
            is_item: 0,
            names: vec![NameRef { index: 3, instance: 5 }],
            from_data_file: 0,
            data_file_index: 0,
            location: loc,
            properties_offset: 0,
            trailing: 0,
            properties: props,
            extra,
        };
        let mut save = Save {
            version: VERSION,
            header_zero: 0,
            game_time: 1234.5,
            save_count: 7,
            data_files: vec![s("TheIsland"), ArkStr::Wide("Ünder\0".encode_utf16().collect())],
            embedded: vec![Embedded { path: s("/Game/x"), parts: vec![vec![vec![1, 2, 3, 4], vec![]]] }],
            object_map: vec![ObjectMapEntry { level: 1, names: vec![s("a"), ArkStr::Empty] }],
            objects: vec![obj(props, vec![0, 0, 0, 0, 1, 0, 0, 0], Some([1.0, 2.0, 3.0, 0.0, 90.0, 0.0])), obj(vec![], vec![0, 0, 0, 0], None)],
            hibernation: vec![0xff, 0xff, 0xff, 0xff, 2, 0, 0, 0],
            names: names.iter().map(|x| s(x)).collect(),
        };
        // Offsets as the writer lays them out, so a read gives back the same struct.
        let bytes = write(&save);
        let again = read(&bytes).unwrap();
        for (o, a) in save.objects.iter_mut().zip(&again.objects) {
            o.properties_offset = a.properties_offset;
        }
        save
    }

    #[test]
    fn write_then_read_gives_the_same_save_and_bytes() {
        let save = sample();
        let bytes = write(&save);
        let back = read(&bytes).unwrap();
        assert_eq!(back, save);
        assert_eq!(write(&back), bytes);
        assert_eq!(back.name(back.objects[0].names[0]), "Dodo_Character_BP_C_4");
        assert_eq!(back.objects[0].extra, vec![0, 0, 0, 0, 1, 0, 0, 0]);
    }

    #[test]
    fn read_refuses_other_versions_and_bad_offsets() {
        let mut bytes = write(&sample());
        bytes[0] = 8;
        assert!(read(&bytes).unwrap_err().contains("version 8"));
        let mut bytes = write(&sample());
        bytes[10..14].copy_from_slice(&1i32.to_le_bytes());
        assert!(read(&bytes).is_err());
    }
}

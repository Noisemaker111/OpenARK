//! ASE save-side FCustomItemData. Preserve array order and the raw FName number for replication.
use crate::{NameTable, ObjectId, SavedObjRef, World};
use ue_archive::tagged::{self, Property, Tag};
use ue_archive::{ArkStr, NameRef, Reader};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct SavedItemData {
    pub name: Option<(String, i32)>,
    pub strings: Vec<String>,
    pub floats: Vec<f32>,
    pub objects: Vec<SavedObjRef>,
    pub classes: Vec<SavedObjRef>,
    pub names: Vec<(String, i32)>,
    pub bytes: Vec<Vec<u8>>,
    pub doubles: Vec<f64>,
}

/// A missing property is normal. Never return a partial record for a malformed save.
pub fn saved_item_data(world: &World, id: ObjectId) -> Result<Vec<SavedItemData>, String> {
    let names = world.names();
    let store = world.objects();
    let props = store.properties_of(id).ok_or_else(|| format!("invalid item {id:?}"))?;
    let mut matches = props
        .iter()
        .filter(|p| names.eq_base_ignore_ascii_case(p.name, "CustomItemDatas"));
    let Some(p) = matches.next() else { return Ok(Vec::new()) };
    if matches.next().is_some()
        || p.index != 0
        || p.name.instance != 0
        || !array_type(names, p.ty, p.tag, "StructProperty")
    {
        return Err("invalid CustomItemDatas property".into());
    }
    exact(store.property_bytes(p), |r| {
        let mut records = Vec::new();
        for i in 0..r.count()? {
            records.push(record(names, r).map_err(|e| format!("record {i}: {e}"))?);
        }
        Ok(records)
    })
    .map_err(|e| format!("CustomItemDatas: {e}"))
}

fn record(names: &NameTable, r: &mut Reader) -> Result<SavedItemData, String> {
    let [name, strings, floats, objects, classes, name_array, bytes, doubles] = fields(
        names,
        r,
        [
            "CustomDataName",
            "CustomDataStrings",
            "CustomDataFloats",
            "CustomDataObjects",
            "CustomDataClasses",
            "CustomDataNames",
            "CustomDataBytes",
            "CustomDataDoubles",
        ],
    )?;
    let name = match name {
        None => None,
        Some(p) if is(names, p.ty, "NameProperty") => Some(exact(&p.value, |r| read_name(names, r))?),
        Some(_) => return Err("expected NameProperty for CustomDataName".into()),
    };
    let arrays = wrapped(names, bytes, "CustomItemByteArrays", "ByteArrays")?;
    let doubles = wrapped(names, doubles, "CustomItemDoubles", "Doubles")?;
    Ok(SavedItemData {
        name,
        strings: array(names, strings, "StrProperty", |r| text(&r.string()?))?,
        floats: array(names, floats, "FloatProperty", |r| r.f32())?,
        objects: array(names, objects, "ObjectProperty", |r| reference(names, r))?,
        classes: array(names, classes, "ObjectProperty", |r| reference(names, r))?,
        names: array(names, name_array, "NameProperty", |r| read_name(names, r))?,
        bytes: array(names, arrays, "StructProperty", |r| {
            let [bytes] = fields(names, r, ["Bytes"])?;
            array(names, bytes, "ByteProperty", |r| r.u8())
        })?,
        doubles: array(names, doubles, "DoubleProperty", |r| Ok(f64::from_bits(r.u64()?)))?,
    })
}

fn is(names: &NameTable, name: NameRef, expected: &str) -> bool {
    name.instance == 0 && names.eq_base_ignore_ascii_case(name, expected)
}

// Tagged fields can arrive in any order. An omitted field keeps its UE default.
fn fields<const N: usize>(names: &NameTable, r: &mut Reader, keys: [&str; N]) -> Result<[Option<Property>; N], String> {
    let (props, _) = tagged::read(r, |n| names.raw(n), |n| names.is_none(n))?;
    let mut result = [const { None }; N];
    for p in props {
        let Some(i) = keys.iter().position(|key| is(names, p.name, key)) else {
            return Err(format!("unexpected custom item field {}", names.resolve(p.name)));
        };
        if p.index != 0 || result[i].is_some() {
            return Err(format!("invalid index or duplicate field {}", keys[i]));
        }
        result[i] = Some(p);
    }
    Ok(result)
}

// Each tag bounds its own archive, including the None terminator of a nested struct.
fn exact<T>(bytes: &[u8], read: impl FnOnce(&mut Reader) -> Result<T, String>) -> Result<T, String> {
    let mut r = Reader::new(bytes);
    let value = read(&mut r)?;
    if r.remaining() != 0 {
        return Err(format!("{} trailing bytes", r.remaining()));
    }
    Ok(value)
}

fn wrapped(names: &NameTable, prop: Option<Property>, ty: &str, key: &str) -> Result<Option<Property>, String> {
    let Some(p) = prop else { return Ok(None) };
    if !matches!(p.tag, Tag::Struct(inner) if is(names, inner, ty)) || !is(names, p.ty, "StructProperty") {
        return Err(format!("expected {ty} for {}", names.resolve(p.name)));
    }
    let [inner] = exact(&p.value, |r| fields(names, r, [key]))?;
    Ok(inner)
}

fn array_type(names: &NameTable, ty: NameRef, tag: Tag, element: &str) -> bool {
    is(names, ty, "ArrayProperty") && matches!(tag, Tag::Array(inner) if is(names, inner, element))
}

fn array<T>(
    names: &NameTable,
    prop: Option<Property>,
    element: &str,
    mut read: impl FnMut(&mut Reader) -> Result<T, String>,
) -> Result<Vec<T>, String> {
    let Some(p) = prop else { return Ok(Vec::new()) };
    if !array_type(names, p.ty, p.tag, element) {
        return Err(format!("expected {element} array for {}", names.resolve(p.name)));
    }
    exact(&p.value, |r| (0..r.count()?).map(|_| read(r)).collect())
        .map_err(|e| format!("{}: {e}", names.resolve(p.name)))
}

fn text(s: &ArkStr) -> Result<String, String> {
    match s {
        ArkStr::Empty => Ok(String::new()),
        ArkStr::Narrow(b) => Ok(b
            .strip_suffix(&[0])
            .ok_or("unterminated narrow string")?
            .iter()
            .copied()
            .map(char::from)
            .collect()),
        ArkStr::Wide(w) => {
            String::from_utf16(w.strip_suffix(&[0]).ok_or("unterminated wide string")?).map_err(|e| e.to_string())
        }
    }
}

fn read_name(names: &NameTable, r: &mut Reader) -> Result<(String, i32), String> {
    let n = r.name()?;
    let raw = names.raw(n).ok_or_else(|| format!("invalid name index {}", n.index))?;
    Ok((text(raw)?, n.instance))
}

fn reference(names: &NameTable, r: &mut Reader) -> Result<SavedObjRef, String> {
    match r.i32()? {
        -1 => Ok(SavedObjRef::Index(-1)),
        0 => Ok(SavedObjRef::Index(r.i32()?)),
        1 => {
            let (mut path, number) = read_name(names, r)?;
            if number > 0 {
                path.push_str(&format!("_{}", number - 1));
            }
            Ok(SavedObjRef::Path(path))
        }
        kind => Err(format!("unknown saved reference kind {kind}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ue_archive::Writer;

    fn property(names: &mut NameTable, key: &str, ty: &str, tag: Tag, value: Vec<u8>) -> Property {
        Property {
            name: names.intern(key),
            ty: names.intern(ty),
            size: value.len() as i32,
            index: 0,
            tag,
            value,
        }
    }

    fn list(names: &mut NameTable, key: &str, element: &str, value: Vec<u8>) -> Property {
        let tag = Tag::Array(names.intern(element));
        property(names, key, "ArrayProperty", tag, value)
    }

    fn wrapper(names: &mut NameTable, key: &str, ty: &str, child: Property) -> Property {
        let tag = Tag::Struct(names.intern(ty));
        let mut value = Writer::default();
        tagged::write(&mut value, &[child], names.none_ref());
        property(names, key, "StructProperty", tag, value.into_vec())
    }

    fn decode(world: &mut World, id: ObjectId, value: Vec<u8>) -> Result<Vec<SavedItemData>, String> {
        let p = list(world.names_mut(), "CustomItemDatas", "StructProperty", value);
        assert!(world.objects_mut().set_property(id, p));
        saved_item_data(world, id)
    }

    fn words(words: &[i32]) -> Vec<u8> {
        words.iter().flat_map(|v| v.to_le_bytes()).collect()
    }

    #[test]
    fn preserves_record_order_numbers_reference_kinds_and_nested_arrays() {
        let mut world = World::new();
        let id = world.spawn_actor("Item", [0.0; 6]);
        let n = world.names_mut();
        let key = n.intern("Key_7").index;
        let path = "BlueprintGeneratedClass /Game/Mods/Example/Thing.Thing_C";
        let class = n.intern(path).index;
        let mut strings = Writer::default();
        strings.count(3);
        strings.string(&ArkStr::Narrow(vec![0xe9, 0]));
        strings.string(&ArkStr::Empty);
        strings.string(&ArkStr::new("雪"));

        let mut bytes = Writer::default();
        bytes.count(3);
        for value in [vec![1, 2, 0, 255], vec![], vec![3]] {
            let mut data = Writer::default();
            data.count(value.len());
            data.bytes(&value);
            let child = list(n, "Bytes", "ByteProperty", data.into_vec());
            tagged::write(&mut bytes, &[child], n.none_ref());
        }
        let arrays = list(n, "ByteArrays", "StructProperty", bytes.into_vec());
        let mut doubles = Writer::default();
        doubles.count(2);
        doubles.u64(1.0000000000000002f64.to_bits());
        doubles.u64(0x7ff8_0000_0000_0123);
        let doubles = list(n, "Doubles", "DoubleProperty", doubles.into_vec());
        let fields = [
            list(n, "CustomDataNames", "NameProperty", words(&[2, key, 4, key, 0])),
            property(n, "CustomDataName", "NameProperty", Tag::None, words(&[key, 9])),
            list(n, "CustomDataStrings", "StrProperty", strings.into_vec()),
            list(
                n,
                "CustomDataFloats",
                "FloatProperty",
                words(&[2, i32::MIN, 0x7fc0_1234]),
            ),
            list(
                n,
                "CustomDataObjects",
                "ObjectProperty",
                words(&[3, -1, 0, 42, 1, key, 3]),
            ),
            list(n, "CustomDataClasses", "ObjectProperty", words(&[1, 1, class, 0])),
            wrapper(n, "CustomDataBytes", "CustomItemByteArrays", arrays),
            wrapper(n, "CustomDataDoubles", "CustomItemDoubles", doubles),
        ];
        let mut value = Writer::default();
        value.count(2);
        tagged::write(&mut value, &fields, n.none_ref());
        tagged::write(&mut value, &[], n.none_ref());
        let data = decode(&mut world, id, value.into_vec()).unwrap();
        assert_eq!(data.len(), 2);
        assert_eq!(data[1], SavedItemData::default());
        let d = &data[0];
        assert_eq!(d.name, Some(("Key_7".into(), 9)));
        assert_eq!(d.names, [("Key_7".into(), 4), ("Key_7".into(), 0)]);
        assert_eq!(d.strings, ["é", "", "雪"]);
        assert_eq!(
            d.floats.iter().map(|f| f.to_bits()).collect::<Vec<_>>(),
            [0x8000_0000, 0x7fc0_1234]
        );
        assert_eq!(
            d.objects,
            [
                SavedObjRef::Index(-1),
                SavedObjRef::Index(42),
                SavedObjRef::Path("Key_7_2".into())
            ]
        );
        assert_eq!(d.classes, [SavedObjRef::Path(path.into())]);
        assert_eq!(d.bytes, [vec![1, 2, 0, 255], vec![], vec![3]]);
        assert_eq!(
            d.doubles.iter().map(|f| f.to_bits()).collect::<Vec<_>>(),
            [0x3ff0_0000_0000_0001, 0x7ff8_0000_0000_0123]
        );
    }

    #[test]
    fn absent_or_empty_is_distinct_from_invalid_or_partial() {
        let mut world = World::new();
        let id = world.spawn_actor("Item", [0.0; 6]);
        assert!(saved_item_data(&world, id).unwrap().is_empty());
        assert!(saved_item_data(&world, ObjectId::NONE).is_err());
        assert!(decode(&mut world, id, words(&[0])).unwrap().is_empty());
        for bad in [vec![], words(&[-1]), words(&[0, 1]), words(&[2, 1, 0])] {
            assert!(decode(&mut world, id, bad).is_err());
        }

        let n = world.names_mut();
        let end = n.none_ref();
        let short = list(n, "Doubles", "DoubleProperty", words(&[1, 0]));
        let invalid = [
            list(n, "CustomDataNames", "NameProperty", words(&[1, 0, 0])),
            list(n, "CustomDataClasses", "ObjectProperty", words(&[1, 1, i32::MAX, 0])),
            list(n, "CustomDataObjects", "ObjectProperty", words(&[1, 2])),
            list(n, "CustomDataStrings", "StrProperty", words(&[1, 4, -1])),
            list(n, "CustomDataFloats", "FloatProperty", words(&[0, 0])),
            list(n, "CustomDataFloats", "IntProperty", words(&[1, 0])),
            wrapper(n, "CustomDataDoubles", "CustomItemDoubles", short),
        ];
        for field in invalid {
            let mut value = Writer::default();
            value.count(2);
            tagged::write(&mut value, &[], end);
            tagged::write(&mut value, &[field], end);
            assert!(decode(&mut world, id, value.into_vec()).is_err());
        }
    }
}

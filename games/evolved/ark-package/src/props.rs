//! Step 2 of the packages reader: each export's data as `UObject::Serialize` writes it first (ASE
//! server 0x1fa83c0). The tagged properties ([`ue_archive::tagged`]; an export whose class is
//! `UClass` itself has none), then `FLazyObjectPtr::PossiblySerializeObjectGuid` (0x1f8ca10): a
//! 4-byte flag and, when it is set, the object's 16-byte GUID. What follows is the class's own
//! `Serialize` data (Blueprint bytecode, meshes, textures: later steps), kept as written. A class
//! default object (`RF_ClassDefaultObject`) loads through `UClass::SerializeDefaultObject`
//! (0x1f855e0) instead: its tagged properties and nothing else.
//!
//! Every value is decoded by its type and must use exactly its tag's size; the export is then
//! written back from the decoded values and compared with the file. Types and structs this step
//! does not decode stay [`Value::Raw`] and are counted, so the coverage says what is left. Names
//! resolve the way `FLinkerLoad::operator<<(FName&)` does: text `None` is `NAME_None` whatever the
//! instance number. Value layouts are UE 4.5's `SerializeItem`s: byte properties with an enum
//! write the enumerator's name, bools in arrays one byte, object-like properties a package index,
//! delegates an object and a function name, asset references their path as an `FString`.
use crate::{Export, Package, PackageIndex};
pub use ue_archive::tagged::Tag;
use ue_archive::tagged;
use ue_archive::{ArkStr, NameRef, Reader, Writer};

/// A decoded property value.
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    /// `BoolProperty`: the value is the tag's byte; no value bytes.
    Bool,
    /// A bool array element (one byte).
    BoolItem(u8),
    Byte(u8),
    /// A byte property with an enum: the enumerator's name.
    Enum(NameRef),
    I8(i8),
    I16(i16),
    I32(i32),
    I64(i64),
    U16(u16),
    U32(u32),
    U64(u64),
    /// Float bits, so every value (NaN payloads too) round trips.
    F32(u32),
    F64(u64),
    Name(NameRef),
    Str(ArkStr),
    /// Object, class, weak-object and interface properties: a package index.
    Object(PackageIndex),
    /// `LazyObjectProperty`: the object's GUID.
    Lazy([u8; 16]),
    /// `AssetObjectProperty` / `AssetClassProperty` (`FStringAssetReference`): the object path.
    Asset(ArkStr),
    /// `DelegateProperty`: object and function name.
    Delegate(PackageIndex, NameRef),
    /// `MulticastDelegateProperty`: its bound (object, function) pairs.
    Multicast(Vec<(PackageIndex, NameRef)>),
    /// A struct written as tagged properties.
    Struct(Props),
    /// An immutable struct of known layout (`Vector`, `Rotator`, `Color`, ...): its bytes.
    Binary(Vec<u8>),
    Array(Vec<Value>),
    /// Bytes this step does not decode (text, native-serialized structs, struct array elements
    /// of unknown layout): kept as written.
    Raw(Vec<u8>),
}

/// One decoded property.
#[derive(Clone, Debug, PartialEq)]
pub struct Prop {
    pub name: NameRef,
    pub ty: NameRef,
    pub index: i32,
    pub tag: Tag,
    pub value: Value,
}

/// A tagged-property stream and the `None` that ended it, as written.
#[derive(Clone, Debug, PartialEq)]
pub struct Props {
    pub props: Vec<Prop>,
    pub end: NameRef,
}

/// `EObjectFlags::RF_ClassDefaultObject` (the bit `SerializeDefaultObject` tests).
pub const RF_CLASS_DEFAULT_OBJECT: u32 = 0x10;

/// An export's data, split the way `UObject::Serialize` (or, for a class default object,
/// `UClass::SerializeDefaultObject`) wrote it.
#[derive(Clone, Debug, PartialEq)]
pub struct Body<'a> {
    /// `None` for an export of class `UClass` itself.
    pub props: Option<Props>,
    /// The GUID flag as written (a bool stored in 4 bytes) and the GUID when it is set; a class
    /// default object has neither.
    pub guid: Option<(u32, Option<[u8; 16]>)>,
    /// The class's own `Serialize` data after the GUID.
    pub native: &'a [u8],
}

/// What [`Package::check_body`] found for one export.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BodyCheck {
    /// Tagged-property bytes (tags, values and the closing `None`).
    pub props_bytes: usize,
    /// Of those, value bytes kept raw.
    pub raw_bytes: usize,
    /// The class's own data after the GUID.
    pub native_bytes: usize,
    /// First offset where the export written back differs from the file (None: identical).
    pub first_diff: Option<usize>,
}

/// Immutable structs serialize as their fields' bytes (`SerializeBin`), with these sizes.
pub const BINARY_STRUCTS: &[(&str, usize)] = &[
    ("Vector", 12),
    ("Vector2D", 8),
    ("Vector4", 16),
    ("Plane", 16),
    ("Rotator", 12),
    ("Quat", 16),
    ("Color", 4),
    ("LinearColor", 16),
    ("Guid", 16),
    ("IntPoint", 8),
    ("IntVector", 12),
    ("Box", 25),
    ("Box2D", 17),
    ("BoxSphereBounds", 28),
    ("Matrix", 64),
    ("TwoVectors", 24),
    ("PackedNormal", 4),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Bool,
    Byte,
    I8,
    I16,
    I32,
    I64,
    U16,
    U32,
    U64,
    F32,
    F64,
    Name,
    Str,
    Object,
    Lazy,
    Asset,
    Delegate,
    Multicast,
    Struct,
    Array,
    /// Text and any type this step does not know.
    Other,
}

const KINDS: &[(&str, Kind)] = &[
    ("BoolProperty", Kind::Bool),
    ("ByteProperty", Kind::Byte),
    ("Int8Property", Kind::I8),
    ("Int16Property", Kind::I16),
    ("IntProperty", Kind::I32),
    ("Int64Property", Kind::I64),
    ("UInt16Property", Kind::U16),
    ("UInt32Property", Kind::U32),
    ("UInt64Property", Kind::U64),
    ("FloatProperty", Kind::F32),
    ("DoubleProperty", Kind::F64),
    ("NameProperty", Kind::Name),
    ("StrProperty", Kind::Str),
    ("ObjectProperty", Kind::Object),
    ("ClassProperty", Kind::Object),
    ("WeakObjectProperty", Kind::Object),
    ("InterfaceProperty", Kind::Object),
    ("LazyObjectProperty", Kind::Lazy),
    ("AssetObjectProperty", Kind::Asset),
    ("AssetClassProperty", Kind::Asset),
    ("DelegateProperty", Kind::Delegate),
    ("MulticastDelegateProperty", Kind::Multicast),
    ("StructProperty", Kind::Struct),
    ("ArrayProperty", Kind::Array),
];

fn kind_of(ty: &ArkStr) -> Kind {
    KINDS.iter().find(|(t, _)| ty.eq_ignore_ascii_case(t)).map_or(Kind::Other, |&(_, k)| k)
}

/// Writes one value as its type's `SerializeItem` does.
pub fn encode(v: &Value, w: &mut Writer) {
    match v {
        Value::Bool => {}
        Value::BoolItem(b) | Value::Byte(b) => w.u8(*b),
        Value::Enum(n) | Value::Name(n) => w.name(*n),
        Value::I8(x) => w.u8(*x as u8),
        Value::I16(x) => w.i16(*x),
        Value::I32(x) | Value::Object(x) => w.i32(*x),
        Value::I64(x) => w.i64(*x),
        Value::U16(x) => w.u16(*x),
        Value::U32(x) | Value::F32(x) => w.u32(*x),
        Value::U64(x) | Value::F64(x) => w.u64(*x),
        Value::Str(s) | Value::Asset(s) => w.string(s),
        Value::Lazy(g) => w.bytes(g),
        Value::Delegate(o, f) => {
            w.i32(*o);
            w.name(*f);
        }
        Value::Multicast(list) => {
            w.count(list.len());
            for (o, f) in list {
                w.i32(*o);
                w.name(*f);
            }
        }
        Value::Struct(p) => write_props(w, p),
        Value::Binary(b) | Value::Raw(b) => w.bytes(b),
        Value::Array(items) => {
            w.count(items.len());
            items.iter().for_each(|i| encode(i, w));
        }
    }
}

/// Writes a property stream from its decoded values (each tag's size is its value's length).
pub fn write_props(w: &mut Writer, p: &Props) {
    for x in &p.props {
        let mut v = Writer::default();
        encode(&x.value, &mut v);
        tagged::write_tag(w, x.name, x.ty, i32::try_from(v.len()).expect("value fits in i32"), x.index, x.tag);
        w.bytes(v.as_slice());
    }
    w.name(p.end);
}

/// Bytes of `v` kept as [`Value::Raw`].
pub fn raw_len(v: &Value) -> usize {
    match v {
        Value::Raw(b) => b.len(),
        Value::Struct(p) => p.props.iter().map(|x| raw_len(&x.value)).sum(),
        Value::Array(items) => items.iter().map(raw_len).sum(),
        _ => 0,
    }
}

impl Package {
    fn text(&self, n: NameRef) -> Option<&ArkStr> {
        usize::try_from(n.index).ok().and_then(|i| self.names.get(i))
    }

    /// `FLinkerLoad`'s rule: a name whose text is `None` loads as `NAME_None`, whatever its number.
    pub fn is_none(&self, n: NameRef) -> bool {
        self.text(n).is_some_and(|s| s.eq_ignore_ascii_case("None"))
    }

    /// A tagged-property stream at the reader, each value decoded.
    pub fn read_props(&self, r: &mut Reader) -> Result<Props, String> {
        let (raw, end) = tagged::read(r, |n| self.text(n), |n| self.is_none(n))?;
        let props = raw.into_iter().map(|p| Prop { name: p.name, ty: p.ty, index: p.index, tag: p.tag, value: self.value(p.ty, p.tag, &p.value) }).collect();
        Ok(Props { props, end })
    }

    /// The data `data` of an export of class `class` with object flags `flags`, split as it was written.
    pub fn read_body<'a>(&self, data: &'a [u8], class: PackageIndex, flags: u32) -> Result<Body<'a>, String> {
        let mut r = Reader::new(data);
        if flags & RF_CLASS_DEFAULT_OBJECT != 0 {
            let props = Some(self.read_props(&mut r)?);
            return Ok(Body { props, guid: None, native: &data[r.pos()..] });
        }
        let props = if class == 0 { None } else { Some(self.read_props(&mut r)?) };
        let flag = r.u32().map_err(|e| format!("object GUID flag: {e}"))?;
        let guid = if flag != 0 { Some(r.guid().map_err(|e| format!("object GUID: {e}"))?) } else { None };
        Ok(Body { props, guid: Some((flag, guid)), native: &data[r.pos()..] })
    }

    /// Export `e`'s data in the package bytes `b`.
    pub fn export_data<'a>(&self, b: &'a [u8], e: &Export) -> Result<&'a [u8], String> {
        let start = usize::try_from(e.serial_offset).ok();
        let end = start.zip(usize::try_from(e.serial_size).ok()).and_then(|(s, n)| s.checked_add(n));
        start.zip(end).and_then(|(s, end)| b.get(s..end)).ok_or_else(|| format!("export data [{}, +{}) outside the file ({} bytes)", e.serial_offset, e.serial_size, b.len()))
    }

    /// Step 2's truth check of export `e`: its data split, decoded, written back and compared.
    pub fn check_body<'a>(&self, b: &'a [u8], e: &Export) -> Result<(Body<'a>, BodyCheck), String> {
        let data = self.export_data(b, e)?;
        let body = self.read_body(data, e.class, e.object_flags)?;
        let guid_bytes = match body.guid {
            None => 0,
            Some((_, g)) => 4 + if g.is_some() { 16 } else { 0 },
        };
        let props_bytes = data.len() - body.native.len() - guid_bytes;
        let raw_bytes = body.props.as_ref().map_or(0, |p| p.props.iter().map(|x| raw_len(&x.value)).sum());
        let written = self.write_body(&body);
        let first_diff = written.iter().zip(data).position(|(x, y)| x != y).or_else(|| (written.len() != data.len()).then_some(written.len().min(data.len())));
        let c = BodyCheck { props_bytes, raw_bytes, native_bytes: body.native.len(), first_diff };
        Ok((body, c))
    }

    /// Writes a body back: properties from their decoded values, the GUID, the native data.
    pub fn write_body(&self, body: &Body) -> Vec<u8> {
        let mut w = Writer::default();
        if let Some(p) = &body.props {
            write_props(&mut w, p);
        }
        if let Some((flag, guid)) = &body.guid {
            w.u32(*flag);
            if let Some(g) = guid {
                w.bytes(g);
            }
        }
        w.bytes(body.native);
        w.into_vec()
    }

    /// The value bytes of a property of type `ty`, decoded, or [`Value::Raw`] when they do not fit.
    fn value(&self, ty: NameRef, tag: Tag, bytes: &[u8]) -> Value {
        self.try_value(ty, tag, bytes).unwrap_or_else(|| Value::Raw(bytes.to_vec()))
    }

    fn try_value(&self, ty: NameRef, tag: Tag, bytes: &[u8]) -> Option<Value> {
        let kind = kind_of(self.text(ty)?);
        let mut r = Reader::new(bytes);
        let v = match (kind, tag) {
            (Kind::Bool, Tag::Bool(_)) if bytes.is_empty() => Value::Bool,
            (Kind::Byte, Tag::Byte(e)) if self.is_none(e) => Value::Byte(r.u8().ok()?),
            (Kind::Byte, Tag::Byte(_)) => Value::Enum(r.name().ok()?),
            (Kind::Struct, Tag::Struct(s)) => return self.struct_value(s, bytes),
            (Kind::Array, Tag::Array(inner)) => return self.array_value(inner, bytes),
            (Kind::Bool | Kind::Byte | Kind::Struct | Kind::Array | Kind::Other, _) => return None,
            (k, _) => self.item(k, &mut r).ok()?,
        };
        (r.remaining() == 0).then_some(v)
    }

    /// One element of a type with no tag of its own (array elements, plain values).
    fn item(&self, kind: Kind, r: &mut Reader) -> Result<Value, String> {
        Ok(match kind {
            Kind::I8 => Value::I8(r.u8()? as i8),
            Kind::I16 => Value::I16(r.i16()?),
            Kind::I32 => Value::I32(r.i32()?),
            Kind::I64 => Value::I64(r.i64()?),
            Kind::U16 => Value::U16(r.u16()?),
            Kind::U32 => Value::U32(r.u32()?),
            Kind::U64 => Value::U64(r.u64()?),
            Kind::F32 => Value::F32(r.u32()?),
            Kind::F64 => Value::F64(r.u64()?),
            Kind::Name => Value::Name(r.name()?),
            Kind::Str => Value::Str(r.string()?),
            Kind::Object => Value::Object(r.i32()?),
            Kind::Lazy => Value::Lazy(r.guid()?),
            Kind::Asset => Value::Asset(r.string()?),
            Kind::Delegate => Value::Delegate(r.i32()?, r.name()?),
            Kind::Multicast => {
                let n = r.count()?;
                Value::Multicast((0..n).map(|_| Ok((r.i32()?, r.name()?))).collect::<Result<_, String>>()?)
            }
            Kind::Struct => Value::Struct(self.read_props(r)?),
            Kind::Bool | Kind::Byte | Kind::Array | Kind::Other => return Err(format!("{kind:?} has no fixed item layout")),
        })
    }

    fn struct_value(&self, s: NameRef, bytes: &[u8]) -> Option<Value> {
        let name = self.text(s)?;
        if BINARY_STRUCTS.iter().any(|&(n, len)| len == bytes.len() && name.eq_ignore_ascii_case(n)) {
            return Some(Value::Binary(bytes.to_vec()));
        }
        let mut r = Reader::new(bytes);
        let p = self.read_props(&mut r).ok()?;
        (r.remaining() == 0).then_some(Value::Struct(p))
    }

    /// `TArray` values: a count, then each element as the inner type's `SerializeItem` writes it.
    /// 4.5 tags do not name a struct array's element struct: elements that are not tagged streams
    /// stay raw, one per element when the bytes divide evenly.
    fn array_value(&self, inner: NameRef, bytes: &[u8]) -> Option<Value> {
        let mut r = Reader::new(bytes);
        let n = r.count().ok()?;
        let items = &bytes[4..];
        let each = |f: &dyn Fn(&[u8]) -> Value, size: usize| (items.len() == n * size).then(|| items.chunks_exact(size).map(f).collect::<Vec<_>>());
        let out = match kind_of(self.text(inner)?) {
            _ if n == 0 => (items.is_empty()).then(Vec::new),
            Kind::Bool => each(&|c| Value::BoolItem(c[0]), 1),
            Kind::Byte => each(&|c| Value::Byte(c[0]), 1).or_else(|| each(&|c| Value::Enum(Reader::new(c).name().expect("8 bytes")), 8)),
            Kind::Struct => {
                let tagged = (0..n).map(|_| self.read_props(&mut r).map(Value::Struct)).collect::<Result<Vec<_>, _>>();
                match tagged {
                    Ok(v) if r.remaining() == 0 => Some(v),
                    _ if items.len().is_multiple_of(n) && !items.is_empty() => each(&|c| Value::Raw(c.to_vec()), items.len() / n),
                    _ => None,
                }
            }
            Kind::Array | Kind::Other => None,
            k => (0..n).map(|_| self.item(k, &mut r)).collect::<Result<Vec<_>, _>>().ok().filter(|_| r.remaining() == 0),
        };
        out.map(Value::Array)
    }
}

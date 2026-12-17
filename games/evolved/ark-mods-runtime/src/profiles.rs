//! Binary `.arkprofile`, `.arktribe`, and ARK obelisk cluster-transfer codec built on `ue-archive`
//! with typed accessors, safe in-place mutations, and byte-identical round-trip serialization.
//!
//! Binary layout (verified against real ASE `LocalPlayer.arkprofile`, `PlayerLocalData.arkprofile`,
//! and `.arktribe` files plus `ShooterGame.pdb` `UPrimalPlayerData`, `UPrimalTribeData`, and
//! `UArkCloudInventoryData`):
//! - Header: `version: i32` (`1` for `.arkprofile`/`.arktribe`/cluster, `4` for local profile),
//!   `object_count: i32`, followed by `object_count` object headers (same fields as `.ark` world
//!   saves, except class & outer names are inline `FString`s instead of name-table indices, and
//!   `properties_offset` is an absolute byte offset into the file).
//! - Properties: string-named tagged property stream (`FNameAsString`): `name: FString`,
//!   `type: FString`, `size: i32`, `index: i32`, optional type-specific tag (`u8` for `BoolProperty`,
//!   `FString` for `ByteProperty` / `StructProperty` / `ArrayProperty`), `size` value bytes; ended
//!   by `FString("None")` plus any trailing `extra` bytes up to the next object (or EOF).
//! - Cluster transfer blobs (`clusters/<ClusterId>/<SteamId64>`) support both the standard
//!   `ArkObjectContainer` (`ArkCloudInventoryData`) framing and raw `StrProps` streams.

use std::mem::size_of;
use ue_archive::{ArkStr, Reader, Writer};

/// Type-specific tag carried by a string-named UE4 property.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StrTag {
    None,
    Bool(u8),
    /// Enum name (`"None"` for a plain byte).
    Byte(ArkStr),
    /// Struct type name (e.g. `"PrimalPlayerDataStruct"`, `"TribeData"`, `"UniqueNetIdRepl"`).
    Struct(ArkStr),
    /// Inner element property type name (e.g. `"StrProperty"`, `"UInt32Property"`, `"StructProperty"`).
    Array(ArkStr),
}

/// One string-named tagged property as ASE writes it in `.arkprofile`, `.arktribe`, and cluster files.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StrProperty {
    pub name: ArkStr,
    pub ty: ArkStr,
    pub size: i32,
    pub index: i32,
    pub tag: StrTag,
    pub value: Vec<u8>,
}

impl StrProperty {
    pub fn name_str(&self) -> String {
        self.name.to_string_lossy()
    }

    pub fn ty_str(&self) -> String {
        self.ty.to_string_lossy()
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self.tag {
            StrTag::Bool(b) => Some(b != 0),
            _ => None,
        }
    }

    pub fn as_u8(&self) -> Option<u8> {
        (self.value.len() == 1).then(|| self.value[0])
    }

    pub fn as_u16(&self) -> Option<u16> {
        self.value.as_slice().try_into().ok().map(u16::from_le_bytes)
    }

    pub fn as_i32(&self) -> Option<i32> {
        self.value.as_slice().try_into().ok().map(i32::from_le_bytes)
    }

    pub fn as_u32(&self) -> Option<u32> {
        self.value.as_slice().try_into().ok().map(u32::from_le_bytes)
    }

    pub fn as_i64(&self) -> Option<i64> {
        self.value.as_slice().try_into().ok().map(i64::from_le_bytes)
    }

    pub fn as_u64(&self) -> Option<u64> {
        self.value.as_slice().try_into().ok().map(u64::from_le_bytes)
    }

    pub fn as_f32(&self) -> Option<f32> {
        self.value.as_slice().try_into().ok().map(f32::from_le_bytes)
    }

    pub fn as_f64(&self) -> Option<f64> {
        self.value.as_slice().try_into().ok().map(f64::from_le_bytes)
    }

    pub fn as_str(&self) -> Option<String> {
        let mut r = Reader::new(&self.value);
        let s = r.string().ok()?;
        (r.remaining() == 0).then(|| s.to_string_lossy())
    }

    /// Decodes a `StructProperty` body as a nested [`StrProps`] stream.
    pub fn as_struct_props(&self) -> Result<StrProps, String> {
        let mut r = Reader::new(&self.value);
        let props = StrProps::read(&mut r)?;
        if r.remaining() != 0 {
            return Err(format!(
                "struct {} had {} trailing bytes",
                self.name_str(),
                r.remaining()
            ));
        }
        Ok(props)
    }

    /// Decodes a `UniqueNetIdRepl` binary struct (`i32 header` + `ArkStr id_string`).
    pub fn as_unique_net_id(&self) -> Option<UniqueNetId> {
        let mut r = Reader::new(&self.value);
        let kind_size = r.i32().ok()?;
        let id = r.string().ok()?;
        (r.remaining() == 0).then(|| UniqueNetId {
            kind_size,
            id: id.to_string_lossy(),
        })
    }

    /// Decodes an `ArrayProperty` of `StrProperty` elements.
    pub fn as_string_array(&self) -> Result<Vec<String>, String> {
        let mut r = Reader::new(&self.value);
        let count = r.count()?;
        let mut out = Vec::with_capacity(count);
        for _ in 0..count {
            out.push(r.string()?.to_string_lossy());
        }
        Ok(out)
    }

    /// Decodes an `ArrayProperty` of `UInt32Property` elements.
    pub fn as_u32_array(&self) -> Result<Vec<u32>, String> {
        let mut r = Reader::new(&self.value);
        let count = r.count()?;
        let mut out = Vec::with_capacity(count);
        for _ in 0..count {
            out.push(r.u32()?);
        }
        Ok(out)
    }

    /// Decodes an `ArrayProperty` of `ByteProperty` elements (raw byte blob).
    pub fn as_byte_array(&self) -> Result<Vec<u8>, String> {
        let mut r = Reader::new(&self.value);
        let count = r.count()?;
        Ok(r.bytes(count)?.to_vec())
    }

    /// Decodes a single `ObjectProperty` element (`(1, FString)` path ref or `(0, i32)` index).
    pub fn as_object_ref(&self) -> Option<String> {
        let mut r = Reader::new(&self.value);
        let kind = r.i32().ok()?;
        if kind == 1 {
            Some(r.string().ok()?.to_string_lossy())
        } else {
            None
        }
    }

    /// Decodes an `ArrayProperty` of `ObjectProperty` elements (either `(1, FString)` path refs
    /// or `(0, i32)` container object indices).
    pub fn as_object_ref_array(&self) -> Result<Vec<String>, String> {
        let mut r = Reader::new(&self.value);
        let count = r.count()?;
        let mut out = Vec::with_capacity(count);
        for _ in 0..count {
            let kind = r.i32()?;
            if kind == 1 {
                out.push(r.string()?.to_string_lossy());
            } else {
                let idx = r.i32()?;
                out.push(format!("ObjectIndex({idx})"));
            }
        }
        Ok(out)
    }

    /// Decodes an `ArrayProperty` of tagged `StructProperty` elements (`FArkTributeInventoryItem`,
    /// `FARKTributeDino`, `FArkTributePlayerData`, etc.).
    pub fn as_struct_array(&self) -> Result<Vec<StrProps>, String> {
        let mut r = Reader::new(&self.value);
        let count = r.count()?;
        let mut out = Vec::with_capacity(count);
        for _ in 0..count {
            out.push(StrProps::read(&mut r)?);
        }
        Ok(out)
    }

    // --- Typed constructors for building/mutating properties ---

    pub fn new_bool(name: &str, val: bool) -> Self {
        Self {
            name: ArkStr::new(name),
            ty: ArkStr::new("BoolProperty"),
            size: 0,
            index: 0,
            tag: StrTag::Bool(u8::from(val)),
            value: Vec::new(),
        }
    }

    pub fn new_byte(name: &str, index: i32, val: u8) -> Self {
        Self {
            name: ArkStr::new(name),
            ty: ArkStr::new("ByteProperty"),
            size: 1,
            index,
            tag: StrTag::Byte(ArkStr::new("None")),
            value: vec![val],
        }
    }

    pub fn new_u16(name: &str, val: u16) -> Self {
        Self {
            name: ArkStr::new(name),
            ty: ArkStr::new("UInt16Property"),
            size: 2,
            index: 0,
            tag: StrTag::None,
            value: val.to_le_bytes().to_vec(),
        }
    }

    pub fn new_i32(name: &str, val: i32) -> Self {
        Self {
            name: ArkStr::new(name),
            ty: ArkStr::new("IntProperty"),
            size: 4,
            index: 0,
            tag: StrTag::None,
            value: val.to_le_bytes().to_vec(),
        }
    }

    pub fn new_u32(name: &str, val: u32) -> Self {
        Self {
            name: ArkStr::new(name),
            ty: ArkStr::new("UInt32Property"),
            size: 4,
            index: 0,
            tag: StrTag::None,
            value: val.to_le_bytes().to_vec(),
        }
    }

    pub fn new_u64(name: &str, val: u64) -> Self {
        Self {
            name: ArkStr::new(name),
            ty: ArkStr::new("UInt64Property"),
            size: 8,
            index: 0,
            tag: StrTag::None,
            value: val.to_le_bytes().to_vec(),
        }
    }

    pub fn new_f32(name: &str, val: f32) -> Self {
        Self {
            name: ArkStr::new(name),
            ty: ArkStr::new("FloatProperty"),
            size: 4,
            index: 0,
            tag: StrTag::None,
            value: val.to_le_bytes().to_vec(),
        }
    }

    pub fn new_f64(name: &str, val: f64) -> Self {
        Self {
            name: ArkStr::new(name),
            ty: ArkStr::new("DoubleProperty"),
            size: 8,
            index: 0,
            tag: StrTag::None,
            value: val.to_le_bytes().to_vec(),
        }
    }

    pub fn new_str(name: &str, val: &str) -> Self {
        let mut w = Writer::default();
        w.string(&ArkStr::new(val));
        let bytes = w.into_vec();
        Self {
            name: ArkStr::new(name),
            ty: ArkStr::new("StrProperty"),
            size: bytes.len() as i32,
            index: 0,
            tag: StrTag::None,
            value: bytes,
        }
    }

    pub fn new_unique_net_id(name: &str, steam_id: &str) -> Self {
        let mut w = Writer::default();
        w.i32(8);
        w.string(&ArkStr::new(steam_id));
        let bytes = w.into_vec();
        Self {
            name: ArkStr::new(name),
            ty: ArkStr::new("StructProperty"),
            size: bytes.len() as i32,
            index: 0,
            tag: StrTag::Struct(ArkStr::new("UniqueNetIdRepl")),
            value: bytes,
        }
    }

    pub fn new_struct(name: &str, struct_type: &str, inner: &StrProps) -> Self {
        let mut w = Writer::default();
        inner.write(&mut w);
        let bytes = w.into_vec();
        Self {
            name: ArkStr::new(name),
            ty: ArkStr::new("StructProperty"),
            size: bytes.len() as i32,
            index: 0,
            tag: StrTag::Struct(ArkStr::new(struct_type)),
            value: bytes,
        }
    }

    pub fn new_string_array(name: &str, items: &[String]) -> Self {
        let mut w = Writer::default();
        w.count(items.len());
        for s in items {
            w.string(&ArkStr::new(s));
        }
        let bytes = w.into_vec();
        Self {
            name: ArkStr::new(name),
            ty: ArkStr::new("ArrayProperty"),
            size: bytes.len() as i32,
            index: 0,
            tag: StrTag::Array(ArkStr::new("StrProperty")),
            value: bytes,
        }
    }

    pub fn new_u32_array(name: &str, items: &[u32]) -> Self {
        let mut w = Writer::default();
        w.count(items.len());
        for &v in items {
            w.u32(v);
        }
        let bytes = w.into_vec();
        Self {
            name: ArkStr::new(name),
            ty: ArkStr::new("ArrayProperty"),
            size: bytes.len() as i32,
            index: 0,
            tag: StrTag::Array(ArkStr::new("UInt32Property")),
            value: bytes,
        }
    }

    pub fn new_byte_array(name: &str, data: &[u8]) -> Self {
        let mut w = Writer::default();
        w.count(data.len());
        w.bytes(data);
        let bytes = w.into_vec();
        Self {
            name: ArkStr::new(name),
            ty: ArkStr::new("ArrayProperty"),
            size: bytes.len() as i32,
            index: 0,
            tag: StrTag::Array(ArkStr::new("ByteProperty")),
            value: bytes,
        }
    }

    pub fn new_object_path_array(name: &str, paths: &[String]) -> Self {
        let mut w = Writer::default();
        w.count(paths.len());
        for p in paths {
            w.i32(1);
            w.string(&ArkStr::new(p));
        }
        let bytes = w.into_vec();
        Self {
            name: ArkStr::new(name),
            ty: ArkStr::new("ArrayProperty"),
            size: bytes.len() as i32,
            index: 0,
            tag: StrTag::Array(ArkStr::new("ObjectProperty")),
            value: bytes,
        }
    }

    pub fn new_struct_array(name: &str, items: &[StrProps]) -> Self {
        let mut w = Writer::default();
        w.count(items.len());
        for s in items {
            s.write(&mut w);
        }
        let bytes = w.into_vec();
        Self {
            name: ArkStr::new(name),
            ty: ArkStr::new("ArrayProperty"),
            size: bytes.len() as i32,
            index: 0,
            tag: StrTag::Array(ArkStr::new("StructProperty")),
            value: bytes,
        }
    }
}

/// Decoded `FUniqueNetIdRepl` (SteamID64 string + type header).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UniqueNetId {
    pub kind_size: i32,
    pub id: String,
}

/// A string-named tagged-property stream and its terminating `"None"` `ArkStr` as written.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StrProps {
    pub props: Vec<StrProperty>,
    pub end: ArkStr,
}

impl Default for StrProps {
    fn default() -> Self {
        Self { props: Vec::new(), end: ArkStr::new("None") }
    }
}

impl StrProps {
    pub fn read(r: &mut Reader) -> Result<Self, String> {
        let mut props = Vec::new();
        loop {
            let at = r.pos();
            let name = r.string().map_err(|e| format!("prop name at {at}: {e}"))?;
            if name.eq_ignore_ascii_case("None") {
                return Ok(Self { props, end: name });
            }
            let ty = r.string().map_err(|e| format!("prop type at {at}: {e}"))?;
            let size = r.i32().map_err(|e| format!("prop size at {at}: {e}"))?;
            let index = r.i32().map_err(|e| format!("prop index at {at}: {e}"))?;
            let tag = if ty.eq_ignore_ascii_case("BoolProperty") {
                StrTag::Bool(r.u8().map_err(|e| format!("bool tag at {at}: {e}"))?)
            } else if ty.eq_ignore_ascii_case("ByteProperty") {
                StrTag::Byte(r.string().map_err(|e| format!("byte enum at {at}: {e}"))?)
            } else if ty.eq_ignore_ascii_case("StructProperty") {
                StrTag::Struct(r.string().map_err(|e| format!("struct name at {at}: {e}"))?)
            } else if ty.eq_ignore_ascii_case("ArrayProperty") {
                StrTag::Array(r.string().map_err(|e| format!("array inner at {at}: {e}"))?)
            } else {
                StrTag::None
            };
            let len = usize::try_from(size).map_err(|_| format!("negative prop size {size} at {at}"))?;
            let value = r.bytes(len).map_err(|e| format!("prop value at {at}: {e}"))?.to_vec();
            props.push(StrProperty { name, ty, size, index, tag, value });
        }
    }

    pub fn write(&self, w: &mut Writer) {
        for p in &self.props {
            w.string(&p.name);
            w.string(&p.ty);
            w.i32(p.size);
            w.i32(p.index);
            match &p.tag {
                StrTag::None => {}
                StrTag::Bool(b) => w.u8(*b),
                StrTag::Byte(s) | StrTag::Struct(s) | StrTag::Array(s) => w.string(s),
            }
            w.bytes(&p.value);
        }
        w.string(&self.end);
    }

    pub fn find(&self, name: &str) -> Option<&StrProperty> {
        self.props.iter().find(|p| p.name.eq_ignore_ascii_case(name))
    }

    pub fn find_all<'a>(&'a self, name: &'a str) -> Vec<&'a StrProperty> {
        self.props
            .iter()
            .filter(|p| p.name.eq_ignore_ascii_case(name))
            .collect()
    }

    /// Replaces the first property matching `prop.name` (and `prop.index`), or appends it.
    pub fn upsert(&mut self, prop: StrProperty) {
        let name = prop.name_str();
        if let Some(existing) = self
            .props
            .iter_mut()
            .find(|p| p.name.eq_ignore_ascii_case(&name) && p.index == prop.index)
        {
            *existing = prop;
        } else {
            self.props.push(prop);
        }
    }

    /// Mutates a nested `StructProperty` in place and re-serializes its payload & `size`.
    pub fn mutate_struct<F>(&mut self, name: &str, f: F) -> Result<(), String>
    where
        F: FnOnce(&mut StrProps) -> Result<(), String>,
    {
        let prop = self
            .props
            .iter_mut()
            .find(|p| p.name.eq_ignore_ascii_case(name))
            .ok_or_else(|| format!("struct property {name} not found"))?;
        let mut inner = prop.as_struct_props()?;
        f(&mut inner)?;
        let mut w = Writer::default();
        inner.write(&mut w);
        let bytes = w.into_vec();
        prop.size = i32::try_from(bytes.len()).map_err(|_| "struct size overflow")?;
        prop.value = bytes;
        Ok(())
    }

    fn estimated_heap_bytes(&self) -> usize {
        self.props
            .iter()
            .map(|p| size_of::<StrProperty>() + p.value.capacity())
            .sum()
    }
}

/// One object stored inside an [`ArkObjectContainer`] (`.arkprofile`, `.arktribe`, cluster file).
#[derive(Clone, Debug, PartialEq)]
pub struct ContainerObject {
    pub guid: [u8; 16],
    pub class: ArkStr,
    pub is_item: i32,
    pub names: Vec<ArkStr>,
    pub from_data_file: i32,
    pub data_file_index: i32,
    pub location: Option<[f32; 6]>,
    pub properties_offset: i32,
    pub trailing: i32,
    pub properties: StrProps,
    /// Class-specific trailing bytes after the closing `"None"` (commonly 4 zero bytes).
    pub extra: Vec<u8>,
}

impl ContainerObject {
    fn write_header(&self, w: &mut Writer, props_offset: i32) {
        w.bytes(&self.guid);
        w.string(&self.class);
        w.i32(self.is_item);
        w.count(self.names.len());
        for n in &self.names {
            w.string(n);
        }
        w.i32(self.from_data_file);
        w.i32(self.data_file_index);
        match self.location {
            None => w.i32(0),
            Some(loc) => {
                w.i32(1);
                for v in loc {
                    w.f32(v);
                }
            }
        }
        w.i32(props_offset);
        w.i32(self.trailing);
    }
}

/// Maximum object count accepted by `UObjectSerializer::DeSerializeObject` (`0x1403c2c90`,
/// `count < 0xf4241`, i.e., `1_000_000` objects).
pub const MAX_CONTAINER_OBJECTS: usize = 1_000_000;

/// Default `AShooterGameMode::MaxTribeLogs` (`0x140c8a090`).
pub const DEFAULT_MAX_TRIBE_LOGS: usize = 400;

/// Minimum player-created tribe ID accepted by `AShooterGameMode::AddToTribeLog` (`0x140d2f100`,
/// `TribeID > 0x3b9b8d50` = `1_000_050_000`).
pub const MIN_VALID_TRIBE_ID: i32 = 0x3b9b_8d50;

/// Current `FPrimalPlayerDataStruct::PlayerDataVersion` stamped by `UPrimalPlayerData::LoadFromFile`
/// (`0x140870bd0`).
pub const PLAYER_DATA_VERSION_CURRENT: i32 = 3;

/// ASE binary object container shared by `.arkprofile`, `.arktribe`, and cluster files.
#[derive(Clone, Debug, PartialEq)]
pub struct ArkObjectContainer {
    pub version: i32,
    pub objects: Vec<ContainerObject>,
}

impl ArkObjectContainer {
    pub fn read(bytes: &[u8]) -> Result<Self, String> {
        let mut r = Reader::new(bytes);
        let version = r.i32().map_err(|e| format!("container version: {e}"))?;
        if !(1..=16).contains(&version) {
            return Err(format!("unexpected container version {version}"));
        }
        let count = r.count().map_err(|e| format!("container object count: {e}"))?;
        if count == 0 || count > MAX_CONTAINER_OBJECTS {
            return Err(format!("invalid container object count {count}"));
        }
        let mut objects = Vec::with_capacity(count);
        for i in 0..count {
            let guid = r.guid().map_err(|e| format!("object {i} guid: {e}"))?;
            let class = r.string().map_err(|e| format!("object {i} class: {e}"))?;
            let is_item = r.i32().map_err(|e| format!("object {i} is_item: {e}"))?;
            let name_count = r.count().map_err(|e| format!("object {i} name count: {e}"))?;
            let mut names = Vec::with_capacity(name_count);
            for j in 0..name_count {
                names.push(r.string().map_err(|e| format!("object {i} name[{j}]: {e}"))?);
            }
            let from_data_file = r.i32()?;
            let data_file_index = r.i32()?;
            let location = match r.i32()? {
                0 => None,
                1 => Some([r.f32()?, r.f32()?, r.f32()?, r.f32()?, r.f32()?, r.f32()?]),
                flag => return Err(format!("object {i}: invalid has_location flag {flag}")),
            };
            let properties_offset = r.i32()?;
            let trailing = r.i32()?;
            objects.push(ContainerObject {
                guid,
                class,
                is_item,
                names,
                from_data_file,
                data_file_index,
                location,
                properties_offset,
                trailing,
                properties: StrProps::default(),
                extra: Vec::new(),
            });
        }

        let header_end = r.pos();
        for i in 0..objects.len() {
            let start = usize::try_from(objects[i].properties_offset)
                .map_err(|_| format!("object {i}: negative properties_offset"))?;
            let end = match objects.get(i + 1) {
                Some(next) => usize::try_from(next.properties_offset)
                    .map_err(|_| format!("object {}: negative properties_offset", i + 1))?,
                None => bytes.len(),
            };
            if start < header_end || start > end || end > bytes.len() {
                return Err(format!(
                    "object {i}: properties range {start}..{end} outside [{header_end}, {})",
                    bytes.len()
                ));
            }
            let mut pr = Reader::new(&bytes[start..end]);
            let props = StrProps::read(&mut pr)
                .map_err(|e| format!("object {i} ({}): {e}", objects[i].class.to_string_lossy()))?;
            let extra = bytes[start + pr.pos()..end].to_vec();
            objects[i].properties = props;
            objects[i].extra = extra;
        }

        Ok(Self { version, objects })
    }

    /// Serializes back to bytes; an unmodified read writes back the exact identical bytes.
    pub fn write(&self) -> Vec<u8> {
        let mut prop_blobs: Vec<Vec<u8>> = Vec::with_capacity(self.objects.len());
        for obj in &self.objects {
            let mut pw = Writer::default();
            obj.properties.write(&mut pw);
            pw.bytes(&obj.extra);
            prop_blobs.push(pw.into_vec());
        }

        // First pass: measure exact header size.
        let mut measure = Writer::default();
        measure.i32(self.version);
        measure.count(self.objects.len());
        for obj in &self.objects {
            obj.write_header(&mut measure, 0);
        }
        let header_len = measure.len();

        let mut w = Writer::default();
        w.i32(self.version);
        w.count(self.objects.len());
        let mut cursor = header_len;
        for (obj, blob) in self.objects.iter().zip(&prop_blobs) {
            obj.write_header(&mut w, cursor as i32);
            cursor += blob.len();
        }
        debug_assert_eq!(w.len(), header_len);
        for blob in &prop_blobs {
            w.bytes(blob);
        }
        w.into_vec()
    }

    pub fn root(&self) -> Option<&ContainerObject> {
        self.objects.first()
    }

    pub fn root_mut(&mut self) -> Option<&mut ContainerObject> {
        self.objects.first_mut()
    }

    pub fn estimated_heap_bytes(&self) -> usize {
        self.objects
            .iter()
            .map(|o| {
                size_of::<ContainerObject>()
                    + o.properties.estimated_heap_bytes()
                    + o.extra.capacity()
            })
            .sum()
    }
}

/// Typed `.arkprofile` wrapper (`UPrimalPlayerData` / `PrimalPlayerDataBP_C`) with byte-identical round-trip.
#[derive(Clone, Debug, PartialEq)]
pub struct ArkProfile {
    pub container: ArkObjectContainer,
}

impl ArkProfile {
    pub fn read(bytes: &[u8]) -> Result<Self, String> {
        let container = ArkObjectContainer::read(bytes)?;
        Ok(Self { container })
    }

    pub fn write(&self) -> Vec<u8> {
        self.container.write()
    }

    /// Constructs a valid minimal `.arkprofile` for native server survivor creation and testing.
    pub fn new_minimal(
        steam_id: &str,
        player_data_id: u64,
        player_name: &str,
        character_name: &str,
        tribe_id: Option<i32>,
        map_name: &str,
    ) -> Self {
        let char_cfg = StrProps {
            props: vec![
                StrProperty::new_bool("bIsFemale", false),
                StrProperty::new_str("PlayerCharacterName", character_name),
            ],
            end: ArkStr::new("None"),
        };
        let stats = StrProps {
            props: vec![
                StrProperty::new_u16("CharacterStatusComponent_ExtraCharacterLevel", 1),
                StrProperty::new_f32("CharacterStatusComponent_ExperiencePoints", 0.0),
                StrProperty::new_i32("PlayerState_TotalEngramPoints", 8),
                StrProperty::new_i32("PlayerState_PurchasedEngramPoints", 0),
                StrProperty::new_byte("CharacterStatusComponent_NumberOfLevelUpPointsApplied", 0, 1),
            ],
            end: ArkStr::new("None"),
        };
        let mut my_data_props = vec![
            StrProperty::new_u64("PlayerDataID", player_data_id),
            StrProperty::new_unique_net_id("UniqueID", steam_id),
            StrProperty::new_str("PlayerName", player_name),
            StrProperty::new_bool("bFirstSpawned", true),
            StrProperty::new_struct(
                "MyPlayerCharacterConfig",
                "PrimalPlayerCharacterConfigStruct",
                &char_cfg,
            ),
            StrProperty::new_struct(
                "MyPersistentCharacterStats",
                "PrimalPersistentCharacterStatsStruct",
                &stats,
            ),
        ];
        if let Some(tid) = tribe_id {
            my_data_props.push(StrProperty::new_i32("TribeID", tid));
        }
        let my_data = StrProps { props: my_data_props, end: ArkStr::new("None") };

        let root_props = StrProps {
            props: vec![
                StrProperty::new_i32("SavedPlayerDataVersion", 9),
                StrProperty::new_struct("MyData", "PrimalPlayerDataStruct", &my_data),
            ],
            end: ArkStr::new("None"),
        };
        let obj = ContainerObject {
            guid: [0; 16],
            class: ArkStr::new("PrimalPlayerDataBP_C"),
            is_item: 0,
            names: vec![
                ArkStr::new("PrimalPlayerDataBP_C_1"),
                ArkStr::new("ArkGameMode"),
                ArkStr::new("PersistentLevel"),
                ArkStr::new(map_name),
                ArkStr::new(&format!("/Game/Maps/{map_name}SubMaps/{map_name}")),
            ],
            from_data_file: 0,
            data_file_index: 0,
            location: None,
            properties_offset: 0,
            trailing: 0,
            properties: root_props,
            extra: vec![0, 0, 0, 0],
        };
        let container = ArkObjectContainer { version: 1, objects: vec![obj] };
        let bytes = container.write();
        Self::read(&bytes).expect("self-built ArkProfile must parse")
    }

    fn my_data(&self) -> Option<StrProps> {
        self.container
            .root()?
            .properties
            .find("MyData")?
            .as_struct_props()
            .ok()
    }

    fn char_config(&self) -> Option<StrProps> {
        self.my_data()?
            .find("MyPlayerCharacterConfig")?
            .as_struct_props()
            .ok()
    }

    fn persistent_stats(&self) -> Option<StrProps> {
        self.my_data()?
            .find("MyPersistentCharacterStats")?
            .as_struct_props()
            .ok()
    }

    pub fn saved_player_data_version(&self) -> Option<i32> {
        self.container
            .root()?
            .properties
            .find("SavedPlayerDataVersion")?
            .as_i32()
    }

    pub fn player_data_id(&self) -> Option<u64> {
        self.my_data()?.find("PlayerDataID")?.as_u64()
    }

    pub fn unique_id(&self) -> Option<UniqueNetId> {
        self.my_data()?.find("UniqueID")?.as_unique_net_id()
    }

    pub fn player_name(&self) -> Option<String> {
        self.my_data()?.find("PlayerName")?.as_str()
    }

    pub fn character_name(&self) -> Option<String> {
        self.char_config()?.find("PlayerCharacterName")?.as_str()
    }

    pub fn is_female(&self) -> Option<bool> {
        self.char_config()?.find("bIsFemale")?.as_bool()
    }

    pub fn tribe_id(&self) -> Option<i32> {
        self.my_data()?.find("TribeID")?.as_i32()
    }

    pub fn extra_character_level(&self) -> Option<u16> {
        self.persistent_stats()?
            .find("CharacterStatusComponent_ExtraCharacterLevel")?
            .as_u16()
    }

    pub fn experience_points(&self) -> Option<f32> {
        self.persistent_stats()?
            .find("CharacterStatusComponent_ExperiencePoints")?
            .as_f32()
    }

    pub fn total_engram_points(&self) -> Option<i32> {
        self.persistent_stats()?
            .find("PlayerState_TotalEngramPoints")?
            .as_i32()
    }

    pub fn purchased_engram_points(&self) -> Option<i32> {
        self.persistent_stats()?
            .find("PlayerState_PurchasedEngramPoints")?
            .as_i32()
    }

    pub fn engram_blueprints(&self) -> Vec<String> {
        self.persistent_stats()
            .and_then(|s| s.find("PlayerState_EngramBlueprints")?.as_object_ref_array().ok())
            .unwrap_or_default()
    }

    /// Reads `MyPersistentCharacterStats.PlayerState_DefaultItemSlotClasses[0..10]`
    /// (the survivor's saved 10-slot hotbar class bindings, including empty/grayed and engram slots).
    pub fn default_item_slot_classes(&self) -> [Option<String>; 10] {
        let mut out: [Option<String>; 10] = [None, None, None, None, None, None, None, None, None, None];
        if let Some(stats) = self.persistent_stats() {
            for p in stats.find_all("PlayerState_DefaultItemSlotClasses") {
                if let Ok(idx) = usize::try_from(p.index)
                    && idx < 10
                    && let Some(raw) = p.as_object_ref()
                {
                    let trimmed = raw.trim();
                    if !trimmed.is_empty() && !trimmed.eq_ignore_ascii_case("None") {
                        out[idx] = Some(trimmed.to_string());
                    }
                }
            }
        }
        out
    }

    /// Reads `MyPersistentCharacterStats.PlayerState_DefaultItemSlotEngrams[0..10]`
    /// (`1` when that hotbar slot is an engram shortcut rather than an item class).
    pub fn default_item_slot_engrams(&self) -> [u8; 10] {
        let mut out = [0u8; 10];
        if let Some(stats) = self.persistent_stats() {
            for p in stats.find_all("PlayerState_DefaultItemSlotEngrams") {
                if let Ok(idx) = usize::try_from(p.index)
                    && idx < 10
                    && let Some(v) = p.as_u8()
                {
                    out[idx] = v;
                }
            }
        }
        out
    }

    pub fn level_up_points_applied(&self) -> [u8; 12] {
        let mut out = [0u8; 12];
        if let Some(stats) = self.persistent_stats() {
            for p in stats.find_all("CharacterStatusComponent_NumberOfLevelUpPointsApplied") {
                if let Ok(idx) = usize::try_from(p.index)
                    && idx < 12
                    && let Some(v) = p.as_u8()
                {
                    out[idx] = v;
                }
            }
        }
        out
    }

    pub fn login_time(&self) -> Option<f64> {
        self.my_data()?.find("LoginTime")?.as_f64()
    }

    pub fn last_login_time(&self) -> Option<f64> {
        self.my_data()?.find("LastLoginTime")?.as_f64()
    }

    pub fn player_data_version(&self) -> Option<i32> {
        self.my_data()?.find("PlayerDataVersion")?.as_i32()
    }

    pub fn use_spectator(&self) -> Option<bool> {
        self.my_data()?.find("bUseSpectator")?.as_bool()
    }

    /// Mirrors `UPrimalPlayerData::LoadFromFile` (`0x140870bd0`):
    /// - Clears `MyData.bUseSpectator = false`.
    /// - If `level_engram_points` is non-empty, recomputes `PlayerState_TotalEngramPoints` as
    ///   `sum(level_engram_points[1..=ExtraCharacterLevel]) + PlayerState_PurchasedEngramPoints`
    ///   (clamping to `level_engram_points.len()`).
    /// - Stamps `MyData.PlayerDataVersion = PLAYER_DATA_VERSION_CURRENT` (`3`).
    pub fn normalize_on_load(&mut self, level_engram_points: &[i32]) -> Result<(), String> {
        let root = self.container.root_mut().ok_or("empty ArkProfile container")?;
        root.properties.mutate_struct("MyData", |md| {
            md.upsert(StrProperty::new_bool("bUseSpectator", false));
            md.upsert(StrProperty::new_i32(
                "PlayerDataVersion",
                PLAYER_DATA_VERSION_CURRENT,
            ));
            if !level_engram_points.is_empty() {
                md.mutate_struct("MyPersistentCharacterStats", |st| {
                    let extra_lvl = st
                        .find("CharacterStatusComponent_ExtraCharacterLevel")
                        .and_then(StrProperty::as_u16)
                        .unwrap_or(0) as usize;
                    let purchased = st
                        .find("PlayerState_PurchasedEngramPoints")
                        .and_then(StrProperty::as_i32)
                        .unwrap_or(0);
                    let end = (extra_lvl + 1).min(level_engram_points.len());
                    let earned: i32 = level_engram_points
                        .get(1..end)
                        .unwrap_or(&[])
                        .iter()
                        .copied()
                        .sum();
                    st.upsert(StrProperty::new_i32(
                        "PlayerState_TotalEngramPoints",
                        earned.saturating_add(purchased),
                    ));
                    Ok(())
                })?;
            }
            Ok(())
        })
    }

    /// Updates `MyData.TribeID` in place while keeping all other properties byte-identical.
    pub fn set_tribe_id(&mut self, tribe_id: i32) -> Result<(), String> {
        let root = self.container.root_mut().ok_or("empty ArkProfile container")?;
        root.properties.mutate_struct("MyData", |md| {
            md.upsert(StrProperty::new_i32("TribeID", tribe_id));
            Ok(())
        })
    }

    /// Updates `MyData.PlayerName` in place while keeping all other properties byte-identical.
    pub fn set_player_name(&mut self, name: &str) -> Result<(), String> {
        let root = self.container.root_mut().ok_or("empty ArkProfile container")?;
        root.properties.mutate_struct("MyData", |md| {
            md.upsert(StrProperty::new_str("PlayerName", name));
            Ok(())
        })
    }
}

/// Typed `.arktribe` wrapper (`UPrimalTribeData` / `FTribeData`) with byte-identical round-trip.
#[derive(Clone, Debug, PartialEq)]
pub struct ArkTribe {
    pub container: ArkObjectContainer,
}

impl ArkTribe {
    pub fn read(bytes: &[u8]) -> Result<Self, String> {
        let container = ArkObjectContainer::read(bytes)?;
        Ok(Self { container })
    }

    pub fn write(&self) -> Vec<u8> {
        self.container.write()
    }

    /// Constructs a valid minimal `.arktribe` matching ASE's exact property layout.
    pub fn new_minimal(
        tribe_id: i32,
        tribe_name: &str,
        owner_player_data_id: u32,
        owner_name: &str,
        map_name: &str,
    ) -> Self {
        let gov = StrProps {
            props: vec![
                StrProperty::new_i32("TribeGovern_DinoOwnership", 1),
                StrProperty::new_i32("TribeGovern_StructureOwnership", 1),
            ],
            end: ArkStr::new("None"),
        };
        let tribe_data = StrProps {
            props: vec![
                StrProperty::new_str("TribeName", tribe_name),
                StrProperty::new_u32("OwnerPlayerDataID", owner_player_data_id),
                StrProperty::new_i32("TribeId", tribe_id),
                StrProperty::new_string_array("MembersPlayerName", &[owner_name.to_string()]),
                StrProperty::new_u32_array("MembersPlayerDataID", &[owner_player_data_id]),
                StrProperty::new_bool("bSetGovernment", true),
                StrProperty::new_struct("TribeGovernment", "TribeGovernment", &gov),
                StrProperty::new_string_array(
                    "TribeLog",
                    &[format!("Day 1, 00:00:00: {owner_name} created the Tribe!")],
                ),
                StrProperty::new_i32("LogIndex", 1),
            ],
            end: ArkStr::new("None"),
        };
        let root_props = StrProps {
            props: vec![StrProperty::new_struct("TribeData", "TribeData", &tribe_data)],
            end: ArkStr::new("None"),
        };
        let obj = ContainerObject {
            guid: [0; 16],
            class: ArkStr::new("PrimalTribeData"),
            is_item: 0,
            names: vec![
                ArkStr::new("PrimalTribeData_1"),
                ArkStr::new("ArkGameMode"),
                ArkStr::new("PersistentLevel"),
                ArkStr::new(map_name),
                ArkStr::new(&format!("/Game/Maps/{map_name}SubMaps/{map_name}")),
            ],
            from_data_file: 0,
            data_file_index: 0,
            location: None,
            properties_offset: 0,
            trailing: 0,
            properties: root_props,
            extra: vec![0, 0, 0, 0],
        };
        let container = ArkObjectContainer { version: 1, objects: vec![obj] };
        let bytes = container.write();
        Self::read(&bytes).expect("self-built ArkTribe must parse")
    }

    fn tribe_data(&self) -> Option<StrProps> {
        self.container
            .root()?
            .properties
            .find("TribeData")?
            .as_struct_props()
            .ok()
    }

    pub fn tribe_id(&self) -> Option<i32> {
        self.tribe_data()?.find("TribeId")?.as_i32()
    }

    pub fn tribe_name(&self) -> Option<String> {
        self.tribe_data()?.find("TribeName")?.as_str()
    }

    pub fn owner_player_data_id(&self) -> Option<u32> {
        self.tribe_data()?.find("OwnerPlayerDataID")?.as_u32()
    }

    pub fn members_player_names(&self) -> Vec<String> {
        self.tribe_data()
            .and_then(|t| t.find("MembersPlayerName")?.as_string_array().ok())
            .unwrap_or_default()
    }

    pub fn members_player_data_ids(&self) -> Vec<u32> {
        self.tribe_data()
            .and_then(|t| t.find("MembersPlayerDataID")?.as_u32_array().ok())
            .unwrap_or_default()
    }

    pub fn tribe_admins(&self) -> Vec<u32> {
        self.tribe_data()
            .and_then(|t| t.find("TribeAdmins")?.as_u32_array().ok())
            .unwrap_or_default()
    }

    pub fn tribe_log(&self) -> Vec<String> {
        self.tribe_data()
            .and_then(|t| t.find("TribeLog")?.as_string_array().ok())
            .unwrap_or_default()
    }

    pub fn log_index(&self) -> Option<i32> {
        self.tribe_data()?.find("LogIndex")?.as_i32()
    }

    pub fn set_government(&self) -> Option<bool> {
        self.tribe_data()?.find("bSetGovernment")?.as_bool()
    }

    /// Appends one entry to `TribeData.TribeLog` and increments `LogIndex`.
    pub fn append_tribe_log(&mut self, entry: &str) -> Result<(), String> {
        self.append_tribe_log_capped(entry, usize::MAX)
    }

    /// Stock `AShooterGameMode::AddToTribeLog` (`0x140d2f100`):
    /// Appends `entry` to `TribeData.TribeLog`, evicts oldest entries (FIFO from index 0) while
    /// `TribeLog.len() > max_logs` (default `DEFAULT_MAX_TRIBE_LOGS = 400`), and increments `LogIndex`.
    pub fn append_tribe_log_capped(&mut self, entry: &str, max_logs: usize) -> Result<(), String> {
        let root = self.container.root_mut().ok_or("empty ArkTribe container")?;
        root.properties.mutate_struct("TribeData", |td| {
            let mut logs = td
                .find("TribeLog")
                .and_then(|p| p.as_string_array().ok())
                .unwrap_or_default();
            logs.push(entry.to_string());
            if max_logs > 0 && logs.len() > max_logs {
                let excess = logs.len() - max_logs;
                logs.drain(0..excess);
            }
            let next_idx = td
                .find("LogIndex")
                .and_then(StrProperty::as_i32)
                .unwrap_or(0)
                + 1;
            td.upsert(StrProperty::new_string_array("TribeLog", &logs));
            td.upsert(StrProperty::new_i32("LogIndex", next_idx));
            Ok(())
        })
    }

    /// Returns true when this tribe has a valid player tribe ID (`> MIN_VALID_TRIBE_ID`,
    /// matching `AShooterGameMode::AddToTribeLog` @ `0x140d2f100`).
    pub fn has_valid_tribe_id(&self) -> bool {
        self.tribe_id().is_some_and(|id| id > MIN_VALID_TRIBE_ID)
    }
}

/// Summary of one item uploaded to an ARK obelisk (`FArkTributeInventoryItem`).
#[derive(Clone, Debug, PartialEq)]
pub struct ClusterItemSummary {
    pub item_archetype: String,
    pub item_quantity: u32,
    pub is_blueprint: bool,
    pub item_rating: f32,
    pub custom_name: Option<String>,
}

/// Summary of one tamed dino uploaded to an ARK obelisk (`FARKTributeDino`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClusterDinoSummary {
    pub dino_class: String,
    pub dino_name: String,
    pub dino_id1: u32,
    pub dino_id2: u32,
    pub data_bytes_len: usize,
    pub stats_text: Vec<String>,
}

/// Summary of one survivor uploaded to an ARK obelisk (`FArkTributePlayerData`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClusterSurvivorSummary {
    pub player_data_id: u64,
    pub player_name: String,
    pub character_name: String,
    pub level: u16,
    pub data_bytes_len: usize,
}

/// Framing variant of an ARK obelisk cluster-transfer file (`clusters/<ClusterId>/<SteamId64>`).
#[derive(Clone, Debug, PartialEq)]
pub enum ClusterTransferFraming {
    /// Standard `ArkObjectContainer` (`ArkCloudInventoryData` object with `MyArkData`).
    Container(ArkObjectContainer),
    /// Versioned raw string-tagged property stream (`version: i32` + `StrProps` + trailing `extra`).
    VersionedStream { version: i32, properties: StrProps, extra: Vec<u8> },
    /// Bare unversioned `StrProps` stream (as written directly by `FObjectWriter` on some servers).
    RawStream { properties: StrProps, extra: Vec<u8> },
}

/// Binary ARK obelisk cluster-transfer blob (`UArkCloudInventoryData` / `FArkInventoryData`).
#[derive(Clone, Debug, PartialEq)]
pub struct ClusterTransferBlob {
    pub framing: ClusterTransferFraming,
}

impl ClusterTransferBlob {
    /// Auto-detects container vs versioned stream vs raw stream and decodes losslessly.
    pub fn read(bytes: &[u8]) -> Result<Self, String> {
        if let Ok(container) = ArkObjectContainer::read(bytes) {
            return Ok(Self { framing: ClusterTransferFraming::Container(container) });
        }
        // Try versioned raw property stream (`version: i32` + `StrProps`).
        if bytes.len() >= 8 {
            let mut r = Reader::new(bytes);
            if let Ok(version) = r.i32()
                && (1..=16).contains(&version)
                && let Ok(properties) = StrProps::read(&mut r)
                && (!properties.props.is_empty() || r.remaining() <= 8)
            {
                let extra = bytes[r.pos()..].to_vec();
                return Ok(Self {
                    framing: ClusterTransferFraming::VersionedStream { version, properties, extra },
                });
            }
        }
        // Fallback: bare unversioned `StrProps` stream.
        let mut r = Reader::new(bytes);
        let properties = StrProps::read(&mut r)
            .map_err(|e| format!("cluster transfer blob decode failed: {e}"))?;
        let extra = bytes[r.pos()..].to_vec();
        Ok(Self { framing: ClusterTransferFraming::RawStream { properties, extra } })
    }

    /// Serializes back to bytes; an unmodified read writes back the exact identical bytes.
    pub fn write(&self) -> Vec<u8> {
        match &self.framing {
            ClusterTransferFraming::Container(c) => c.write(),
            ClusterTransferFraming::VersionedStream { version, properties, extra } => {
                let mut w = Writer::default();
                w.i32(*version);
                properties.write(&mut w);
                w.bytes(extra);
                w.into_vec()
            }
            ClusterTransferFraming::RawStream { properties, extra } => {
                let mut w = Writer::default();
                properties.write(&mut w);
                w.bytes(extra);
                w.into_vec()
            }
        }
    }

    /// Builds a valid `ArkCloudInventoryData` cluster transfer blob with items, dinos, and survivors.
    pub fn build_container(
        items: &[ClusterItemSummary],
        dinos: &[ClusterDinoSummary],
        survivors: &[ClusterSurvivorSummary],
    ) -> Self {
        let item_structs: Vec<StrProps> = items
            .iter()
            .map(|it| {
                let mut net_item = vec![
                    StrProperty::new_str("ItemArchetype", &it.item_archetype),
                    StrProperty::new_u32("ItemQuantity", it.item_quantity),
                    StrProperty::new_bool("bIsBlueprint", it.is_blueprint),
                    StrProperty::new_f32("ItemRating", it.item_rating),
                ];
                if let Some(ref cn) = it.custom_name {
                    net_item.push(StrProperty::new_str("CustomItemName", cn));
                }
                StrProps {
                    props: vec![StrProperty::new_struct(
                        "ArkTributeItem",
                        "ItemNetInfo",
                        &StrProps { props: net_item, end: ArkStr::new("None") },
                    )],
                    end: ArkStr::new("None"),
                }
            })
            .collect();

        let dino_structs: Vec<StrProps> = dinos
            .iter()
            .map(|d| StrProps {
                props: vec![
                    StrProperty::new_str("DinoClassName", &d.dino_class),
                    StrProperty::new_str("DinoName", &d.dino_name),
                    StrProperty::new_u32("DinoID1", d.dino_id1),
                    StrProperty::new_u32("DinoID2", d.dino_id2),
                    StrProperty::new_byte_array("DinoData", &vec![0xAB; d.data_bytes_len]),
                    StrProperty::new_string_array("DinoStats", &d.stats_text),
                ],
                end: ArkStr::new("None"),
            })
            .collect();

        let surv_structs: Vec<StrProps> = survivors
            .iter()
            .map(|s| StrProps {
                props: vec![
                    StrProperty::new_u64("PlayerDataID", s.player_data_id),
                    StrProperty::new_str("PlayerName", &s.player_name),
                    StrProperty::new_str("PlayerCharacterName", &s.character_name),
                    StrProperty::new_u16("CharacterLevel", s.level),
                    StrProperty::new_byte_array("PlayerDataBytes", &vec![0xCD; s.data_bytes_len]),
                ],
                end: ArkStr::new("None"),
            })
            .collect();

        let mut ark_data_props = Vec::new();
        if !item_structs.is_empty() {
            ark_data_props.push(StrProperty::new_struct_array("ArkItems", &item_structs));
        }
        if !dino_structs.is_empty() {
            ark_data_props.push(StrProperty::new_struct_array("ArkTamedDinosData", &dino_structs));
        }
        if !surv_structs.is_empty() {
            ark_data_props.push(StrProperty::new_struct_array("ArkPlayerData", &surv_structs));
        }
        let my_ark_data = StrProps { props: ark_data_props, end: ArkStr::new("None") };

        let root_props = StrProps {
            props: vec![StrProperty::new_struct(
                "MyArkData",
                "ArkInventoryData",
                &my_ark_data,
            )],
            end: ArkStr::new("None"),
        };
        let obj = ContainerObject {
            guid: [0; 16],
            class: ArkStr::new("ArkCloudInventoryData"),
            is_item: 0,
            names: vec![ArkStr::new("ArkCloudInventoryData_0")],
            from_data_file: 0,
            data_file_index: 0,
            location: None,
            properties_offset: 0,
            trailing: 0,
            properties: root_props,
            extra: vec![0, 0, 0, 0],
        };
        let container = ArkObjectContainer { version: 1, objects: vec![obj] };
        let bytes = container.write();
        Self::read(&bytes).expect("self-built ClusterTransferBlob must parse")
    }

    fn root_props(&self) -> Option<&StrProps> {
        match &self.framing {
            ClusterTransferFraming::Container(c) => Some(&c.root()?.properties),
            ClusterTransferFraming::VersionedStream { properties, .. }
            | ClusterTransferFraming::RawStream { properties, .. } => Some(properties),
        }
    }

    fn my_ark_data(&self) -> Option<StrProps> {
        let root = self.root_props()?;
        if let Some(p) = root.find("MyArkData") {
            return p.as_struct_props().ok();
        }
        Some(root.clone())
    }

    pub fn uploaded_items(&self) -> Vec<ClusterItemSummary> {
        let Some(data) = self.my_ark_data() else { return Vec::new() };
        let Some(arr) = data.find("ArkItems").and_then(|p| p.as_struct_array().ok()) else {
            return Vec::new();
        };
        arr.into_iter()
            .map(|entry| {
                let net = entry
                    .find("ArkTributeItem")
                    .and_then(|p| p.as_struct_props().ok())
                    .unwrap_or(entry);
                ClusterItemSummary {
                    item_archetype: net
                        .find("ItemArchetype")
                        .and_then(StrProperty::as_str)
                        .unwrap_or_default(),
                    item_quantity: net
                        .find("ItemQuantity")
                        .and_then(StrProperty::as_u32)
                        .unwrap_or(1),
                    is_blueprint: net
                        .find("bIsBlueprint")
                        .and_then(StrProperty::as_bool)
                        .unwrap_or(false),
                    item_rating: net
                        .find("ItemRating")
                        .and_then(StrProperty::as_f32)
                        .unwrap_or(0.0),
                    custom_name: net.find("CustomItemName").and_then(StrProperty::as_str),
                }
            })
            .collect()
    }

    pub fn uploaded_dinos(&self) -> Vec<ClusterDinoSummary> {
        let Some(data) = self.my_ark_data() else { return Vec::new() };
        let Some(arr) = data
            .find("ArkTamedDinosData")
            .and_then(|p| p.as_struct_array().ok())
        else {
            return Vec::new();
        };
        arr.into_iter()
            .map(|entry| ClusterDinoSummary {
                dino_class: entry
                    .find("DinoClassName")
                    .or_else(|| entry.find("DinoClass"))
                    .and_then(StrProperty::as_str)
                    .unwrap_or_default(),
                dino_name: entry
                    .find("DinoName")
                    .or_else(|| entry.find("DinoNameInMap"))
                    .and_then(StrProperty::as_str)
                    .unwrap_or_default(),
                dino_id1: entry
                    .find("DinoID1")
                    .and_then(StrProperty::as_u32)
                    .unwrap_or(0),
                dino_id2: entry
                    .find("DinoID2")
                    .and_then(StrProperty::as_u32)
                    .unwrap_or(0),
                data_bytes_len: entry
                    .find("DinoData")
                    .and_then(|p| p.as_byte_array().ok())
                    .map_or(0, |b| b.len()),
                stats_text: entry
                    .find("DinoStats")
                    .and_then(|p| p.as_string_array().ok())
                    .unwrap_or_default(),
            })
            .collect()
    }

    pub fn uploaded_survivors(&self) -> Vec<ClusterSurvivorSummary> {
        let Some(data) = self.my_ark_data() else { return Vec::new() };
        let Some(arr) = data
            .find("ArkPlayerData")
            .and_then(|p| p.as_struct_array().ok())
        else {
            return Vec::new();
        };
        arr.into_iter()
            .map(|entry| ClusterSurvivorSummary {
                player_data_id: entry
                    .find("PlayerDataID")
                    .and_then(StrProperty::as_u64)
                    .unwrap_or(0),
                player_name: entry
                    .find("PlayerName")
                    .and_then(StrProperty::as_str)
                    .unwrap_or_default(),
                character_name: entry
                    .find("PlayerCharacterName")
                    .and_then(StrProperty::as_str)
                    .unwrap_or_default(),
                level: entry
                    .find("CharacterLevel")
                    .and_then(StrProperty::as_u16)
                    .unwrap_or(1),
                data_bytes_len: entry
                    .find("PlayerDataBytes")
                    .and_then(|p| p.as_byte_array().ok())
                    .map_or(0, |b| b.len()),
            })
            .collect()
    }

    pub fn counts(&self) -> (usize, usize, usize) {
        (
            self.uploaded_items().len(),
            self.uploaded_dinos().len(),
            self.uploaded_survivors().len(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arkprofile_roundtrips_byte_identically_and_supports_mutation() {
        let mut prof = ArkProfile::new_minimal(
            "76561198090749127",
            39_543_804,
            "Jon",
            "Bob",
            Some(1_611_295_132),
            "TheIsland",
        );
        let bytes = prof.write();
        let decoded = ArkProfile::read(&bytes).unwrap();
        assert_eq!(decoded.write(), bytes, ".arkprofile must round-trip byte-identically");
        assert_eq!(decoded.saved_player_data_version(), Some(9));
        assert_eq!(decoded.player_data_id(), Some(39_543_804));
        assert_eq!(decoded.unique_id().unwrap().id, "76561198090749127");
        assert_eq!(decoded.player_name().as_deref(), Some("Jon"));
        assert_eq!(decoded.character_name().as_deref(), Some("Bob"));
        assert_eq!(decoded.tribe_id(), Some(1_611_295_132));
        assert_eq!(decoded.extra_character_level(), Some(1));
        assert_eq!(decoded.level_up_points_applied()[0], 1);

        prof.set_tribe_id(999_888).unwrap();
        prof.set_player_name("JonRenamed").unwrap();
        let mutated = prof.write();
        let re = ArkProfile::read(&mutated).unwrap();
        assert_eq!(re.write(), mutated);
        assert_eq!(re.tribe_id(), Some(999_888));
        assert_eq!(re.player_name().as_deref(), Some("JonRenamed"));
    }

    #[test]
    fn arktribe_roundtrips_byte_identically_and_appends_log() {
        let mut tribe = ArkTribe::new_minimal(1_611_295_132, "Tribe of Bench", 77_700_002, "Bench", "TheIsland");
        let bytes = tribe.write();
        let decoded = ArkTribe::read(&bytes).unwrap();
        assert_eq!(decoded.write(), bytes, ".arktribe must round-trip byte-identically");
        assert_eq!(decoded.tribe_id(), Some(1_611_295_132));
        assert_eq!(decoded.tribe_name().as_deref(), Some("Tribe of Bench"));
        assert_eq!(decoded.owner_player_data_id(), Some(77_700_002));
        assert_eq!(decoded.members_player_names(), vec!["Bench"]);
        assert_eq!(decoded.members_player_data_ids(), vec![77_700_002]);
        assert_eq!(decoded.log_index(), Some(1));

        tribe.append_tribe_log("Day 2, 12:00:00: Tamed a Rex!").unwrap();
        let mutated = tribe.write();
        let re = ArkTribe::read(&mutated).unwrap();
        assert_eq!(re.write(), mutated);
        assert_eq!(re.tribe_log().len(), 2);
        assert_eq!(re.log_index(), Some(2));
    }

    #[test]
    fn cluster_transfer_blob_roundtrips_container_and_raw_streams() {
        let blob = ClusterTransferBlob::build_container(
            &[ClusterItemSummary {
                item_archetype: "Blueprint'/Game/PrimalEarth/CoreBlueprints/Weapons/PrimalItem_WeaponCrossbow.PrimalItem_WeaponCrossbow'".into(),
                item_quantity: 1,
                is_blueprint: true,
                item_rating: 145.5,
                custom_name: Some("Mastercraft Crossbow".into()),
            }],
            &[ClusterDinoSummary {
                dino_class: "Rex_Character_BP_C".into(),
                dino_name: "Chomper".into(),
                dino_id1: 1111,
                dino_id2: 2222,
                data_bytes_len: 4096,
                stats_text: vec!["Health: 12000".into(), "Melee: 450%".into()],
            }],
            &[ClusterSurvivorSummary {
                player_data_id: 39_543_804,
                player_name: "Jon".into(),
                character_name: "Bob".into(),
                level: 105,
                data_bytes_len: 2048,
            }],
        );
        let bytes = blob.write();
        let back = ClusterTransferBlob::read(&bytes).unwrap();
        assert_eq!(back.write(), bytes, "container cluster blob must round-trip byte-identically");
        assert_eq!(back.counts(), (1, 1, 1));
        assert_eq!(back.uploaded_items()[0].custom_name.as_deref(), Some("Mastercraft Crossbow"));
        assert_eq!(back.uploaded_dinos()[0].dino_name, "Chomper");
        assert_eq!(back.uploaded_dinos()[0].data_bytes_len, 4096);
        assert_eq!(back.uploaded_survivors()[0].level, 105);

        // Also test raw unversioned StrProps cluster stream framing.
        let raw_props = StrProps {
            props: vec![StrProperty::new_struct_array(
                "ArkTamedDinosData",
                &[StrProps {
                    props: vec![
                        StrProperty::new_str("DinoClassName", "Argent_Character_BP_C"),
                        StrProperty::new_str("DinoName", "Skyhawk"),
                        StrProperty::new_u32("DinoID1", 42),
                        StrProperty::new_u32("DinoID2", 99),
                    ],
                    end: ArkStr::new("None"),
                }],
            )],
            end: ArkStr::new("None"),
        };
        let mut w = Writer::default();
        raw_props.write(&mut w);
        let raw_bytes = w.into_vec();
        let raw_blob = ClusterTransferBlob::read(&raw_bytes).unwrap();
        assert_eq!(raw_blob.write(), raw_bytes, "raw stream cluster blob must round-trip byte-identically");
        assert_eq!(raw_blob.uploaded_dinos()[0].dino_name, "Skyhawk");
    }

    #[test]
    fn load_from_file_normalization_and_tribe_log_fifo_cap() {
        // `UPrimalPlayerData::LoadFromFile` (0x140870bd0): clears bUseSpectator, recomputes
        // TotalEngramPoints from level table + purchased, stamps PlayerDataVersion = 3.
        let mut prof = ArkProfile::new_minimal(
            "76561198090749127",
            42,
            "Jon",
            "Bob",
            Some(1_500_000_000),
            "TheIsland",
        );
        prof.container
            .root_mut()
            .unwrap()
            .properties
            .mutate_struct("MyData", |md| {
                md.upsert(StrProperty::new_bool("bUseSpectator", true));
                md.mutate_struct("MyPersistentCharacterStats", |st| {
                    st.upsert(StrProperty::new_u16("CharacterStatusComponent_ExtraCharacterLevel", 3));
                    st.upsert(StrProperty::new_i32("PlayerState_PurchasedEngramPoints", 5));
                    st.upsert(StrProperty::new_i32("PlayerState_TotalEngramPoints", 999));
                    Ok(())
                })
            })
            .unwrap();
        // level_engram_points[1..=3] = 8 + 8 + 12 = 28; + 5 purchased = 33.
        prof.normalize_on_load(&[0, 8, 8, 12, 12]).unwrap();
        assert_eq!(prof.use_spectator(), Some(false));
        assert_eq!(prof.player_data_version(), Some(PLAYER_DATA_VERSION_CURRENT));
        assert_eq!(prof.total_engram_points(), Some(33));

        // `AShooterGameMode::AddToTribeLog` (0x140d2f100): FIFO eviction at cap & TribeID guard.
        let mut tribe = ArkTribe::new_minimal(
            MIN_VALID_TRIBE_ID + 1,
            "FIFO Tribe",
            1,
            "Jon",
            "TheIsland",
        );
        assert!(tribe.has_valid_tribe_id());
        let npc_tribe = ArkTribe::new_minimal(1000, "NPC Tribe", 1, "NPC", "TheIsland");
        assert!(!npc_tribe.has_valid_tribe_id());

        tribe.append_tribe_log_capped("Entry 2", 3).unwrap();
        tribe.append_tribe_log_capped("Entry 3", 3).unwrap();
        tribe.append_tribe_log_capped("Entry 4", 3).unwrap();
        let logs = tribe.tribe_log();
        assert_eq!(logs, vec!["Entry 2", "Entry 3", "Entry 4"]);
        assert_eq!(tribe.log_index(), Some(4));
    }
}

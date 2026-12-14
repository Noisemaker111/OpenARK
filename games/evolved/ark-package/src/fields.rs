//! Step 3: class-definition exports (Blueprint classes, their functions, properties, structs and
//! enums), the data each one's `Serialize` writes after `UObject`'s part ([`crate::props::Body`]).
//! Layouts from the ASE server, for packages of UE4 version 400 on (every stock and mod package):
//!
//! - `UProperty::Serialize` (0x1fb1a80): `Next` (object), `ArrayDim` i32, `PropertyFlags` u64,
//!   `RepNotifyFunc` (name). Then by class: bool properties their `BoolSize` and `NativeBool` bytes
//!   (0x1fb7d60); byte properties their enum (0x1fb8cc0); object, weak, lazy, asset, interface,
//!   struct, array and delegate properties one object (their class, struct, inner property or
//!   signature; 0x1fbaaa0, 0x1fbd870, 0x1fb3e60 and the functions folded into them); class and
//!   asset class properties two (class, meta class; 0x1fb5470). Numbers, names, strings and text
//!   add nothing.
//! - `UStruct::Serialize` (0x1f80b10): `Next`, `SuperStruct`, `Children` (objects), then the script
//!   ([`crate::script`]). The bytecode is loaded only from version 400 with a licensee version of at
//!   least 0; this module refuses older packages instead of guessing.
//! - `UFunction::Serialize` (0x1f86ae0): the struct, `FunctionFlags` u32, `RepOffset` u16 when
//!   `FUNC_Net` (0x40) is set.
//! - `UScriptStruct::Serialize` (0x1f83010): the struct, `StructFlags` u32.
//! - `UClass::Serialize` (0x1f84f60): the struct, the function map (count, then name and function),
//!   `ClassFlags` u32, `ClassWithin` (object), `ClassConfigName` (name), `ClassGeneratedBy`
//!   (object), the interfaces (count, then class, pointer offset i32 and a 4-byte bool each,
//!   0x1f85720), an unused u32 and name, `bCooked` (4-byte bool) and the class default object.
//! - `UEnum::Serialize` (0x1f87b30): `Next`, the names (count, then each), `CppForm` (a byte).
//!
//! Blueprint classes, user structs and enums and delegate functions have no `Serialize` of their
//! own in this build (the PDB lists none), so they use their parent's layout. The truth check:
//! every field export's data is used exactly, its script's tokens add up to both stored sizes, and
//! written back from the decoded values it is the identical bytes.
use crate::script::{self, Script};
use crate::{Export, Package, PackageIndex};
use ue_archive::{NameRef, Reader, Writer};

/// Packages before this UE4 version (or with a negative licensee version) have their bytecode
/// read and dropped by `UStruct::Serialize` (0x1f80e2e).
pub const VER_SCRIPT_LOADED: i32 = 400;

/// `EFunctionFlags::FUNC_Net`: the function has a replication offset.
pub const FUNC_NET: u32 = 0x40;

/// Which `Serialize` an export's class runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Layout {
    Property(Extra),
    Function,
    ScriptStruct,
    Class,
    Enum,
}

/// What a property class adds after `UProperty`'s fields.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Extra {
    None,
    /// `BoolSize` and `NativeBool`.
    Bool,
    /// One object (class, enum, struct, inner property or signature function).
    Object,
    /// Two objects (class and meta class).
    Class,
}

/// Native classes by name, as packages import them from `/Script/...`.
pub const LAYOUTS: &[(&str, Layout)] = &[
    ("BoolProperty", Layout::Property(Extra::Bool)),
    ("ByteProperty", Layout::Property(Extra::Object)),
    ("Int8Property", Layout::Property(Extra::None)),
    ("Int16Property", Layout::Property(Extra::None)),
    ("IntProperty", Layout::Property(Extra::None)),
    ("Int64Property", Layout::Property(Extra::None)),
    ("UInt16Property", Layout::Property(Extra::None)),
    ("UInt32Property", Layout::Property(Extra::None)),
    ("UInt64Property", Layout::Property(Extra::None)),
    ("FloatProperty", Layout::Property(Extra::None)),
    ("DoubleProperty", Layout::Property(Extra::None)),
    ("NameProperty", Layout::Property(Extra::None)),
    ("StrProperty", Layout::Property(Extra::None)),
    ("TextProperty", Layout::Property(Extra::None)),
    ("ObjectProperty", Layout::Property(Extra::Object)),
    ("WeakObjectProperty", Layout::Property(Extra::Object)),
    ("LazyObjectProperty", Layout::Property(Extra::Object)),
    ("AssetObjectProperty", Layout::Property(Extra::Object)),
    ("InterfaceProperty", Layout::Property(Extra::Object)),
    ("StructProperty", Layout::Property(Extra::Object)),
    ("ArrayProperty", Layout::Property(Extra::Object)),
    ("DelegateProperty", Layout::Property(Extra::Object)),
    ("MulticastDelegateProperty", Layout::Property(Extra::Object)),
    ("ClassProperty", Layout::Property(Extra::Class)),
    ("AssetClassProperty", Layout::Property(Extra::Class)),
    ("Function", Layout::Function),
    ("DelegateFunction", Layout::Function),
    ("ScriptStruct", Layout::ScriptStruct),
    ("UserDefinedStruct", Layout::ScriptStruct),
    ("Class", Layout::Class),
    ("BlueprintGeneratedClass", Layout::Class),
    ("AnimBlueprintGeneratedClass", Layout::Class),
    ("WidgetBlueprintGeneratedClass", Layout::Class),
    ("Enum", Layout::Enum),
    ("UserDefinedEnum", Layout::Enum),
];

/// `UStruct`'s part.
#[derive(Clone, Debug, PartialEq)]
pub struct StructPart {
    pub next: PackageIndex,
    pub super_struct: PackageIndex,
    pub children: PackageIndex,
    pub script: Script,
}

/// What a property adds after `UProperty`'s fields.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PropertyExtra {
    None,
    Bool { size: u8, native: u8 },
    Object(PackageIndex),
    Class(PackageIndex, PackageIndex),
}

/// `FImplementedInterface`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Interface {
    pub class: PackageIndex,
    pub pointer_offset: i32,
    /// A bool stored in 4 bytes, kept as written.
    pub implemented_by_k2: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Class {
    pub st: StructPart,
    pub func_map: Vec<(NameRef, PackageIndex)>,
    pub flags: u32,
    pub within: PackageIndex,
    pub config_name: NameRef,
    pub generated_by: PackageIndex,
    pub interfaces: Vec<Interface>,
    pub unused: u32,
    pub unused_name: NameRef,
    /// A bool stored in 4 bytes, kept as written.
    pub cooked: u32,
    pub default_object: PackageIndex,
}

/// A class-definition export's own data.
#[derive(Clone, Debug, PartialEq)]
pub enum Field {
    Property { next: PackageIndex, array_dim: i32, flags: u64, rep_notify: NameRef, extra: PropertyExtra },
    Function { st: StructPart, flags: u32, rep_offset: Option<u16> },
    ScriptStruct { st: StructPart, flags: u32 },
    Class(Box<Class>),
    Enum { next: PackageIndex, names: Vec<NameRef>, cpp_form: u8 },
}

impl Field {
    /// The script, for the struct-like fields.
    pub fn script(&self) -> Option<&Script> {
        match self {
            Field::Function { st, .. } | Field::ScriptStruct { st, .. } => Some(&st.script),
            Field::Class(c) => Some(&c.st.script),
            Field::Property { .. } | Field::Enum { .. } => None,
        }
    }
}

fn read_struct(r: &mut Reader) -> Result<StructPart, String> {
    let (next, super_struct, children) = (r.i32()?, r.i32()?, r.i32()?);
    let script = script::read_script(r)?;
    Ok(StructPart { next, super_struct, children, script })
}

fn write_struct(w: &mut Writer, s: &StructPart) {
    w.i32(s.next);
    w.i32(s.super_struct);
    w.i32(s.children);
    script::write_script(w, &s.script);
}

/// Reads the data of a field with layout `layout`; every byte must be used.
pub fn read_field(data: &[u8], layout: Layout) -> Result<Field, String> {
    let mut r = Reader::new(data);
    let f = match layout {
        Layout::Property(extra) => {
            let (next, array_dim, flags, rep_notify) = (r.i32()?, r.i32()?, r.u64()?, r.name()?);
            let extra = match extra {
                Extra::None => PropertyExtra::None,
                Extra::Bool => PropertyExtra::Bool { size: r.u8()?, native: r.u8()? },
                Extra::Object => PropertyExtra::Object(r.i32()?),
                Extra::Class => PropertyExtra::Class(r.i32()?, r.i32()?),
            };
            Field::Property { next, array_dim, flags, rep_notify, extra }
        }
        Layout::Function => {
            let st = read_struct(&mut r)?;
            let flags = r.u32()?;
            let rep_offset = if flags & FUNC_NET != 0 { Some(r.u16()?) } else { None };
            Field::Function { st, flags, rep_offset }
        }
        Layout::ScriptStruct => Field::ScriptStruct { st: read_struct(&mut r)?, flags: r.u32()? },
        Layout::Class => {
            let st = read_struct(&mut r)?;
            let n = r.count()?;
            let func_map = (0..n).map(|_| Ok((r.name()?, r.i32()?))).collect::<Result<Vec<_>, String>>()?;
            let (flags, within, config_name, generated_by) = (r.u32()?, r.i32()?, r.name()?, r.i32()?);
            let n = r.count()?;
            let interfaces = (0..n).map(|_| Ok(Interface { class: r.i32()?, pointer_offset: r.i32()?, implemented_by_k2: r.u32()? })).collect::<Result<Vec<_>, String>>()?;
            let (unused, unused_name, cooked, default_object) = (r.u32()?, r.name()?, r.u32()?, r.i32()?);
            Field::Class(Box::new(Class { st, func_map, flags, within, config_name, generated_by, interfaces, unused, unused_name, cooked, default_object }))
        }
        Layout::Enum => {
            let next = r.i32()?;
            let n = r.count()?;
            let names = (0..n).map(|_| r.name()).collect::<Result<Vec<_>, _>>()?;
            Field::Enum { next, names, cpp_form: r.u8()? }
        }
    };
    match r.remaining() {
        0 => Ok(f),
        n => Err(format!("{n} bytes after the {layout:?} data")),
    }
}

/// Writes a field's data back.
pub fn write_field(w: &mut Writer, f: &Field) {
    match f {
        Field::Property { next, array_dim, flags, rep_notify, extra } => {
            w.i32(*next);
            w.i32(*array_dim);
            w.u64(*flags);
            w.name(*rep_notify);
            match *extra {
                PropertyExtra::None => {}
                PropertyExtra::Bool { size, native } => {
                    w.u8(size);
                    w.u8(native);
                }
                PropertyExtra::Object(o) => w.i32(o),
                PropertyExtra::Class(c, m) => {
                    w.i32(c);
                    w.i32(m);
                }
            }
        }
        Field::Function { st, flags, rep_offset } => {
            write_struct(w, st);
            w.u32(*flags);
            if let Some(o) = rep_offset {
                w.u16(*o);
            }
        }
        Field::ScriptStruct { st, flags } => {
            write_struct(w, st);
            w.u32(*flags);
        }
        Field::Class(c) => {
            write_struct(w, &c.st);
            w.count(c.func_map.len());
            for (n, f) in &c.func_map {
                w.name(*n);
                w.i32(*f);
            }
            w.u32(c.flags);
            w.i32(c.within);
            w.name(c.config_name);
            w.i32(c.generated_by);
            w.count(c.interfaces.len());
            for i in &c.interfaces {
                w.i32(i.class);
                w.i32(i.pointer_offset);
                w.u32(i.implemented_by_k2);
            }
            w.u32(c.unused);
            w.name(c.unused_name);
            w.u32(c.cooked);
            w.i32(c.default_object);
        }
        Field::Enum { next, names, cpp_form } => {
            w.i32(*next);
            w.count(names.len());
            names.iter().for_each(|&n| w.name(n));
            w.u8(*cpp_form);
        }
    }
}

impl Package {
    /// The layout of export `e`'s class when it is a native class-definition class (a class
    /// imported from a `/Script/` package, or `UClass` itself).
    pub fn layout(&self, e: &Export) -> Option<Layout> {
        if e.class == 0 {
            return Some(Layout::Class);
        }
        let class = self.imports.get(usize::try_from(-i64::from(e.class) - 1).ok()?)?;
        let package = self.imports.get(usize::try_from(-i64::from(class.outer) - 1).ok()?)?;
        if !self.name(package.object_name).starts_with("/Script/") {
            return None;
        }
        let name = self.name(class.object_name);
        LAYOUTS.iter().find(|(n, _)| name.eq_ignore_ascii_case(n)).map(|&(_, l)| l)
    }

    /// Step 3's truth check of a field export: the class data `native` (after the object's
    /// properties and GUID) decoded with `layout`, written back and compared. `Err` when it does
    /// not decode; the offset of the first difference when it decodes but does not write back.
    pub fn check_field(&self, native: &[u8], layout: Layout) -> Result<(Field, Option<usize>), String> {
        let s = &self.summary;
        if s.file_version_ue4 < VER_SCRIPT_LOADED || s.file_version_licensee_ue4 < 0 {
            return Err(format!("UE4 version {} licensee {}: this build drops such packages' bytecode; not decoded", s.file_version_ue4, s.file_version_licensee_ue4));
        }
        let f = read_field(native, layout)?;
        let mut w = Writer::default();
        write_field(&mut w, &f);
        let written = w.as_slice();
        let diff = written.iter().zip(native).position(|(x, y)| x != y).or_else(|| (written.len() != native.len()).then_some(written.len().min(native.len())));
        Ok((f, diff))
    }
}

//! Cooked UE 4.5 package loader (`PackageRegistry`) powered by `ark-package`:
//! loads `.uasset` / `.umap` files to extract Class Default Objects (CDOs), Blueprint/class
//! definitions, and cooked level actor templates without any UE4 engine dependency.

use crate::names::NameTable;
use ark_package::fields::{self, Field, Layout};
use ark_package::props::{self, Prop, RF_CLASS_DEFAULT_OBJECT, Value};
use ark_package::Package;
use std::collections::HashMap;
use std::mem::size_of;
use std::path::Path;
use ue_archive::tagged::{Property, Tag};
use ue_archive::{ArkStr, Writer};

/// One property value extracted from a cooked Class Default Object (CDO), kept in package-independent
/// string-keyed form so it can be materialized into any `World`'s [`NameTable`].
#[derive(Clone, Debug, PartialEq)]
pub struct DefaultProp {
    pub name: String,
    pub ty: String,
    pub index: i32,
    pub value: DefaultValue,
}

/// Decoded CDO property value decoupled from the source package's local name table.
#[derive(Clone, Debug, PartialEq)]
pub enum DefaultValue {
    Bool(bool),
    Byte(u8),
    Enum { enum_name: String, value_name: String },
    I8(i8),
    I16(i16),
    I32(i32),
    I64(i64),
    U16(u16),
    U32(u32),
    U64(u64),
    F32(f32),
    F64(f64),
    Name(String),
    Str(String),
    ObjectPath(String),
    Struct { struct_name: String, bytes: Vec<u8> },
    Raw(Vec<u8>),
}

impl DefaultProp {
    /// Encodes this default property into a `ue_archive::tagged::Property` interned into `names`.
    /// Returns `None` for non-plain values that cannot be trivially serialized without package context.
    pub fn to_tagged_property(&self, names: &mut NameTable) -> Option<Property> {
        let name = names.intern(&self.name);
        let ty = names.intern(&self.ty);
        let (tag, value) = match &self.value {
            DefaultValue::Bool(b) => (Tag::Bool(u8::from(*b)), Vec::new()),
            DefaultValue::Byte(b) => (Tag::Byte(names.none_ref_mut()), vec![*b]),
            DefaultValue::Enum { enum_name, value_name } => {
                let e = names.intern(enum_name);
                let v = names.intern(value_name);
                let mut w = Writer::default();
                w.name(v);
                (Tag::Byte(e), w.into_vec())
            }
            DefaultValue::I8(v) => (Tag::None, vec![*v as u8]),
            DefaultValue::I16(v) => (Tag::None, v.to_le_bytes().to_vec()),
            DefaultValue::I32(v) => (Tag::None, v.to_le_bytes().to_vec()),
            DefaultValue::I64(v) => (Tag::None, v.to_le_bytes().to_vec()),
            DefaultValue::U16(v) => (Tag::None, v.to_le_bytes().to_vec()),
            DefaultValue::U32(v) => (Tag::None, v.to_le_bytes().to_vec()),
            DefaultValue::U64(v) => (Tag::None, v.to_le_bytes().to_vec()),
            DefaultValue::F32(v) => (Tag::None, v.to_le_bytes().to_vec()),
            DefaultValue::F64(v) => (Tag::None, v.to_le_bytes().to_vec()),
            DefaultValue::Name(s) => {
                let r = names.intern(s);
                let mut w = Writer::default();
                w.name(r);
                (Tag::None, w.into_vec())
            }
            DefaultValue::Str(s) => {
                let mut w = Writer::default();
                w.string(&ArkStr::new(s));
                (Tag::None, w.into_vec())
            }
            DefaultValue::Struct { struct_name, bytes } => {
                let s = names.intern(struct_name);
                (Tag::Struct(s), bytes.clone())
            }
            DefaultValue::ObjectPath(_) | DefaultValue::Raw(_) => return None,
        };
        let size = i32::try_from(value.len()).ok()?;
        Some(Property { name, ty, size, index: self.index, tag, value })
    }
}

/// Extracted Class Default Object from a cooked `.uasset` / `.umap` package.
#[derive(Clone, Debug, PartialEq)]
pub struct ClassDefault {
    pub class_name: String,
    pub object_name: String,
    pub package_path: String,
    pub properties: Vec<DefaultProp>,
}

/// Extracted Blueprint / class metadata from a cooked package.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClassDef {
    pub class_name: String,
    pub super_class: Option<String>,
    pub package_path: String,
    pub class_flags: u32,
    pub function_count: usize,
    pub has_script_bytecode: bool,
}

/// Extracted cooked level actor template (from `.umap` or actor export).
#[derive(Clone, Debug, PartialEq)]
pub struct LevelActorTemplate {
    pub object_name: String,
    pub class_name: String,
    pub package_path: String,
    pub guid: Option<[u8; 16]>,
    pub location: Option<[f32; 3]>,
    pub properties: Vec<DefaultProp>,
}

/// Summary of loading one or more cooked packages into [`PackageRegistry`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PackageLoadSummary {
    pub packages_loaded: usize,
    pub packages_failed: usize,
    pub exports_scanned: usize,
    pub cdos_loaded: usize,
    pub classes_loaded: usize,
    pub level_actors_loaded: usize,
}

/// Registry of cooked class defaults, class definitions, and level actor templates.
#[derive(Clone, Debug, Default)]
pub struct PackageRegistry {
    /// Lowercased class name -> ClassDefault.
    cdos: HashMap<String, ClassDefault>,
    /// Lowercased class name -> ClassDef.
    classes: HashMap<String, ClassDef>,
    /// Cooked level actors discovered in loaded `.umap` packages.
    level_actors: Vec<LevelActorTemplate>,
}

impl PackageRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cdo_count(&self) -> usize {
        self.cdos.len()
    }

    pub fn class_count(&self) -> usize {
        self.classes.len()
    }

    pub fn level_actor_count(&self) -> usize {
        self.level_actors.len()
    }

    pub fn cdo(&self, class_name: &str) -> Option<&ClassDefault> {
        self.cdos.get(&class_name.to_ascii_lowercase())
    }

    pub fn class_def(&self, class_name: &str) -> Option<&ClassDef> {
        self.classes.get(&class_name.to_ascii_lowercase())
    }

    pub fn level_actors(&self) -> &[LevelActorTemplate] {
        &self.level_actors
    }

    /// Inserts a synthetic or pre-built CDO directly (useful for tests or native class defaults).
    pub fn register_cdo(&mut self, cdo: ClassDefault) {
        self.cdos.insert(cdo.class_name.to_ascii_lowercase(), cdo);
    }

    /// Loads a cooked `.uasset` or `.umap` from raw bytes under `package_path` (e.g. `/Game/Foo`).
    pub fn load_package_bytes(&mut self, package_path: &str, bytes: &[u8]) -> Result<PackageLoadSummary, String> {
        let pkg = Package::read(bytes)?;
        let is_map = package_path.ends_with(".umap") || pkg.world_tile.is_some();
        let mut summary = PackageLoadSummary {
            packages_loaded: 1,
            exports_scanned: pkg.exports.len(),
            ..PackageLoadSummary::default()
        };

        for export in &pkg.exports {
            let Ok(data) = pkg.export_data(bytes, export) else { continue };
            let Ok(body) = pkg.read_body(data, export.class, export.object_flags) else { continue };
            let class_name = pkg.class_of(export);
            let object_name = pkg.name(export.object_name);

            if export.object_flags & RF_CLASS_DEFAULT_OBJECT != 0 {
                let properties = body.props.as_ref().map(|p| convert_props(&pkg, package_path, &p.props)).unwrap_or_default();
                let key = class_name.to_ascii_lowercase();
                self.cdos.insert(key, ClassDefault {
                    class_name,
                    object_name,
                    package_path: package_path.to_string(),
                    properties,
                });
                summary.cdos_loaded += 1;
                continue;
            }

            if let Some(Layout::Class) = pkg.layout(export)
                && let Ok(Field::Class(cls)) = fields::read_field(body.native, Layout::Class)
            {
                let super_class = (cls.st.super_struct != 0).then(|| pkg.path_of(cls.st.super_struct, package_path));
                let has_script_bytecode = !cls.st.script.exprs.is_empty();
                let key = object_name.to_ascii_lowercase();
                self.classes.insert(key, ClassDef {
                    class_name: object_name,
                    super_class,
                    package_path: package_path.to_string(),
                    class_flags: cls.flags,
                    function_count: cls.func_map.len(),
                    has_script_bytecode,
                });
                summary.classes_loaded += 1;
                continue;
            }

            if is_map && pkg.layout(export).is_none() {
                let properties = body.props.as_ref().map(|p| convert_props(&pkg, package_path, &p.props)).unwrap_or_default();
                let location = extract_vector(&properties, "RelativeLocation");
                let guid = body.guid.and_then(|(_, g)| g);
                self.level_actors.push(LevelActorTemplate {
                    object_name,
                    class_name,
                    package_path: package_path.to_string(),
                    guid,
                    location,
                    properties,
                });
                summary.level_actors_loaded += 1;
            }
        }
        Ok(summary)
    }

    /// Loads one cooked `.uasset` / `.umap` file from disk.
    pub fn load_package_file(&mut self, path: &Path) -> Result<PackageLoadSummary, String> {
        let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let pkg_path = path.to_string_lossy();
        self.load_package_bytes(&pkg_path, &bytes)
    }

    /// Recursively loads up to `limit` `.uasset`/`.umap` files under `dir`.
    pub fn load_directory(&mut self, dir: &Path, limit: Option<usize>) -> PackageLoadSummary {
        let mut total = PackageLoadSummary::default();
        let mut files = Vec::new();
        collect_packages(dir, &mut files, limit);
        for file in files {
            match self.load_package_file(&file) {
                Ok(s) => {
                    total.packages_loaded += s.packages_loaded;
                    total.exports_scanned += s.exports_scanned;
                    total.cdos_loaded += s.cdos_loaded;
                    total.classes_loaded += s.classes_loaded;
                    total.level_actors_loaded += s.level_actors_loaded;
                }
                Err(_) => total.packages_failed += 1,
            }
        }
        total
    }

    pub fn heap_bytes(&self) -> usize {
        let cdos = self.cdos.capacity() * (size_of::<String>() + size_of::<ClassDefault>() + 8)
            + self.cdos.values().map(|c| {
                c.class_name.capacity() + c.object_name.capacity() + c.package_path.capacity()
                    + c.properties.capacity() * size_of::<DefaultProp>()
            }).sum::<usize>();
        let classes = self.classes.capacity() * (size_of::<String>() + size_of::<ClassDef>() + 8);
        let actors = self.level_actors.capacity() * size_of::<LevelActorTemplate>();
        cdos + classes + actors
    }
}

fn collect_packages(dir: &Path, out: &mut Vec<std::path::PathBuf>, limit: Option<usize>) {
    if limit.is_some_and(|max| out.len() >= max) {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        if limit.is_some_and(|max| out.len() >= max) {
            break;
        }
        let path = entry.path();
        if path.is_dir() {
            collect_packages(&path, out, limit);
        } else if path.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("uasset") || e.eq_ignore_ascii_case("umap")) {
            out.push(path);
        }
    }
}

fn convert_props(pkg: &Package, pkg_path: &str, props: &[Prop]) -> Vec<DefaultProp> {
    let mut out = Vec::with_capacity(props.len());
    for p in props {
        let name = pkg.name(p.name);
        let ty = pkg.name(p.ty);
        let value = match (&p.tag, &p.value) {
            (props::Tag::Bool(b), _) => DefaultValue::Bool(*b != 0),
            (_, Value::Byte(b)) => DefaultValue::Byte(*b),
            (props::Tag::Byte(enum_ref), Value::Enum(val_ref)) => DefaultValue::Enum {
                enum_name: pkg.name(*enum_ref),
                value_name: pkg.name(*val_ref),
            },
            (_, Value::I8(v)) => DefaultValue::I8(*v),
            (_, Value::I16(v)) => DefaultValue::I16(*v),
            (_, Value::I32(v)) => DefaultValue::I32(*v),
            (_, Value::I64(v)) => DefaultValue::I64(*v),
            (_, Value::U16(v)) => DefaultValue::U16(*v),
            (_, Value::U32(v)) => DefaultValue::U32(*v),
            (_, Value::U64(v)) => DefaultValue::U64(*v),
            (_, Value::F32(bits)) => DefaultValue::F32(f32::from_bits(*bits)),
            (_, Value::F64(bits)) => DefaultValue::F64(f64::from_bits(*bits)),
            (_, Value::Name(r)) => DefaultValue::Name(pkg.name(*r)),
            (_, Value::Str(s) | Value::Asset(s)) => DefaultValue::Str(s.to_string_lossy()),
            (_, Value::Object(idx)) => DefaultValue::ObjectPath(pkg.path_of(*idx, pkg_path)),
            (props::Tag::Struct(st), Value::Binary(b)) => DefaultValue::Struct {
                struct_name: pkg.name(*st),
                bytes: b.clone(),
            },
            (_, Value::Raw(b)) => DefaultValue::Raw(b.clone()),
            _ => {
                let mut w = Writer::default();
                props::encode(&p.value, &mut w);
                DefaultValue::Raw(w.into_vec())
            }
        };
        out.push(DefaultProp { name, ty, index: p.index, value });
    }
    out
}

fn extract_vector(props: &[DefaultProp], prop_name: &str) -> Option<[f32; 3]> {
    let p = props.iter().find(|p| p.name.eq_ignore_ascii_case(prop_name))?;
    match &p.value {
        DefaultValue::Struct { bytes, .. } if bytes.len() == 12 => {
            let x = f32::from_le_bytes(bytes[0..4].try_into().ok()?);
            let y = f32::from_le_bytes(bytes[4..8].try_into().ok()?);
            let z = f32::from_le_bytes(bytes[8..12].try_into().ok()?);
            Some([x, y, z])
        }
        _ => None,
    }
}

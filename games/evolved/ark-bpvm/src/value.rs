//! UE 4.5 Blueprint VM runtime value types and conversions.

use ark_package::Package;
use ark_package::props::{self, Tag};
use std::collections::BTreeMap;
use std::fmt;

/// Opaque runtime handle to a `UObject` managed by a [`crate::host::VmHost`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ObjectId(pub u64);

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Vec3 {
    pub x: f32,
    pub y: f32,
    pub z: f32,
}

impl Vec3 {
    pub const ZERO: Self = Self { x: 0.0, y: 0.0, z: 0.0 };
    pub const ONE: Self = Self { x: 1.0, y: 1.0, z: 1.0 };

    pub fn new(x: f32, y: f32, z: f32) -> Self {
        Self { x, y, z }
    }

    pub fn len_sq(self) -> f32 {
        self.x * self.x + self.y * self.y + self.z * self.z
    }

    pub fn len(self) -> f32 {
        self.len_sq().sqrt()
    }

    pub fn dot(self, rhs: Self) -> f32 {
        self.x * rhs.x + self.y * rhs.y + self.z * rhs.z
    }

    pub fn cross(self, rhs: Self) -> Self {
        Self {
            x: self.y * rhs.z - self.z * rhs.y,
            y: self.z * rhs.x - self.x * rhs.z,
            z: self.x * rhs.y - self.y * rhs.x,
        }
    }

    pub fn normalized(self, tolerance: f32) -> Self {
        let sq = self.len_sq();
        if sq > tolerance * tolerance {
            let inv = sq.sqrt().recip();
            Self::new(self.x * inv, self.y * inv, self.z * inv)
        } else {
            Self::ZERO
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rotator {
    pub pitch: f32,
    pub yaw: f32,
    pub roll: f32,
}

impl Rotator {
    pub const ZERO: Self = Self { pitch: 0.0, yaw: 0.0, roll: 0.0 };

    pub fn new(pitch: f32, yaw: f32, roll: f32) -> Self {
        Self { pitch, yaw, roll }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Quat {
    pub x: f32,
    pub y: f32,
    pub z: f32,
    pub w: f32,
}

impl Default for Quat {
    fn default() -> Self {
        Self::IDENTITY
    }
}

impl Quat {
    pub const IDENTITY: Self = Self { x: 0.0, y: 0.0, z: 0.0, w: 1.0 };

    pub fn new(x: f32, y: f32, z: f32, w: f32) -> Self {
        Self { x, y, z, w }
    }

    /// Rotate vector `v` by unit quaternion `self`.
    pub fn rotate_vector(self, v: Vec3) -> Vec3 {
        let qv = Vec3::new(self.x, self.y, self.z);
        let t = qv.cross(v);
        let t2 = Vec3::new(t.x * 2.0, t.y * 2.0, t.z * 2.0);
        let c = qv.cross(t2);
        Vec3::new(v.x + self.w * t2.x + c.x, v.y + self.w * t2.y + c.y, v.z + self.w * t2.z + c.z)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Transform {
    pub rotation: Quat,
    pub translation: Vec3,
    pub scale3d: Vec3,
}

impl Default for Transform {
    fn default() -> Self {
        Self::IDENTITY
    }
}

impl Transform {
    pub const IDENTITY: Self = Self { rotation: Quat::IDENTITY, translation: Vec3::ZERO, scale3d: Vec3::ONE };

    pub fn transform_position(self, p: Vec3) -> Vec3 {
        let scaled = Vec3::new(p.x * self.scale3d.x, p.y * self.scale3d.y, p.z * self.scale3d.z);
        let rot = self.rotation.rotate_vector(scaled);
        Vec3::new(rot.x + self.translation.x, rot.y + self.translation.y, rot.z + self.translation.z)
    }
}

/// UE4 `FText` literal representation.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FText {
    pub source: String,
    pub key: String,
    pub namespace: String,
}

impl FText {
    pub fn from_string(s: impl Into<String>) -> Self {
        Self { source: s.into(), key: String::new(), namespace: String::new() }
    }
}

/// UE4 single-cast `FScriptDelegate`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DelegateRef {
    pub object: Option<ObjectId>,
    pub function: String,
}

impl DelegateRef {
    pub fn is_bound(&self) -> bool {
        self.object.is_some() && !self.function.is_empty() && !self.function.eq_ignore_ascii_case("None")
    }
}

/// Runtime value flowing through Kismet expressions, variables, and function calls.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Value {
    #[default]
    None,
    Bool(bool),
    Byte(u8),
    Int(i32),
    Int64(i64),
    Float(f32),
    Double(f64),
    Name(String),
    Str(String),
    Text(FText),
    Vector(Vec3),
    Rotator(Rotator),
    Quat(Quat),
    Transform(Transform),
    Object(Option<ObjectId>),
    WeakObject(Option<ObjectId>),
    Class(Option<String>),
    Interface {
        object: Option<ObjectId>,
        interface_class: Option<String>,
    },
    Delegate(DelegateRef),
    MulticastDelegate(Vec<DelegateRef>),
    Struct {
        type_name: String,
        fields: BTreeMap<String, Value>,
    },
    Array(Vec<Value>),
    Map(Vec<(Value, Value)>),
    Set(Vec<Value>),
}

impl Value {
    /// Returns the UE 4.5 zero-initialized default value for this value's runtime type
    /// (`UProperty::InitializeValue` semantics for out-of-bounds array reads, resizing, etc.).
    pub fn zero_default(&self) -> Value {
        match self {
            Value::None => Value::None,
            Value::Bool(_) => Value::Bool(false),
            Value::Byte(_) => Value::Byte(0),
            Value::Int(_) => Value::Int(0),
            Value::Int64(_) => Value::Int64(0),
            Value::Float(_) => Value::Float(0.0),
            Value::Double(_) => Value::Double(0.0),
            Value::Name(_) => Value::Name("None".into()),
            Value::Str(_) => Value::Str(String::new()),
            Value::Text(_) => Value::Text(FText::default()),
            Value::Vector(_) => Value::Vector(Vec3::ZERO),
            Value::Rotator(_) => Value::Rotator(Rotator::ZERO),
            Value::Quat(_) => Value::Quat(Quat::IDENTITY),
            Value::Transform(_) => Value::Transform(Transform::IDENTITY),
            Value::Object(_) => Value::Object(None),
            Value::WeakObject(_) => Value::WeakObject(None),
            Value::Class(_) => Value::Class(None),
            Value::Interface { interface_class, .. } => Value::Interface {
                object: None,
                interface_class: interface_class.clone(),
            },
            Value::Delegate(_) => Value::Delegate(DelegateRef::default()),
            Value::MulticastDelegate(_) => Value::MulticastDelegate(Vec::new()),
            Value::Struct { type_name, fields } => Value::Struct {
                type_name: type_name.clone(),
                fields: fields.iter().map(|(k, v)| (k.clone(), v.zero_default())).collect(),
            },
            Value::Array(_) => Value::Array(Vec::new()),
            Value::Map(_) => Value::Map(Vec::new()),
            Value::Set(_) => Value::Set(Vec::new()),
        }
    }

    pub fn as_bool(&self) -> bool {
        match self {
            Value::None => false,
            Value::Bool(b) => *b,
            Value::Byte(b) => *b != 0,
            Value::Int(i) => *i != 0,
            Value::Int64(i) => *i != 0,
            Value::Float(f) => *f != 0.0,
            Value::Double(d) => *d != 0.0,
            Value::Name(n) => !n.is_empty() && !n.eq_ignore_ascii_case("None"),
            Value::Str(s) => !s.is_empty(),
            Value::Text(t) => !t.source.is_empty(),
            Value::Object(o) | Value::WeakObject(o) => o.is_some(),
            Value::Class(c) => c.is_some(),
            Value::Interface { object, .. } => object.is_some(),
            Value::Delegate(d) => d.is_bound(),
            Value::MulticastDelegate(list) => !list.is_empty(),
            Value::Array(items) => !items.is_empty(),
            Value::Map(items) => !items.is_empty(),
            Value::Set(items) => !items.is_empty(),
            Value::Vector(_) | Value::Rotator(_) | Value::Quat(_) | Value::Transform(_) | Value::Struct { .. } => true,
        }
    }

    pub fn as_u8(&self) -> u8 {
        match self {
            Value::Byte(v) => *v,
            Value::Bool(b) => u8::from(*b),
            Value::Int(i) => *i as u8,
            Value::Int64(i) => *i as u8,
            Value::Float(f) => *f as u8,
            Value::Double(d) => *d as u8,
            _ => 0,
        }
    }

    pub fn as_i32(&self) -> i32 {
        match self {
            Value::Int(v) => *v,
            Value::Byte(v) => i32::from(*v),
            Value::Bool(b) => i32::from(*b),
            Value::Int64(v) => *v as i32,
            Value::Float(f) => *f as i32,
            Value::Double(d) => *d as i32,
            Value::Str(s) => parse_c_i32(s),
            _ => 0,
        }
    }

    pub fn as_i64(&self) -> i64 {
        match self {
            Value::Int64(v) => *v,
            Value::Int(v) => i64::from(*v),
            Value::Byte(v) => i64::from(*v),
            Value::Bool(b) => i64::from(*b),
            Value::Float(f) => *f as i64,
            Value::Double(d) => *d as i64,
            Value::Str(s) => parse_c_i64(s),
            _ => 0,
        }
    }

    pub fn as_f32(&self) -> f32 {
        match self {
            Value::Float(v) => *v,
            Value::Double(v) => *v as f32,
            Value::Int(v) => *v as f32,
            Value::Int64(v) => *v as f32,
            Value::Byte(v) => f32::from(*v),
            Value::Bool(b) => if *b { 1.0 } else { 0.0 },
            Value::Str(s) => parse_c_f32(s),
            _ => 0.0,
        }
    }

    pub fn as_f64(&self) -> f64 {
        match self {
            Value::Double(v) => *v,
            Value::Float(v) => f64::from(*v),
            Value::Int(v) => f64::from(*v),
            Value::Int64(v) => *v as f64,
            Value::Byte(v) => f64::from(*v),
            Value::Bool(b) => if *b { 1.0 } else { 0.0 },
            Value::Str(s) => parse_c_f64(s),
            _ => 0.0,
        }
    }

    pub fn as_str_value(&self) -> String {
        match self {
            Value::None => String::new(),
            Value::Str(s) => s.clone(),
            Value::Name(n) => n.clone(),
            Value::Text(t) => t.source.clone(),
            Value::Bool(b) => if *b { "true".into() } else { "false".into() },
            Value::Byte(b) => b.to_string(),
            Value::Int(i) => i.to_string(),
            Value::Int64(i) => i.to_string(),
            Value::Float(f) => format!("{f}"),
            Value::Double(d) => format!("{d}"),
            Value::Vector(v) => format!("X={:.3} Y={:.3} Z={:.3}", v.x, v.y, v.z),
            Value::Rotator(r) => format!("P={:.6} Y={:.6} R={:.6}", r.pitch, r.yaw, r.roll),
            Value::Quat(q) => format!("X={:.6} Y={:.6} Z={:.6} W={:.6}", q.x, q.y, q.z, q.w),
            Value::Transform(t) => format!(
                "Translation: ({:.3},{:.3},{:.3}) Rotation: ({:.6},{:.6},{:.6},{:.6}) Scale: ({:.3},{:.3},{:.3})",
                t.translation.x, t.translation.y, t.translation.z,
                t.rotation.x, t.rotation.y, t.rotation.z, t.rotation.w,
                t.scale3d.x, t.scale3d.y, t.scale3d.z
            ),
            Value::Object(Some(id)) | Value::WeakObject(Some(id)) => format!("Object({})", id.0),
            Value::Object(None) | Value::WeakObject(None) => "None".into(),
            Value::Class(Some(c)) => c.clone(),
            Value::Class(None) => "None".into(),
            Value::Interface { object: Some(id), .. } => format!("Interface({})", id.0),
            Value::Interface { object: None, .. } => "None".into(),
            Value::Delegate(d) => format!("{:?}::{}", d.object, d.function),
            Value::MulticastDelegate(list) => format!("Multicast({})", list.len()),
            Value::Struct { type_name, .. } => format!("Struct({type_name})"),
            Value::Array(items) => format!("Array({})", items.len()),
            Value::Map(items) => format!("Map({})", items.len()),
            Value::Set(items) => format!("Set({})", items.len()),
        }
    }

    pub fn as_object(&self) -> Option<ObjectId> {
        match self {
            Value::Object(o) | Value::WeakObject(o) => *o,
            Value::Interface { object, .. } => *object,
            _ => None,
        }
    }

    pub fn as_vector(&self) -> Vec3 {
        match self {
            Value::Vector(v) => *v,
            Value::Struct { fields, .. } => Vec3::new(
                struct_field_ci(fields, "X").map_or(0.0, Value::as_f32),
                struct_field_ci(fields, "Y").map_or(0.0, Value::as_f32),
                struct_field_ci(fields, "Z").map_or(0.0, Value::as_f32),
            ),
            _ => Vec3::ZERO,
        }
    }

    pub fn as_rotator(&self) -> Rotator {
        match self {
            Value::Rotator(r) => *r,
            Value::Struct { fields, .. } => Rotator::new(
                struct_field_ci(fields, "Pitch").map_or(0.0, Value::as_f32),
                struct_field_ci(fields, "Yaw").map_or(0.0, Value::as_f32),
                struct_field_ci(fields, "Roll").map_or(0.0, Value::as_f32),
            ),
            _ => Rotator::ZERO,
        }
    }

    pub fn as_quat(&self) -> Quat {
        match self {
            Value::Quat(q) => *q,
            Value::Struct { fields, .. } => Quat::new(
                struct_field_ci(fields, "X").map_or(0.0, Value::as_f32),
                struct_field_ci(fields, "Y").map_or(0.0, Value::as_f32),
                struct_field_ci(fields, "Z").map_or(0.0, Value::as_f32),
                struct_field_ci(fields, "W").map_or(1.0, Value::as_f32),
            ),
            _ => Quat::IDENTITY,
        }
    }

    pub fn as_transform(&self) -> Transform {
        match self {
            Value::Transform(t) => *t,
            Value::Struct { fields, .. } => Transform {
                rotation: struct_field_ci(fields, "Rotation").map_or(Quat::IDENTITY, Value::as_quat),
                translation: struct_field_ci(fields, "Translation").map_or(Vec3::ZERO, Value::as_vector),
                scale3d: struct_field_ci(fields, "Scale3D").map_or(Vec3::ONE, Value::as_vector),
            },
            _ => Transform::IDENTITY,
        }
    }

    /// Reads a named member from any built-in or dynamic struct value (case-insensitive, matching UE4 `FName`).
    pub fn get_struct_field(&self, field: &str) -> Value {
        match self {
            Value::Vector(v) => {
                if field.eq_ignore_ascii_case("X") {
                    Value::Float(v.x)
                } else if field.eq_ignore_ascii_case("Y") {
                    Value::Float(v.y)
                } else if field.eq_ignore_ascii_case("Z") {
                    Value::Float(v.z)
                } else {
                    Value::None
                }
            }
            Value::Rotator(r) => {
                if field.eq_ignore_ascii_case("Pitch") {
                    Value::Float(r.pitch)
                } else if field.eq_ignore_ascii_case("Yaw") {
                    Value::Float(r.yaw)
                } else if field.eq_ignore_ascii_case("Roll") {
                    Value::Float(r.roll)
                } else {
                    Value::None
                }
            }
            Value::Quat(q) => {
                if field.eq_ignore_ascii_case("X") {
                    Value::Float(q.x)
                } else if field.eq_ignore_ascii_case("Y") {
                    Value::Float(q.y)
                } else if field.eq_ignore_ascii_case("Z") {
                    Value::Float(q.z)
                } else if field.eq_ignore_ascii_case("W") {
                    Value::Float(q.w)
                } else {
                    Value::None
                }
            }
            Value::Transform(t) => {
                if field.eq_ignore_ascii_case("Rotation") {
                    Value::Quat(t.rotation)
                } else if field.eq_ignore_ascii_case("Translation") {
                    Value::Vector(t.translation)
                } else if field.eq_ignore_ascii_case("Scale3D") {
                    Value::Vector(t.scale3d)
                } else {
                    Value::None
                }
            }
            Value::Struct { fields, .. } => struct_field_ci(fields, field).cloned().unwrap_or(Value::None),
            _ => Value::None,
        }
    }

    /// Mutates a named member on a built-in or dynamic struct value in place.
    pub fn set_struct_field(&mut self, field: &str, val: Value) {
        match self {
            Value::Vector(v) => {
                if field.eq_ignore_ascii_case("X") {
                    v.x = val.as_f32();
                } else if field.eq_ignore_ascii_case("Y") {
                    v.y = val.as_f32();
                } else if field.eq_ignore_ascii_case("Z") {
                    v.z = val.as_f32();
                }
            }
            Value::Rotator(r) => {
                if field.eq_ignore_ascii_case("Pitch") {
                    r.pitch = val.as_f32();
                } else if field.eq_ignore_ascii_case("Yaw") {
                    r.yaw = val.as_f32();
                } else if field.eq_ignore_ascii_case("Roll") {
                    r.roll = val.as_f32();
                }
            }
            Value::Quat(q) => {
                if field.eq_ignore_ascii_case("X") {
                    q.x = val.as_f32();
                } else if field.eq_ignore_ascii_case("Y") {
                    q.y = val.as_f32();
                } else if field.eq_ignore_ascii_case("Z") {
                    q.z = val.as_f32();
                } else if field.eq_ignore_ascii_case("W") {
                    q.w = val.as_f32();
                }
            }
            Value::Transform(t) => {
                if field.eq_ignore_ascii_case("Rotation") {
                    t.rotation = val.as_quat();
                } else if field.eq_ignore_ascii_case("Translation") {
                    t.translation = val.as_vector();
                } else if field.eq_ignore_ascii_case("Scale3D") {
                    t.scale3d = val.as_vector();
                }
            }
            Value::Struct { fields, .. } => {
                if let Some(existing_key) = fields.keys().find(|k| k.eq_ignore_ascii_case(field)).cloned() {
                    fields.insert(existing_key, val);
                } else {
                    fields.insert(field.to_string(), val);
                }
            }
            Value::None => {
                let mut fields = BTreeMap::new();
                fields.insert(field.to_string(), val);
                *self = Value::Struct { type_name: String::new(), fields };
            }
            _ => {}
        }
    }

    /// UE4-style equality comparison (`FName`s compare case-insensitively).
    pub fn ue_eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Value::Name(a), Value::Name(b)) => a.eq_ignore_ascii_case(b),
            (Value::Bool(a), Value::Bool(b)) => a == b,
            (Value::Byte(a), Value::Byte(b)) => a == b,
            (Value::Int(a), Value::Int(b)) => a == b,
            (Value::Int64(a), Value::Int64(b)) => a == b,
            (Value::Float(a), Value::Float(b)) => a == b,
            (Value::Double(a), Value::Double(b)) => a == b,
            (Value::Str(a), Value::Str(b)) => a == b,
            (Value::Text(a), Value::Text(b)) => a.source == b.source,
            (Value::Object(a), Value::Object(b))
            | (Value::WeakObject(a), Value::WeakObject(b))
            | (Value::Object(a), Value::WeakObject(b))
            | (Value::WeakObject(a), Value::Object(b)) => a == b,
            (Value::Class(a), Value::Class(b)) => match (a, b) {
                (Some(x), Some(y)) => x.eq_ignore_ascii_case(y),
                (None, None) => true,
                _ => false,
            },
            _ => self == other,
        }
    }

    /// Converts a decoded `ark-package` property value into a VM runtime [`Value`].
    pub fn from_package_prop(pkg: &Package, tag: Tag, v: &props::Value) -> Value {
        match (v, tag) {
            (props::Value::Bool, Tag::Bool(b)) => Value::Bool(b != 0),
            (props::Value::Bool, _) => Value::Bool(false),
            (props::Value::BoolItem(b), _) => Value::Bool(*b != 0),
            (props::Value::Byte(b), _) => Value::Byte(*b),
            (props::Value::Enum(n), _) | (props::Value::Name(n), _) => Value::Name(pkg.name(*n)),
            (props::Value::I8(x), _) => Value::Int(i32::from(*x)),
            (props::Value::I16(x), _) => Value::Int(i32::from(*x)),
            (props::Value::I32(x), _) => Value::Int(*x),
            (props::Value::I64(x), _) => Value::Int64(*x),
            (props::Value::U16(x), _) => Value::Int(i32::from(*x)),
            (props::Value::U32(x), _) => Value::Int(*x as i32),
            (props::Value::U64(x), _) => Value::Int64(*x as i64),
            (props::Value::F32(bits), _) => Value::Float(f32::from_bits(*bits)),
            (props::Value::F64(bits), _) => Value::Double(f64::from_bits(*bits)),
            (props::Value::Str(s), _) | (props::Value::Asset(s), _) => Value::Str(s.to_string_lossy()),
            (props::Value::Object(idx), _) => {
                if *idx == 0 {
                    Value::Object(None)
                } else {
                    // Store package index symbolically until host resolves it; class refs keep name.
                    let name = resolve_pkg_index_name(pkg, *idx);
                    if name.ends_with("_C") || name.starts_with("Class") {
                        Value::Class(Some(name))
                    } else {
                        Value::Object(None)
                    }
                }
            }
            (props::Value::Lazy(_), _) => Value::Object(None),
            (props::Value::Delegate(_, func), _) => Value::Delegate(DelegateRef { object: None, function: pkg.name(*func) }),
            (props::Value::Multicast(list), _) => Value::MulticastDelegate(
                list.iter().map(|(_, func)| DelegateRef { object: None, function: pkg.name(*func) }).collect(),
            ),
            (props::Value::Struct(p), Tag::Struct(st_name)) => {
                let mut fields = BTreeMap::new();
                for prop in &p.props {
                    fields.insert(pkg.name(prop.name), Value::from_package_prop(pkg, prop.tag, &prop.value));
                }
                Value::Struct { type_name: pkg.name(st_name), fields }
            }
            (props::Value::Struct(p), _) => {
                let mut fields = BTreeMap::new();
                for prop in &p.props {
                    fields.insert(pkg.name(prop.name), Value::from_package_prop(pkg, prop.tag, &prop.value));
                }
                Value::Struct { type_name: String::new(), fields }
            }
            (props::Value::Binary(bytes), Tag::Struct(st_name)) => {
                let sname = pkg.name(st_name);
                if sname.eq_ignore_ascii_case("Vector") && bytes.len() == 12 {
                    Value::Vector(Vec3::new(f32_le(&bytes[0..4]), f32_le(&bytes[4..8]), f32_le(&bytes[8..12])))
                } else if sname.eq_ignore_ascii_case("Rotator") && bytes.len() == 12 {
                    Value::Rotator(Rotator::new(f32_le(&bytes[0..4]), f32_le(&bytes[4..8]), f32_le(&bytes[8..12])))
                } else if sname.eq_ignore_ascii_case("Quat") && bytes.len() == 16 {
                    Value::Quat(Quat::new(f32_le(&bytes[0..4]), f32_le(&bytes[4..8]), f32_le(&bytes[8..12]), f32_le(&bytes[12..16])))
                } else if sname.eq_ignore_ascii_case("Vector2D") && bytes.len() == 8 {
                    let mut fields = BTreeMap::new();
                    fields.insert("X".into(), Value::Float(f32_le(&bytes[0..4])));
                    fields.insert("Y".into(), Value::Float(f32_le(&bytes[4..8])));
                    Value::Struct { type_name: "Vector2D".into(), fields }
                } else if sname.eq_ignore_ascii_case("LinearColor") && bytes.len() == 16 {
                    let mut fields = BTreeMap::new();
                    fields.insert("R".into(), Value::Float(f32_le(&bytes[0..4])));
                    fields.insert("G".into(), Value::Float(f32_le(&bytes[4..8])));
                    fields.insert("B".into(), Value::Float(f32_le(&bytes[8..12])));
                    fields.insert("A".into(), Value::Float(f32_le(&bytes[12..16])));
                    Value::Struct { type_name: "LinearColor".into(), fields }
                } else {
                    Value::Struct { type_name: sname, fields: BTreeMap::new() }
                }
            }
            (props::Value::Binary(_), _) | (props::Value::Raw(_), _) => Value::None,
            (props::Value::Array(items), _) => {
                Value::Array(items.iter().map(|i| Value::from_package_prop(pkg, Tag::None, i)).collect())
            }
        }
    }
}

/// Parses the leading base-10 signed integer prefix like C `_wtoi` / `FCString::Atoi`
/// (`UKismetStringLibrary::execConv_StringToInt @ 0x1429d48c0`).
pub fn parse_c_i32(s: &str) -> i32 {
    let trimmed = s.trim_start();
    let bytes = trimmed.as_bytes();
    if bytes.is_empty() {
        return 0;
    }
    let mut i = 0;
    let neg = if bytes[i] == b'-' {
        i += 1;
        true
    } else {
        if bytes[i] == b'+' {
            i += 1;
        }
        false
    };
    let start = i;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    if i == start {
        return 0;
    }
    let mut acc: i64 = 0;
    for &b in &bytes[start..i] {
        acc = acc.saturating_mul(10).saturating_add(i64::from(b - b'0'));
    }
    let signed = if neg { -acc } else { acc };
    signed.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32
}

/// Parses the leading base-10 signed 64-bit integer prefix like C `_wtoi64` / `FCString::Atoi64`.
pub fn parse_c_i64(s: &str) -> i64 {
    let trimmed = s.trim_start();
    let bytes = trimmed.as_bytes();
    if bytes.is_empty() {
        return 0;
    }
    let mut i = 0;
    let neg = if bytes[i] == b'-' {
        i += 1;
        true
    } else {
        if bytes[i] == b'+' {
            i += 1;
        }
        false
    };
    let start = i;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    if i == start {
        return 0;
    }
    let mut acc: u64 = 0;
    for &b in &bytes[start..i] {
        acc = acc.saturating_mul(10).saturating_add(u64::from(b - b'0'));
    }
    if neg {
        if acc > (i64::MAX as u64) { i64::MIN } else { -(acc as i64) }
    } else {
        acc.min(i64::MAX as u64) as i64
    }
}

/// Parses the leading decimal floating-point prefix like C `_wtof` / `FCString::Atod`
/// (`UKismetStringLibrary::execConv_StringToFloat @ 0x1429d49d0`).
pub fn parse_c_f64(s: &str) -> f64 {
    let trimmed = s.trim_start();
    let bytes = trimmed.as_bytes();
    if bytes.is_empty() {
        return 0.0;
    }
    let mut i = 0;
    if bytes[i] == b'+' || bytes[i] == b'-' {
        i += 1;
    }
    let mut has_digits = false;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        has_digits = true;
        i += 1;
    }
    if i < bytes.len() && bytes[i] == b'.' {
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            has_digits = true;
            i += 1;
        }
    }
    if !has_digits {
        return 0.0;
    }
    let mantissa_end = i;
    if i < bytes.len() && (bytes[i] == b'e' || bytes[i] == b'E') {
        let mut exp_i = i + 1;
        if exp_i < bytes.len() && (bytes[exp_i] == b'+' || bytes[exp_i] == b'-') {
            exp_i += 1;
        }
        let exp_digits_start = exp_i;
        while exp_i < bytes.len() && bytes[exp_i].is_ascii_digit() {
            exp_i += 1;
        }
        if exp_i > exp_digits_start {
            i = exp_i;
        } else {
            i = mantissa_end;
        }
    }
    trimmed[..i].parse::<f64>().unwrap_or(0.0)
}

/// Parses the leading floating-point prefix as `f32`, matching `UKismetStringLibrary::Conv_StringToFloat`.
pub fn parse_c_f32(s: &str) -> f32 {
    parse_c_f64(s) as f32
}

fn f32_le(b: &[u8]) -> f32 {
    f32::from_le_bytes(b.try_into().expect("4 bytes"))
}

fn resolve_pkg_index_name(pkg: &Package, idx: i32) -> String {
    if idx < 0 {
        pkg.imports.get((-idx - 1) as usize).map(|x| pkg.name(x.object_name)).unwrap_or_default()
    } else if idx > 0 {
        pkg.exports.get((idx - 1) as usize).map(|x| pkg.name(x.object_name)).unwrap_or_default()
    } else {
        String::new()
    }
}

fn struct_field_ci<'a>(fields: &'a BTreeMap<String, Value>, name: &str) -> Option<&'a Value> {
    fields.get(name).or_else(|| fields.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v))
}

impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.as_str_value())
    }
}

//! UE 4.5 `UBlackboardData` asset loader and runtime `Blackboard` key-value store with
//! change-tracking revisions for Behavior Tree observer aborts.

use std::collections::HashMap;

use ark_package::{
    Package, PackageIndex,
    props::{Props, Value},
};

use crate::math::Vec3;

/// Strongly-typed UE 4.5 Blackboard key types (`UBlackboardKeyType_*`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BlackboardKeyType {
    Bool,
    Int,
    Float,
    String,
    Name,
    Enum(String),
    Vector,
    Rotator,
    Object(String),
    Class(String),
}

/// One entry in a `UBlackboardData::Keys` array (`FBlackboardEntry`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlackboardKeyDef {
    pub name: String,
    pub key_type: BlackboardKeyType,
}

/// Decoded `UBlackboardData` asset schema (e.g. `Dino_BB.uasset` with its 22 keys).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BlackboardSchema {
    pub name: String,
    pub parent_name: Option<String>,
    pub keys: Vec<BlackboardKeyDef>,
}

impl BlackboardSchema {
    /// Loads a `BlackboardData` export directly from a cooked `.uasset` package via `ark-package`.
    pub fn from_package(pkg: &Package, file_bytes: &[u8]) -> Result<Self, String> {
        let exp = pkg
            .exports
            .iter()
            .find(|e| pkg.class_of(e).eq_ignore_ascii_case("BlackboardData"))
            .ok_or("no BlackboardData export found in package")?;
        let data = pkg.export_data(file_bytes, exp)?;
        let body = pkg.read_body(data, exp.class, exp.object_flags)?;
        let Some(props) = body.props else {
            return Err("BlackboardData export has no properties".into());
        };

        let mut schema = Self {
            name: pkg.name(exp.object_name),
            parent_name: None,
            keys: Vec::new(),
        };

        for p in &props.props {
            let pname = pkg.name(p.name);
            match (pname.as_str(), &p.value) {
                ("Parent", Value::Object(idx)) if *idx != 0 => {
                    schema.parent_name = Some(resolve_object_name(pkg, *idx));
                }
                ("Keys", Value::Array(items)) => {
                    for item in items {
                        if let Value::Struct(entry_props) = item
                            && let Some(def) = decode_bb_entry(pkg, file_bytes, entry_props)
                        {
                            schema.keys.push(def);
                        }
                    }
                }
                _ => {}
            }
        }
        Ok(schema)
    }

    /// Standard ARK `Dino_BB` schema matching `/Game/PrimalEarth/CoreAI/Dino_BB.uasset`.
    pub fn ark_dino_default() -> Self {
        let k = |name: &str, key_type: BlackboardKeyType| BlackboardKeyDef {
            name: name.to_string(),
            key_type,
        };
        Self {
            name: "Dino_BB".to_string(),
            parent_name: None,
            keys: vec![
                k("SelfActor", BlackboardKeyType::Object("Actor".into())),
                k("Target", BlackboardKeyType::Object("Actor".into())),
                k("NavigationTargetActor", BlackboardKeyType::Object("Actor".into())),
                k("NavigationTargetPoint", BlackboardKeyType::Vector),
                k("Last Closest Point To Attacker", BlackboardKeyType::Vector),
                k("WithinAttackRange", BlackboardKeyType::Bool),
                k("IsAttacking", BlackboardKeyType::Bool),
                k("ShouldFlee", BlackboardKeyType::Bool),
                k("IsFleeing", BlackboardKeyType::Bool),
                k("IsFlying", BlackboardKeyType::Bool),
                k("ShouldLand", BlackboardKeyType::Bool),
                k("FlyTowardsTamer", BlackboardKeyType::Bool),
                k("MoveAroundBlockade", BlackboardKeyType::Bool),
                k("UseMissionTree", BlackboardKeyType::Bool),
                k("Use Anternate Move Point", BlackboardKeyType::Bool),
                k("BestAttackIndex", BlackboardKeyType::Int),
                k("AttackDestinationOffsetKey", BlackboardKeyType::Float),
                k("AttackIntervalKey", BlackboardKeyType::Float),
                k("AttackRotationRangeKey", BlackboardKeyType::Float),
                k("FleeCoolDownTime", BlackboardKeyType::Float),
                k("FleeTimeLimit", BlackboardKeyType::Float),
                k("FollowStoppingDistance", BlackboardKeyType::Float),
            ],
        }
    }
}

fn decode_bb_entry(pkg: &Package, file_bytes: &[u8], props: &Props) -> Option<BlackboardKeyDef> {
    let mut name = None;
    let mut key_type_idx = 0i32;
    for p in &props.props {
        let pname = pkg.name(p.name);
        match (pname.as_str(), &p.value) {
            ("EntryName", Value::Name(n)) => name = Some(pkg.name(*n)),
            ("KeyType", Value::Object(idx)) => key_type_idx = *idx,
            _ => {}
        }
    }
    let name = name?;
    let key_type = decode_key_type_export(pkg, file_bytes, key_type_idx);
    Some(BlackboardKeyDef { name, key_type })
}

fn decode_key_type_export(pkg: &Package, file_bytes: &[u8], idx: PackageIndex) -> BlackboardKeyType {
    if idx <= 0 {
        return BlackboardKeyType::Object("Object".into());
    }
    let Some(exp) = pkg.exports.get((idx - 1) as usize) else {
        return BlackboardKeyType::Object("Object".into());
    };
    let cls = pkg.class_of(exp);
    match cls.as_str() {
        "BlackboardKeyType_Bool" => BlackboardKeyType::Bool,
        "BlackboardKeyType_Int" => BlackboardKeyType::Int,
        "BlackboardKeyType_Float" => BlackboardKeyType::Float,
        "BlackboardKeyType_String" => BlackboardKeyType::String,
        "BlackboardKeyType_Name" => BlackboardKeyType::Name,
        "BlackboardKeyType_Vector" => BlackboardKeyType::Vector,
        "BlackboardKeyType_Rotator" => BlackboardKeyType::Rotator,
        "BlackboardKeyType_Enum" | "BlackboardKeyType_NativeEnum" => {
            let mut enum_name = String::new();
            if let Ok(data) = pkg.export_data(file_bytes, exp)
                && let Ok(body) = pkg.read_body(data, exp.class, exp.object_flags)
                && let Some(props) = body.props
            {
                for p in &props.props {
                    if pkg.name(p.name) == "EnumName"
                        && let Value::Str(s) = &p.value
                    {
                        enum_name = s.to_string_lossy();
                    }
                }
            }
            BlackboardKeyType::Enum(enum_name)
        }
        "BlackboardKeyType_Class" => BlackboardKeyType::Class(read_base_class(pkg, file_bytes, exp)),
        _ => BlackboardKeyType::Object(read_base_class(pkg, file_bytes, exp)),
    }
}

fn read_base_class(pkg: &Package, file_bytes: &[u8], exp: &ark_package::Export) -> String {
    if let Ok(data) = pkg.export_data(file_bytes, exp)
        && let Ok(body) = pkg.read_body(data, exp.class, exp.object_flags)
        && let Some(props) = body.props
    {
        for p in &props.props {
            if pkg.name(p.name) == "BaseClass"
                && let Value::Object(idx) = p.value
            {
                return resolve_object_name(pkg, idx);
            }
        }
    }
    "Object".to_string()
}

pub(crate) fn resolve_object_name(pkg: &Package, idx: PackageIndex) -> String {
    match idx {
        0 => "None".to_string(),
        i if i < 0 => pkg
            .imports
            .get((-i - 1) as usize)
            .map(|imp| pkg.name(imp.object_name))
            .unwrap_or_else(|| format!("<import {i}>")),
        i => pkg
            .exports
            .get((i - 1) as usize)
            .map(|exp| pkg.name(exp.object_name))
            .unwrap_or_else(|| format!("<export {i}>")),
    }
}

/// Runtime value stored in a [`Blackboard`].
#[derive(Clone, Debug, PartialEq)]
pub enum BlackboardValue {
    Bool(bool),
    Int(i32),
    Float(f32),
    String(String),
    Name(String),
    Enum(u8),
    Vector(Vec3),
    Rotator([f32; 3]),
    /// Object / Actor handle (`0` means unset/null).
    Object(u64),
    Class(String),
}

impl BlackboardValue {
    /// UE 4.5 `IsSet` semantics: a Bool is set iff `true`; Object is set iff `!= 0`;
    /// Vector is set iff finite; String/Name/Class is set iff non-empty; numeric values are set.
    pub fn is_set(&self) -> bool {
        match self {
            BlackboardValue::Bool(b) => *b,
            BlackboardValue::Object(id) => *id != 0,
            BlackboardValue::String(s) | BlackboardValue::Name(s) | BlackboardValue::Class(s) => !s.is_empty(),
            BlackboardValue::Vector(v) => v.x.is_finite() && v.y.is_finite() && v.z.is_finite(),
            BlackboardValue::Rotator(r) => r.iter().all(|c| c.is_finite()),
            BlackboardValue::Int(_) | BlackboardValue::Float(_) | BlackboardValue::Enum(_) => true,
        }
    }
}

/// Runtime Blackboard component (`UBlackboardComponent`) with per-key change revisions so
/// `BTDecorator_Blackboard` observers can trigger exact `Self` / `LowerPriority` / `Both` aborts.
#[derive(Clone, Debug, Default)]
pub struct Blackboard {
    values: HashMap<String, BlackboardValue>,
    key_revisions: HashMap<String, u64>,
    revision: u64,
}

impl Blackboard {
    pub fn new() -> Self {
        Self::default()
    }

    /// Monotonically increasing write counter (increments whenever any key changes value).
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Last revision at which `key` was written or cleared (`0` if never modified).
    pub fn key_revision(&self, key: &str) -> u64 {
        self.key_revisions.get(key).copied().unwrap_or(0)
    }

    pub fn get(&self, key: &str) -> Option<&BlackboardValue> {
        self.values.get(key)
    }

    pub fn is_set(&self, key: &str) -> bool {
        self.values.get(key).is_some_and(BlackboardValue::is_set)
    }

    pub fn set(&mut self, key: impl Into<String>, value: BlackboardValue) -> bool {
        let key = key.into();
        if self.values.get(&key) == Some(&value) {
            return false;
        }
        self.revision += 1;
        self.key_revisions.insert(key.clone(), self.revision);
        self.values.insert(key, value);
        true
    }

    pub fn clear(&mut self, key: &str) -> bool {
        if self.values.remove(key).is_some() {
            self.revision += 1;
            self.key_revisions.insert(key.to_string(), self.revision);
            true
        } else {
            false
        }
    }

    pub fn set_bool(&mut self, key: impl Into<String>, v: bool) -> bool {
        self.set(key, BlackboardValue::Bool(v))
    }

    pub fn get_bool(&self, key: &str) -> bool {
        matches!(self.values.get(key), Some(BlackboardValue::Bool(true)))
    }

    pub fn set_int(&mut self, key: impl Into<String>, v: i32) -> bool {
        self.set(key, BlackboardValue::Int(v))
    }

    pub fn get_int(&self, key: &str) -> Option<i32> {
        match self.values.get(key) {
            Some(BlackboardValue::Int(v)) => Some(*v),
            _ => None,
        }
    }

    pub fn set_float(&mut self, key: impl Into<String>, v: f32) -> bool {
        self.set(key, BlackboardValue::Float(v))
    }

    pub fn get_float(&self, key: &str) -> Option<f32> {
        match self.values.get(key) {
            Some(BlackboardValue::Float(v)) => Some(*v),
            _ => None,
        }
    }

    pub fn set_vector(&mut self, key: impl Into<String>, v: Vec3) -> bool {
        self.set(key, BlackboardValue::Vector(v))
    }

    pub fn get_vector(&self, key: &str) -> Option<Vec3> {
        match self.values.get(key) {
            Some(BlackboardValue::Vector(v)) => Some(*v),
            _ => None,
        }
    }

    pub fn set_object(&mut self, key: impl Into<String>, id: u64) -> bool {
        if id == 0 {
            self.clear(&key.into())
        } else {
            self.set(key, BlackboardValue::Object(id))
        }
    }

    pub fn get_object(&self, key: &str) -> Option<u64> {
        match self.values.get(key) {
            Some(BlackboardValue::Object(id)) if *id != 0 => Some(*id),
            _ => None,
        }
    }

    pub fn set_string(&mut self, key: impl Into<String>, s: impl Into<String>) -> bool {
        self.set(key, BlackboardValue::String(s.into()))
    }

    pub fn get_string(&self, key: &str) -> Option<&str> {
        match self.values.get(key) {
            Some(BlackboardValue::String(s)) | Some(BlackboardValue::Name(s)) => Some(s.as_str()),
            _ => None,
        }
    }
}

//! Execution frame (`FFrame`) and writable lvalue paths (`MostRecentPropertyAddress`).

use crate::host::{VmError, VmHost};
use crate::value::{ObjectId, Value};
use std::collections::{BTreeMap, HashMap};

/// Addressable storage location produced by variable, struct-member, and array-ref expressions
/// (equivalent to UE 4.5's `FFrame::MostRecentPropertyAddress` + `MostRecentProperty`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LValue {
    /// Local variable or parameter in a specific call frame (`frame_depth` = index in call stack).
    Local { frame_depth: usize, name: String },
    /// Instance property on a `UObject`.
    Instance { object: ObjectId, prop: String },
    /// Named field inside another lvalue (supports arbitrarily nested `a.b.c = x`).
    StructField { base: Box<LValue>, field: String },
    /// Element inside an array lvalue (supports `arr[i] = x` and `arr[i].field = x`).
    ArrayElem { base: Box<LValue>, index: usize },
}

/// Active UE 4.5 `FFrame` on the VM call stack.
#[derive(Clone, Debug)]
pub struct Frame {
    pub func_name: String,
    pub object: ObjectId,
    pub locals: BTreeMap<String, Value>,
    /// Maps an out/ref parameter name (lowercased) to the caller's target [`LValue`].
    pub out_parms: HashMap<String, LValue>,
    /// Execution flow stack for `EX_PushExecutionFlow` / `EX_PopExecutionFlow` / `EX_PopExecutionFlowIfNot`.
    pub flow_stack: Vec<u32>,
    /// Index of the next top-level statement to execute.
    pub pc: usize,
    /// Last evaluated addressable location (UE 4.5 `MostRecentPropertyAddress`).
    pub most_recent_lvalue: Option<LValue>,
}

impl Frame {
    pub fn new(func_name: impl Into<String>, object: ObjectId) -> Self {
        Self {
            func_name: func_name.into(),
            object,
            locals: BTreeMap::new(),
            out_parms: HashMap::new(),
            flow_stack: Vec::new(),
            pc: 0,
            most_recent_lvalue: None,
        }
    }

    pub fn get_local(&self, name: &str) -> Option<&Value> {
        self.locals.get(name).or_else(|| self.locals.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v))
    }

    pub fn set_local(&mut self, name: &str, value: Value) {
        if let Some(existing) = self.locals.keys().find(|k| k.eq_ignore_ascii_case(name)).cloned() {
            self.locals.insert(existing, value);
        } else {
            self.locals.insert(name.to_string(), value);
        }
    }

    pub fn get_out_lvalue(&self, name: &str) -> Option<&LValue> {
        self.out_parms.get(&name.to_ascii_lowercase())
    }
}

/// Reads the current value at `lval` from either the call stack (`frames`) or `host`.
pub fn read_lvalue<H: VmHost + ?Sized>(frames: &[Frame], host: &H, lval: &LValue) -> Result<Value, VmError> {
    match lval {
        LValue::Local { frame_depth, name } => {
            Ok(frames.get(*frame_depth).and_then(|f| f.get_local(name)).cloned().unwrap_or(Value::None))
        }
        LValue::Instance { object, prop } => host.get_property(*object, prop),
        LValue::StructField { base, field } => {
            let parent = read_lvalue(frames, host, base)?;
            Ok(parent.get_struct_field(field))
        }
        LValue::ArrayElem { base, index } => {
            let arr = read_lvalue(frames, host, base)?;
            match arr {
                Value::Array(items) => Ok(items.get(*index).cloned().unwrap_or(Value::None)),
                _ => Ok(Value::None),
            }
        }
    }
}

/// Writes `value` into `lval`, updating either a frame local, an object property, a nested struct
/// member, or an array element in place.
pub fn write_lvalue<H: VmHost + ?Sized>(frames: &mut [Frame], host: &mut H, lval: &LValue, value: Value) -> Result<(), VmError> {
    match lval {
        LValue::Local { frame_depth, name } => {
            if let Some(f) = frames.get_mut(*frame_depth) {
                f.set_local(name, value);
            }
            Ok(())
        }
        LValue::Instance { object, prop } => host.set_property(*object, prop, value),
        LValue::StructField { base, field } => {
            let mut parent = read_lvalue(frames, host, base)?;
            parent.set_struct_field(field, value);
            write_lvalue(frames, host, base, parent)
        }
        LValue::ArrayElem { base, index } => {
            let mut arr = read_lvalue(frames, host, base)?;
            if let Value::Array(ref mut items) = arr {
                if *index >= items.len() {
                    items.resize(*index + 1, Value::None);
                }
                items[*index] = value;
            }
            write_lvalue(frames, host, base, arr)
        }
    }
}

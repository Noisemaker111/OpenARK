//! Host abstraction (`VmHost`) so `ark-world` (Module 4) and native C++ ports plug into
//! `ark-bpvm` with zero coupling, plus a standalone in-memory [`MemoryHost`] for offline testing
//! and running real cooked Blueprint packages.

use crate::natives;
use crate::program::CompiledFunction;
use crate::value::{ObjectId, Value};
use std::collections::{BTreeMap, HashMap};
use std::rc::Rc;

/// Errors raised during Blueprint VM execution.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VmError {
    UnsupportedOpcode(u8),
    UnsupportedCast(u8),
    InvalidJumpTarget { offset: u32, func: String },
    EmptyFlowStack { func: String },
    StepLimitExceeded { limit: u64, func: String },
    CallDepthExceeded { limit: usize, func: String },
    FunctionNotFound { target: Option<ObjectId>, name: String },
    ObjectNotFound(ObjectId),
    InvalidOperand { opcode: &'static str, detail: String },
    NativeCallFailed { name: String, detail: String },
    AssertionFailed { line: u16, debug_mode: u8, func: String },
}

impl std::fmt::Display for VmError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnsupportedOpcode(op) => write!(f, "unsupported bytecode opcode 0x{op:02x}"),
            Self::UnsupportedCast(c) => write!(f, "unsupported primitive cast token 0x{c:02x}"),
            Self::InvalidJumpTarget { offset, func } => write!(f, "invalid jump target offset {offset} in {func}"),
            Self::EmptyFlowStack { func } => write!(f, "pop from empty execution flow stack in {func}"),
            Self::StepLimitExceeded { limit, func } => write!(f, "runaway loop guard: exceeded {limit} steps in {func}"),
            Self::CallDepthExceeded { limit, func } => write!(f, "call stack depth exceeded {limit} calling {func}"),
            Self::FunctionNotFound { target, name } => write!(f, "function {name:?} not found on {target:?}"),
            Self::ObjectNotFound(id) => write!(f, "object {id:?} not found"),
            Self::InvalidOperand { opcode, detail } => write!(f, "invalid operand for {opcode}: {detail}"),
            Self::NativeCallFailed { name, detail } => write!(f, "native call {name} failed: {detail}"),
            Self::AssertionFailed { line, debug_mode, func } => write!(f, "script assert failed in {func} at line {line} (debug={debug_mode})"),
        }
    }
}

impl std::error::Error for VmError {}

/// One field in a `UScriptStruct`, used by `EX_StructConst` to bind positional member expressions.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StructFieldDef {
    pub name: String,
    pub is_array: bool,
}

/// How a resolved function call dispatches.
#[derive(Clone)]
pub enum FunctionTarget {
    /// Cooked Blueprint bytecode function.
    Blueprint(Rc<CompiledFunction>),
    /// Native C++ / Rust thunk (invoked via [`VmHost::call_native`]).
    Native { class_hint: Option<String>, func_name: String },
}

/// Clean boundary between the Kismet bytecode VM and the host world / object model.
pub trait VmHost {
    fn get_property(&self, obj: ObjectId, prop: &str) -> Result<Value, VmError>;
    fn set_property(&mut self, obj: ObjectId, prop: &str, value: Value) -> Result<(), VmError>;

    /// Reads the Class Default Object (CDO) value of `prop` for `obj`'s class (`EX_DefaultVariable`).
    fn get_default_property(&self, obj: ObjectId, prop: &str) -> Result<Value, VmError> {
        self.get_property(obj, prop)
    }

    fn get_class_name(&self, obj: ObjectId) -> Option<String>;

    /// True when `obj` is an instance of `class_name` or any subclass of `class_name`.
    fn is_a(&self, obj: ObjectId, class_name: &str) -> bool {
        self.get_class_name(obj).is_some_and(|c| self.class_is_child_of(&c, class_name))
    }

    /// True when `class_name` equals or inherits from `parent_class` (case-insensitive).
    fn class_is_child_of(&self, class_name: &str, parent_class: &str) -> bool {
        class_name.eq_ignore_ascii_case(parent_class)
    }

    /// True when `obj`'s class implements `interface_name`.
    fn implements_interface(&self, _obj: ObjectId, _interface_name: &str) -> bool {
        false
    }

    /// Resolves a cooked object path or symbol name (`EX_ObjectConst`) to a runtime `ObjectId`.
    fn resolve_object(&mut self, _path: &str) -> Option<ObjectId> {
        None
    }

    /// Resolves a function call on `obj` (virtual or final).
    /// `class_hint` is the owning class name from the cooked `UFunction` reference when known.
    fn resolve_function(&self, obj: Option<ObjectId>, class_hint: Option<&str>, func_name: &str) -> Option<FunctionTarget>;

    /// Invokes a native thunk; `args` may be mutated in place for `out`/`ref` parameters.
    fn call_native(
        &mut self,
        target: Option<ObjectId>,
        class_hint: Option<&str>,
        func_name: &str,
        args: &mut [Value],
    ) -> Result<Option<Value>, VmError>;

    /// Struct field list in `PropertyLink` order (needed by `EX_StructConst`).
    fn get_struct_fields(&self, _struct_name: &str) -> Option<Vec<StructFieldDef>> {
        None
    }

    /// Resolves `EX_StringLocConst` / `EX_TextConst` localization lookup (defaults to `source`).
    fn lookup_localized_string(&self, _namespace: &str, _key: &str, source: &str) -> String {
        source.to_string()
    }

    /// Called when `EX_Assert` fails. Return `Err` to abort or `Ok(())` to log and continue.
    fn on_assert_failed(&mut self, line: u16, debug_mode: u8, func: &str) -> Result<(), VmError> {
        Err(VmError::AssertionFailed { line, debug_mode, func: func.to_string() })
    }

    /// Optional hook for `EX_Tracepoint` / `EX_WireTracepoint` / `EX_Breakpoint`.
    fn on_tracepoint(&mut self, _func: &str, _offset: u32, _opcode: u8) {}
}

/// Custom Rust native thunk signature registered on [`MemoryHost`].
pub type NativeThunk = fn(&mut MemoryHost, Option<ObjectId>, &mut [Value]) -> Result<Option<Value>, VmError>;

#[derive(Clone, Debug)]
pub struct ClassDef {
    pub name: String,
    pub super_class: Option<String>,
    pub interfaces: Vec<String>,
    pub defaults: BTreeMap<String, Value>,
    pub functions: HashMap<String, Rc<CompiledFunction>>,
}

#[derive(Clone, Debug)]
pub struct ObjectInstance {
    pub id: ObjectId,
    pub name: String,
    pub class_name: String,
    pub properties: BTreeMap<String, Value>,
}

/// Standalone in-memory UE 4.5 object store, class hierarchy, Blueprint registry, and Kismet native library host.
pub struct MemoryHost {
    next_id: u64,
    pub classes: HashMap<String, ClassDef>,
    pub objects: HashMap<ObjectId, ObjectInstance>,
    pub named_objects: HashMap<String, ObjectId>,
    pub structs: HashMap<String, Vec<StructFieldDef>>,
    pub custom_natives: HashMap<String, NativeThunk>,
    pub localized_strings: HashMap<(String, String), String>,
    pub print_log: Vec<String>,
    pub trace_log: Vec<(String, u32, u8)>,
    pub fail_on_assert: bool,
}

impl Default for MemoryHost {
    fn default() -> Self {
        Self::new()
    }
}

impl MemoryHost {
    pub fn new() -> Self {
        let mut host = Self {
            next_id: 1,
            classes: HashMap::new(),
            objects: HashMap::new(),
            named_objects: HashMap::new(),
            structs: HashMap::new(),
            custom_natives: HashMap::new(),
            localized_strings: HashMap::new(),
            print_log: Vec::new(),
            trace_log: Vec::new(),
            fail_on_assert: true,
        };
        host.register_builtin_structs();
        host
    }

    fn register_builtin_structs(&mut self) {
        let field = |name: &str| StructFieldDef { name: name.into(), is_array: false };
        self.register_struct("Vector", vec![field("X"), field("Y"), field("Z")]);
        self.register_struct("Vector2D", vec![field("X"), field("Y")]);
        self.register_struct("Rotator", vec![field("Pitch"), field("Yaw"), field("Roll")]);
        self.register_struct("Quat", vec![field("X"), field("Y"), field("Z"), field("W")]);
        self.register_struct("LinearColor", vec![field("R"), field("G"), field("B"), field("A")]);
        self.register_struct("Color", vec![field("B"), field("G"), field("R"), field("A")]);
        self.register_struct("Transform", vec![field("Rotation"), field("Translation"), field("Scale3D")]);
    }

    pub fn register_struct(&mut self, name: impl Into<String>, fields: Vec<StructFieldDef>) {
        self.structs.insert(name.into().to_ascii_lowercase(), fields);
    }

    pub fn register_class(&mut self, def: ClassDef) {
        self.classes.insert(def.name.to_ascii_lowercase(), def);
    }

    pub fn add_blueprint_function(&mut self, class_name: &str, func: CompiledFunction) {
        let key = class_name.to_ascii_lowercase();
        let entry = self.classes.entry(key).or_insert_with(|| ClassDef {
            name: class_name.to_string(),
            super_class: None,
            interfaces: Vec::new(),
            defaults: BTreeMap::new(),
            functions: HashMap::new(),
        });
        entry.functions.insert(func.name.to_ascii_lowercase(), Rc::new(func));
    }

    pub fn register_native(&mut self, name: &str, thunk: NativeThunk) {
        self.custom_natives.insert(name.to_ascii_lowercase(), thunk);
    }

    pub fn spawn_object(&mut self, name: impl Into<String>, class_name: impl Into<String>) -> ObjectId {
        let id = ObjectId(self.next_id);
        self.next_id += 1;
        let name = name.into();
        let class_name = class_name.into();
        let mut properties = BTreeMap::new();
        // Copy inherited class defaults (base -> derived).
        let mut chain = Vec::new();
        let mut cur = Some(class_name.to_ascii_lowercase());
        while let Some(c) = cur {
            if let Some(def) = self.classes.get(&c) {
                chain.push(c.clone());
                cur = def.super_class.as_ref().map(|s| s.to_ascii_lowercase());
            } else {
                break;
            }
            if chain.len() > 64 {
                break;
            }
        }
        for c in chain.into_iter().rev() {
            if let Some(def) = self.classes.get(&c) {
                for (k, v) in &def.defaults {
                    properties.insert(k.clone(), v.clone());
                }
            }
        }
        self.named_objects.insert(name.to_ascii_lowercase(), id);
        self.objects.insert(id, ObjectInstance { id, name, class_name, properties });
        id
    }

    /// Looks up a Blueprint function walking the class inheritance chain.
    fn find_bp_function(&self, class_name: &str, func_name: &str) -> Option<Rc<CompiledFunction>> {
        let func_key = func_name.to_ascii_lowercase();
        let mut cur = Some(class_name.to_ascii_lowercase());
        let mut depth = 0;
        while let Some(c) = cur {
            if depth > 64 {
                break;
            }
            depth += 1;
            let def = self.classes.get(&c)?;
            if let Some(f) = def.functions.get(&func_key) {
                return Some(Rc::clone(f));
            }
            cur = def.super_class.as_ref().map(|s| s.to_ascii_lowercase());
        }
        None
    }
}

impl VmHost for MemoryHost {
    fn get_property(&self, obj: ObjectId, prop: &str) -> Result<Value, VmError> {
        let inst = self.objects.get(&obj).ok_or(VmError::ObjectNotFound(obj))?;
        if let Some(v) = inst.properties.get(prop) {
            return Ok(v.clone());
        }
        if let Some((_, v)) = inst.properties.iter().find(|(k, _)| k.eq_ignore_ascii_case(prop)) {
            return Ok(v.clone());
        }
        self.get_default_property(obj, prop)
    }

    fn set_property(&mut self, obj: ObjectId, prop: &str, value: Value) -> Result<(), VmError> {
        let inst = self.objects.get_mut(&obj).ok_or(VmError::ObjectNotFound(obj))?;
        if let Some(existing) = inst.properties.keys().find(|k| k.eq_ignore_ascii_case(prop)).cloned() {
            inst.properties.insert(existing, value);
        } else {
            inst.properties.insert(prop.to_string(), value);
        }
        Ok(())
    }

    fn get_default_property(&self, obj: ObjectId, prop: &str) -> Result<Value, VmError> {
        let inst = self.objects.get(&obj).ok_or(VmError::ObjectNotFound(obj))?;
        let mut cur = Some(inst.class_name.to_ascii_lowercase());
        let mut depth = 0;
        while let Some(c) = cur {
            if depth > 64 {
                break;
            }
            depth += 1;
            let Some(def) = self.classes.get(&c) else { break };
            if let Some(v) = def.defaults.get(prop) {
                return Ok(v.clone());
            }
            if let Some((_, v)) = def.defaults.iter().find(|(k, _)| k.eq_ignore_ascii_case(prop)) {
                return Ok(v.clone());
            }
            cur = def.super_class.as_ref().map(|s| s.to_ascii_lowercase());
        }
        Ok(Value::None)
    }

    fn get_class_name(&self, obj: ObjectId) -> Option<String> {
        self.objects.get(&obj).map(|o| o.class_name.clone())
    }

    fn class_is_child_of(&self, class_name: &str, parent_class: &str) -> bool {
        if class_name.eq_ignore_ascii_case(parent_class) {
            return true;
        }
        let mut cur = Some(class_name.to_ascii_lowercase());
        let mut depth = 0;
        while let Some(c) = cur {
            if depth > 64 {
                break;
            }
            depth += 1;
            if c.eq_ignore_ascii_case(parent_class) {
                return true;
            }
            let Some(def) = self.classes.get(&c) else { break };
            cur = def.super_class.as_ref().map(|s| s.to_ascii_lowercase());
        }
        false
    }

    fn implements_interface(&self, obj: ObjectId, interface_name: &str) -> bool {
        let Some(inst) = self.objects.get(&obj) else { return false };
        let mut cur = Some(inst.class_name.to_ascii_lowercase());
        let mut depth = 0;
        while let Some(c) = cur {
            if depth > 64 {
                break;
            }
            depth += 1;
            let Some(def) = self.classes.get(&c) else { break };
            if def.interfaces.iter().any(|i| i.eq_ignore_ascii_case(interface_name)) {
                return true;
            }
            cur = def.super_class.as_ref().map(|s| s.to_ascii_lowercase());
        }
        false
    }

    fn resolve_object(&mut self, path: &str) -> Option<ObjectId> {
        let key = path.to_ascii_lowercase();
        if let Some(&id) = self.named_objects.get(&key) {
            return Some(id);
        }
        // Check short name after last '.' or '/'
        let short = path.rsplit(['.', '/', ':']).next().unwrap_or(path).to_ascii_lowercase();
        if let Some(&id) = self.named_objects.get(&short) {
            return Some(id);
        }
        // Automatically materialize CDOs of Kismet library singletons (`Default__KismetMathLibrary`, etc.)
        if short.starts_with("default__") {
            let cls = path.rsplit(['.', '/']).next().unwrap_or(path);
            let cls_name = cls.strip_prefix("Default__").or_else(|| cls.strip_prefix("default__")).unwrap_or(cls);
            let id = self.spawn_object(cls.to_string(), cls_name.to_string());
            self.named_objects.insert(key, id);
            return Some(id);
        }
        None
    }

    fn resolve_function(&self, obj: Option<ObjectId>, class_hint: Option<&str>, func_name: &str) -> Option<FunctionTarget> {
        // When `class_hint` is supplied (`EX_FinalFunction`), UE 4.5 dispatches non-virtually on that
        // exact class (e.g. `Super::ReceiveBeginPlay` or `KismetMathLibrary::Add_IntInt`), never
        // re-dispatching down to a derived override on `obj`'s dynamic class.
        if let Some(cls) = class_hint {
            if let Some(bp) = self.find_bp_function(cls, func_name) {
                return Some(FunctionTarget::Blueprint(bp));
            }
            let lower = func_name.to_ascii_lowercase();
            if self.custom_natives.contains_key(&lower) || natives::has_builtin(Some(cls), func_name) {
                return Some(FunctionTarget::Native { class_hint: Some(cls.to_string()), func_name: func_name.to_string() });
            }
            return None;
        }
        // Virtual dispatch (`EX_VirtualFunction` / dynamic call): walk receiver object's dynamic class hierarchy.
        if let Some(id) = obj
            && let Some(inst) = self.objects.get(&id)
            && let Some(bp) = self.find_bp_function(&inst.class_name, func_name)
        {
            return Some(FunctionTarget::Blueprint(bp));
        }
        let lower = func_name.to_ascii_lowercase();
        if self.custom_natives.contains_key(&lower) || natives::has_builtin(None, func_name) {
            return Some(FunctionTarget::Native { class_hint: None, func_name: func_name.to_string() });
        }
        None
    }

    fn call_native(
        &mut self,
        target: Option<ObjectId>,
        class_hint: Option<&str>,
        func_name: &str,
        args: &mut [Value],
    ) -> Result<Option<Value>, VmError> {
        let lower = func_name.to_ascii_lowercase();
        if let Some(&thunk) = self.custom_natives.get(&lower) {
            return thunk(self, target, args);
        }
        natives::dispatch_builtin(self, target, class_hint, func_name, args)
    }

    fn get_struct_fields(&self, struct_name: &str) -> Option<Vec<StructFieldDef>> {
        self.structs.get(&struct_name.to_ascii_lowercase()).cloned()
    }

    fn lookup_localized_string(&self, namespace: &str, key: &str, source: &str) -> String {
        self.localized_strings
            .get(&(namespace.to_string(), key.to_string()))
            .cloned()
            .unwrap_or_else(|| source.to_string())
    }

    fn on_assert_failed(&mut self, line: u16, debug_mode: u8, func: &str) -> Result<(), VmError> {
        if self.fail_on_assert {
            Err(VmError::AssertionFailed { line, debug_mode, func: func.to_string() })
        } else {
            Ok(())
        }
    }

    fn on_tracepoint(&mut self, func: &str, offset: u32, opcode: u8) {
        self.trace_log.push((func.to_string(), offset, opcode));
    }
}

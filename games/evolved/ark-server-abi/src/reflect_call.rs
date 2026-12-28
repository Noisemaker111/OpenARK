//! Generic UE4 reflection path traversal (`get_prop_by_path` / `set_prop_by_path`),
//! class/struct introspection (`list_props` / `list_funcs`), and typed `UFunction` invocation
//! (`call_ufunc` via `UObject::ProcessEvent`).
use std::fmt;

/// Typed reflection value exchanged between `ark-server-abi` and `modharness` JSON-RPC.
#[derive(Clone, Debug, PartialEq)]
pub enum ReflectValue {
    Null,
    Bool(bool),
    Int(i64),
    UInt(u64),
    Float(f64),
    Str(String),
    Object { ptr: usize, name: String, class: String },
    Array(Vec<ReflectValue>),
    Struct { type_name: String, fields: Vec<(String, ReflectValue)> },
}

/// One segment of a nested property path such as `MyInventoryComponent.InventoryItems[0].ItemID.ItemID1`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PathSeg {
    pub name: String,
    pub index: Option<usize>,
}

/// Reflected `UProperty` metadata returned by `list_props`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PropInfo {
    /// The property's own record.
    pub prop: usize,
    pub name: String,
    pub prop_class: String,
    pub offset: usize,
    pub array_dim: i32,
    pub elem_size: i32,
    pub flags: u64,
    pub detail: String,
}

/// Reflected `UFunction` parameter metadata.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParamInfo {
    pub name: String,
    pub prop_class: String,
    pub offset: usize,
    pub is_out: bool,
    pub is_return: bool,
    pub detail: String,
}

/// Reflected `UFunction` metadata returned by `list_funcs`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FuncInfo {
    pub name: String,
    pub owner_class: String,
    pub parms_size: u16,
    pub flags: u32,
    pub params: Vec<ParamInfo>,
}

/// Result of a `call_ufunc` invocation.
#[derive(Clone, Debug, PartialEq)]
pub struct CallResult {
    pub function: String,
    pub return_value: ReflectValue,
    pub out_params: Vec<(String, ReflectValue)>,
}

impl fmt::Display for PathSeg {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.index {
            Some(i) => write!(f, "{}[{i}]", self.name),
            None => write!(f, "{}", self.name),
        }
    }
}

/// Parses a dotted/indexed property path like `Comp.Items[2].ItemID.ItemID1`.
pub fn parse_prop_path(path: &str) -> Result<Vec<PathSeg>, String> {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return Err("property path is empty".into());
    }
    let mut out = Vec::new();
    for raw in trimmed.split('.') {
        let seg = raw.trim();
        if seg.is_empty() {
            return Err(format!("empty segment in property path '{path}'"));
        }
        if let Some(lb) = seg.find('[') {
            if !seg.ends_with(']') {
                return Err(format!("unclosed '[' in segment '{seg}' of path '{path}'"));
            }
            let name = seg[..lb].trim();
            if name.is_empty() {
                return Err(format!("missing property name before '[' in segment '{seg}' of path '{path}'"));
            }
            let idx_str = seg[lb + 1..seg.len() - 1].trim();
            let idx = idx_str
                .parse::<usize>()
                .map_err(|_| format!("invalid array index '{idx_str}' in segment '{seg}' of path '{path}'"))?;
            out.push(PathSeg { name: name.to_string(), index: Some(idx) });
        } else {
            out.push(PathSeg { name: seg.to_string(), index: None });
        }
    }
    Ok(out)
}

#[cfg(target_os = "linux")]
mod runtime {
    use super::{CallResult, FuncInfo, ParamInfo, PropInfo, ReflectValue, parse_prop_path};
    use crate::offsets::{
        ARRAY_INNER, BOOL_BYTE_MASK, BOOL_BYTE_OFFSET, CPF_OUT_PARM, CPF_PARM, CPF_RETURN_PARM, DEAD_FLAGS,
        FIELD_NAME, FIELD_NEXT, FMEMORY_FREE, FMEMORY_FREE_PROLOGUE, FMEMORY_REALLOC, FMEMORY_REALLOC_PROLOGUE,
        FNAME_INIT_ANSI, FNAME_INIT_ANSI_PROLOGUE, OBJ_CLASS, OBJ_FLAGS, PROP_ARRAY_DIM, PROP_ELEM_SIZE,
        PROP_FLAGS, PROP_LINK_NEXT, PROP_OFFSET, SLOT_PROCESS_EVENT, STRUCT_CHILDREN, STRUCT_PROP_STRUCT,
        STRUCT_PROPERTY_LINK, UFUNCTION_FLAGS, UFUNCTION_PARMS_SIZE, prologue_ok,
    };
    use crate::reflect;
    use crate::ue::{
        WeakPtr, free_ue_fstring, is_canonical_ptr, read_fstring, read_tarray, weak_get, weak_of, write_ue_fstring,
    };
    use crate::world::{find_function_in_hierarchy, find_object, load_class};
    use std::ffi::{CString, c_char};

    const MAX_ARRAY_READ: usize = 64;
    const MAX_STRUCT_DEPTH: usize = 3;

    #[inline]
    fn is_live_uobj_or_cdo(obj: usize) -> bool {
        if !is_canonical_ptr(obj) {
            return false;
        }
        let flags = unsafe { *((obj + OBJ_FLAGS) as *const u32) };
        if (flags & DEAD_FLAGS) != 0 {
            return false;
        }
        is_canonical_ptr(unsafe { *((obj + OBJ_CLASS) as *const usize) })
    }

    fn prop_detail(prop: usize, pclass: &str) -> String {
        match pclass {
            "StructProperty" => {
                let st = unsafe { *((prop + STRUCT_PROP_STRUCT) as *const usize) };
                if is_canonical_ptr(st) { reflect::obj_name(st) } else { String::new() }
            }
            "ArrayProperty" => {
                let inner = unsafe { *((prop + ARRAY_INNER) as *const usize) };
                if is_canonical_ptr(inner) {
                    let ic = reflect::class_name(inner);
                    let sub = prop_detail(inner, &ic);
                    if sub.is_empty() { ic } else { format!("{ic}<{sub}>") }
                } else {
                    String::new()
                }
            }
            "ObjectProperty" | "ClassProperty" | "WeakObjectProperty" => {
                let pc = unsafe { *((prop + ARRAY_INNER) as *const usize) };
                if is_canonical_ptr(pc) { reflect::obj_name(pc) } else { String::new() }
            }
            _ => String::new(),
        }
    }

    fn find_prop_in_struct(ustruct: usize, field: &str) -> Option<(usize, String, usize, i32, i32)> {
        if !is_canonical_ptr(ustruct) {
            return None;
        }
        let mut p = unsafe { *((ustruct + STRUCT_PROPERTY_LINK) as *const usize) };
        for _ in 0..8192 {
            if !is_canonical_ptr(p) {
                return None;
            }
            if reflect::name(unsafe { *((p + FIELD_NAME) as *const i32) })
                .as_deref()
                .is_some_and(|n| n.eq_ignore_ascii_case(field))
            {
                let off = unsafe { *((p + PROP_OFFSET) as *const i32) };
                let dim = unsafe { *((p + PROP_ARRAY_DIM) as *const i32) }.max(1);
                let elem = unsafe { *((p + PROP_ELEM_SIZE) as *const i32) }.max(0);
                return (off >= 0).then(|| (p, reflect::class_name(p), off as usize, dim, elem));
            }
            p = unsafe { *((p + PROP_LINK_NEXT) as *const usize) };
        }
        None
    }

    fn read_fname(addr: usize) -> String {
        let idx = unsafe { *(addr as *const i32) };
        let num = unsafe { *((addr + 4) as *const i32) };
        let base = reflect::name(idx).unwrap_or_else(|| "None".into());
        if num > 0 { format!("{base}_{}", num - 1) } else { base }
    }

    fn write_fname(addr: usize, s: &str) -> Result<(), String> {
        static OK: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        let ok = *OK.get_or_init(|| unsafe { prologue_ok(FNAME_INIT_ANSI, FNAME_INIT_ANSI_PROLOGUE) });
        if !ok {
            return Err("FName::Init prologue mismatch".into());
        }
        if s.is_empty() || s.eq_ignore_ascii_case("None") {
            unsafe { *(addr as *mut [i32; 2]) = [0, 0] };
            return Ok(());
        }
        let cstr = CString::new(s).map_err(|_| format!("FName contains NUL byte: '{s}'"))?;
        let init: extern "C" fn(*mut [i32; 2], *const c_char, i32, i32) = unsafe { std::mem::transmute(FNAME_INIT_ANSI) };
        init(addr as *mut [i32; 2], cstr.as_ptr(), 0, 1);
        Ok(())
    }

    fn read_struct_fields(ustruct: usize, base_addr: usize, depth: usize) -> ReflectValue {
        let type_name = reflect::obj_name(ustruct);
        let mut fields = Vec::new();
        if depth >= MAX_STRUCT_DEPTH || !is_canonical_ptr(ustruct) {
            return ReflectValue::Struct { type_name, fields };
        }
        let mut p = unsafe { *((ustruct + STRUCT_PROPERTY_LINK) as *const usize) };
        for _ in 0..256 {
            if !is_canonical_ptr(p) {
                break;
            }
            let fname = reflect::name(unsafe { *((p + FIELD_NAME) as *const i32) }).unwrap_or_default();
            let pclass = reflect::class_name(p);
            let off = unsafe { *((p + PROP_OFFSET) as *const i32) };
            let dim = unsafe { *((p + PROP_ARRAY_DIM) as *const i32) }.max(1);
            let elem = unsafe { *((p + PROP_ELEM_SIZE) as *const i32) }.max(0) as usize;
            if !fname.is_empty() && off >= 0 {
                let addr = base_addr + off as usize;
                let val = if dim > 1 && elem > 0 {
                    let items = (0..(dim as usize).min(MAX_ARRAY_READ))
                        .map(|i| read_single_prop(p, &pclass, addr + i * elem, depth + 1))
                        .collect();
                    ReflectValue::Array(items)
                } else {
                    read_single_prop(p, &pclass, addr, depth + 1)
                };
                fields.push((fname, val));
            }
            p = unsafe { *((p + PROP_LINK_NEXT) as *const usize) };
        }
        ReflectValue::Struct { type_name, fields }
    }

    fn read_obj_ref(ptr: usize) -> ReflectValue {
        if !is_canonical_ptr(ptr) {
            ReflectValue::Null
        } else {
            ReflectValue::Object { ptr, name: reflect::obj_name(ptr), class: reflect::class_name(ptr) }
        }
    }

    fn read_single_prop(prop: usize, pclass: &str, addr: usize, depth: usize) -> ReflectValue {
        match pclass {
            "FloatProperty" => ReflectValue::Float(unsafe { *(addr as *const f32) } as f64),
            "DoubleProperty" => ReflectValue::Float(unsafe { *(addr as *const f64) }),
            "IntProperty" => ReflectValue::Int(unsafe { *(addr as *const i32) } as i64),
            "UInt32Property" => ReflectValue::UInt(unsafe { *(addr as *const u32) } as u64),
            "Int16Property" => ReflectValue::Int(unsafe { *(addr as *const i16) } as i64),
            "UInt16Property" => ReflectValue::UInt(unsafe { *(addr as *const u16) } as u64),
            "Int64Property" => ReflectValue::Int(unsafe { *(addr as *const i64) }),
            "UInt64Property" => ReflectValue::UInt(unsafe { *(addr as *const u64) }),
            "ByteProperty" => ReflectValue::Int(unsafe { *(addr as *const u8) } as i64),
            "BoolProperty" => {
                let boff = unsafe { *((prop + BOOL_BYTE_OFFSET) as *const u8) } as usize;
                let mask = unsafe { *((prop + BOOL_BYTE_MASK) as *const u8) };
                ReflectValue::Bool((unsafe { *((addr + boff) as *const u8) } & mask) != 0)
            }
            "StrProperty" => ReflectValue::Str(unsafe { read_fstring(addr) }),
            "NameProperty" => ReflectValue::Str(read_fname(addr)),
            "ObjectProperty" | "ClassProperty" | "AssetClassProperty" => read_obj_ref(unsafe { *(addr as *const usize) }),
            "WeakObjectProperty" => {
                let wp = unsafe { *(addr as *const WeakPtr) };
                read_obj_ref(weak_get(&wp))
            }
            "StructProperty" => {
                let st = unsafe { *((prop + STRUCT_PROP_STRUCT) as *const usize) };
                read_struct_fields(st, addr, depth)
            }
            "ArrayProperty" => {
                let inner = unsafe { *((prop + ARRAY_INNER) as *const usize) };
                let (data, num) = unsafe { read_tarray(addr) };
                if !is_canonical_ptr(inner) || data.is_null() || num == 0 {
                    return ReflectValue::Array(Vec::new());
                }
                let iclass = reflect::class_name(inner);
                let ielem = unsafe { *((inner + PROP_ELEM_SIZE) as *const i32) }.max(0) as usize;
                if ielem == 0 {
                    return ReflectValue::Array(Vec::new());
                }
                let mut out = Vec::with_capacity(num.min(MAX_ARRAY_READ));
                for i in 0..num.min(MAX_ARRAY_READ) {
                    out.push(read_single_prop(inner, &iclass, (data as usize) + i * ielem, depth + 1));
                }
                ReflectValue::Array(out)
            }
            other => ReflectValue::Str(format!("<{other}>")),
        }
    }

    fn resolve_obj_arg(val: &ReflectValue, is_class_prop: bool) -> Result<usize, String> {
        match val {
            ReflectValue::Null => Ok(0),
            ReflectValue::Int(0) | ReflectValue::UInt(0) => Ok(0),
            ReflectValue::Int(n) if *n > 0 => {
                let p = *n as usize;
                if is_canonical_ptr(p) { Ok(p) } else { Err(format!("invalid object pointer {p:#x}")) }
            }
            ReflectValue::UInt(n) => {
                let p = *n as usize;
                if is_canonical_ptr(p) { Ok(p) } else { Err(format!("invalid object pointer {p:#x}")) }
            }
            ReflectValue::Object { ptr, .. } => {
                if *ptr == 0 || is_canonical_ptr(*ptr) { Ok(*ptr) } else { Err(format!("invalid object pointer {ptr:#x}")) }
            }
            ReflectValue::Str(s) => {
                let t = s.trim();
                if t.is_empty() || t.eq_ignore_ascii_case("none") || t == "0" || t == "0x0" {
                    return Ok(0);
                }
                if let Some(hex) = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
                    let p = usize::from_str_radix(hex, 16)
                        .map_err(|_| format!("invalid hex pointer '{t}'"))?;
                    return if p == 0 || is_canonical_ptr(p) {
                        Ok(p)
                    } else {
                        Err(format!("non-canonical pointer '{t}'"))
                    };
                }
                let found = find_object(t);
                if found != 0 {
                    return Ok(found);
                }
                if is_class_prop || t.ends_with("_C") || t.starts_with('/') {
                    load_class(t)
                } else {
                    Err(format!("object not found: '{t}'"))
                }
            }
            other => Err(format!("expected object pointer/path/null, got {other:?}")),
        }
    }

    fn as_f64(val: &ReflectValue) -> Result<f64, String> {
        match val {
            ReflectValue::Float(f) => Ok(*f),
            ReflectValue::Int(i) => Ok(*i as f64),
            ReflectValue::UInt(u) => Ok(*u as f64),
            ReflectValue::Bool(b) => Ok(if *b { 1.0 } else { 0.0 }),
            ReflectValue::Str(s) => s.trim().parse::<f64>().map_err(|_| format!("cannot parse '{s}' as number")),
            other => Err(format!("expected number, got {other:?}")),
        }
    }

    fn as_i64(val: &ReflectValue) -> Result<i64, String> {
        match val {
            ReflectValue::Int(i) => Ok(*i),
            ReflectValue::UInt(u) => i64::try_from(*u).map_err(|_| format!("u64 {u} overflows i64")),
            ReflectValue::Float(f) => Ok(f.round() as i64),
            ReflectValue::Bool(b) => Ok(i64::from(*b)),
            ReflectValue::Str(s) => s.trim().parse::<i64>().map_err(|_| format!("cannot parse '{s}' as int")),
            other => Err(format!("expected integer, got {other:?}")),
        }
    }

    fn as_u64(val: &ReflectValue) -> Result<u64, String> {
        match val {
            ReflectValue::UInt(u) => Ok(*u),
            ReflectValue::Int(i) if *i >= 0 => Ok(*i as u64),
            ReflectValue::Float(f) if *f >= 0.0 => Ok(f.round() as u64),
            ReflectValue::Bool(b) => Ok(u64::from(*b)),
            ReflectValue::Str(s) => s.trim().parse::<u64>().map_err(|_| format!("cannot parse '{s}' as uint")),
            other => Err(format!("expected unsigned integer, got {other:?}")),
        }
    }

    fn as_bool(val: &ReflectValue) -> Result<bool, String> {
        match val {
            ReflectValue::Bool(b) => Ok(*b),
            ReflectValue::Int(i) => Ok(*i != 0),
            ReflectValue::UInt(u) => Ok(*u != 0),
            ReflectValue::Float(f) => Ok(*f != 0.0),
            ReflectValue::Str(s) => match s.trim().to_ascii_lowercase().as_str() {
                "true" | "1" | "yes" => Ok(true),
                "false" | "0" | "no" => Ok(false),
                _ => Err(format!("cannot parse '{s}' as bool")),
            },
            other => Err(format!("expected bool, got {other:?}")),
        }
    }

    fn write_struct_value(ustruct: usize, base_addr: usize, val: &ReflectValue) -> Result<(), String> {
        if !is_canonical_ptr(ustruct) {
            return Err("null UStruct for StructProperty".into());
        }
        let sname = reflect::obj_name(ustruct);
        match val {
            ReflectValue::Struct { fields, .. } => {
                for (k, v) in fields {
                    let (p, pc, off, dim, elem) = find_prop_in_struct(ustruct, k)
                        .ok_or_else(|| format!("struct '{sname}' has no field '{k}'"))?;
                    write_prop_slot(p, &pc, base_addr + off, dim, elem as usize, v)?;
                }
                Ok(())
            }
            ReflectValue::Array(items) => {
                let lower = sname.to_ascii_lowercase();
                // Vector (x, y, z) and Rotator (pitch, yaw, roll): three floats in declaration order.
                if (lower.starts_with("vector") || lower == "rotator") && items.len() == 3 {
                    let a = as_f64(&items[0])? as f32;
                    let b = as_f64(&items[1])? as f32;
                    let c = as_f64(&items[2])? as f32;
                    unsafe { *(base_addr as *mut [f32; 3]) = [a, b, c] };
                    Ok(())
                } else if lower == "itemnetid" && items.len() == 2 {
                    let id1 = as_u64(&items[0])? as u32;
                    let id2 = as_u64(&items[1])? as u32;
                    unsafe { *(base_addr as *mut [u32; 2]) = [id1, id2] };
                    Ok(())
                } else {
                    Err(format!("cannot convert array of len {} into struct '{sname}'", items.len()))
                }
            }
            other => Err(format!("expected struct object (or shorthand array for Vector/Rotator/ItemNetID) for '{sname}', got {other:?}")),
        }
    }

    fn write_tarray_value(prop: usize, addr: usize, items: &[ReflectValue]) -> Result<(), String> {
        static OK: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        let ok = *OK.get_or_init(|| unsafe {
            prologue_ok(FMEMORY_REALLOC, FMEMORY_REALLOC_PROLOGUE) && prologue_ok(FMEMORY_FREE, FMEMORY_FREE_PROLOGUE)
        });
        if !ok {
            return Err("FMemory::Realloc/Free prologue mismatch".into());
        }
        let inner = unsafe { *((prop + ARRAY_INNER) as *const usize) };
        if !is_canonical_ptr(inner) {
            return Err("ArrayProperty has null Inner".into());
        }
        let iclass = reflect::class_name(inner);
        let ielem = unsafe { *((inner + PROP_ELEM_SIZE) as *const i32) }.max(0) as usize;
        if ielem == 0 {
            return Err(format!("ArrayProperty inner '{iclass}' has 0 element size"));
        }
        let old_data = unsafe { *(addr as *const usize) };
        let free_fn: extern "C" fn(usize) = unsafe { std::mem::transmute(FMEMORY_FREE) };
        if items.is_empty() {
            if old_data != 0 {
                free_fn(old_data);
            }
            unsafe {
                *(addr as *mut usize) = 0;
                *((addr + 8) as *mut i32) = 0;
                *((addr + 12) as *mut i32) = 0;
            }
            return Ok(());
        }
        let bytes = items.len().checked_mul(ielem).ok_or("array size overflow")?;
        let realloc_fn: extern "C" fn(usize, usize, u32) -> usize = unsafe { std::mem::transmute(FMEMORY_REALLOC) };
        let buf = realloc_fn(old_data, bytes, 8);
        if buf == 0 {
            return Err("FMemory::Realloc returned null for TArray".into());
        }
        unsafe { std::ptr::write_bytes(buf as *mut u8, 0, bytes) };
        for (i, item) in items.iter().enumerate() {
            write_single_prop(inner, &iclass, buf + i * ielem, item)?;
        }
        unsafe {
            *(addr as *mut usize) = buf;
            *((addr + 8) as *mut i32) = items.len() as i32;
            *((addr + 12) as *mut i32) = items.len() as i32;
        }
        Ok(())
    }

    fn write_single_prop(prop: usize, pclass: &str, addr: usize, val: &ReflectValue) -> Result<(), String> {
        match pclass {
            "FloatProperty" => {
                let v = as_f64(val)? as f32;
                unsafe { *(addr as *mut f32) = v };
                Ok(())
            }
            "DoubleProperty" => {
                let v = as_f64(val)?;
                unsafe { *(addr as *mut f64) = v };
                Ok(())
            }
            "IntProperty" => {
                let v = as_i64(val)? as i32;
                unsafe { *(addr as *mut i32) = v };
                Ok(())
            }
            "UInt32Property" => {
                let v = as_u64(val)? as u32;
                unsafe { *(addr as *mut u32) = v };
                Ok(())
            }
            "Int16Property" => {
                let v = as_i64(val)? as i16;
                unsafe { *(addr as *mut i16) = v };
                Ok(())
            }
            "UInt16Property" => {
                let v = as_u64(val)? as u16;
                unsafe { *(addr as *mut u16) = v };
                Ok(())
            }
            "Int64Property" => {
                let v = as_i64(val)?;
                unsafe { *(addr as *mut i64) = v };
                Ok(())
            }
            "UInt64Property" => {
                let v = as_u64(val)?;
                unsafe { *(addr as *mut u64) = v };
                Ok(())
            }
            "ByteProperty" => {
                let v = as_i64(val)?.clamp(0, 255) as u8;
                unsafe { *(addr as *mut u8) = v };
                Ok(())
            }
            "BoolProperty" => {
                let b = as_bool(val)?;
                let boff = unsafe { *((prop + BOOL_BYTE_OFFSET) as *const u8) } as usize;
                let mask = unsafe { *((prop + BOOL_BYTE_MASK) as *const u8) };
                if mask == 0 {
                    return Err("BoolProperty has zero ByteMask".into());
                }
                let ptr = (addr + boff) as *mut u8;
                unsafe {
                    let cur = *ptr;
                    *ptr = if b { cur | mask } else { cur & !mask };
                }
                Ok(())
            }
            "StrProperty" => {
                let s = match val {
                    ReflectValue::Str(s) => s.as_str(),
                    ReflectValue::Null => "",
                    other => return Err(format!("expected string for StrProperty, got {other:?}")),
                };
                unsafe { write_ue_fstring(addr, s) }
            }
            "NameProperty" => {
                let s = match val {
                    ReflectValue::Str(s) => s.as_str(),
                    ReflectValue::Null => "None",
                    other => return Err(format!("expected string for NameProperty, got {other:?}")),
                };
                write_fname(addr, s)
            }
            "ObjectProperty" | "ClassProperty" | "AssetClassProperty" => {
                let p = resolve_obj_arg(val, pclass != "ObjectProperty")?;
                unsafe { *(addr as *mut usize) = p };
                Ok(())
            }
            "WeakObjectProperty" => {
                let p = resolve_obj_arg(val, false)?;
                let wp = if p == 0 { WeakPtr::default() } else { weak_of(p) };
                unsafe { *(addr as *mut WeakPtr) = wp };
                Ok(())
            }
            "StructProperty" => {
                let st = unsafe { *((prop + STRUCT_PROP_STRUCT) as *const usize) };
                write_struct_value(st, addr, val)
            }
            "ArrayProperty" => match val {
                ReflectValue::Array(items) => write_tarray_value(prop, addr, items),
                other => Err(format!("expected array for ArrayProperty, got {other:?}")),
            },
            other => Err(format!("writing property class '{other}' is not supported")),
        }
    }

    fn write_prop_slot(
        prop: usize,
        pclass: &str,
        addr: usize,
        dim: i32,
        elem: usize,
        val: &ReflectValue,
    ) -> Result<(), String> {
        if dim > 1 && elem > 0
            && let ReflectValue::Array(items) = val
        {
            let count = items.len().min(dim as usize);
            for (i, item) in items.iter().take(count).enumerate() {
                write_single_prop(prop, pclass, addr + i * elem, item)?;
            }
            return Ok(());
        }
        write_single_prop(prop, pclass, addr, val)
    }

    enum ResolvedTarget {
        Prop { prop: usize, pclass: String, addr: usize, dim: i32, elem: usize },
        Length(usize),
    }

    fn resolve_path(root_obj: usize, path: &str) -> Result<ResolvedTarget, String> {
        if !is_live_uobj_or_cdo(root_obj) {
            return Err(format!("invalid target UObject {root_obj:#x}"));
        }
        let segs = parse_prop_path(path)?;
        let mut cur_struct = reflect::obj_class(root_obj);
        let mut cur_base = root_obj;

        for (si, seg) in segs.iter().enumerate() {
            let is_last = si + 1 == segs.len();
            let (prop, pclass, off, dim, elem_i) = find_prop_in_struct(cur_struct, &seg.name).ok_or_else(|| {
                format!(
                    "segment '{seg}' (#{si}): property '{}' not found on '{}'",
                    seg.name,
                    reflect::obj_name(cur_struct)
                )
            })?;
            let elem = elem_i.max(0) as usize;
            let addr = cur_base + off;

            // Special `.length` pseudo-field on the next segment for arrays.
            if !is_last && seg.index.is_none() && segs[si + 1].name.eq_ignore_ascii_case("length") && si + 2 == segs.len() {
                if pclass == "ArrayProperty" {
                    let (_, num) = unsafe { read_tarray(addr) };
                    return Ok(ResolvedTarget::Length(num));
                }
                if dim > 1 {
                    return Ok(ResolvedTarget::Length(dim as usize));
                }
                return Err(format!("segment '{seg}': '.length' is only valid on ArrayProperty or fixed array (got {pclass})"));
            }

            // Apply index if provided on this segment.
            let (eff_prop, eff_class, eff_addr, eff_dim, eff_elem) = if let Some(idx) = seg.index {
                if pclass == "ArrayProperty" {
                    let inner = unsafe { *((prop + ARRAY_INNER) as *const usize) };
                    if !is_canonical_ptr(inner) {
                        return Err(format!("segment '{seg}': ArrayProperty has null inner descriptor"));
                    }
                    let (data, num) = unsafe { read_tarray(addr) };
                    if data.is_null() || idx >= num {
                        return Err(format!("segment '{seg}': index {idx} out of bounds (TArray len={num})"));
                    }
                    let ielem = unsafe { *((inner + PROP_ELEM_SIZE) as *const i32) }.max(0) as usize;
                    if ielem == 0 {
                        return Err(format!("segment '{seg}': ArrayProperty inner has 0 element size"));
                    }
                    (inner, reflect::class_name(inner), (data as usize) + idx * ielem, 1, ielem)
                } else if dim > 1 {
                    if idx >= dim as usize {
                        return Err(format!("segment '{seg}': index {idx} out of bounds (ArrayDim={dim})"));
                    }
                    (prop, pclass.clone(), addr + idx * elem, 1, elem)
                } else {
                    return Err(format!("segment '{seg}': cannot index non-array property ({pclass}, ArrayDim={dim})"));
                }
            } else {
                (prop, pclass.clone(), addr, dim, elem)
            };

            if is_last {
                return Ok(ResolvedTarget::Prop {
                    prop: eff_prop,
                    pclass: eff_class,
                    addr: eff_addr,
                    dim: eff_dim,
                    elem: eff_elem,
                });
            }

            // Dereference into next container.
            match eff_class.as_str() {
                "ObjectProperty" | "ClassProperty" | "AssetClassProperty" => {
                    let next = unsafe { *(eff_addr as *const usize) };
                    if !is_live_uobj_or_cdo(next) {
                        return Err(format!("segment '{seg}': object reference is null or invalid ({next:#x})"));
                    }
                    cur_base = next;
                    cur_struct = reflect::obj_class(next);
                }
                "WeakObjectProperty" => {
                    let wp = unsafe { *(eff_addr as *const WeakPtr) };
                    let next = weak_get(&wp);
                    if !is_live_uobj_or_cdo(next) {
                        return Err(format!("segment '{seg}': weak object reference is null/stale"));
                    }
                    cur_base = next;
                    cur_struct = reflect::obj_class(next);
                }
                "StructProperty" => {
                    let st = unsafe { *((eff_prop + STRUCT_PROP_STRUCT) as *const usize) };
                    if !is_canonical_ptr(st) {
                        return Err(format!("segment '{seg}': StructProperty has null UStruct"));
                    }
                    cur_base = eff_addr;
                    cur_struct = st;
                }
                other => {
                    return Err(format!("segment '{seg}': cannot traverse through '{other}'"));
                }
            }
        }
        Err(format!("unresolved path '{path}'"))
    }

    pub fn get_prop_by_path(root_obj: usize, path: &str) -> Result<ReflectValue, String> {
        match resolve_path(root_obj, path)? {
            ResolvedTarget::Length(n) => Ok(ReflectValue::Int(n as i64)),
            ResolvedTarget::Prop { prop, pclass, addr, dim, elem } => {
                if dim > 1 && elem > 0 {
                    let items = (0..(dim as usize).min(MAX_ARRAY_READ))
                        .map(|i| read_single_prop(prop, &pclass, addr + i * elem, 0))
                        .collect();
                    Ok(ReflectValue::Array(items))
                } else {
                    Ok(read_single_prop(prop, &pclass, addr, 0))
                }
            }
        }
    }

    pub fn set_prop_by_path(root_obj: usize, path: &str, val: &ReflectValue) -> Result<(), String> {
        match resolve_path(root_obj, path)? {
            ResolvedTarget::Length(_) => Err("cannot assign to '.length'".into()),
            ResolvedTarget::Prop { prop, pclass, addr, dim, elem } => write_prop_slot(prop, &pclass, addr, dim, elem, val),
        }
    }

    /// The whole of a field `list_props` told of, without looking it up again. Lists come entire; what lies
    /// inside a list or a struct stops where `get_prop_by_path` stops.
    pub fn read_prop(obj: usize, field: &PropInfo) -> ReflectValue {
        let addr = obj + field.offset;
        let one = |prop: usize, class: &str, at: usize| read_single_prop(prop, class, at, 0);
        if field.array_dim > 1 && field.elem_size > 0 {
            let step = field.elem_size as usize;
            return ReflectValue::Array((0..field.array_dim as usize).map(|i| one(field.prop, &field.prop_class, addr + i * step)).collect());
        }
        if field.prop_class == "ArrayProperty" {
            let inner = unsafe { *((field.prop + ARRAY_INNER) as *const usize) };
            let (data, num) = unsafe { read_tarray(addr) };
            if !is_canonical_ptr(inner) || data.is_null() {
                return ReflectValue::Array(Vec::new());
            }
            let class = reflect::class_name(inner);
            let step = unsafe { *((inner + PROP_ELEM_SIZE) as *const i32) }.max(0) as usize;
            return ReflectValue::Array((0..if step == 0 { 0 } else { num }).map(|i| one(inner, &class, data as usize + i * step)).collect());
        }
        one(field.prop, &field.prop_class, addr)
    }

    pub fn write_prop(obj: usize, field: &PropInfo, value: &ReflectValue) -> Result<(), String> {
        write_prop_slot(field.prop, &field.prop_class, obj + field.offset, field.array_dim, field.elem_size.max(0) as usize, value)
    }

    pub fn list_props(target: usize) -> Result<Vec<PropInfo>, String> {
        if !is_live_uobj_or_cdo(target) {
            return Err(format!("invalid target {target:#x}"));
        }
        let ustruct = if reflect::is_a(target, "Struct") { target } else { reflect::obj_class(target) };
        let mut out = Vec::new();
        let mut p = unsafe { *((ustruct + STRUCT_PROPERTY_LINK) as *const usize) };
        for _ in 0..8192 {
            if !is_canonical_ptr(p) {
                break;
            }
            let name = reflect::name(unsafe { *((p + FIELD_NAME) as *const i32) }).unwrap_or_default();
            let pclass = reflect::class_name(p);
            let off = unsafe { *((p + PROP_OFFSET) as *const i32) };
            let dim = unsafe { *((p + PROP_ARRAY_DIM) as *const i32) }.max(1);
            let elem = unsafe { *((p + PROP_ELEM_SIZE) as *const i32) }.max(0);
            let flags = unsafe { *((p + PROP_FLAGS) as *const u64) };
            if !name.is_empty() && off >= 0 {
                let detail = prop_detail(p, &pclass);
                out.push(PropInfo { prop: p, name, prop_class: pclass, offset: off as usize, array_dim: dim, elem_size: elem, flags, detail });
            }
            p = unsafe { *((p + PROP_LINK_NEXT) as *const usize) };
        }
        Ok(out)
    }

    fn collect_func_params(func: usize) -> Vec<(usize, String, String, usize, i32, usize, u64)> {
        let mut out = Vec::new();
        let mut f = unsafe { *((func + STRUCT_CHILDREN) as *const usize) };
        for _ in 0..256 {
            if !is_canonical_ptr(f) {
                break;
            }
            let flags = unsafe { *((f + PROP_FLAGS) as *const u64) };
            let off = unsafe { *((f + PROP_OFFSET) as *const i32) };
            let pclass = reflect::class_name(f);
            if pclass.ends_with("Property") && (flags & CPF_PARM) != 0 && off >= 0 {
                let name = reflect::name(unsafe { *((f + FIELD_NAME) as *const i32) }).unwrap_or_default();
                let dim = unsafe { *((f + PROP_ARRAY_DIM) as *const i32) }.max(1);
                let elem = unsafe { *((f + PROP_ELEM_SIZE) as *const i32) }.max(0) as usize;
                out.push((f, name, pclass, off as usize, dim, elem, flags));
            }
            f = unsafe { *((f + FIELD_NEXT) as *const usize) };
        }
        if !out.is_empty() {
            return out;
        }
        let mut p = unsafe { *((func + STRUCT_PROPERTY_LINK) as *const usize) };
        for _ in 0..256 {
            if !is_canonical_ptr(p) {
                break;
            }
            let flags = unsafe { *((p + PROP_FLAGS) as *const u64) };
            let off = unsafe { *((p + PROP_OFFSET) as *const i32) };
            if (flags & CPF_PARM) != 0 && off >= 0 {
                let name = reflect::name(unsafe { *((p + FIELD_NAME) as *const i32) }).unwrap_or_default();
                let pclass = reflect::class_name(p);
                let dim = unsafe { *((p + PROP_ARRAY_DIM) as *const i32) }.max(1);
                let elem = unsafe { *((p + PROP_ELEM_SIZE) as *const i32) }.max(0) as usize;
                out.push((p, name, pclass, off as usize, dim, elem, flags));
            }
            p = unsafe { *((p + PROP_LINK_NEXT) as *const usize) };
        }
        out
    }

    pub fn list_funcs(target: usize, filter: Option<&str>) -> Result<Vec<FuncInfo>, String> {
        if !is_live_uobj_or_cdo(target) {
            return Err(format!("invalid target {target:#x}"));
        }
        let cls = if reflect::is_a(target, "Class") { target } else { reflect::obj_class(target) };
        let flt = filter.map(|s| s.to_ascii_lowercase());
        let mut out = Vec::new();
        for c in reflect::class_chain(cls) {
            let owner_class = reflect::obj_name(c);
            for func in reflect::own_functions(c) {
                let name = reflect::obj_name(func);
                if let Some(ref f) = flt
                    && !name.to_ascii_lowercase().contains(f)
                {
                    continue;
                }
                let parms_size = unsafe { *((func + UFUNCTION_PARMS_SIZE) as *const u16) };
                let flags = unsafe { *((func + UFUNCTION_FLAGS) as *const u32) };
                let params = collect_func_params(func)
                    .into_iter()
                    .map(|(p, pn, pc, off, _, _, pf)| ParamInfo {
                        name: pn,
                        detail: prop_detail(p, &pc),
                        prop_class: pc,
                        offset: off,
                        is_out: (pf & CPF_OUT_PARM) != 0 && (pf & CPF_RETURN_PARM) == 0,
                        is_return: (pf & CPF_RETURN_PARM) != 0,
                    })
                    .collect();
                out.push(FuncInfo { name, owner_class: owner_class.clone(), parms_size, flags, params });
                if out.len() >= 512 {
                    return Ok(out);
                }
            }
        }
        Ok(out)
    }

    fn cleanup_param_buffer(params: &[(usize, String, String, usize, i32, usize, u64)], base: usize) {
        let free_ok = unsafe { prologue_ok(FMEMORY_FREE, FMEMORY_FREE_PROLOGUE) };
        let free_fn: Option<extern "C" fn(usize)> = free_ok.then(|| unsafe { std::mem::transmute(FMEMORY_FREE) });
        for (prop, _, pclass, off, _, _, _) in params {
            let addr = base + *off;
            match pclass.as_str() {
                "StrProperty" => unsafe { free_ue_fstring(addr) },
                "ArrayProperty" => {
                    let data = unsafe { *(addr as *const usize) };
                    let num = unsafe { *((addr + 8) as *const i32) }.max(0) as usize;
                    if data != 0 {
                        let inner = unsafe { *((prop + ARRAY_INNER) as *const usize) };
                        if is_canonical_ptr(inner) && reflect::class_name(inner) == "StrProperty" {
                            let ielem = unsafe { *((inner + PROP_ELEM_SIZE) as *const i32) }.max(0) as usize;
                            for i in 0..num.min(4096) {
                                unsafe { free_ue_fstring(data + i * ielem) };
                            }
                        }
                        if let Some(f) = free_fn {
                            f(data);
                        }
                    }
                }
                _ => {}
            }
        }
    }

    /// One `ProcessEvent` with a caller-owned parameter block, for parameters [`call_ufunc`] cannot
    /// carry (large structs, long arrays). `sizes` is each parameter's element size in declaration
    /// order, return value last: any mismatch refuses before the call. `fill` writes the inputs into
    /// the zeroed block at the offsets it is given and `read` takes the results out; whatever either
    /// side allocates in the block is the caller's to free.
    pub fn call_raw<R>(
        target: usize,
        func_name: &str,
        sizes: &[usize],
        fill: impl FnOnce(&[usize], *mut u8) -> Result<(), String>,
        read: impl FnOnce(&[usize], *mut u8) -> R,
    ) -> Result<R, String> {
        if !is_live_uobj_or_cdo(target) {
            return Err(format!("{func_name}: invalid target UObject {target:#x}"));
        }
        let func = find_function_in_hierarchy(reflect::obj_class(target), func_name);
        if !is_canonical_ptr(func) {
            return Err(format!("{func_name}: function not found"));
        }
        let params = collect_func_params(func);
        let found: Vec<usize> = params.iter().map(|p| p.5).collect();
        if found != sizes {
            return Err(format!("{func_name}: parameter sizes are {found:?}, expected {sizes:?}"));
        }
        let offsets: Vec<usize> = params.iter().map(|p| p.3).collect();
        let parms_size = unsafe { *((func + UFUNCTION_PARMS_SIZE) as *const u16) } as usize;
        let end = offsets.iter().zip(sizes).map(|(o, s)| o + s).max().unwrap_or(0);
        let mut block = vec![0u128; parms_size.max(end).max(16).div_ceil(16)];
        let base = block.as_mut_ptr().cast::<u8>();
        let vt = unsafe { *(target as *const *const usize) };
        if !is_canonical_ptr(vt as usize) {
            return Err(format!("{func_name}: target has invalid vtable"));
        }
        let process: extern "C" fn(usize, usize, *mut u8) = unsafe { std::mem::transmute(*vt.add(SLOT_PROCESS_EVENT)) };
        if let Err(e) = fill(&offsets, base) {
            read(&offsets, base);
            return Err(e);
        }
        process(target, func, base);
        Ok(read(&offsets, base))
    }

    /// Calls any reflected `UFunction` on `target` via `UObject::ProcessEvent` (game thread).
    pub fn call_ufunc(
        target: usize,
        func_name: &str,
        named_args: &[(String, ReflectValue)],
        positional_args: &[ReflectValue],
    ) -> Result<CallResult, String> {
        if !is_live_uobj_or_cdo(target) {
            return Err(format!("call_ufunc '{func_name}': invalid target UObject {target:#x}"));
        }
        let cls = reflect::obj_class(target);
        let func = find_function_in_hierarchy(cls, func_name);
        if !is_canonical_ptr(func) {
            return Err(format!("call_ufunc '{func_name}': function not found on class '{}'", reflect::obj_name(cls)));
        }
        let real_name = reflect::obj_name(func);
        let params = collect_func_params(func);
        let parms_size = unsafe { *((func + UFUNCTION_PARMS_SIZE) as *const u16) } as usize;
        let max_end = params.iter().map(|(_, _, _, off, dim, elem, _)| off + elem * (*dim as usize)).max().unwrap_or(0);
        let buf_bytes = parms_size.max(max_end).max(8);
        let mut buf = vec![0u64; buf_bytes.div_ceil(8)];
        let base = buf.as_mut_ptr() as usize;

        // Populate positional arguments (matching non-return params in declaration order).
        let input_indices: Vec<usize> = params
            .iter()
            .enumerate()
            .filter(|(_, (_, _, _, _, _, _, pf))| (pf & CPF_RETURN_PARM) == 0)
            .map(|(i, _)| i)
            .collect();
        if positional_args.len() > input_indices.len() {
            return Err(format!(
                "call_ufunc '{real_name}': got {} positional args, function takes at most {}",
                positional_args.len(),
                input_indices.len()
            ));
        }
        for (arg_i, val) in positional_args.iter().enumerate() {
            let (prop, pname, pclass, off, dim, elem, _) = &params[input_indices[arg_i]];
            if let Err(e) = write_prop_slot(*prop, pclass, base + *off, *dim, *elem, val) {
                cleanup_param_buffer(&params, base);
                return Err(format!("call_ufunc '{real_name}': arg #{arg_i} '{pname}': {e}"));
            }
        }
        // Populate named arguments (case-insensitive).
        for (k, val) in named_args {
            let Some((prop, pname, pclass, off, dim, elem, _)) = params.iter().find(|(_, n, _, _, _, _, _)| n.eq_ignore_ascii_case(k)) else {
                cleanup_param_buffer(&params, base);
                let avail: Vec<&str> = params.iter().map(|(_, n, _, _, _, _, _)| n.as_str()).collect();
                return Err(format!("call_ufunc '{real_name}': unknown param '{k}' (available: [{}])", avail.join(", ")));
            };
            if let Err(e) = write_prop_slot(*prop, pclass, base + *off, *dim, *elem, val) {
                cleanup_param_buffer(&params, base);
                return Err(format!("call_ufunc '{real_name}': param '{pname}': {e}"));
            }
        }

        let vt = unsafe { *(target as *const *const usize) };
        if !is_canonical_ptr(vt as usize) {
            cleanup_param_buffer(&params, base);
            return Err(format!("call_ufunc '{real_name}': target has invalid vtable"));
        }
        let process: extern "C" fn(usize, usize, usize) = unsafe { std::mem::transmute(*vt.add(SLOT_PROCESS_EVENT)) };
        process(target, func, base);

        let mut return_value = ReflectValue::Null;
        let mut out_params = Vec::new();
        for (prop, pname, pclass, off, dim, elem, pf) in &params {
            let is_ret = (pf & CPF_RETURN_PARM) != 0;
            let is_out = (pf & CPF_OUT_PARM) != 0 && !is_ret;
            if !is_ret && !is_out {
                continue;
            }
            let addr = base + *off;
            let val = if *dim > 1 && *elem > 0 {
                ReflectValue::Array((0..(*dim as usize).min(MAX_ARRAY_READ)).map(|i| read_single_prop(*prop, pclass, addr + i * *elem, 0)).collect())
            } else {
                read_single_prop(*prop, pclass, addr, 0)
            };
            if is_ret {
                return_value = val;
            } else {
                out_params.push((pname.clone(), val));
            }
        }

        cleanup_param_buffer(&params, base);
        Ok(CallResult { function: real_name, return_value, out_params })
    }
}

#[cfg(target_os = "linux")]
pub use runtime::{call_raw, call_ufunc, get_prop_by_path, list_funcs, list_props, read_prop, set_prop_by_path, write_prop};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_simple_and_nested_paths() {
        assert_eq!(
            parse_prop_path("TargetingTeam").unwrap(),
            vec![PathSeg { name: "TargetingTeam".into(), index: None }]
        );
        assert_eq!(
            parse_prop_path("MyInventoryComponent.InventoryItems[0].ItemID.ItemID1").unwrap(),
            vec![
                PathSeg { name: "MyInventoryComponent".into(), index: None },
                PathSeg { name: "InventoryItems".into(), index: Some(0) },
                PathSeg { name: "ItemID".into(), index: None },
                PathSeg { name: "ItemID1".into(), index: None },
            ]
        );
        assert_eq!(
            parse_prop_path("MaxStatusValues[2]").unwrap(),
            vec![PathSeg { name: "MaxStatusValues".into(), index: Some(2) }]
        );
    }

    #[test]
    fn parse_rejects_malformed_paths() {
        assert!(parse_prop_path("").is_err());
        assert!(parse_prop_path("Foo..Bar").is_err());
        assert!(parse_prop_path("Arr[abc]").is_err());
        assert!(parse_prop_path("Arr[0").is_err());
        assert!(parse_prop_path("[0]").is_err());
    }
}

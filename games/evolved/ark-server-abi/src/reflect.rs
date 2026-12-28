//! Cached UE4 UObject/UStruct/UProperty reflection, FName lookup, and scalar UProperty text importer.
use crate::offsets::{
    ARRAY_INNER, BOOL_BYTE_MASK, BOOL_BYTE_OFFSET, FIELD_NAME, FIELD_NEXT, GWARN, NAMES_PTR, OBJ_CLASS, OBJ_NAME,
    PROP_ARRAY_DIM, PROP_ELEM_SIZE, PROP_IMPORT_TEXT_VTABLE, PROP_LINK_NEXT, PROP_OFFSET, STRUCT_CHILDREN,
    STRUCT_PROP_STRUCT, STRUCT_PROPERTY_LINK, STRUCT_SUPER,
};
use crate::ue::{is_valid_uobj, read_fstring, read_fstring_max};
use std::collections::HashMap;
use std::sync::Mutex;

/// Reads an FName's text from the global `TNameEntryArray` (256 chunks of 16,384 entries).
pub fn name(index: i32) -> Option<String> {
    if index < 0 {
        return None;
    }
    let ci = (index as usize) >> 14;
    if ci >= 256 {
        return None;
    }
    let table = unsafe { *(NAMES_PTR as *const *const *const usize) };
    if table.is_null() {
        return None;
    }
    let chunk = unsafe { *table.add(ci) };
    if chunk.is_null() {
        return None;
    }
    let entry = unsafe { *chunk.add((index as usize) & 0x3fff) };
    if entry == 0 {
        return None;
    }
    let wide = unsafe { *(entry as *const i32) } & 1 != 0;
    let mut s = String::new();
    for i in 0..256 {
        let c = if wide {
            unsafe { *((entry + 0x10) as *const u32).add(i) }
        } else {
            (unsafe { *((entry + 0x10) as *const u8).add(i) }) as u32
        };
        if c == 0 {
            break;
        }
        s.push(char::from_u32(c)?);
    }
    Some(s)
}

/// One name character against an ASCII byte, ignoring case as `FName` does: the engine keeps one
/// spelling per name for the whole process (`ItemId` from a parameter wins over the `ItemID`
/// field), so an exact-case match silently misses fields.
pub fn ascii_ci_eq(c: u32, b: u8) -> bool {
    c == u32::from(b) || (c < 128 && (c as u8).eq_ignore_ascii_case(&b))
}

/// Zero-allocation ASCII equality check (case-insensitive, as `FName`) against an `FName` index.
pub fn fname_eq_ascii(index: i32, target: &[u8]) -> bool {
    if index < 0 {
        return false;
    }
    let ci = (index as usize) >> 14;
    if ci >= 256 {
        return false;
    }
    let table = unsafe { *(NAMES_PTR as *const *const *const usize) };
    if table.is_null() {
        return false;
    }
    let chunk = unsafe { *table.add(ci) };
    if chunk.is_null() {
        return false;
    }
    let entry = unsafe { *chunk.add((index as usize) & 0x3fff) };
    if entry == 0 {
        return false;
    }
    let wide = unsafe { *(entry as *const i32) } & 1 != 0;
    if wide {
        let p = (entry + 0x10) as *const u32;
        for (i, &b) in target.iter().enumerate() {
            if !ascii_ci_eq(unsafe { *p.add(i) }, b) {
                return false;
            }
        }
        unsafe { *p.add(target.len()) == 0 }
    } else {
        let p = (entry + 0x10) as *const u8;
        for (i, &b) in target.iter().enumerate() {
            if !ascii_ci_eq(u32::from(unsafe { *p.add(i) }), b) {
                return false;
            }
        }
        unsafe { *p.add(target.len()) == 0 }
    }
}

#[inline]
pub fn obj_class(obj: usize) -> usize {
    if obj < 0x10000 { 0 } else { unsafe { *((obj + OBJ_CLASS) as *const usize) } }
}

/// Object's FName including `_N` suffix when instance number is non-zero.
pub fn obj_name(obj: usize) -> String {
    if obj < 0x10000 {
        return String::new();
    }
    let idx = unsafe { *((obj + OBJ_NAME) as *const i32) };
    let num = unsafe { *((obj + OBJ_NAME + 4) as *const i32) };
    let base = name(idx).unwrap_or_default();
    if num > 0 { format!("{base}_{}", num - 1) } else { base }
}

pub fn class_name(obj: usize) -> String {
    let cls = obj_class(obj);
    if cls < 0x10000 {
        return String::new();
    }
    name(unsafe { *((cls + OBJ_NAME) as *const i32) }).unwrap_or_default()
}

pub fn class_chain(cls: usize) -> Vec<usize> {
    let mut out = Vec::new();
    let mut c = cls;
    while c >= 0x10000 && out.len() < 64 {
        out.push(c);
        c = unsafe { *((c + STRUCT_SUPER) as *const usize) };
    }
    out
}

pub fn own_functions(cls: usize) -> Vec<usize> {
    let mut out = Vec::new();
    let mut f = unsafe { *((cls + STRUCT_CHILDREN) as *const usize) };
    while f >= 0x10000 && out.len() < 4096 {
        if obj_name(obj_class(f)) == "Function" {
            out.push(f);
        }
        f = unsafe { *((f + FIELD_NEXT) as *const usize) };
    }
    out
}

/// Per (class, field name) lookups, filled on first use.
type FieldCache<T> = Mutex<Option<HashMap<(usize, &'static str), T>>>;
static OFFSET_CACHE: FieldCache<Option<usize>> = Mutex::new(None);
static BOOL_CACHE: FieldCache<Option<(usize, u8)>> = Mutex::new(None);
static ISA_CACHE: Mutex<Option<HashMap<(usize, &'static str), bool>>> = Mutex::new(None);

/// True when `obj` is an instance of `target_class` or any subclass (cached per `UClass*`).
pub fn is_a(obj: usize, target_class: &'static str) -> bool {
    let class = obj_class(obj);
    if class < 0x10000 {
        return false;
    }
    let mut g = ISA_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    *g.get_or_insert_with(HashMap::new).entry((class, target_class)).or_insert_with(|| {
        let mut cur = class;
        for _ in 0..64 {
            if cur < 0x10000 {
                return false;
            }
            if fname_eq_ascii(unsafe { *((cur + OBJ_NAME) as *const i32) }, target_class.as_bytes()) {
                return true;
            }
            cur = unsafe { *((cur + STRUCT_SUPER) as *const usize) };
        }
        false
    })
}

/// Reflected byte offset of `field` on `obj`'s class (cached per `UClass*`).
pub fn offset(obj: usize, field: &'static str) -> Option<usize> {
    let class = obj_class(obj);
    if class < 0x10000 {
        return None;
    }
    let mut g = OFFSET_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    *g.get_or_insert_with(HashMap::new).entry((class, field)).or_insert_with(|| {
        let mut p = unsafe { *((class + STRUCT_PROPERTY_LINK) as *const usize) };
        for _ in 0..8192 {
            if p < 0x10000 {
                return None;
            }
            if fname_eq_ascii(unsafe { *((p + FIELD_NAME) as *const i32) }, field.as_bytes()) {
                let off = unsafe { *((p + PROP_OFFSET) as *const i32) };
                return (off >= 0).then_some(off as usize);
            }
            p = unsafe { *((p + PROP_LINK_NEXT) as *const usize) };
        }
        None
    })
}

/// Zero-allocation reflected byte offset lookup by ASCII name bytes.
pub fn uprop_offset_ascii(obj: usize, field: &[u8]) -> Option<usize> {
    let class = obj_class(obj);
    if class < 0x10000 {
        return None;
    }
    let mut prop = unsafe { *((class + STRUCT_PROPERTY_LINK) as *const usize) };
    for _ in 0..8192 {
        if prop < 0x10000 {
            return None;
        }
        if fname_eq_ascii(unsafe { *((prop + FIELD_NAME) as *const i32) }, field) {
            return usize::try_from(unsafe { *((prop + PROP_OFFSET) as *const i32) }).ok();
        }
        prop = unsafe { *((prop + PROP_LINK_NEXT) as *const usize) };
    }
    None
}

/// Case-insensitive property descriptor lookup returning `(prop_ptr, prop_class, offset, array_dim)`.
pub fn find_prop_ci(obj: usize, field: &str) -> Option<(usize, String, usize, i32)> {
    let class = obj_class(obj);
    if class < 0x10000 {
        return None;
    }
    let mut p = unsafe { *((class + STRUCT_PROPERTY_LINK) as *const usize) };
    for _ in 0..8192 {
        if p < 0x10000 {
            return None;
        }
        if name(unsafe { *((p + FIELD_NAME) as *const i32) })
            .as_deref()
            .is_some_and(|n| n.eq_ignore_ascii_case(field))
        {
            let off = unsafe { *((p + PROP_OFFSET) as *const i32) };
            let dim = unsafe { *((p + PROP_ARRAY_DIM) as *const i32) };
            return (off >= 0).then(|| (p, class_name(p), off as usize, dim.max(1)));
        }
        p = unsafe { *((p + PROP_LINK_NEXT) as *const usize) };
    }
    None
}

/// Reads a reflected field as `T`. Unaligned: a field's offset only has its own type's alignment
/// (`UPrimalItem::ItemID`, an `FItemNetID` of two `u32`s at +0x254, is read as one `u64`).
pub fn get<T: Copy>(obj: usize, field: &'static str) -> Option<T> {
    offset(obj, field).map(|o| unsafe { std::ptr::read_unaligned((obj + o) as *const T) })
}

/// Copy a reflected TArray<uint32> on the game thread. Reject stale or
/// unexpected layouts instead of interpreting object pointers as IDs.
pub fn u32_array(obj: usize, field: &str, limit: usize) -> Option<Vec<u32>> {
    copy_array(obj, field, "UInt32Property", limit)
}

/// Preserve null slots when reading references. Use only during the current game tick.
pub fn object_array(obj: usize, field: &str, limit: usize) -> Option<Vec<usize>> {
    copy_array(obj, field, "ObjectProperty", limit)
}

fn copy_array<T: Copy>(obj: usize, field: &str, expected: &str, limit: usize) -> Option<Vec<T>> {
    let (prop, kind, off, dim) = find_prop_ci(obj, field)?;
    if kind != "ArrayProperty" || dim != 1 { return None; }
    let inner = unsafe { *((prop + ARRAY_INNER) as *const usize) };
    if !crate::ue::is_canonical_ptr(inner) || class_name(inner) != expected
        || unsafe { *((inner + PROP_ELEM_SIZE) as *const i32) } != std::mem::size_of::<T>() as i32 { return None; }
    let a = unsafe { &*((obj + off) as *const crate::ue::TArray<T>) };
    let len = usize::try_from(a.num).ok()?;
    if len > limit || a.num > a.max { return None; }
    if len == 0 { return Some(vec![]); }
    if !crate::ue::is_canonical_ptr(a.data as usize) || !a.data.is_aligned() { return None; }
    Some(unsafe { std::slice::from_raw_parts(a.data, len) }.to_vec())
}

pub fn set<T: Copy>(obj: usize, field: &'static str, val: T) -> bool {
    let Some(o) = offset(obj, field) else { return false };
    unsafe { *((obj + o) as *mut T) = val };
    true
}

/// Resolves a `UBoolProperty` to `(byte_offset, byte_mask)` on `obj`'s class (cached).
pub fn bool_spec(obj: usize, field: &'static str) -> Option<(usize, u8)> {
    let class = obj_class(obj);
    if class < 0x10000 {
        return None;
    }
    let mut g = BOOL_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    *g.get_or_insert_with(HashMap::new).entry((class, field)).or_insert_with(|| {
        let mut p = unsafe { *((class + STRUCT_PROPERTY_LINK) as *const usize) };
        for _ in 0..8192 {
            if p < 0x10000 {
                return None;
            }
            if fname_eq_ascii(unsafe { *((p + FIELD_NAME) as *const i32) }, field.as_bytes()) {
                let base = unsafe { *((p + PROP_OFFSET) as *const i32) };
                if base < 0 {
                    return None;
                }
                let byte_off = unsafe { *((p + BOOL_BYTE_OFFSET) as *const u8) } as usize;
                let byte_mask = unsafe { *((p + BOOL_BYTE_MASK) as *const u8) };
                return (byte_mask != 0).then_some((base as usize + byte_off, byte_mask));
            }
            p = unsafe { *((p + PROP_LINK_NEXT) as *const usize) };
        }
        None
    })
}

pub fn get_bool(obj: usize, field: &'static str) -> Option<bool> {
    let (off, mask) = bool_spec(obj, field)?;
    Some((unsafe { *((obj + off) as *const u8) } & mask) != 0)
}

/// Sets a reflected `UBoolProperty` bitfield on `obj` cleanly using its exact byte offset & mask.
pub fn set_bool(obj: usize, field: &'static str, val: bool) -> bool {
    let Some((off, mask)) = bool_spec(obj, field) else {
        return false;
    };
    let ptr = (obj + off) as *mut u8;
    unsafe {
        let cur = *ptr;
        *ptr = if val { cur | mask } else { cur & !mask };
    }
    true
}

pub fn get_fstring(obj: usize, field: &'static str) -> Option<String> {
    let off = offset(obj, field)?;
    Some(unsafe { read_fstring_max(obj + off, 4096) })
}

pub fn get_fname(obj: usize, field: &'static str) -> Option<String> {
    let idx: i32 = get(obj, field)?;
    name(idx)
}

/// Finds a `UProperty*` by name on a `UStruct*` (including `UFunction*` parameter lists).
pub fn property(ustruct: usize, field: &str) -> usize {
    if ustruct < 0x10000 {
        return 0;
    }
    let mut p = unsafe { *((ustruct + STRUCT_PROPERTY_LINK) as *const usize) };
    for _ in 0..4096 {
        if p < 0x10000 || fname_eq_ascii(unsafe { *((p + FIELD_NAME) as *const i32) }, field.as_bytes()) {
            return p;
        }
        p = unsafe { *((p + PROP_LINK_NEXT) as *const usize) };
    }
    0
}

/// For a `TArray<FStruct>` property on `obj`, returns `(array_offset, elem_size, inner_ustruct)`.
pub fn struct_array_info(obj: usize, field: &'static str) -> Option<(usize, usize, usize)> {
    let class = obj_class(obj);
    if class < 0x10000 {
        return None;
    }
    let mut p = unsafe { *((class + STRUCT_PROPERTY_LINK) as *const usize) };
    for _ in 0..8192 {
        if p < 0x10000 {
            return None;
        }
        if fname_eq_ascii(unsafe { *((p + FIELD_NAME) as *const i32) }, field.as_bytes()) {
            let off = unsafe { *((p + PROP_OFFSET) as *const i32) };
            let inner = unsafe { *((p + ARRAY_INNER) as *const usize) };
            if off < 0 || inner < 0x10000 {
                return None;
            }
            let elem_size = unsafe { *((inner + PROP_ELEM_SIZE) as *const i32) };
            let ustruct = unsafe { *((inner + STRUCT_PROP_STRUCT) as *const usize) };
            return (elem_size > 0 && ustruct >= 0x10000).then_some((off as usize, elem_size as usize, ustruct));
        }
        p = unsafe { *((p + PROP_LINK_NEXT) as *const usize) };
    }
    None
}

pub fn struct_field_offset(ustruct: usize, field: &'static str) -> Option<usize> {
    let p = property(ustruct, field);
    if p < 0x10000 {
        return None;
    }
    let off = unsafe { *((p + PROP_OFFSET) as *const i32) };
    (off >= 0).then_some(off as usize)
}

pub fn struct_bool_spec(ustruct: usize, field: &'static str) -> Option<(usize, u8)> {
    let p = property(ustruct, field);
    if p < 0x10000 {
        return None;
    }
    let base = unsafe { *((p + PROP_OFFSET) as *const i32) };
    if base < 0 {
        return None;
    }
    let byte_off = unsafe { *((p + BOOL_BYTE_OFFSET) as *const u8) } as usize;
    let byte_mask = unsafe { *((p + BOOL_BYTE_MASK) as *const u8) };
    (byte_mask != 0).then_some((base as usize + byte_off, byte_mask))
}

/// Reads any reflected UE4 property on `obj` as a human-readable string (arrays and bool bitfields included).
pub fn read_prop_string(obj: usize, field: &str) -> Option<String> {
    let (prop, pclass, off, dim) = find_prop_ci(obj, field)?;
    let addr = obj + off;
    match pclass.as_str() {
        "FloatProperty" => {
            if dim > 1 {
                let vals: Vec<String> = (0..dim.min(16) as usize)
                    .map(|i| format!("{:.3}", unsafe { *((addr + i * 4) as *const f32) }))
                    .collect();
                Some(format!("[{}]", vals.join(", ")))
            } else {
                Some(format!("{:.4}", unsafe { *(addr as *const f32) }))
            }
        }
        "DoubleProperty" => Some(format!("{:.4}", unsafe { *(addr as *const f64) })),
        "IntProperty" => Some(format!("{}", unsafe { *(addr as *const i32) })),
        "UInt32Property" => Some(format!("{}", unsafe { *(addr as *const u32) })),
        "UInt16Property" => Some(format!("{}", unsafe { *(addr as *const u16) })),
        "Int16Property" => Some(format!("{}", unsafe { *(addr as *const i16) })),
        "Int64Property" => Some(format!("{}", unsafe { *(addr as *const i64) })),
        "ByteProperty" => Some(format!("{}", unsafe { *(addr as *const u8) })),
        "BoolProperty" => {
            let boff = unsafe { *((prop + BOOL_BYTE_OFFSET) as *const u8) } as usize;
            let mask = unsafe { *((prop + BOOL_BYTE_MASK) as *const u8) };
            Some(if (unsafe { *((addr + boff) as *const u8) } & mask) != 0 { "true".into() } else { "false".into() })
        }
        "StrProperty" => Some(unsafe { read_fstring(addr) }),
        "NameProperty" => {
            let idx = unsafe { *(addr as *const i32) };
            Some(name(idx).unwrap_or_else(|| "None".into()))
        }
        "ObjectProperty" | "ClassProperty" | "AssetClassProperty" => {
            let ptr = unsafe { *(addr as *const usize) };
            if ptr == 0 {
                Some("None".into())
            } else {
                Some(format!("{} ({})", obj_name(ptr), class_name(ptr)))
            }
        }
        "ArrayProperty" => {
            let num = unsafe { *((addr + 8) as *const i32) };
            Some(format!("TArray(len={})", num.max(0)))
        }
        other => Some(format!("<{other} @+{off:#x}>")),
    }
}

/// One value to write: the property's lower-case name, its index in a fixed array, the text, and the setting it comes from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Setting {
    pub prop: String,
    pub index: Option<usize>,
    pub value: String,
    pub from: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scalar {
    Float,
    Double,
    Int,
    Byte,
    /// The bit this flag has in its byte.
    Bool(u8),
}

/// Where [`apply_scalar_uprops`] wrote a setting, so it can be read back later.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Written {
    pub from: String,
    /// The property as the engine spells it, with its index in a fixed array.
    pub label: String,
    pub addr: usize,
    pub kind: Scalar,
    pub want: String,
    /// The engine accepted the text.
    pub taken: bool,
}

impl Written {
    /// What memory holds now when it is not what was asked for.
    ///
    /// # Safety
    /// `addr` still points into the live object it was written on.
    pub unsafe fn differs(&self) -> Option<String> {
        let number = self.want.trim().parse::<f64>();
        let near = |got: f64| number.as_ref().is_ok_and(|w| (got - w).abs() <= 1e-4 * w.abs().max(1.0));
        let rounded = |got: f64| number.as_ref().is_ok_and(|w| got == w.round());
        let (same, got) = unsafe {
            match self.kind {
                Scalar::Float => { let v = *(self.addr as *const f32); (near(f64::from(v)), v.to_string()) }
                Scalar::Double => { let v = *(self.addr as *const f64); (near(v), v.to_string()) }
                Scalar::Int => { let v = *(self.addr as *const i32); (rounded(f64::from(v)), v.to_string()) }
                Scalar::Byte => { let v = *(self.addr as *const u8); (rounded(f64::from(v)), v.to_string()) }
                Scalar::Bool(mask) => {
                    let v = *(self.addr as *const u8) & mask != 0;
                    let want = self.want.trim();
                    (v == (want.eq_ignore_ascii_case("true") || want == "1"), if v { "True".into() } else { "False".into() })
                }
            }
        };
        (!same).then_some(got)
    }
}

/// Writes matching scalar UProperties (`Float`/`Bool`/`Int`/`Byte`/`Double`, including fixed
/// arrays) onto `obj` via UE4's virtual `UProperty::ImportText_Internal` (`vtable +0x278`).
///
/// # Safety
/// Must run on the game thread with a valid `UObject*`.
pub unsafe fn apply_scalar_uprops(obj: usize, settings: &[Setting]) -> Vec<Written> {
    let mut written = Vec::new();
    if !unsafe { is_valid_uobj(obj) } {
        return written;
    }
    let cls = obj_class(obj);
    if cls < 0x10000 {
        return written;
    }
    let gwarn = unsafe { *(GWARN as *const usize) };
    let mut prop = unsafe { *((cls + STRUCT_PROPERTY_LINK) as *const usize) };
    let mut steps = 0usize;
    while prop >= 0x10000 && steps < 8192 {
        steps += 1;
        let next = unsafe { *((prop + PROP_LINK_NEXT) as *const usize) };
        let pcls = obj_class(prop);
        let class = if pcls >= 0x10000 { name(unsafe { *((pcls + FIELD_NAME) as *const i32) }) } else { None };
        let kind = match class.as_deref() {
            Some("FloatProperty") => Some(Scalar::Float),
            Some("DoubleProperty") => Some(Scalar::Double),
            Some("IntProperty") => Some(Scalar::Int),
            Some("ByteProperty") => Some(Scalar::Byte),
            Some("BoolProperty") => Some(Scalar::Bool(unsafe { *((prop + BOOL_BYTE_MASK) as *const u8) })),
            _ => None,
        };
        if let Some(kind) = kind
            && let Some(pname) = name(unsafe { *((prop + FIELD_NAME) as *const i32) })
        {
            let pname_l = pname.to_ascii_lowercase();
            let pname_nob = pname_l.strip_prefix('b').unwrap_or(&pname_l);
            let array_dim = unsafe { *((prop + PROP_ARRAY_DIM) as *const i32) }.max(1) as usize;
            let elem_size = unsafe { *((prop + PROP_ELEM_SIZE) as *const i32) }.max(0) as usize;
            let off = unsafe { *((prop + PROP_OFFSET) as *const i32) };
            if off >= 0 && elem_size > 0 {
                let vt = unsafe { *(prop as *const *const usize) };
                let import_fn: extern "C" fn(usize, *const u32, usize, i32, usize, usize) -> *const u32 =
                    unsafe { std::mem::transmute(*vt.byte_add(PROP_IMPORT_TEXT_VTABLE)) };
                for s in settings {
                    let matched = s.prop == pname_l
                        || s.prop == pname_nob
                        || (s.prop.starts_with('b') && &s.prop[1..] == pname_nob);
                    let idx = s.index.unwrap_or(0);
                    if !matched || idx >= array_dim {
                        continue;
                    }
                    let whole = matches!(kind, Scalar::Int | Scalar::Byte) && s.value.contains('.');
                    let text = match s.value.parse::<f64>() {
                        Ok(v) if whole => format!("{}", v.round() as i64),
                        _ => s.value.clone(),
                    };
                    let data_ptr = obj + (off as usize) + idx * elem_size;
                    let wide: Vec<u32> = text.chars().map(|c| c as u32).chain([0]).collect();
                    let res = import_fn(prop, wide.as_ptr(), data_ptr, 0, obj, gwarn);
                    let bit = if matches!(kind, Scalar::Bool(_)) { usize::from(unsafe { *((prop + BOOL_BYTE_OFFSET) as *const u8) }) } else { 0 };
                    written.push(Written {
                        from: s.from.clone(),
                        label: s.index.map_or_else(|| pname.clone(), |i| format!("{pname}[{i}]")),
                        addr: data_ptr + bit,
                        kind,
                        want: s.value.clone(),
                        taken: !res.is_null(),
                    });
                }
            }
        }
        prop = next;
    }
    written
}

#[cfg(test)]
mod name_case_tests {
    use super::ascii_ci_eq;

    #[test]
    fn field_names_match_whatever_spelling_the_engine_kept() {
        let kept = "ItemId";
        assert!("ItemID".bytes().zip(kept.bytes()).all(|(b, c)| ascii_ci_eq(u32::from(c), b)));
        assert!(!ascii_ci_eq(u32::from(b'x'), b'y'));
        assert!(!ascii_ci_eq(0x130, b'i'), "non-ASCII never folds");
    }
}

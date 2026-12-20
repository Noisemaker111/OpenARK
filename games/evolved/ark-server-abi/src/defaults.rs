//! Class defaults as a running server holds them, for module 2 step 3 of the native server: every
//! content class's default object (`/Game/...`), with each property whose value differs from the
//! parent class's default object (or, for a property the class adds, from a zeroed value), in the
//! form `ark_contracts::class_defaults` defines and `arkpkg defaults` checks the packages' decoded
//! values against. A stock server's defaults must come out of the packages with identical values.
use crate::offsets::{
    ARRAY_INNER, BOOL_BYTE_MASK, BOOL_BYTE_OFFSET, CLASS_CDO, FIELD_NAME, OBJ_CLASS, OBJ_NAME,
    OBJ_OUTER, PROP_ARRAY_DIM, PROP_ELEM_SIZE, PROP_FLAGS, PROP_LINK_NEXT, PROP_OFFSET, STRUCT_PROPERTIES_SIZE,
    STRUCT_PROPERTY_LINK, STRUCT_PROP_STRUCT, STRUCT_SUPER,
};
#[cfg(doc)]
use ark_contracts::class_defaults::parse_request;
use ark_contracts::class_defaults::{Value, hex, object_line, quote, value_line};
use std::collections::HashSet;
use std::fmt::Write;

/// `RF_ClassDefaultObject`.
pub const RF_CLASS_DEFAULT_OBJECT: u32 = 0x10;
/// `UByteProperty::Enum` and `UObjectPropertyBase::PropertyClass`: the first slot after `UProperty`.
pub(crate) const PROP_REF: usize = 0x70;
/// `UEnum::Names` (`TArray<FName>`; `UEnum::Serialize` 0x1f87b30 writes it from here).
pub(crate) const ENUM_NAMES: usize = 0x40;
/// `FAssetPtr`: weak pointer, tag, then the `FStringAssetReference` path.
const ASSET_PATH: usize = 0x10;
const ASSET_PTR_SIZE: i32 = 0x20;
/// Struct and array nesting no class reaches; deeper memory is reported as `?`.
const MAX_DEPTH: usize = 32;
/// Elements a dynamic array is read to; a larger count is reported as `?`.
const MAX_ELEMENTS: i32 = 1 << 20;

pub(crate) fn ok(p: usize) -> bool {
    (0x10000..1 << 47).contains(&p) && p.is_multiple_of(8)
}

/// # Safety
/// `a` must be readable for `size_of::<T>()` bytes.
pub(crate) unsafe fn rd<T: Copy>(a: usize) -> T {
    unsafe { std::ptr::read_unaligned(a as *const T) }
}

/// One value: key, property class, property flags, value.
pub type Line = Value;

/// Reads values out of engine memory; `names` resolves `FName` indices (the server's name table,
/// or a test's).
pub struct Dumper<'a> {
    pub names: &'a dyn Fn(i32) -> Option<String>,
}

impl Dumper<'_> {
    fn fname(&self, index: i32, number: i32) -> String {
        let base = (self.names)(index).unwrap_or_else(|| format!("<name {index}>"));
        if number > 0 { format!("{base}_{}", number - 1) } else { base }
    }

    /// # Safety
    /// `obj` is 0 or a live object.
    pub unsafe fn name_of(&self, obj: usize) -> String {
        if !ok(obj) {
            return "None".into();
        }
        unsafe { self.fname(rd(obj + OBJ_NAME), rd(obj + OBJ_NAME + 4)) }
    }

    /// The object's path from its outermost package down, `.` between every level; `None` for null.
    ///
    /// # Safety
    /// `obj` is 0 or a live object.
    pub unsafe fn path(&self, obj: usize) -> String {
        if !ok(obj) {
            return "None".into();
        }
        let mut parts = Vec::new();
        let mut o = obj;
        while ok(o) && parts.len() < 64 {
            parts.push(unsafe { self.name_of(o) });
            o = unsafe { rd(o + OBJ_OUTER) };
        }
        parts.reverse();
        parts.join(".")
    }

    /// The name of `obj` when it is a native script package (an outermost `Package` named
    /// `/Script/...`).
    ///
    /// # Safety
    /// `obj` is 0 or a live object.
    pub unsafe fn script_package(&self, obj: usize) -> Option<String> {
        if !ok(obj) || unsafe { rd::<usize>(obj + OBJ_OUTER) } != 0 {
            return None;
        }
        let name = unsafe { self.name_of(obj) };
        (name.starts_with("/Script/") && unsafe { self.name_of(rd(obj + OBJ_CLASS)) } == "Package").then_some(name)
    }

    /// The path of `obj` when it is a native class: a `Class` whose outer is a script package
    /// (`/Script/Engine.Actor`). Blueprint classes are `BlueprintGeneratedClass`es in content packages.
    ///
    /// # Safety
    /// `obj` is 0 or a live object.
    pub unsafe fn native_class(&self, obj: usize) -> Option<String> {
        if !ok(obj) || unsafe { self.name_of(rd(obj + OBJ_CLASS)) } != "Class" {
            return None;
        }
        unsafe { self.script_package(rd(obj + OBJ_OUTER)) }?;
        Some(unsafe { self.path(obj) })
    }

    /// A property's class name (`FloatProperty`, ...).
    unsafe fn kind(&self, prop: usize) -> String {
        unsafe { self.name_of(rd(prop + OBJ_CLASS)) }
    }

    /// A struct's or class's properties, own and inherited (`PropertyLink`).
    unsafe fn props(&self, s: usize) -> Vec<usize> {
        let mut out = Vec::new();
        let mut p: usize = unsafe { rd(s + STRUCT_PROPERTY_LINK) };
        while ok(p) && out.len() < 16384 {
            out.push(p);
            p = unsafe { rd(p + PROP_LINK_NEXT) };
        }
        out
    }

    unsafe fn layout(&self, prop: usize) -> (usize, usize, usize) {
        unsafe {
            let off = usize::try_from(rd::<i32>(prop + PROP_OFFSET)).unwrap_or(0);
            let size = usize::try_from(rd::<i32>(prop + PROP_ELEM_SIZE)).unwrap_or(0);
            let dim = usize::try_from(rd::<i32>(prop + PROP_ARRAY_DIM)).unwrap_or(1).max(1);
            (off, size, dim)
        }
    }

    /// Every element of `prop` in the object or struct at `container`, under `prefix`.
    ///
    /// # Safety
    /// `prop` is a property of the struct `container` holds.
    pub unsafe fn property(&self, prop: usize, container: usize, prefix: &str, out: &mut Vec<Line>) {
        let (off, size, dim) = unsafe { self.layout(prop) };
        let kind = unsafe { self.kind(prop) };
        let name = unsafe { self.fname(rd(prop + FIELD_NAME), rd(prop + FIELD_NAME + 4)) };
        let flags: u64 = unsafe { rd(prop + PROP_FLAGS) };
        for i in 0..dim {
            let key = if i == 0 { format!("{prefix}{name}") } else { format!("{prefix}{name}#{i}") };
            unsafe { self.value(prop, &kind, flags, container + off + i * size, key, out, 0) };
        }
    }

    /// The bytes `SerializeBin` saves the struct `s` at `addr` as, when every member is a plain
    /// number (enum bytes, bools, names, objects and containers save differently from memory).
    unsafe fn plain_bytes(&self, s: usize, addr: usize, depth: usize) -> Option<Vec<u8>> {
        if depth > MAX_DEPTH {
            return None;
        }
        let mut out = Vec::new();
        for m in unsafe { self.props(s) } {
            let (off, size, dim) = unsafe { self.layout(m) };
            match unsafe { self.kind(m) }.as_str() {
                "Int8Property" | "Int16Property" | "IntProperty" | "Int64Property" | "UInt16Property" | "UInt32Property"
                | "UInt64Property" | "FloatProperty" | "DoubleProperty" => {
                    out.extend_from_slice(unsafe { std::slice::from_raw_parts((addr + off) as *const u8, size * dim) })
                }
                "ByteProperty" if !ok(unsafe { rd(m + PROP_REF) }) => {
                    out.extend_from_slice(unsafe { std::slice::from_raw_parts((addr + off) as *const u8, size * dim) })
                }
                "StructProperty" => {
                    let inner: usize = unsafe { rd(m + STRUCT_PROP_STRUCT) };
                    for i in 0..dim {
                        out.extend(unsafe { self.plain_bytes(inner, addr + off + i * size, depth + 1) }?);
                    }
                }
                _ => return None,
            }
        }
        Some(out)
    }

    #[allow(clippy::too_many_arguments)]
    unsafe fn value(&self, prop: usize, kind: &str, flags: u64, addr: usize, key: String, out: &mut Vec<Line>, depth: usize) {
        let v = if depth > MAX_DEPTH {
            "?".to_string()
        } else {
            match kind {
                "BoolProperty" => unsafe {
                    let byte: u8 = rd(prop + BOOL_BYTE_OFFSET);
                    let mask: u8 = rd(prop + BOOL_BYTE_MASK);
                    (rd::<u8>(addr + usize::from(byte)) & mask != 0).to_string()
                },
                "ByteProperty" => unsafe {
                    let b: u8 = rd(addr);
                    let e: usize = rd(prop + PROP_REF);
                    if ok(e) { self.enumerator(e, b) } else { b.to_string() }
                },
                "Int8Property" => unsafe { rd::<i8>(addr) }.to_string(),
                "Int16Property" => unsafe { rd::<i16>(addr) }.to_string(),
                "IntProperty" => unsafe { rd::<i32>(addr) }.to_string(),
                "Int64Property" => unsafe { rd::<i64>(addr) }.to_string(),
                "UInt16Property" => unsafe { rd::<u16>(addr) }.to_string(),
                "UInt32Property" => unsafe { rd::<u32>(addr) }.to_string(),
                "UInt64Property" => unsafe { rd::<u64>(addr) }.to_string(),
                "FloatProperty" => format!("0x{:08x}", unsafe { rd::<u32>(addr) }),
                "DoubleProperty" => format!("0x{:016x}", unsafe { rd::<u64>(addr) }),
                "NameProperty" => unsafe { self.fname(rd(addr), rd(addr + 4)) },
                "StrProperty" => quote(&unsafe { self.string(addr) }.unwrap_or_default()),
                "ObjectProperty" | "ClassProperty" | "InterfaceProperty" => unsafe { self.path(rd(addr)) },
                "AssetObjectProperty" | "AssetClassProperty" if unsafe { rd::<i32>(prop + PROP_ELEM_SIZE) } == ASSET_PTR_SIZE => {
                    unsafe { self.string(addr + ASSET_PATH) }.map_or("?".into(), |s| quote(&s))
                }
                "StructProperty" => {
                    let s: usize = unsafe { rd(prop + STRUCT_PROP_STRUCT) };
                    let mut head = format!("struct {}", unsafe { self.name_of(s) });
                    if let Some(b) = unsafe { self.plain_bytes(s, addr, depth) } {
                        let _ = write!(head, " bin={}", hex(&b));
                    }
                    out.push(Value { key: key.clone(), kind: kind.to_string(), flags, value: head });
                    for m in unsafe { self.props(s) } {
                        let (off, size, dim) = unsafe { self.layout(m) };
                        let (mkind, mflags) = (unsafe { self.kind(m) }, unsafe { rd::<u64>(m + PROP_FLAGS) });
                        let mname = unsafe { self.fname(rd(m + FIELD_NAME), rd(m + FIELD_NAME + 4)) };
                        for i in 0..dim {
                            let mkey = if i == 0 { format!("{key}.{mname}") } else { format!("{key}.{mname}#{i}") };
                            unsafe { self.value(m, &mkind, mflags, addr + off + i * size, mkey, out, depth + 1) };
                        }
                    }
                    return;
                }
                "ArrayProperty" => {
                    let (data, n): (usize, i32) = unsafe { (rd(addr), rd(addr + 8)) };
                    if !(0..=MAX_ELEMENTS).contains(&n) || (n > 0 && !ok(data)) {
                        "?".to_string()
                    } else {
                        out.push(Value { key: key.clone(), kind: kind.to_string(), flags, value: format!("n={n}") });
                        let inner: usize = unsafe { rd(prop + ARRAY_INNER) };
                        let (ikind, iflags) = (unsafe { self.kind(inner) }, unsafe { rd::<u64>(inner + PROP_FLAGS) });
                        let isize = usize::try_from(unsafe { rd::<i32>(inner + PROP_ELEM_SIZE) }).unwrap_or(0);
                        for i in 0..n as usize {
                            unsafe { self.value(inner, &ikind, iflags, data + i * isize, format!("{key}[{i}]"), out, depth + 1) };
                        }
                        return;
                    }
                }
                _ => "?".to_string(),
            }
        };
        out.push(Value { key, kind: kind.to_string(), flags, value: v });
    }

    /// `UEnum::Names[b]`, or `<b>` past the end (`?` when the byte property's enum slot holds no enum).
    unsafe fn enumerator(&self, e: usize, b: u8) -> String {
        if !unsafe { self.kind(e) }.ends_with("Enum") {
            return "?".into();
        }
        let (data, n): (usize, i32) = unsafe { (rd(e + ENUM_NAMES), rd(e + ENUM_NAMES + 8)) };
        if i32::from(b) < n && ok(data) {
            let at = data + usize::from(b) * 8;
            unsafe { self.fname(rd(at), rd(at + 4)) }
        } else {
            format!("<{b}>")
        }
    }

    /// An `FString` (UTF-32 `TCHAR`s on Linux) without its terminator.
    unsafe fn string(&self, addr: usize) -> Option<String> {
        let (data, n): (usize, i32) = unsafe { (rd(addr), rd(addr + 8)) };
        if n <= 1 {
            return Some(String::new());
        }
        if !ok(data & !7) || n > MAX_ELEMENTS {
            return None;
        }
        Some((0..(n - 1) as usize).map(|i| char::from_u32(unsafe { rd::<u32>(data + i * 4) }).unwrap_or('\u{fffd}')).collect())
    }

    /// The `C`/`V` lines of the default object at `path`: every value of the properties `wanted`
    /// names (lowercased, as [`parse_request`] gives them), and of the others those that differ
    /// from the parent class's default object, or from zero for properties its class adds.
    ///
    /// # Safety
    /// `cdo` is a live class default object and nothing changes it while this runs.
    pub unsafe fn default_object(&self, cdo: usize, path: &str, wanted: Option<&HashSet<String>>, text: &mut String) -> usize {
        let class: usize = unsafe { rd(cdo + OBJ_CLASS) };
        let sup: usize = unsafe { rd(class + STRUCT_SUPER) };
        let parent: usize = if ok(sup) { unsafe { rd(sup + CLASS_CDO) } } else { 0 };
        let inherited: HashSet<usize> = if ok(sup) { unsafe { self.props(sup) }.into_iter().collect() } else { HashSet::new() };
        let size = usize::try_from(unsafe { rd::<i32>(class + STRUCT_PROPERTIES_SIZE) }).unwrap_or(0);
        let zero = vec![0u64; size.div_ceil(8) + 1];
        text.push_str(&object_line(path));
        let mut values = 0;
        for p in unsafe { self.props(class) } {
            let mut mine = Vec::new();
            unsafe { self.property(p, cdo, "", &mut mine) };
            let name = unsafe { self.fname(rd(p + FIELD_NAME), rd(p + FIELD_NAME + 4)) };
            if !wanted.is_some_and(|w| w.contains(&name.to_ascii_lowercase())) {
                let base_at = if inherited.contains(&p) && ok(parent) { parent } else { zero.as_ptr() as usize };
                let mut base = Vec::new();
                unsafe { self.property(p, base_at, "", &mut base) };
                if mine == base {
                    continue;
                }
            }
            values += mine.len();
            mine.iter().for_each(|v| text.push_str(&value_line(v)));
        }
        values
    }
}

/// Every live object in the server's object array (unreachable and pending-kill ones skipped).
///
/// # Safety
/// Only in the server exe, on the game thread (nothing may load or collect objects meanwhile).
#[cfg(target_os = "linux")]
pub(crate) unsafe fn live_objects() -> impl Iterator<Item = usize> {
    use crate::offsets::{DEAD_FLAGS, GUOBJECT_CHUNKS, GUOBJECT_NUM, OBJ_FLAGS};
    use crate::prefetch::object_item;
    let (chunks, num): (usize, i32) = unsafe { (rd(GUOBJECT_CHUNKS), rd(GUOBJECT_NUM)) };
    (0..num).filter_map(move |i| {
        let item = unsafe { object_item(chunks, num, i) };
        let obj: usize = if item == 0 { 0 } else { unsafe { rd(item) } };
        (ok(obj) && unsafe { rd::<u32>(obj + OBJ_FLAGS) } & DEAD_FLAGS == 0).then_some(obj)
    })
}

/// The server's native classes, then every live content default object in its object
/// array as [`Dumper::default_object`] writes them, with the properties `request` names for each
/// ([`parse_request`]): the text, the number of default objects and of values.
///
/// # Safety
/// Only in the server exe, on the game thread (nothing may load or collect objects meanwhile).
#[cfg(target_os = "linux")]
pub unsafe fn dump_server(request: &std::collections::HashMap<String, HashSet<String>>) -> (String, usize, usize) {
    use crate::offsets::OBJ_FLAGS;
    use ark_contracts::class_defaults::class_line;
    let d = Dumper { names: &crate::reflect::name };
    let (mut classes, mut text, mut cdos, mut values) = (String::new(), String::new(), 0, 0);
    for obj in unsafe { live_objects() } {
        if let Some(class) = unsafe { d.native_class(obj) } {
            classes.push_str(&class_line(&class));
        }
        if unsafe { rd::<u32>(obj + OBJ_FLAGS) } & RF_CLASS_DEFAULT_OBJECT == 0 {
            continue;
        }
        let path = unsafe { d.path(obj) };
        if !path.starts_with("/Game/") {
            continue;
        }
        cdos += 1;
        values += unsafe { d.default_object(obj, &path, request.get(&path.to_ascii_lowercase()), &mut text) };
    }
    classes.push_str(&text);
    (classes, cdos, values)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Fake engine memory: 8-byte aligned blocks that stay put.
    #[derive(Default)]
    struct Heap(Vec<Vec<u64>>);
    impl Heap {
        fn alloc(&mut self, bytes: usize) -> usize {
            self.0.push(vec![0; bytes.div_ceil(8) + 1]);
            self.0.last().unwrap().as_ptr() as usize
        }
    }
    fn put<T: Copy>(at: usize, v: T) {
        unsafe { std::ptr::write_unaligned(at as *mut T, v) }
    }

    const NAMES: &[&str] = &[
        "None", "IntProperty", "FloatProperty", "BoolProperty", "ByteProperty", "NameProperty", "StrProperty", "ObjectProperty",
        "StructProperty", "ArrayProperty", "TextProperty", "Health", "Speed", "bAlive", "Kind", "Tag", "Title", "Owner", "Loc",
        "Ints", "Label", "Vector", "X", "Y", "Z", "EKind::Small", "EKind::Big", "/Game/Dinos/Rex", "Rex_C", "Default__Rex_C",
        "/Script/Engine", "Actor", "Default__Actor", "EKind", "Class", "Enum", "Package",
    ];
    fn n(s: &str) -> i32 {
        NAMES.iter().position(|x| *x == s).unwrap() as i32
    }

    struct World {
        heap: Heap,
        kinds: std::collections::HashMap<&'static str, usize>,
    }
    impl World {
        fn obj(&mut self, name: &str, number: i32, outer: usize, class: usize, bytes: usize) -> usize {
            let o = self.heap.alloc(bytes.max(0x80));
            put(o + OBJ_NAME, n(name));
            put(o + OBJ_NAME + 4, number);
            put(o + OBJ_OUTER, outer);
            put(o + OBJ_CLASS, class);
            o
        }
        fn kind(&mut self, k: &'static str) -> usize {
            if let Some(&c) = self.kinds.get(k) {
                return c;
            }
            let c = self.obj(k, 0, 0, 0, 0x80);
            self.kinds.insert(k, c);
            c
        }
        /// A property linked after `next`: name, class, offset, element size, dim.
        fn prop(&mut self, name: &str, k: &'static str, off: i32, size: i32, next: usize) -> usize {
            let class = self.kind(k);
            let p = self.obj(name, 0, 0, class, 0x80);
            put(p + PROP_OFFSET, off);
            put(p + PROP_ELEM_SIZE, size);
            put(p + PROP_ARRAY_DIM, 1i32);
            put(p + PROP_LINK_NEXT, next);
            p
        }
    }

    /// A Blueprint class with one property of each kind over a native parent, its default object
    /// differing from the parent's in some of them: only those are written, in the shared form.
    #[test]
    fn a_default_object_lists_what_differs_from_its_parent_in_the_shared_form() {
        let mut w = World { heap: Heap::default(), kinds: Default::default() };
        let script = w.obj("/Script/Engine", 0, 0, 0, 0x80);
        let game = w.obj("/Game/Dinos/Rex", 0, 0, 0, 0x80);
        // A Vector-like struct of three floats, and an enum of two names.
        let vector = w.obj("Vector", 0, script, 0, 0x80);
        let z = w.prop("Z", "FloatProperty", 8, 4, 0);
        let y = w.prop("Y", "FloatProperty", 4, 4, z);
        let x = w.prop("X", "FloatProperty", 0, 4, y);
        put(vector + STRUCT_PROPERTY_LINK, x);
        let enum_class = w.kind("Enum");
        let ekind = w.obj("EKind", 0, script, enum_class, 0x80);
        let enames = w.heap.alloc(16);
        put(enames, n("EKind::Small"));
        put(enames + 8, n("EKind::Big"));
        put(ekind + ENUM_NAMES, enames);
        put(ekind + ENUM_NAMES + 8, 2i32);
        // Native parent: Health (int) and Speed (float).
        let speed = w.prop("Speed", "FloatProperty", 0x34, 4, 0);
        let health = w.prop("Health", "IntProperty", 0x30, 4, speed);
        let actor = w.obj("Actor", 0, script, 0, 0x100);
        put(actor + STRUCT_PROPERTY_LINK, health);
        put(actor + STRUCT_PROPERTIES_SIZE, 0x38i32);
        // The Blueprint adds the rest, linked ahead of the inherited ones.
        let label = w.prop("Label", "TextProperty", 0x98, 0x18, health);
        let inner = w.prop("None", "IntProperty", 0, 4, 0);
        let ints = w.prop("Ints", "ArrayProperty", 0x88, 16, label);
        put(ints + ARRAY_INNER, inner);
        let loc = w.prop("Loc", "StructProperty", 0x7c, 12, ints);
        put(loc + STRUCT_PROP_STRUCT, vector);
        let owner = w.prop("Owner", "ObjectProperty", 0x70, 8, loc);
        let title = w.prop("Title", "StrProperty", 0x60, 16, owner);
        let tag = w.prop("Tag", "NameProperty", 0x58, 8, title);
        let kind = w.prop("Kind", "ByteProperty", 0x3c, 1, tag);
        put(kind + PROP_REF, ekind);
        let alive = w.prop("bAlive", "BoolProperty", 0x38, 1, kind);
        put(alive + BOOL_BYTE_OFFSET, 0u8);
        put(alive + BOOL_BYTE_MASK, 4u8);
        put(alive + PROP_FLAGS, 0x4001u64);
        let rex = w.obj("Rex_C", 0, game, 0, 0x100);
        put(rex + STRUCT_SUPER, actor);
        put(rex + STRUCT_PROPERTY_LINK, alive);
        put(rex + STRUCT_PROPERTIES_SIZE, 0xb0i32);
        let parent = w.obj("Default__Actor", 0, script, actor, 0x100);
        put(actor + CLASS_CDO, parent);
        put(parent + 0x30, 100i32);
        put(parent + 0x34, 1.5f32);
        let cdo = w.obj("Default__Rex_C", 0, game, rex, 0x100);
        put(cdo + 0x30, 100i32); // same as the parent: not written
        put(cdo + 0x34, 2.5f32);
        put(cdo + 0x38, 0b100u8);
        put(cdo + 0x3c, 1u8);
        put(cdo + 0x58, n("Rex_C"));
        put(cdo + 0x5c, 3i32);
        let chars = w.heap.alloc(16);
        for (i, c) in "a\"b".chars().chain(['\0']).enumerate() {
            put(chars + i * 4, c as u32);
        }
        put(cdo + 0x60, chars);
        put(cdo + 0x68, 4i32);
        put(cdo + 0x70, rex);
        for (i, v) in [1.0f32, 2.0, 3.0].into_iter().enumerate() {
            put(cdo + 0x7c + i * 4, v);
        }
        let data = w.heap.alloc(8);
        put(data, 7i32);
        put(data + 4, -1i32);
        put(cdo + 0x88, data);
        put(cdo + 0x90, 2i32);
        for k in ["IntProperty", "FloatProperty", "BoolProperty", "ByteProperty", "NameProperty", "StrProperty", "ObjectProperty", "StructProperty", "ArrayProperty", "TextProperty"] {
            let _ = w.kind(k);
        }
        let names = |i: i32| NAMES.get(usize::try_from(i).ok()?).map(|s| s.to_string());
        let d = Dumper { names: &names };
        let path = unsafe { d.path(cdo) };
        let mut text = String::new();
        let values = unsafe { d.default_object(cdo, &path, None, &mut text) };
        let mut want = vec![
            "C\t/Game/Dinos/Rex.Default__Rex_C",
            "V\tbAlive\tBoolProperty\t0x4001\ttrue",
            "V\tKind\tByteProperty\t0x0\tEKind::Big",
            "V\tTag\tNameProperty\t0x0\tRex_C_2",
            "V\tTitle\tStrProperty\t0x0\t\"a\\\"b\"",
            "V\tOwner\tObjectProperty\t0x0\t/Game/Dinos/Rex.Rex_C",
            "V\tLoc\tStructProperty\t0x0\tstruct Vector bin=0000803f0000004000004040",
            "V\tLoc.X\tFloatProperty\t0x0\t0x3f800000",
            "V\tLoc.Y\tFloatProperty\t0x0\t0x40000000",
            "V\tLoc.Z\tFloatProperty\t0x0\t0x40400000",
            "V\tInts\tArrayProperty\t0x0\tn=2",
            "V\tInts[0]\tIntProperty\t0x0\t7",
            "V\tInts[1]\tIntProperty\t0x0\t-1",
            "V\tSpeed\tFloatProperty\t0x0\t0x40200000",
        ];
        assert_eq!(text.lines().collect::<Vec<_>>(), want);
        assert_eq!(values, want.len() - 1);

        // Only an outermost Package named /Script/... is a script package.
        let package = w.kind("Package");
        put(script + OBJ_CLASS, package);
        assert_eq!(unsafe { d.script_package(script) }.as_deref(), Some("/Script/Engine"));
        put(game + OBJ_CLASS, package);
        assert_eq!(unsafe { d.script_package(game) }, None);
        assert_eq!(unsafe { d.script_package(vector) }, None);
        assert_eq!(unsafe { d.script_package(0) }, None);

        // A property the request names is written even at its parent's value.
        let wanted: HashSet<String> = ["health".to_string()].into();
        let mut text = String::new();
        let values = unsafe { d.default_object(cdo, &path, Some(&wanted), &mut text) };
        want.insert(want.len() - 1, "V\tHealth\tIntProperty\t0x0\t100");
        assert_eq!(text.lines().collect::<Vec<_>>(), want);
        assert_eq!(values, want.len() - 1);

        // A native class is a Class in a script package; a class in a content package is not.
        let class = w.kind("Class");
        put(actor + OBJ_CLASS, class);
        put(rex + OBJ_CLASS, class);
        assert_eq!(unsafe { d.native_class(actor) }.as_deref(), Some("/Script/Engine.Actor"));
        assert_eq!(unsafe { d.native_class(rex) }, None);
        assert_eq!(unsafe { d.native_class(vector) }, None);
        assert_eq!(unsafe { d.native_class(0) }, None);
    }
}

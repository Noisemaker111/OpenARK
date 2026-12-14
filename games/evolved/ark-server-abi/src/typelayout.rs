//! The type layout dump ([`ark_contracts::type_layout`]): every native class and struct the server
//! holds, with its size, alignment and the offset of each property it declares, as the Linux compiler
//! laid them out. The Linux server has no debug info, so this is where the generated PDB map
//! (`openark map`) gets its Linux offsets: the Windows server PDB has the same types, but platform
//! `#if`s move some of them (`AActor` is 8 bytes shorter on Linux).
use crate::defaults::{Dumper, ok, rd};
use crate::offsets::{
    BOOL_BYTE_OFFSET, FIELD_NEXT, OBJ_CLASS, OBJ_OUTER, PROP_ARRAY_DIM, PROP_ELEM_SIZE, PROP_OFFSET, STRUCT_CHILDREN,
    STRUCT_PROPERTIES_SIZE, STRUCT_SUPER,
};
use ark_contracts::type_layout::{Prop, Struct, prop_line, struct_line};

/// `UStruct::MinAlignment` (between `Script` +0x48 and `PropertyLink` +0x60, which Linux shares).
const STRUCT_MIN_ALIGNMENT: usize = 0x58;
/// `UBoolProperty::FieldSize`; `ByteOffset`, `ByteMask` and `FieldMask` follow it.
const BOOL_FIELD_SIZE: usize = BOOL_BYTE_OFFSET - 1;
/// Fields a struct is read to; a longer chain is broken memory.
const MAX_FIELDS: usize = 1 << 14;

#[derive(Debug, Default)]
pub struct Written {
    pub text: String,
    pub structs: usize,
    pub props: usize,
}

fn count(v: i32) -> u32 {
    u32::try_from(v).unwrap_or(0)
}

/// The layout of the native class or struct at `obj` (outer is a `/Script/` package); `None` for
/// anything else: functions, Blueprint classes and structs, packages, plain objects.
///
/// # Safety
/// `obj` is a live object.
pub unsafe fn layout(d: &Dumper, obj: usize) -> Option<Struct> {
    let kind = unsafe { d.name_of(rd(obj + OBJ_CLASS)) };
    if kind != "Class" && kind != "ScriptStruct" {
        return None;
    }
    unsafe { d.script_package(rd(obj + OBJ_OUTER)) }?;
    let sup: usize = unsafe { rd(obj + STRUCT_SUPER) };
    let mut s = Struct {
        path: unsafe { d.path(obj) },
        kind,
        size: count(unsafe { rd(obj + STRUCT_PROPERTIES_SIZE) }),
        align: count(unsafe { rd(obj + STRUCT_MIN_ALIGNMENT) }),
        sup: ok(sup).then(|| unsafe { d.path(sup) }),
        props: Vec::new(),
    };
    let mut f: usize = unsafe { rd(obj + STRUCT_CHILDREN) };
    for _ in 0..MAX_FIELDS {
        if !ok(f) {
            break;
        }
        let class = unsafe { d.name_of(rd(f + OBJ_CLASS)) };
        if class.ends_with("Property") {
            s.props.push(unsafe {
                Prop {
                    name: d.name_of(f),
                    bool: (class == "BoolProperty").then(|| rd::<[u8; 4]>(f + BOOL_FIELD_SIZE)),
                    class,
                    offset: count(rd(f + PROP_OFFSET)),
                    size: count(rd(f + PROP_ELEM_SIZE)),
                    dim: count(rd(f + PROP_ARRAY_DIM)),
                }
            });
        }
        f = unsafe { rd(f + FIELD_NEXT) };
    }
    Some(s)
}

/// Every native class and struct among `objects`, in their order.
///
/// # Safety
/// Every address in `objects` is a live object.
pub unsafe fn dump(d: &Dumper, objects: impl IntoIterator<Item = usize>) -> Written {
    let mut w = Written::default();
    for obj in objects {
        let Some(s) = (unsafe { layout(d, obj) }) else { continue };
        w.structs += 1;
        w.props += s.props.len();
        w.text.push_str(&struct_line(&s));
        s.props.iter().for_each(|p| w.text.push_str(&prop_line(p)));
    }
    w
}

/// [`dump`] over the server's object array.
///
/// # Safety
/// Only in the server exe, on the game thread.
#[cfg(target_os = "linux")]
pub unsafe fn dump_server() -> Written {
    let d = Dumper { names: &crate::reflect::name };
    unsafe { dump(&d, crate::defaults::live_objects()) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::offsets::OBJ_NAME;

    const NAMES: &[&str] = &[
        "None", "Class", "Package", "ScriptStruct", "FloatProperty", "BoolProperty", "Function", "/Script/Engine",
        "/Script/CoreUObject", "/Game/Rex", "BlueprintGeneratedClass", "Object", "Actor", "Vector", "X", "Y",
        "CustomTimeDilation", "bHidden", "Tick", "Rex_C",
    ];

    /// Fake engine memory: objects of 0x100 zeroed bytes that stay put.
    #[derive(Default)]
    struct Heap(Vec<Vec<u64>>);
    impl Heap {
        fn obj(&mut self, name: &str, class: usize, outer: usize) -> usize {
            self.0.push(vec![0; 0x100 / 8]);
            let o = self.0.last().unwrap().as_ptr() as usize;
            put(o + OBJ_CLASS, if class == 0 { o } else { class });
            put(o + OBJ_NAME, NAMES.iter().position(|n| *n == name).unwrap() as i32);
            put(o + OBJ_OUTER, outer);
            o
        }
    }
    fn put<T: Copy>(at: usize, v: T) {
        unsafe { std::ptr::write_unaligned(at as *mut T, v) }
    }

    #[test]
    fn native_classes_and_structs_list_their_own_properties_and_nothing_else_is_dumped() {
        let mut h = Heap::default();
        let class = h.obj("Class", 0, 0);
        let (package, script_struct, float, boolp, function, bpgc) = (
            h.obj("Package", class, 0),
            h.obj("ScriptStruct", class, 0),
            h.obj("FloatProperty", class, 0),
            h.obj("BoolProperty", class, 0),
            h.obj("Function", class, 0),
            h.obj("BlueprintGeneratedClass", class, 0),
        );
        let (engine, core, game) = (h.obj("/Script/Engine", package, 0), h.obj("/Script/CoreUObject", package, 0), h.obj("/Game/Rex", package, 0));
        let object = h.obj("Object", class, core);
        put(object + STRUCT_PROPERTIES_SIZE, 0x28i32);
        put(object + STRUCT_MIN_ALIGNMENT, 8i32);
        let actor = h.obj("Actor", class, engine);
        put(actor + STRUCT_SUPER, object);
        put(actor + STRUCT_PROPERTIES_SIZE, 0x470i32);
        put(actor + STRUCT_MIN_ALIGNMENT, 8i32);
        let (dilation, tick, hidden) = (h.obj("CustomTimeDilation", float, actor), h.obj("Tick", function, actor), h.obj("bHidden", boolp, actor));
        put(actor + STRUCT_CHILDREN, dilation);
        put(dilation + FIELD_NEXT, tick);
        put(tick + FIELD_NEXT, hidden);
        for (p, off, size) in [(dilation, 0x84i32, 4i32), (hidden, 0x80, 1)] {
            put(p + PROP_OFFSET, off);
            put(p + PROP_ELEM_SIZE, size);
            put(p + PROP_ARRAY_DIM, 1i32);
        }
        put(hidden + BOOL_FIELD_SIZE, [1u8, 0, 1, 1]);
        let vector = h.obj("Vector", script_struct, core);
        put(vector + STRUCT_PROPERTIES_SIZE, 0xci32);
        put(vector + STRUCT_MIN_ALIGNMENT, 4i32);
        let (x, y) = (h.obj("X", float, vector), h.obj("Y", float, vector));
        put(vector + STRUCT_CHILDREN, x);
        put(x + FIELD_NEXT, y);
        for (p, off) in [(x, 0i32), (y, 4)] {
            put(p + PROP_OFFSET, off);
            put(p + PROP_ELEM_SIZE, 4i32);
            put(p + PROP_ARRAY_DIM, 1i32);
        }
        let rex = h.obj("Rex_C", bpgc, game);
        let d = Dumper { names: &|i| NAMES.get(usize::try_from(i).ok()?).map(|s| s.to_string()) };
        let w = unsafe { dump(&d, [class, engine, object, actor, tick, vector, rex, hidden]) };
        assert_eq!(
            w.text,
            "S\t/Script/CoreUObject.Object\tClass\t0x28\t0x8\t-\n\
             S\t/Script/Engine.Actor\tClass\t0x470\t0x8\t/Script/CoreUObject.Object\n\
             P\tCustomTimeDilation\tFloatProperty\t0x84\t0x4\t1\t-\n\
             P\tbHidden\tBoolProperty\t0x80\t0x1\t1\t1/0/1/1\n\
             S\t/Script/CoreUObject.Vector\tScriptStruct\t0xc\t0x4\t-\n\
             P\tX\tFloatProperty\t0x0\t0x4\t1\t-\n\
             P\tY\tFloatProperty\t0x4\t0x4\t1\t-\n"
        );
        assert_eq!((w.structs, w.props), (3, 4));
        assert_eq!(ark_contracts::type_layout::parse(&w.text).unwrap()[1].props[1].bit(), Some(0x80 * 8));
    }
}

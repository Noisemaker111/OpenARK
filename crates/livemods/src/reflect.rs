//! Field offsets looked up by name through the engine's own reflection (a class's
//! `PropertyLink` chain, inherited fields included), so the Linux build's layout never
//! has to be guessed from the Windows PDB. The UStruct/UProperty offsets are the ones
//! arkfix's live settings already use.
use std::collections::HashMap;
use std::sync::Mutex;

const NAMES_PTR: usize = 0x5956f30;
const GENGINE: usize = 0x59958f8;
const GET_GAME_WORLD: usize = 0x2630050;
const GET_GAME_WORLD_PROLOGUE: &[u8] = &[0x8b, 0x8f, 0x28, 0x09, 0x00, 0x00, 0x31, 0xd2, 0xeb, 0x09];
const WEAK_PTR_GET: usize = 0x1d56c00;
const WEAK_PTR_GET_PROLOGUE: &[u8] = &[0x8b, 0x4f, 0x04, 0x31, 0xc0, 0x85, 0xc9, 0x74, 0x60];

const OBJ_CLASS: usize = 0x10;
const OBJ_NAME: usize = 0x18;
const STRUCT_SUPER: usize = 0x30;
const STRUCT_PROPERTY_LINK: usize = 0x60;
const FIELD_NAME: usize = 0x18;
const PROP_ELEM_SIZE: usize = 0x34;
const PROP_OFFSET: usize = 0x4c;
const PROP_LINK_NEXT: usize = 0x50;
const ARRAY_INNER: usize = 0x70;
const STRUCT_PROP_STRUCT: usize = 0x70;
const BOOL_BYTE_OFFSET: usize = 0x71;
const BOOL_BYTE_MASK: usize = 0x72;

#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct WeakPtr {
    pub object_index: i32,
    pub serial_number: i32,
}

impl WeakPtr {
    #[inline]
    pub fn key(self) -> u64 {
        ((self.serial_number as u32 as u64) << 32) | (self.object_index as u32 as u64)
    }
}

/// Active `UWorld*` (`EWorldType::Game`) via `GEngine->WorldList`, verified against the
/// Linux `UGameEngine::GetGameWorld` prologue.
pub fn game_world() -> usize {
    static OK: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let ok = *OK.get_or_init(|| unsafe {
        std::slice::from_raw_parts(GET_GAME_WORLD as *const u8, GET_GAME_WORLD_PROLOGUE.len()) == GET_GAME_WORLD_PROLOGUE
    });
    if !ok {
        return 0;
    }
    let engine = unsafe { *(GENGINE as *const usize) };
    if engine == 0 {
        return 0;
    }
    let get_world: extern "C" fn(usize) -> usize = unsafe { std::mem::transmute(GET_GAME_WORLD) };
    get_world(engine)
}

/// Resolves an `FWeakObjectPtr` to its `UObject*` (0 if stale or pending kill).
pub fn weak_get(wp: &WeakPtr) -> usize {
    static OK: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let ok = *OK.get_or_init(|| unsafe {
        std::slice::from_raw_parts(WEAK_PTR_GET as *const u8, WEAK_PTR_GET_PROLOGUE.len()) == WEAK_PTR_GET_PROLOGUE
    });
    if !ok || wp.serial_number == 0 || wp.object_index < 0 {
        return 0;
    }
    let f: extern "C" fn(*const WeakPtr) -> usize = unsafe { std::mem::transmute(WEAK_PTR_GET) };
    f(wp)
}

/// A weak pointer to `obj` (`FWeakObjectPtr::operator=(const UObject*)`).
pub fn weak_of(obj: usize) -> WeakPtr {
    let mut w = WeakPtr { object_index: 0, serial_number: 0 };
    let assign: extern "C" fn(*mut WeakPtr, usize) = unsafe { std::mem::transmute(0x1d56970usize) };
    assign(&mut w, obj);
    w
}

/// An FName's text (the global name table: 256 chunks of 16384 entries).
pub fn name(index: i32) -> Option<String> {
    if index < 0 {
        return None;
    }
    let table = unsafe { *(NAMES_PTR as *const *const *const usize) };
    if table.is_null() {
        return None;
    }
    let chunk = unsafe { *table.add(index as usize >> 14) };
    if chunk.is_null() {
        return None;
    }
    let entry = unsafe { *chunk.add(index as usize & 0x3fff) };
    if entry == 0 {
        return None;
    }
    let wide = unsafe { *(entry as *const i32) } & 1 != 0;
    let mut s = String::new();
    for i in 0..256 {
        let c = if wide { unsafe { *((entry + 0x10) as *const u32).add(i) } } else { (unsafe { *((entry + 0x10) as *const u8).add(i) }) as u32 };
        if c == 0 {
            break;
        }
        s.push(char::from_u32(c)?);
    }
    Some(s)
}

static CACHE: Mutex<Option<HashMap<(usize, &'static str), Option<usize>>>> = Mutex::new(None);
static BOOL_CACHE: Mutex<Option<HashMap<(usize, &'static str), Option<(usize, u8)>>>> = Mutex::new(None);
static ISA_CACHE: Mutex<Option<HashMap<(usize, &'static str), bool>>> = Mutex::new(None);

/// An object's FName (including `_N` suffix when the instance number is non-zero).
pub fn obj_name(obj: usize) -> String {
    if obj == 0 {
        return String::new();
    }
    let idx = unsafe { *((obj + OBJ_NAME) as *const i32) };
    let num = unsafe { *((obj + OBJ_NAME + 4) as *const i32) };
    let base = name(idx).unwrap_or_default();
    if num > 0 { format!("{base}_{}", num - 1) } else { base }
}

/// The name of `obj`'s `UClass` (e.g. `Rex_Character_BP_C`).
pub fn class_name(obj: usize) -> String {
    if obj == 0 {
        return String::new();
    }
    let cls = unsafe { *((obj + OBJ_CLASS) as *const usize) };
    if cls == 0 {
        return String::new();
    }
    name(unsafe { *((cls + OBJ_NAME) as *const i32) }).unwrap_or_default()
}

/// True when `obj` is an instance of `target_class` or any subclass (cached per `UClass*`).
pub fn is_a(obj: usize, target_class: &'static str) -> bool {
    if obj == 0 {
        return false;
    }
    let class = unsafe { *((obj + OBJ_CLASS) as *const usize) };
    if class == 0 {
        return false;
    }
    let Ok(mut g) = ISA_CACHE.lock() else { return false };
    *g.get_or_insert_with(HashMap::new).entry((class, target_class)).or_insert_with(|| {
        let mut cur = class;
        for _ in 0..64 {
            if cur == 0 {
                return false;
            }
            if name(unsafe { *((cur + OBJ_NAME) as *const i32) }).as_deref() == Some(target_class) {
                return true;
            }
            cur = unsafe { *((cur + STRUCT_SUPER) as *const usize) };
        }
        false
    })
}

/// Where field `field` is in objects of `obj`'s class.
pub fn offset(obj: usize, field: &'static str) -> Option<usize> {
    if obj == 0 {
        return None;
    }
    let class = unsafe { *((obj + OBJ_CLASS) as *const usize) };
    if class == 0 {
        return None;
    }
    let mut g = CACHE.lock().ok()?;
    *g.get_or_insert_with(HashMap::new).entry((class, field)).or_insert_with(|| {
        let mut p = unsafe { *((class + STRUCT_PROPERTY_LINK) as *const usize) };
        for _ in 0..8192 {
            if p == 0 {
                return None;
            }
            if name(unsafe { *((p + FIELD_NAME) as *const i32) }).as_deref() == Some(field) {
                let off = unsafe { *((p + PROP_OFFSET) as *const i32) };
                return (off >= 0).then_some(off as usize);
            }
            p = unsafe { *((p + PROP_LINK_NEXT) as *const usize) };
        }
        None
    })
}

/// `obj.field` read as `T`.
pub fn get<T: Copy>(obj: usize, field: &'static str) -> Option<T> {
    offset(obj, field).map(|o| unsafe { *((obj + o) as *const T) })
}

/// Resolves a `UBoolProperty` to `(byte_offset, byte_mask)` on `obj`'s class.
pub fn bool_spec(obj: usize, field: &'static str) -> Option<(usize, u8)> {
    if obj == 0 {
        return None;
    }
    let class = unsafe { *((obj + OBJ_CLASS) as *const usize) };
    if class == 0 {
        return None;
    }
    let mut g = BOOL_CACHE.lock().ok()?;
    *g.get_or_insert_with(HashMap::new).entry((class, field)).or_insert_with(|| {
        let mut p = unsafe { *((class + STRUCT_PROPERTY_LINK) as *const usize) };
        for _ in 0..8192 {
            if p == 0 {
                return None;
            }
            if name(unsafe { *((p + FIELD_NAME) as *const i32) }).as_deref() == Some(field) {
                let base = unsafe { *((p + PROP_OFFSET) as *const i32) };
                if base < 0 {
                    return None;
                }
                let byte_off = unsafe { *((p + BOOL_BYTE_OFFSET) as *const u8) } as usize;
                let byte_mask = unsafe { *((p + BOOL_BYTE_MASK) as *const u8) };
                if byte_mask == 0 {
                    return None;
                }
                return Some((base as usize + byte_off, byte_mask));
            }
            p = unsafe { *((p + PROP_LINK_NEXT) as *const usize) };
        }
        None
    })
}

/// Reads a `UBoolProperty` (both bitfields and native `bool`s).
pub fn get_bool(obj: usize, field: &'static str) -> Option<bool> {
    let spec = bool_spec(obj, field)?;
    Some((unsafe { *((obj + spec.0) as *const u8) } & spec.1) != 0)
}

/// Reads an `FString` property on `obj` (4-byte UTF-32 characters on Linux).
pub fn get_fstring(obj: usize, field: &'static str) -> Option<String> {
    let off = offset(obj, field)?;
    let s = (obj + off) as *const u8;
    let data = unsafe { *(s as *const *const u32) };
    let num = unsafe { *((s as usize + 8) as *const i32) };
    if data.is_null() || num <= 1 || num > 4096 {
        return Some(String::new());
    }
    Some((0..(num - 1) as usize).filter_map(|i| char::from_u32(unsafe { *data.add(i) })).collect())
}

/// Reads an `FName` property on `obj`.
pub fn get_fname(obj: usize, field: &'static str) -> Option<String> {
    let idx: i32 = get(obj, field)?;
    name(idx)
}

/// For a `TArray<FStruct>` property on `obj`, returns `(array_offset, elem_size, inner_ustruct)`.
pub fn struct_array_info(obj: usize, field: &'static str) -> Option<(usize, usize, usize)> {
    if obj == 0 {
        return None;
    }
    let class = unsafe { *((obj + OBJ_CLASS) as *const usize) };
    if class == 0 {
        return None;
    }
    let mut p = unsafe { *((class + STRUCT_PROPERTY_LINK) as *const usize) };
    for _ in 0..8192 {
        if p == 0 {
            return None;
        }
        if name(unsafe { *((p + FIELD_NAME) as *const i32) }).as_deref() == Some(field) {
            let off = unsafe { *((p + PROP_OFFSET) as *const i32) };
            if off < 0 {
                return None;
            }
            let inner = unsafe { *((p + ARRAY_INNER) as *const usize) };
            if inner == 0 {
                return None;
            }
            let elem_size = unsafe { *((inner + PROP_ELEM_SIZE) as *const i32) };
            let ustruct = unsafe { *((inner + STRUCT_PROP_STRUCT) as *const usize) };
            if elem_size <= 0 || ustruct == 0 {
                return None;
            }
            return Some((off as usize, elem_size as usize, ustruct));
        }
        p = unsafe { *((p + PROP_LINK_NEXT) as *const usize) };
    }
    None
}

/// Offset of `field` inside a `UScriptStruct`.
pub fn struct_field_offset(ustruct: usize, field: &'static str) -> Option<usize> {
    if ustruct == 0 {
        return None;
    }
    let mut p = unsafe { *((ustruct + STRUCT_PROPERTY_LINK) as *const usize) };
    for _ in 0..4096 {
        if p == 0 {
            return None;
        }
        if name(unsafe { *((p + FIELD_NAME) as *const i32) }).as_deref() == Some(field) {
            let off = unsafe { *((p + PROP_OFFSET) as *const i32) };
            return (off >= 0).then_some(off as usize);
        }
        p = unsafe { *((p + PROP_LINK_NEXT) as *const usize) };
    }
    None
}

/// `(byte_offset, byte_mask)` of a `UBoolProperty` inside a `UScriptStruct`.
pub fn struct_bool_spec(ustruct: usize, field: &'static str) -> Option<(usize, u8)> {
    if ustruct == 0 {
        return None;
    }
    let mut p = unsafe { *((ustruct + STRUCT_PROPERTY_LINK) as *const usize) };
    for _ in 0..4096 {
        if p == 0 {
            return None;
        }
        if name(unsafe { *((p + FIELD_NAME) as *const i32) }).as_deref() == Some(field) {
            let base = unsafe { *((p + PROP_OFFSET) as *const i32) };
            if base < 0 {
                return None;
            }
            let byte_off = unsafe { *((p + BOOL_BYTE_OFFSET) as *const u8) } as usize;
            let byte_mask = unsafe { *((p + BOOL_BYTE_MASK) as *const u8) };
            if byte_mask == 0 {
                return None;
            }
            return Some((base as usize + byte_off, byte_mask));
        }
        p = unsafe { *((p + PROP_LINK_NEXT) as *const usize) };
    }
    None
}

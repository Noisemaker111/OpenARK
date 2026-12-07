//! Field offsets looked up by name through the engine's own reflection (a class's
//! `PropertyLink` chain, inherited fields included), so the Linux build's layout never
//! has to be guessed from the Windows PDB. The UStruct/UProperty offsets are the ones
//! arkfix's live settings already use.
use std::collections::HashMap;
use std::sync::Mutex;

const NAMES_PTR: usize = 0x5956f30;
const OBJ_CLASS: usize = 0x10;
const STRUCT_PROPERTY_LINK: usize = 0x60;
const FIELD_NAME: usize = 0x18;
const PROP_OFFSET: usize = 0x4c;
const PROP_LINK_NEXT: usize = 0x50;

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

/// Where field `field` is in objects of `obj`'s class.
pub fn offset(obj: usize, field: &'static str) -> Option<usize> {
    if obj == 0 {
        return None;
    }
    let class = unsafe { *((obj + OBJ_CLASS) as *const usize) };
    let mut g = CACHE.lock().ok()?;
    *g.get_or_insert_with(HashMap::new).entry((class, field)).or_insert_with(|| {
        let mut p = unsafe { *((class + STRUCT_PROPERTY_LINK) as *const usize) };
        for _ in 0..8192 {
            if p == 0 {
                return None;
            }
            if name(unsafe { *((p + FIELD_NAME) as *const i32) }).as_deref() == Some(field) {
                return Some(unsafe { *((p + PROP_OFFSET) as *const i32) } as usize);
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

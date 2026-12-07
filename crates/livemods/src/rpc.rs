//! Wrapping a game function that players call over the network (a `Server*` RPC) from
//! this hot-reloaded library: the engine runs every RPC through its `UFunction::Func`
//! exec thunk, so swapping that one pointer puts our code in front of the game's without
//! patching machine code, and the next copy of this library can swap it again.
use crate::reflect;
use std::sync::atomic::{AtomicUsize, Ordering};

pub const STATIC_FIND_OBJECT: usize = 0x1d4b6f0;
pub const GENGINE: usize = 0x59958f8;
const OBJ_CLASS: usize = 0x10;
const OBJ_NAME: usize = 0x18;
const STRUCT_SUPER: usize = 0x30;
const STRUCT_CHILDREN: usize = 0x38;
const FIELD_NEXT: usize = 0x28;
/// `UFunction::Func`: a GCC pointer-to-member (address, this-adjust).
const FUNCTION_FUNC: usize = 0xa8;
/// `FFrame::Node` and `FFrame::Locals` (the same on Linux as in the PDB: FOutputDevice is
/// a vtable pointer and two bools).
const FRAME_NODE: usize = 0x10;
const FRAME_LOCALS: usize = 0x28;
/// The Linux server is not position independent; its code sits below this.
const EXE_END: usize = 0x0600_0000;

pub type Thunk = extern "C" fn(usize, usize, usize);

fn to_wide(s: &str) -> Vec<u32> {
    s.chars().map(|c| c as u32).chain([0]).collect()
}

pub fn root_uobject_class() -> usize {
    let engine = unsafe { *(GENGINE as *const usize) };
    if engine == 0 {
        return 0;
    }
    let mut cur = unsafe { *((engine + OBJ_CLASS) as *const usize) };
    for _ in 0..32 {
        let up = unsafe { *((cur + STRUCT_SUPER) as *const usize) };
        if up == 0 {
            return cur;
        }
        cur = up;
    }
    cur
}

/// A native ShooterGame class by name (`ShooterWeapon`, `ShooterPlayerController`).
pub fn find_class(name: &str) -> usize {
    let base = root_uobject_class();
    if base == 0 {
        return 0;
    }
    let find: extern "C" fn(usize, usize, *const u32, bool) -> usize = unsafe { std::mem::transmute(STATIC_FIND_OBJECT) };
    let path = to_wide(&format!("/Script/ShooterGame.{name}"));
    find(base, 0, path.as_ptr(), false)
}

pub fn find_function(class: usize, name: &str) -> usize {
    let mut f = unsafe { *((class + STRUCT_CHILDREN) as *const usize) };
    for _ in 0..4096 {
        if f == 0 {
            return 0;
        }
        if reflect::name(unsafe { *((f + OBJ_NAME) as *const i32) }).as_deref() == Some(name) && reflect::class_name(f) == "Function" {
            return f;
        }
        f = unsafe { *((f + FIELD_NEXT) as *const usize) };
    }
    0
}

/// The engine's own exec thunk for `key`. Each hot-reloaded copy of this library wraps
/// again, so the first copy records the engine's thunk in the process environment and
/// later copies chain to it instead of to an older copy's wrapper.
fn native_orig(key: &str, current: usize) -> Option<usize> {
    let key = format!("LIVEMODS_{key}");
    if let Ok(v) = std::env::var(&key) {
        return usize::from_str_radix(v.trim_start_matches("0x"), 16).ok();
    }
    if current == 0 || current >= EXE_END || current & 1 != 0 {
        return None;
    }
    // SAFETY: game thread, before the first wrap is written; nothing else sets this key.
    unsafe { std::env::set_var(&key, format!("{current:#x}")) };
    Some(current)
}

pub enum Wrapped {
    /// The class isn't loaded yet; try again later.
    NoClass,
    /// Hooked: the `UFunction*` (what `FFrame::Node` holds when it runs).
    Ok(usize),
    Failed(String),
}

/// Puts `wrapper` in front of `class::func`; `orig` receives the engine's thunk.
/// `env_key` names the function in the process environment (kept from before this module
/// existed so maps already running keep chaining to the engine's thunk).
pub fn wrap(class: &str, func: &str, env_key: &str, wrapper: Thunk, orig: &AtomicUsize) -> Wrapped {
    let c = find_class(class);
    if c == 0 {
        return Wrapped::NoClass;
    }
    let f = find_function(c, func);
    if f == 0 {
        return Wrapped::Failed(format!("{class}::{func} not found"));
    }
    let slot = (f + FUNCTION_FUNC) as *mut usize;
    let adj = unsafe { *((f + FUNCTION_FUNC + 8) as *const usize) };
    let current = unsafe { *slot };
    let Some(o) = native_orig(env_key, current).filter(|_| adj == 0) else {
        return Wrapped::Failed(format!("{class}::{func} exec {current:#x}/{adj:#x} unexpected"));
    };
    orig.store(o, Ordering::Relaxed);
    unsafe { *slot = wrapper as usize };
    Wrapped::Ok(f)
}

/// Runs the engine's thunk recorded in `orig`.
pub fn call_orig(orig: &AtomicUsize, this: usize, stack: usize, result: usize) {
    let f: Thunk = unsafe { std::mem::transmute(orig.load(Ordering::Relaxed)) };
    f(this, stack, result)
}

/// The call's parameter block, when `stack` is a frame running `function`.
pub fn locals(stack: usize, function: usize) -> Option<usize> {
    if stack == 0 || unsafe { *((stack + FRAME_NODE) as *const usize) } != function {
        return None;
    }
    Some(unsafe { *((stack + FRAME_LOCALS) as *const usize) }).filter(|&l| l != 0)
}

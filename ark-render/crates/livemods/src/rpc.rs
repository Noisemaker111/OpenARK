//! Hot-reload-safe UFunction::Func RPC thunk wrapper backed by arkfix's gen-1 registry and late-load retry helper.
use ark_server_abi::offsets::{EXE_END, FUNCTION_FUNC};
use ark_server_abi::world::{find_function, find_shooter_class};
use std::ffi::CString;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

pub type Thunk = extern "C" fn(usize, usize, usize);

/// Resolves the engine's original exec thunk for `key` via `arkfix_rpc_orig_v1` (avoiding UB
/// `std::env::set_var` in multi-threaded processes). Falls back to read-only env lookup on
/// older gen-1 hosts before `arkfix_rpc_orig_v1` existed.
fn native_orig(key: &str, current: usize) -> Option<usize> {
    if let Ok(ckey) = CString::new(key) {
        let sym = unsafe { libc::dlsym(libc::RTLD_DEFAULT, c"arkfix_rpc_orig_v1".as_ptr()) };
        if !sym.is_null() {
            let f: unsafe extern "C" fn(*const libc::c_char, usize) -> usize = unsafe { std::mem::transmute(sym) };
            let orig = unsafe { f(ckey.as_ptr(), current) };
            return (orig >= 0x10000).then_some(orig);
        }
    }
    let env_key = format!("LIVEMODS_{key}");
    if let Ok(v) = std::env::var(&env_key) {
        return usize::from_str_radix(v.trim_start_matches("0x"), 16).ok();
    }
    if current == 0 || current >= EXE_END || current & 1 != 0 {
        return None;
    }
    Some(current)
}

pub enum Wrapped {
    NoClass,
    Ok,
    Failed(String),
}

/// Wrappers this build installed, as `(UFunction*, wrapper)`. A second feature wrapping the same
/// RPC chains onto the first one's wrapper instead of failing, so features can share an RPC
/// (crafting and the wardrobe both watch `ServerRequestActorItems`).
static INSTALLED: Mutex<Vec<(usize, usize)>> = Mutex::new(Vec::new());

/// The registry key every feature shares for one RPC's native exec thunk.
fn rpc_key(class: &str, func: &str) -> String {
    format!("RPC_{class}_{func}")
}

/// Where a new wrapper's calls go on: another wrapper this build put on the same RPC, else the
/// engine's native thunk (by this feature's key, then by the RPC's shared key).
pub fn resolve_orig(ours: &[(usize, usize)], func: usize, current: usize, native: impl Fn() -> Option<usize>) -> Option<usize> {
    if ours.iter().any(|&(f, w)| f == func && w == current) { Some(current) } else { native() }
}

pub fn wrap(class: &str, func: &str, key: &str, wrapper: Thunk, orig: &AtomicUsize) -> Wrapped {
    let c = find_shooter_class(class);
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
    if current == wrapper as usize {
        return Wrapped::Ok;
    }
    let shared = rpc_key(class, func);
    let mut ours = INSTALLED.lock().unwrap_or_else(|e| e.into_inner());
    let resolved = resolve_orig(&ours, f, current, || native_orig(key, current).or_else(|| native_orig(&shared, current)));
    let Some(o) = resolved.filter(|_| adj == 0) else {
        return Wrapped::Failed(format!("{class}::{func} exec {current:#x}/{adj:#x} unexpected"));
    };
    if o < EXE_END {
        // Lets whichever feature wraps this RPC first after a hot reload find the native thunk.
        let _ = native_orig(&shared, o);
    }
    orig.store(o, Ordering::Relaxed);
    unsafe { *slot = wrapper as usize };
    ours.push((f, wrapper as usize));
    Wrapped::Ok
}

pub fn call_orig(orig: &AtomicUsize, this: usize, stack: usize, result: usize) {
    let f: Thunk = unsafe { std::mem::transmute(orig.load(Ordering::Relaxed)) };
    f(this, stack, result)
}

/// Shared late-class-load retry controller (retries every `RETRY_PASSES`, up to 8 attempts).
pub struct RetryInstall {
    pub done: bool,
    passes: u32,
}

impl RetryInstall {
    pub const fn new() -> Self {
        Self { done: false, passes: 0 }
    }

    pub fn try_step(&mut self, f: impl FnOnce() -> bool) -> bool {
        if self.done || self.passes >= 8 * crate::RETRY_PASSES {
            return false;
        }
        self.passes += 1;
        if self.passes % crate::RETRY_PASSES != 1 {
            return false;
        }
        if f() {
            self.done = true;
            return true;
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::resolve_orig;

    #[test]
    fn a_second_wrapper_chains_onto_this_builds_first_one() {
        let (func, wardrobe, native) = (0x1000, 0x7f00_0000_1000usize, 0x40_0000usize);
        let ours = [(func, wardrobe)];
        assert_eq!(resolve_orig(&ours, func, wardrobe, || None), Some(wardrobe), "chains, never asks the registry");
        assert_eq!(resolve_orig(&ours, 0x2000, wardrobe, || Some(native)), Some(native), "another RPC's wrapper is not ours to chain");
        // An older build's wrapper (after a hot reload) is not ours: go to the native thunk.
        assert_eq!(resolve_orig(&[], func, 0x7e00_0000_2000, || Some(native)), Some(native));
        assert_eq!(resolve_orig(&[], func, 0x7e00_0000_2000, || None), None);
    }
}

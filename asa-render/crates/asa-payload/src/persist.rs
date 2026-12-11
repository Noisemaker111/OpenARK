// persist.rs — Zero-ABI-breakage bridge to `asa-loader`'s process-persistent state store
// (`asa_loader_persist_put` / `asa_loader_persist_get`) so `LandscapeGrid` cell caches and
// active player session handles survive live `asa_payload.dll` hot-reloads seamlessly!

use crate::win32::{GetModuleHandleA, GetProcAddress};

type FnPersistPut = unsafe extern "C" fn(*const u8, usize, *const u8, usize) -> i32;
type FnPersistGet = unsafe extern "C" fn(*const u8, usize, *mut u8, usize, *mut usize) -> i32;

fn resolve_loader_export(name: &'static [u8]) -> usize {
    // Check `VERSION.dll` (live server), `asa_loader.dll`, and main executable (integration tests).
    for mod_name in [
        Some(b"VERSION.dll\0".as_slice()),
        Some(b"asa_loader.dll\0".as_slice()),
        None,
    ] {
        let hmod = unsafe {
            match mod_name {
                Some(m) => GetModuleHandleA(m.as_ptr()),
                None => GetModuleHandleA(std::ptr::null()),
            }
        };
        if !hmod.is_null() {
            let p = unsafe { GetProcAddress(hmod, name.as_ptr()) } as usize;
            if p != 0 {
                return p;
            }
        }
    }
    0
}

pub fn save_bytes(key: &str, data: &[u8]) -> bool {
    let addr = resolve_loader_export(b"asa_loader_persist_put\0");
    if addr == 0 {
        return false;
    }
    let f: FnPersistPut = unsafe { std::mem::transmute(addr) };
    unsafe { f(key.as_ptr(), key.len(), data.as_ptr(), data.len()) == 0 }
}

pub fn load_bytes(key: &str) -> Option<Vec<u8>> {
    let addr = resolve_loader_export(b"asa_loader_persist_get\0");
    if addr == 0 {
        return None;
    }
    let f: FnPersistGet = unsafe { std::mem::transmute(addr) };
    let mut len = 0usize;
    let rc = unsafe { f(key.as_ptr(), key.len(), std::ptr::null_mut(), 0, &mut len) };
    if rc == 1 {
        return None;
    }
    if len == 0 {
        return Some(Vec::new());
    }
    let mut buf = vec![0u8; len];
    let mut out_len = 0usize;
    let rc2 = unsafe { f(key.as_ptr(), key.len(), buf.as_mut_ptr(), buf.len(), &mut out_len) };
    if rc2 == 0 {
        buf.truncate(out_len);
        Some(buf)
    } else {
        None
    }
}

//! Map loads: `ULinkerLoad::CreateExport` adds every object it creates to `GObjLoaded`
//! (the objects a load still has to preload and post-load) with `AddUnique`, which
//! searches the whole list first. The list holds every object of a load until it ends,
//! so the searches grow with its square: a first join to TheIsland froze the client for
//! 212 s, half of it in that search (2026-12-06, `bench: the game froze ...`).
//!
//! The search removes nothing: every consumer of the list (`EndLoad`,
//! `FAsyncPackage::PreLoadObjects`/`PostLoadObjects`) preloads and post-loads through
//! calls that check the object's own `RF_NeedLoad`/`RF_NeedPostLoad` flags, and the
//! other add in the same function already uses plain `Emplace`. So the `AddUnique` call
//! is pointed at that `Emplace`. Both exes, found by the code around `GObjLoaded`, not
//! by address. `-noarkloadfix` turns it off.
use std::ffi::c_void;

use crate::call_sites::{Add, adds_to};

const SYM_CREATE_EXPORT: &str = "?CreateExport@ULinkerLoad@@AEAAPEAVUObject@@H@Z";
const SYM_OBJ_LOADED: &str = "?GObjLoaded@@3V?$TArray@PEAVUObject@@V?$TSizedDefaultAllocator@$0CA@@@@@A";

pub fn install() {
    if crate::has_switch("-noarkloadfix") {
        return;
    }
    let Some(s) = crate::symbols() else { return };
    let base = crate::exe_base();
    let (Some(f), Some(list)) = (s.rva(SYM_CREATE_EXPORT), s.rva(SYM_OBJ_LOADED)) else {
        crate::log("loadfix: CreateExport or GObjLoaded not in the PDB");
        return;
    };
    let start = base + f as usize;
    // The function's end: the next symbol after it.
    let len = s.iter().map(|(_, r)| r).filter(|&r| r > f).min().map_or(0x1000, |r| (r - f) as usize).min(0x4000);
    let code = unsafe { std::slice::from_raw_parts(start as *const u8, len) };
    let adds = adds_to(code, start, base + list as usize);
    let name = |target: usize| s.iter().find(|(_, r)| base + *r as usize == target).map(|(n, _)| n.to_string()).unwrap_or_default();
    let unique: Vec<&Add> = adds.iter().filter(|a| name(a.target).contains("AddUniqueImpl")).collect();
    let Some(emplace) = adds.iter().map(|a| a.target).find(|&t| name(t).contains("Emplace")) else {
        crate::log(&format!("loadfix: no plain add to GObjLoaded in CreateExport ({} adds); left as is", adds.len()));
        return;
    };
    let [site] = unique[..] else {
        crate::log(&format!("loadfix: {} AddUnique calls to GObjLoaded in CreateExport, expected 1; left as is", unique.len()));
        return;
    };
    let call = start + site.at;
    let rel = (emplace as isize - (call + 5) as isize) as i32;
    use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
    use windows_sys::Win32::System::Memory::{PAGE_EXECUTE_READWRITE, VirtualProtect};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut old = 0;
    unsafe {
        if VirtualProtect((call + 1) as *const c_void, 4, PAGE_EXECUTE_READWRITE, &mut old) == 0 {
            crate::log("loadfix: VirtualProtect failed");
            return;
        }
        std::ptr::write_unaligned((call + 1) as *mut i32, rel);
        VirtualProtect((call + 1) as *const c_void, 4, old, &mut old);
        FlushInstructionCache(GetCurrentProcess(), (call + 1) as *const c_void, 4);
    }
    crate::log("loadfix: CreateExport adds to GObjLoaded without searching it");
}

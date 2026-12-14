//! Map-load & mod-load fix installer: `ULinkerLoad::CreateExport` Emplace patch, inline ASCII
//! `TCString::Stristr` & `FString::EndsWith`, `UMaterialFunction::GetDependentFunctions` O(V+E)
//! DAG fix, `FAsyncPackage::FinishObjects` O(K) incremental clear, same-mod-list cache, and
//! 12-thread bulk pre-reader with zero-syscall `FMemFileHandle` (`IFileHandle`).

pub mod fast_paths;
pub mod file_index;
pub mod mem_file;
pub mod mod_cache;
pub mod stream_file;

use std::sync::atomic::{AtomicUsize, Ordering::{Acquire, Release}};
use crate::call_sites::{Add, adds_to};

pub use file_index::{
    invalidate_file_index, stats as file_index_stats, trigger_menu_prewarm, trigger_mod_prewarm,
};
pub use mem_file::set_enabled as set_mem_cache_enabled;

const SYM_CREATE_EXPORT: &str = "?CreateExport@ULinkerLoad@@AEAAPEAVUObject@@H@Z";
const SYM_OBJ_LOADED: &str = "?GObjLoaded@@3V?$TArray@PEAVUObject@@V?$TSizedDefaultAllocator@$0CA@@@@@A";
const SYM_STRISTR: &str = "?Stristr@?$TCString@_W@@SAPEB_WPEB_W0@Z";
// The two GObjLoaded add instantiations inside CreateExport are ICF-folded template
// bodies the PDB names for other element types; either alias resolves to the same code
// the game calls on GObjLoaded (measured Dec 13 2026: the AddUnique body was 55% of the
// 239 s load_game_mods stage, linear-scanning GObjLoaded per created object).
const SYM_GOBJ_ADD_UNIQUE: &str = "??$AddUniqueImpl@AEBQEAVUBeamWeaponComponent@@@?$TArray@PEAVUBeamWeaponComponent@@V?$TSizedDefaultAllocator@$0CA@@@@@AEAAHAEBQEAVUBeamWeaponComponent@@@Z";
const SYM_GOBJ_EMPLACE: &str = "??$Emplace@PEAVAPrimalDinoAIController@@@?$TArray@PEAVAPrimalDinoAIController@@V?$TSizedDefaultAllocator@$0CA@@@@@QEAAH$$QEAPEAVAPrimalDinoAIController@@@Z";

pub fn install(
    plan: &crate::stream_config::ActivationPlan,
    stream_settings: Option<&crate::stream_config::ResolvedStreamSettings>,
) {
    if crate::has_switch("-noarkloadfix") {
        return;
    }
    if plan.install_loadfix_perf_hooks {
        mod_cache::init_symbols();
        if !crate::has_switch("-noarkstristrfix") {
            install_stristr();
        }
    }
    if !crate::has_switch("-noarkfileindex") {
        if plan.install_stream_vfs {
            if let Some(cfg) = stream_settings {
                stream_file::install_with_settings(cfg);
            }
        } else if stream_settings.is_some() && !stream_file::opt_enabled() {
            crate::log("loadfix: stream_file disabled by opt_registry (loadfix.stream_file)");
        }
        if plan.install_loadfix_perf_hooks || stream_file::is_active() {
            file_index::install(plan.install_file_index_prewarm);
        }
    }
    if plan.install_loadfix_perf_hooks {
        fast_paths::install();
        install_create_export();
    }
}

/// Cleans up background pre-reader threads, RAM cache, mod cache, streaming client, and fast-path state on hot-swap.
pub fn on_deactivate() {
    stream_file::on_deactivate();
    file_index::on_deactivate();
    mod_cache::invalidate();
    fast_paths::on_deactivate();
}

fn install_create_export() {
    let Some(s) = crate::symbols() else { return };
    let base = crate::exe_base();
    let (Some(f), Some(list)) = (s.rva(SYM_CREATE_EXPORT), s.rva(SYM_OBJ_LOADED)) else {
        crate::log("loadfix: CreateExport or GObjLoaded not in the PDB");
        return;
    };
    let start = base + f as usize;
    let len = s.iter().map(|(_, r)| r).filter(|&r| r > f).min().map_or(0x1000, |r| (r - f) as usize).min(0x4000);
    let code = unsafe { std::slice::from_raw_parts(start as *const u8, len) };
    let adds = adds_to(code, start, base + list as usize);
    let (Some(add_unique), Some(emplace)) = (s.rva(SYM_GOBJ_ADD_UNIQUE), s.rva(SYM_GOBJ_EMPLACE)) else {
        crate::log("loadfix: GObjLoaded AddUnique/Emplace bodies not in the PDB; left as is");
        return;
    };
    let (add_unique, emplace) = (base + add_unique as usize, base + emplace as usize);
    // The other GObjLoaded add in CreateExport already calls the plain Emplace body;
    // redirecting the AddUnique call to it appends the just-constructed object without
    // the linear search (it cannot already be in the list; the result index is unused).
    let sites: Vec<&Add> = adds.iter().filter(|a| a.target == add_unique).collect();
    let [site] = sites[..] else {
        if sites.is_empty() && adds.iter().any(|a| a.target == emplace) && crate::host::is_hotswap() {
            crate::log("loadfix: CreateExport already patched");
            return;
        }
        crate::log(&format!(
            "loadfix: {} AddUnique calls to GObjLoaded in CreateExport ({} adds), expected 1; left as is",
            sites.len(),
            adds.len()
        ));
        return;
    };
    let call = start + site.at;
    let rel = (emplace as isize - (call + 5) as isize) as i32;
    let expected = unsafe { std::slice::from_raw_parts((call + 1) as *const u8, 4) };
    if unsafe { crate::host::patch_bytes_once(call + 1, expected, &rel.to_le_bytes()) }.is_err() {
        crate::log("loadfix: patch_bytes_once failed on CreateExport");
        return;
    }
    crate::log("loadfix: CreateExport adds to GObjLoaded without searching it");
}

pub(super) static TOWUPPER: AtomicUsize = AtomicUsize::new(0);
static WCSNICMP: AtomicUsize = AtomicUsize::new(0);

pub(super) type Towupper = unsafe extern "C" fn(u16) -> u16;
type Wcsnicmp = unsafe extern "C" fn(*const u16, *const u16, usize) -> i32;

pub(super) fn init_towupper() -> bool {
    if TOWUPPER.load(Acquire) != 0 {
        return true;
    }
    let Some(iat_up) = crate::ue::sym("__imp_towupper") else {
        return false;
    };
    let fn_ptr = unsafe { *(iat_up as *const usize) };
    if fn_ptr == 0 {
        return false;
    }
    TOWUPPER.store(fn_ptr, Release);
    true
}

#[inline]
pub(super) fn fold_upper_wide(c: u16) -> u16 {
    if c < 128 {
        if (b'a' as u16..=b'z' as u16).contains(&c) { c - 32 } else { c }
    } else {
        unsafe { std::mem::transmute::<usize, Towupper>(TOWUPPER.load(Acquire))(c) }
    }
}

#[inline]
fn upper(c: u16) -> u16 {
    fold_upper_wide(c)
}

unsafe fn nicmp(a: *const u16, b: *const u16, n: usize) -> i32 {
    for i in 0..n {
        let (x, y) = unsafe { (*a.add(i), *b.add(i)) };
        if x >= 128 || y >= 128 {
            return unsafe { std::mem::transmute::<usize, Wcsnicmp>(WCSNICMP.load(Acquire))(a.add(i), b.add(i), n - i) };
        }
        if upper(x) != upper(y) {
            return 1;
        }
        if x == 0 {
            return 0;
        }
    }
    0
}

unsafe extern "system" fn stristr(s: *const u16, find: *const u16) -> *const u16 {
    if s.is_null() {
        return std::ptr::null();
    }
    let first = upper(unsafe { *find });
    if first == 0 {
        return std::ptr::null();
    }
    let mut rest = 0;
    while unsafe { *find.add(rest + 1) } != 0 {
        rest += 1;
    }
    let mut p = s;
    loop {
        let c = unsafe { *p };
        if c == 0 {
            return std::ptr::null();
        }
        if upper(c) == first && unsafe { nicmp(p.add(1), find.add(1), rest) } == 0 {
            return p;
        }
        p = unsafe { p.add(1) };
    }
}

fn install_stristr() {
    let Some(s) = crate::symbols() else { return };
    let base = crate::exe_base();
    let (Some(f), Some(iat_up), Some(iat_cmp)) = (
        s.addr_of(base, SYM_STRISTR),
        s.addr_of(base, "__imp_towupper"),
        s.addr_of(base, "__imp__wcsnicmp"),
    ) else {
        crate::log("loadfix: Stristr or its CRT imports not in the PDB");
        return;
    };
    let rva = (f - base) as u32;
    let len = s.iter().map(|(_, r)| r).filter(|&r| r > rva).min().map_or(0, |r| (r - rva) as usize).min(0x400);
    let code = unsafe { std::slice::from_raw_parts(f as *const u8, len) };
    let calls: Vec<usize> = (0..len.saturating_sub(6))
        .filter(|&i| code[i] == 0xFF && code[i + 1] == 0x15)
        .map(|i| (f + i + 6).wrapping_add_signed(i32::from_le_bytes(code[i + 2..i + 6].try_into().unwrap()) as isize))
        .collect();
    let (ups, cmps) = (calls.iter().filter(|&&a| a == iat_up).count(), calls.iter().filter(|&&a| a == iat_cmp).count());
    if len < 14 || ups != 2 || cmps != 1 || calls.len() != 3 {
        crate::log(&format!("loadfix: Stristr is not the expected code ({} import calls: {ups} towupper, {cmps} _wcsnicmp); left as is", calls.len()));
        return;
    }
    TOWUPPER.store(unsafe { *(iat_up as *const usize) }, Release);
    WCSNICMP.store(unsafe { *(iat_cmp as *const usize) }, Release);
    if unsafe { crate::host::hook_replace(f, &code[..14], stristr as *const () as usize) }.is_err() {
        crate::log("loadfix: hook_replace failed on Stristr");
        return;
    }
    crate::log("loadfix: Stristr folds ASCII itself instead of calling towupper per character");
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::Ordering::Relaxed;

    unsafe extern "C" fn crt_upper(c: u16) -> u16 {
        char::from_u32(c as u32).map_or(c, |ch| {
            let mut u = ch.to_uppercase();
            match (u.next(), u.next()) {
                (Some(x), None) if (x as u32) < 0x10000 => x as u16,
                _ => c,
            }
        })
    }

    unsafe extern "C" fn crt_nicmp(a: *const u16, b: *const u16, n: usize) -> i32 {
        for i in 0..n {
            let (x, y) = unsafe { (crt_upper(*a.add(i)), crt_upper(*b.add(i))) };
            if x != y {
                return x as i32 - y as i32;
            }
            if x == 0 {
                return 0;
            }
        }
        0
    }

    fn reference(s: &[u16], find: &[u16]) -> Option<usize> {
        let first = unsafe { crt_upper(find[0]) };
        let rest = find.iter().position(|&c| c == 0).unwrap() as isize - 1;
        let mut i = 0;
        while s[i] != 0 {
            if unsafe { crt_upper(s[i]) } == first && unsafe { crt_nicmp(s[i + 1..].as_ptr(), find[1..].as_ptr(), rest as usize) } == 0 {
                return Some(i);
            }
            i += 1;
        }
        None
    }

    #[test]
    fn stristr_matches_engine_reference() {
        TOWUPPER.store(crt_upper as Towupper as usize, Relaxed);
        WCSNICMP.store(crt_nicmp as Wcsnicmp as usize, Relaxed);
        let w = |t: &str| crate::ue::wide(t);
        let hay = ["/Game/PrimalEarth/Dinos/Rex/Rex_Character_BP.Rex_Character_BP_C", "Engine-INI:Foo", "ÄÖÜäöü/ünder", "", "aaab", ":"];
        let needles = [".", ":", "rex_c", "REX_CHARACTER_BP.", "engine-ini:", "äö", "ÜNDER", "aab", "b", "zz", "x"];
        for h in hay {
            for n in needles {
                let (hw, nw) = (w(h), w(n));
                let got = unsafe { stristr(hw.as_ptr(), nw.as_ptr()) };
                let got = (!got.is_null()).then(|| unsafe { got.offset_from(hw.as_ptr()) } as usize);
                assert_eq!(got, reference(&hw, &nw), "{h:?} / {n:?}");
            }
        }
        let empty = w("");
        assert!(unsafe { stristr(w("abc").as_ptr(), empty.as_ptr()) }.is_null());
    }
}

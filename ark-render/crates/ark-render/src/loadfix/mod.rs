//! Map-load & mod-load fix installer: exact O(1) `GObjLoaded.AddUnique` (`gobj_index`), inline ASCII
//! `TCString::Stristr` & `FString::EndsWith`, `UMaterialFunction::GetDependentFunctions` O(V+E)
//! DAG fix, `FAsyncPackage::FinishObjects` O(K) incremental clear, same-mod-list cache, and
//! 12-thread bulk pre-reader with zero-syscall `FMemFileHandle` (`IFileHandle`).

pub mod fast_paths;
pub mod file_index;
pub(crate) mod open_cost;
pub mod keep_assets;
pub mod keep_world;
mod gobj_index;
mod import_graph;
pub mod missing_movie;
pub mod mem_file;
pub mod mod_cache;
pub mod stream_file;

use std::sync::atomic::{AtomicUsize, Ordering::{Acquire, Release}};
use crate::call_sites::adds_to;

pub use file_index::{
    invalidate_file_index, stats as file_index_stats, trigger_menu_prewarm, trigger_mod_prewarm,
    walk_installed_mods,
};
pub(crate) use file_index::{set_walk_paused, walk_packages, walking};
pub use mem_file::set_enabled as set_mem_cache_enabled;

const SYM_CREATE_EXPORT: &str = "?CreateExport@ULinkerLoad@@AEAAPEAVUObject@@H@Z";
const SYM_STRISTR: &str = "?Stristr@?$TCString@_W@@SAPEB_WPEB_W0@Z";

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
            file_index::install(plan.install_file_index_prewarm, plan.install_loadfix_perf_hooks);
        }
    }
    if plan.install_loadfix_perf_hooks {
        fast_paths::install();
        restore_create_export_add_unique();
        gobj_index::install();
    }
}

/// Cleans up background pre-reader threads, RAM cache, mod cache, streaming client, and fast-path state on hot-swap.
pub fn on_deactivate() {
    stream_file::on_deactivate();
    file_index::on_deactivate();
    mod_cache::invalidate();
    fast_paths::on_deactivate();
    gobj_index::on_deactivate();
}

// DEAD-END: Stage 67 (#91) redirected CreateExport's `GObjLoaded.AddUnique` call to `Emplace`
// (local 7-mod TheIsland 172 s -> 64 s), but that call adds an export found already in memory,
// which can already be listed: duplicates, rig loads crashing in the package loader. Replaced by
// the exact index in gobj_index.rs. A game that took that patch (hot-swap from a payload with
// #91) gets the original call back here, so the index sees every AddUnique.
fn restore_create_export_add_unique() {
    let Some(s) = crate::symbols() else { return };
    let base = crate::exe_base();
    let (Some(f), Some(list), Some(add_unique), Some(emplace)) = (
        s.rva(SYM_CREATE_EXPORT),
        s.rva(gobj_index::SYM_GOBJ_LOADED),
        s.rva(gobj_index::SYM_GOBJ_ADD_UNIQUE),
        s.rva(gobj_index::SYM_GOBJ_EMPLACE),
    ) else {
        return;
    };
    let start = base + f as usize;
    let len = s.iter().map(|(_, r)| r).filter(|&r| r > f).min().map_or(0x1000, |r| (r - f) as usize).min(0x4000);
    let code = unsafe { std::slice::from_raw_parts(start as *const u8, len) };
    let adds = adds_to(code, start, base + list as usize);
    let (add_unique, emplace) = (base + add_unique as usize, base + emplace as usize);
    // Stock order: the AddUnique (found-existing path) comes first, the Emplace second.
    let [first, second] = &adds[..] else { return };
    if first.target != emplace || second.target != emplace {
        return; // stock code, nothing to restore
    }
    let call = start + first.at;
    let stock = ((add_unique as isize - (call + 5) as isize) as i32).to_le_bytes();
    let current = code[first.at + 1..first.at + 5].to_vec();
    // The loader registry knows the stock bytes when this process applied #91's patch.
    let ok = unsafe { crate::host::patch_bytes_once(call + 1, &stock, &stock) }.is_ok()
        || unsafe { crate::host::patch_bytes_once(call + 1, &current, &stock) }.is_ok();
    crate::log(if ok {
        "loadfix: CreateExport calls GObjLoaded.AddUnique again (Stage 67 Emplace redirect undone)"
    } else {
        "loadfix: could not undo the Stage 67 Emplace redirect in CreateExport"
    });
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

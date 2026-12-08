//! Same-mod-list zero-reload fast path for `UShooterEngine::LoadGameMods`.
//!
//! Stock `UShooterEngine::LoadGameMods` (`0x00ee62f0`) unconditionally zeroes
//! `UPrimalGlobals::PrimalGameDataOverride` (`+0x30`), runs `ForceGarbageCollection(true)`,
//! and reloads all mod packages even when rejoining or transferring across a cluster with the
//! exact same mod list (`39.8 s -> 0.0 s`).
//!
//! Conservative GC/pointer safety: every fast-path hit verifies that the ordered list of
//! `(Id, Version, GUID, ModType)` is non-empty and byte-identical, `UPrimalGlobals` is intact,
//! `bGameMediaLoaded == 1`, `PrimalGameDataOverride` still points to the exact recorded UObject,
//! that UObject has zero dead/GC flags (`RF_Unreachable | RF_PendingKill | RF_BeginDestroyed |
//! RF_FinishDestroyed`), and its slot in `GUObjectArray` still points back to it. Any mismatch
//! invalidates the cache and falls straight through to `UShooterEngine::LoadGameMods`.

use std::ffi::c_void;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};

use crate::ue::FString;

/// PDB-verified `FModInfo` layout (`pdbscan client class FModInfo`, size = 48 bytes).
#[repr(C)]
pub(crate) struct FModInfoRaw {
    pub id: u64,         // +0x00
    pub _title: FString, // +0x08 (16 bytes)
    pub version: u8,     // +0x18
    pub _pad: [u8; 3],   // +0x19..+0x1C
    pub guid: [u32; 4],  // +0x1C (16 bytes)
    pub mod_type: i32,   // +0x2C (4 bytes)
}

const _: () = assert!(core::mem::size_of::<FModInfoRaw>() == 48);
const _: () = assert!(core::mem::offset_of!(FModInfoRaw, id) == 0x00);
const _: () = assert!(core::mem::offset_of!(FModInfoRaw, version) == 0x18);
const _: () = assert!(core::mem::offset_of!(FModInfoRaw, guid) == 0x1C);
const _: () = assert!(core::mem::offset_of!(FModInfoRaw, mod_type) == 0x2C);

// PDB-verified client offsets (`ShooterGame.pdb`)
const UENGINE_GAME_SINGLETON_OFF: usize = 0x01D0;
const PRIMAL_GLOBALS_OVERRIDE_OFF: usize = 0x0030;
const PRIMAL_GLOBALS_MEDIA_LOADED_OFF: usize = 0x0108;
const UOBJECT_FLAGS_OFF: usize = 0x0008;
const UOBJECT_INTERNAL_INDEX_OFF: usize = 0x000C;

/// `RF_Unreachable (0x100) | RF_PendingKill (0x4000) | RF_BeginDestroyed (0x8000) | RF_FinishDestroyed (0x10000)`
pub(crate) const DEAD_OBJECT_FLAGS: u32 = 0x0001_C100;

const SYM_GUOBJECT_ARRAY: &str = "?GUObjectArray@@3VFUObjectArray@@A";
static GUOBJECT_ARRAY_ADDR: AtomicUsize = AtomicUsize::new(0);
static SAME_MOD_SKIPS: AtomicU64 = AtomicU64::new(0);

/// Order-preserving identity of a single `FModInfo` entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ModFingerprint {
    pub id: u64,
    pub version: u8,
    pub guid: [u32; 4],
    pub mod_type: i32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LoadedModsSnapshot {
    pub mods: Vec<ModFingerprint>,
    pub globals_ptr: usize,
    pub override_ptr: usize,
}

/// Live engine snapshot read from `UShooterEngine::GameSingleton` (`UPrimalGlobals`) and `GUObjectArray`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct LiveGlobalsProbe {
    pub globals_ptr: usize,
    pub override_ptr: usize,
    pub game_media_loaded: bool,
    pub override_alive: bool,
}

#[derive(Default)]
pub(crate) struct SameModCache {
    loaded: Option<LoadedModsSnapshot>,
}

impl SameModCache {
    pub(crate) fn can_skip(
        &mut self,
        requested: &[ModFingerprint],
        probe: LiveGlobalsProbe,
    ) -> bool {
        if requested.is_empty() {
            self.loaded = None;
            return false;
        }
        let Some(ref snap) = self.loaded else {
            return false;
        };
        let valid = snap.mods.as_slice() == requested
            && probe.globals_ptr != 0
            && probe.globals_ptr == snap.globals_ptr
            && probe.game_media_loaded
            && probe.override_ptr != 0
            && probe.override_ptr == snap.override_ptr
            && probe.override_alive;
        if !valid {
            self.loaded = None;
        }
        valid
    }

    pub(crate) fn record_loaded(
        &mut self,
        mods: Vec<ModFingerprint>,
        probe: LiveGlobalsProbe,
    ) -> bool {
        if mods.is_empty()
            || probe.globals_ptr == 0
            || !probe.game_media_loaded
            || probe.override_ptr == 0
            || !probe.override_alive
        {
            self.loaded = None;
            return false;
        }
        self.loaded = Some(LoadedModsSnapshot {
            mods,
            globals_ptr: probe.globals_ptr,
            override_ptr: probe.override_ptr,
        });
        true
    }

    pub(crate) fn invalidate(&mut self) {
        self.loaded = None;
    }

    #[cfg(test)]
    pub(crate) fn is_populated(&self) -> bool {
        self.loaded.is_some()
    }
}

static CACHE: OnceLock<Mutex<SameModCache>> = OnceLock::new();

fn cache() -> &'static Mutex<SameModCache> {
    CACHE.get_or_init(|| Mutex::new(SameModCache::default()))
}

pub(crate) fn init_symbols() {
    if let Some(addr) = crate::ue::sym(SYM_GUOBJECT_ARRAY) {
        GUOBJECT_ARRAY_ADDR.store(addr, Ordering::Release);
    }
}

/// Invalidates the cached loaded-mod snapshot (called on mod file changes, empty mod loads,
/// failed `LoadGameMods`, or hot-swap deactivation).
pub fn invalidate() {
    if let Some(lock) = CACHE.get() {
        if let Ok(mut g) = lock.lock() {
            g.invalidate();
        }
    }
}

pub fn skip_count() -> u64 {
    SAME_MOD_SKIPS.load(Ordering::Relaxed)
}

/// Verifies that `obj_ptr` is a live `UObject` registered in `GUObjectArray` at its own
/// `InternalIndex` with none of `DEAD_OBJECT_FLAGS` set.
pub(crate) unsafe fn is_uobject_alive(guobj_base: usize, obj_ptr: usize) -> bool {
    if guobj_base == 0 || obj_ptr < 0x10000 {
        return false;
    }
    let obj = obj_ptr as *const u8;
    let flags = unsafe { *(obj.add(UOBJECT_FLAGS_OFF) as *const u32) };
    if (flags & DEAD_OBJECT_FLAGS) != 0 {
        return false;
    }
    let idx = unsafe { *(obj.add(UOBJECT_INTERNAL_INDEX_OFF) as *const i32) };
    if idx < 0 {
        return false;
    }
    let num_elements = unsafe { *((guobj_base + 0x24) as *const i32) };
    if idx >= num_elements {
        return false;
    }
    let chunk_idx = (idx >> 16) as usize;
    let num_chunks = unsafe { *((guobj_base + 0x2C) as *const i32) };
    if (chunk_idx as i32) >= num_chunks {
        return false;
    }
    let objects = unsafe { *((guobj_base + 0x10) as *const *const *const u8) };
    if (objects as usize) < 0x10000 {
        return false;
    }
    let chunk = unsafe { *objects.add(chunk_idx) };
    if (chunk as usize) < 0x10000 {
        return false;
    }
    // `FUObjectItem` stride is 16 bytes (`+0x00: Object*`, `+0x08: SerialNumber`).
    let slot_obj = unsafe { *(chunk.add(((idx & 0xFFFF) as usize) * 16) as *const usize) };
    slot_obj == obj_ptr
}

/// Reads the ordered list of `FModInfo` fingerprints from the `const TArray<FModInfo>&` argument.
pub(crate) unsafe fn extract_mod_fingerprints(mods_tarray: *const c_void) -> Option<Vec<ModFingerprint>> {
    if (mods_tarray as usize) < 0x10000 {
        return None;
    }
    let base = mods_tarray as *const u8;
    let data = unsafe { *(base as *const *const FModInfoRaw) };
    let num = unsafe { *(base.add(8) as *const i32) };
    if num < 0 || num > 1024 {
        return None;
    }
    if num == 0 {
        return Some(Vec::new());
    }
    if (data as usize) < 0x10000 {
        return None;
    }
    let mut out = Vec::with_capacity(num as usize);
    for i in 0..(num as usize) {
        let entry = unsafe { &*data.add(i) };
        out.push(ModFingerprint {
            id: entry.id,
            version: entry.version,
            guid: entry.guid,
            mod_type: entry.mod_type,
        });
    }
    Some(out)
}

unsafe fn probe_live_globals(engine: *mut c_void) -> LiveGlobalsProbe {
    let empty = LiveGlobalsProbe {
        globals_ptr: 0,
        override_ptr: 0,
        game_media_loaded: false,
        override_alive: false,
    };
    if (engine as usize) < 0x10000 {
        return empty;
    }
    let globals_ptr = unsafe { *((engine as *const u8).add(UENGINE_GAME_SINGLETON_OFF) as *const usize) };
    if globals_ptr < 0x10000 {
        return empty;
    }
    let globals = globals_ptr as *const u8;
    let override_ptr = unsafe { *(globals.add(PRIMAL_GLOBALS_OVERRIDE_OFF) as *const usize) };
    let game_media_loaded = unsafe { *globals.add(PRIMAL_GLOBALS_MEDIA_LOADED_OFF) } != 0;
    let guobj = GUOBJECT_ARRAY_ADDR.load(Ordering::Acquire);
    let override_alive = unsafe { is_uobject_alive(guobj, override_ptr) };
    LiveGlobalsProbe {
        globals_ptr,
        override_ptr,
        game_media_loaded,
        override_alive,
    }
}

/// Returns `true` if `UShooterEngine::LoadGameMods` can safely skip reloading because the exact
/// same non-empty mod list and `UPrimalGlobals::PrimalGameDataOverride` are already loaded and
/// verified alive in `GUObjectArray`.
pub(crate) unsafe fn try_skip_same_mods(
    engine: *mut c_void,
    requested: &[ModFingerprint],
) -> bool {
    if crate::has_switch("-noarksamemodcache") || requested.is_empty() {
        invalidate();
        return false;
    }
    let probe = unsafe { probe_live_globals(engine) };
    let hit = cache()
        .lock()
        .map(|mut c| c.can_skip(requested, probe))
        .unwrap_or(false);
    if hit {
        let skips = SAME_MOD_SKIPS.fetch_add(1, Ordering::Relaxed) + 1;
        let ids: Vec<String> = requested.iter().map(|m| m.id.to_string()).collect();
        crate::log(&format!(
            "loadfix: LoadGameMods fast-skip #{skips} (same {} mod(s) [{}] already loaded & verified live)",
            requested.len(),
            ids.join(",")
        ));
        crate::diag::event(
            "load_mods_cache_hit",
            &format!("skipped reloading {} identical mod(s)", requested.len()),
            &format!("\"mod_count\":{},\"skip_count\":{skips}", requested.len()),
        );
    }
    hit
}

/// Records the successfully loaded mod list & live `UPrimalGlobals::PrimalGameDataOverride`
/// pointer right after `UShooterEngine::LoadGameMods` returns `true`.
pub(crate) unsafe fn record_loaded_mods(engine: *mut c_void, loaded: Vec<ModFingerprint>) {
    if crate::has_switch("-noarksamemodcache") || loaded.is_empty() {
        invalidate();
        return;
    }
    let probe = unsafe { probe_live_globals(engine) };
    let ok = cache()
        .lock()
        .map(|mut c| c.record_loaded(loaded, probe))
        .unwrap_or(false);
    if !ok {
        crate::log("loadfix: same-mod cache skipped recording (PrimalGameDataOverride not verified live)");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fp(id: u64, version: u8) -> ModFingerprint {
        ModFingerprint {
            id,
            version,
            guid: [id as u32, (id >> 32) as u32, version as u32, 0xCAFE],
            mod_type: 1,
        }
    }

    #[test]
    fn same_mod_cache_hits_only_when_mods_and_live_override_match_exactly() {
        let mut c = SameModCache::default();
        let mods_a = vec![fp(1404697612, 1), fp(1967741708, 2)];
        let good_probe = LiveGlobalsProbe {
            globals_ptr: 0x1000_0000,
            override_ptr: 0x2000_0000,
            game_media_loaded: true,
            override_alive: true,
        };

        // Cold cache misses.
        assert!(!c.can_skip(&mods_a, good_probe));
        assert!(c.record_loaded(mods_a.clone(), good_probe));
        assert!(c.is_populated());

        // Exact same ordered mod list + live intact PrimalGameDataOverride -> HIT!
        assert!(c.can_skip(&mods_a, good_probe));

        // Mod order change -> immediate miss + invalidation!
        let swapped = vec![fp(1967741708, 2), fp(1404697612, 1)];
        assert!(!c.can_skip(&swapped, good_probe));
        assert!(!c.is_populated());

        // Re-populate and test version change -> miss + invalidation.
        assert!(c.record_loaded(mods_a.clone(), good_probe));
        let bumped = vec![fp(1404697612, 2), fp(1967741708, 2)];
        assert!(!c.can_skip(&bumped, good_probe));
        assert!(!c.is_populated());

        // Re-populate and test dead/GC'd override object -> miss + invalidation.
        assert!(c.record_loaded(mods_a.clone(), good_probe));
        let dead_probe = LiveGlobalsProbe { override_alive: false, ..good_probe };
        assert!(!c.can_skip(&mods_a, dead_probe));
        assert!(!c.is_populated());

        // Re-populate and test changed override pointer -> miss + invalidation.
        assert!(c.record_loaded(mods_a.clone(), good_probe));
        let moved_probe = LiveGlobalsProbe { override_ptr: 0x3000_0000, ..good_probe };
        assert!(!c.can_skip(&mods_a, moved_probe));
        assert!(!c.is_populated());

        // Re-populate and test bGameMediaLoaded == false -> miss + invalidation.
        assert!(c.record_loaded(mods_a.clone(), good_probe));
        let unloaded_media = LiveGlobalsProbe { game_media_loaded: false, ..good_probe };
        assert!(!c.can_skip(&mods_a, unloaded_media));
        assert!(!c.is_populated());

        // Empty mod list must never skip and must invalidate cached state.
        assert!(c.record_loaded(mods_a.clone(), good_probe));
        assert!(!c.can_skip(&[], good_probe));
        assert!(!c.is_populated());
    }

    #[test]
    fn is_uobject_alive_validates_flags_and_guobject_array_backpointer() {
        #[repr(C)]
        #[allow(dead_code)]
        struct FakeUObject {
            _vt: usize,
            flags: u32,
            internal_index: i32,
        }
        #[repr(C)]
        #[allow(dead_code)]
        struct FakeItem {
            object: usize,
            serial: i32,
            _pad: i32,
        }

        let mut alive = FakeUObject { _vt: 0, flags: 0x0000_0081, internal_index: 0 };
        let mut pending = FakeUObject { _vt: 0, flags: 0x0000_4000, internal_index: 1 };
        let mut unreach = FakeUObject { _vt: 0, flags: 0x0000_0100, internal_index: 2 };
        let mut stale = FakeUObject { _vt: 0, flags: 0, internal_index: 3 };

        let chunk = [
            FakeItem { object: &mut alive as *mut FakeUObject as usize, serial: 1, _pad: 0 },
            FakeItem { object: &mut pending as *mut FakeUObject as usize, serial: 2, _pad: 0 },
            FakeItem { object: &mut unreach as *mut FakeUObject as usize, serial: 3, _pad: 0 },
            FakeItem { object: 0, serial: 4, _pad: 0 }, // slot cleared by GC!
        ];
        let chunks = [chunk.as_ptr() as *const u8];
        let mut guobj = [0u64; 8];
        let gp = guobj.as_mut_ptr() as *mut u8;
        unsafe {
            *(gp.add(0x10) as *mut usize) = chunks.as_ptr() as usize;
            *(gp.add(0x24) as *mut i32) = 4;
            *(gp.add(0x2C) as *mut i32) = 1;
        }
        let base = gp as usize;

        unsafe {
            assert!(is_uobject_alive(base, &alive as *const FakeUObject as usize));
            assert!(!is_uobject_alive(base, &pending as *const FakeUObject as usize));
            assert!(!is_uobject_alive(base, &unreach as *const FakeUObject as usize));
            assert!(!is_uobject_alive(base, &stale as *const FakeUObject as usize));
            assert!(!is_uobject_alive(0, &alive as *const FakeUObject as usize));
            assert!(!is_uobject_alive(base, 0));
        }
    }
}

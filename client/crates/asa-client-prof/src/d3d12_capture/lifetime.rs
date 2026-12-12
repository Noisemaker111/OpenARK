//! Zero-VRAM-leak live-resource tracking for captured D3D12 resources.
//!
//! Root cause (live `--capture-d3d12 --rt-readback`, frame 121): view records held raw
//! `ID3D12Resource*` pointers with no lifetime tracking, so a stale RTV (freed/reused
//! swapchain backbuffer) was passed to `IUnknown::from_raw` + `cast` and crashed.
//!
//! Fix: attach a 40-byte COM death observer to each resource via
//! `ID3D12Object::SetPrivateDataInterface`. The observer holds **no** reference to the
//! resource (we `Release` our local handle right after `SetPrivateDataInterface`
//! `AddRef`s it), so nothing is pinned in VRAM. When the resource is destroyed, D3D12
//! releases the observer, which removes `(ptr, generation)` from a lock-isolated
//! registry. Views store the generation, so ABA pointer reuse (new resource at a freed
//! address) can never resurrect a stale binding: `is_resource_alive_gen` is fail-closed.
//!
//! The registry has its own lock, never touched while holding `CAPTURE_STATE`, so the
//! observer callback (fired from arbitrary D3D12 destruction paths) cannot deadlock.
//! Resources created before hooks attached (incl. reserved resources, which have no
//! creation hook here) are marked lazily on first observed view creation.

use std::collections::HashMap;
use std::sync::RwLock;
use std::sync::atomic::{AtomicU64, Ordering, fence};

/// `IID_IUnknown` (`00000000-0000-0000-C000-000000000046`) in GUID memory layout.
pub(crate) const IID_IUNKNOWN_BYTES: [u8; 16] = [0, 0, 0, 0, 0, 0, 0, 0, 0xC0, 0, 0, 0, 0, 0, 0, 0x46];
/// `OPENARK_RESOURCE_DEATH_GUID`: private-data key for the death observer.
const OPENARK_RESOURCE_DEATH_GUID: [u8; 16] = [
    0x4F, 0x70, 0x65, 0x6E, 0x41, 0x52, 0x4B, 0x44, 0x45, 0x41, 0x54, 0x48, 0xFF, 0x01, 0x9C, 0x7E,
];
const S_OK: i32 = 0;
const E_NOINTERFACE: i32 = 0x8000_4002u32 as i32;
const E_INVALIDARG: i32 = 0x8007_0057u32 as i32;

/// Thread-safe `(resource_ptr -> generation)` live registry with ABA-safe generations.
pub struct LifetimeRegistry {
    live: RwLock<HashMap<usize, u64>>,
    next_generation: AtomicU64,
}

impl LifetimeRegistry {
    pub fn new() -> Self {
        Self {
            live: RwLock::new(HashMap::new()),
            next_generation: AtomicU64::new(1),
        }
    }

    /// Registers `ptr` if absent and returns `(generation, newly_inserted)`.
    /// Generations are monotonic and never reused, so stale `(ptr, old_gen)` pairs
    /// can never match a later resource allocated at the same address.
    pub fn begin_registration(&self, ptr: usize) -> (u64, bool) {
        let mut live = self.live.write().unwrap_or_else(|e| e.into_inner());
        if let Some(&generation) = live.get(&ptr) {
            return (generation, false);
        }
        let generation = self.next_generation.fetch_add(1, Ordering::AcqRel).max(1);
        live.insert(ptr, generation);
        (generation, true)
    }

    /// Registers `ptr` (or returns its existing generation). Pure registry path.
    #[cfg(test)]
    pub fn mark_live(&self, ptr: usize) -> u64 {
        self.begin_registration(ptr).0
    }

    pub fn generation(&self, ptr: usize) -> Option<u64> {
        self.live.read().unwrap_or_else(|e| e.into_inner()).get(&ptr).copied()
    }

    pub fn is_alive(&self, ptr: usize) -> bool {
        ptr != 0 && self.generation(ptr).is_some()
    }

    /// `true` only when `ptr` is currently live with exactly `generation`.
    pub fn is_alive_gen(&self, ptr: usize, generation: u64) -> bool {
        generation != 0 && self.generation(ptr) == Some(generation)
    }

    /// Removes `ptr` only when its current generation matches `generation`
    /// (a stale observer firing after pointer reuse must not evict the new entry).
    pub fn on_resource_destroyed(&self, ptr: usize, generation: u64) {
        let mut live = self.live.write().unwrap_or_else(|e| e.into_inner());
        if live.get(&ptr) == Some(&generation) {
            live.remove(&ptr);
        }
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.live.read().unwrap_or_else(|e| e.into_inner()).len()
    }

    #[cfg(test)]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Clears all registrations (detach). Observers still attached to live resources
    /// fire later with their old generation and harmlessly no-op against new entries.
    pub fn clear(&self) {
        self.live.write().unwrap_or_else(|e| e.into_inner()).clear();
    }
}

impl Default for LifetimeRegistry {
    fn default() -> Self {
        Self::new()
    }
}

/// Process-global registry, isolated from `CAPTURE_STATE` (see module docs).
pub static LIFETIME_REGISTRY: std::sync::LazyLock<LifetimeRegistry> = std::sync::LazyLock::new(LifetimeRegistry::new);

pub fn is_resource_alive(resource_ptr: usize) -> bool {
    LIFETIME_REGISTRY.is_alive(resource_ptr)
}

pub fn is_resource_alive_gen(resource_ptr: usize, generation: u64) -> bool {
    LIFETIME_REGISTRY.is_alive_gen(resource_ptr, generation)
}

pub fn live_resource_generation(resource_ptr: usize) -> Option<u64> {
    LIFETIME_REGISTRY.generation(resource_ptr)
}

pub fn on_resource_destroyed(resource_ptr: usize, generation: u64) {
    LIFETIME_REGISTRY.on_resource_destroyed(resource_ptr, generation);
}

pub fn clear_live_resources() {
    LIFETIME_REGISTRY.clear();
}

// =============================================================================
// COM death observer (holds NO reference to the observed resource)
// =============================================================================

type ObserverQueryInterfaceFn =
    unsafe extern "system" fn(*mut std::ffi::c_void, *const u8, *mut *mut std::ffi::c_void) -> i32;
type ObserverRefFn = unsafe extern "system" fn(*mut std::ffi::c_void) -> u32;

/// Minimal `IUnknown` vtable for [`ResourceDeathObserver`].
#[repr(C)]
pub struct ResourceDeathObserverVtbl {
    pub query_interface: ObserverQueryInterfaceFn,
    pub add_ref: ObserverRefFn,
    pub release: ObserverRefFn,
}

static RESOURCE_DEATH_OBSERVER_VTBL: ResourceDeathObserverVtbl = ResourceDeathObserverVtbl {
    query_interface: observer_query_interface,
    add_ref: observer_add_ref,
    release: observer_release,
};

/// 40-byte heap observer owned solely by the observed resource's private data.
#[repr(C)]
pub struct ResourceDeathObserver {
    vtable: *const ResourceDeathObserverVtbl,
    ref_count: std::sync::atomic::AtomicU32,
    resource_ptr: usize,
    generation: u64,
    callback: fn(usize, u64),
}

impl ResourceDeathObserver {
    pub fn new(resource_ptr: usize, generation: u64, callback: fn(usize, u64)) -> Self {
        Self {
            vtable: &raw const RESOURCE_DEATH_OBSERVER_VTBL,
            ref_count: std::sync::atomic::AtomicU32::new(1),
            resource_ptr,
            generation,
            callback,
        }
    }
}

unsafe extern "system" fn observer_query_interface(
    this: *mut std::ffi::c_void,
    riid: *const u8,
    ppv: *mut *mut std::ffi::c_void,
) -> i32 {
    if this.is_null() || ppv.is_null() {
        return E_INVALIDARG;
    }
    if riid.is_null() || unsafe { std::slice::from_raw_parts(riid, 16) } != IID_IUNKNOWN_BYTES {
        return E_NOINTERFACE;
    }
    unsafe { observer_add_ref(this) };
    unsafe { *ppv = this };
    S_OK
}

unsafe extern "system" fn observer_add_ref(this: *mut std::ffi::c_void) -> u32 {
    let observer = unsafe { &*(this as *const ResourceDeathObserver) };
    observer.ref_count.fetch_add(1, Ordering::Relaxed) + 1
}

unsafe extern "system" fn observer_release(this: *mut std::ffi::c_void) -> u32 {
    let observer = unsafe { &*(this as *const ResourceDeathObserver) };
    let prev = observer.ref_count.fetch_sub(1, Ordering::AcqRel);
    if prev == 1 {
        fence(Ordering::Acquire);
        let resource_ptr = observer.resource_ptr;
        let generation = observer.generation;
        let callback = observer.callback;
        drop(unsafe { Box::from_raw(this as *mut ResourceDeathObserver) });
        callback(resource_ptr, generation);
        0
    } else {
        prev - 1
    }
}

/// Attaches the death observer to a live `ID3D12Resource*` and returns its generation,
/// or `None` when already being registered / `SetPrivateDataInterface` fails (fail
/// closed: the tentative registry entry is removed, never left marked live).
#[cfg(windows)]
pub(crate) unsafe fn mark_resource_live(resource_raw: *mut std::ffi::c_void) -> Option<u64> {
    let ptr = resource_raw as usize;
    if ptr < 0x1_0000 {
        return None;
    }
    let (generation, newly_inserted) = LIFETIME_REGISTRY.begin_registration(ptr);
    if !newly_inserted {
        return Some(generation);
    }
    let observer = Box::into_raw(Box::new(ResourceDeathObserver::new(
        ptr,
        generation,
        on_resource_destroyed,
    ))) as *mut std::ffi::c_void;
    // ID3D12Object vtable slot 5 = SetPrivateDataInterface(REFGUID, void*).
    let vtable = unsafe { *(resource_raw as *const *const usize) };
    if (vtable as usize) < 0x1_0000 {
        unsafe { observer_release(observer) };
        LIFETIME_REGISTRY.on_resource_destroyed(ptr, generation);
        return None;
    }
    type SetPrivateDataInterfaceFn =
        unsafe extern "system" fn(*mut std::ffi::c_void, *const u8, *const std::ffi::c_void) -> i32;
    let set_private: SetPrivateDataInterfaceFn = unsafe { std::mem::transmute(*vtable.add(5)) };
    let hr = unsafe { set_private(resource_raw, OPENARK_RESOURCE_DEATH_GUID.as_ptr(), observer) };
    // SetPrivateDataInterface AddRef'd the observer (1 -> 2); drop our local ref (-> 1)
    // so ONLY the resource owns it. On failure this Release frees the box (and fires
    // the gen-checked removal). Net observer refs held by us across frames: zero.
    unsafe { observer_release(observer) };
    if hr != S_OK {
        LIFETIME_REGISTRY.on_resource_destroyed(ptr, generation);
        return None;
    }
    Some(generation)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    static TEST_CALLBACK_PTR: AtomicUsize = AtomicUsize::new(0);
    static TEST_CALLBACK_GEN: AtomicU64 = AtomicU64::new(0);
    static TEST_CALLBACK_COUNT: AtomicUsize = AtomicUsize::new(0);

    fn recording_callback(ptr: usize, generation: u64) {
        TEST_CALLBACK_PTR.store(ptr, Ordering::SeqCst);
        TEST_CALLBACK_GEN.store(generation, Ordering::SeqCst);
        TEST_CALLBACK_COUNT.fetch_add(1, Ordering::SeqCst);
    }

    #[test]
    fn observer_com_refcount_lifecycle_and_callback() {
        TEST_CALLBACK_COUNT.store(0, Ordering::SeqCst);
        let raw = Box::into_raw(Box::new(ResourceDeathObserver::new(0x1000, 42, recording_callback)))
            as *mut std::ffi::c_void;
        // QueryInterface(IID_IUnknown) AddRefs and returns self.
        let mut out: *mut std::ffi::c_void = std::ptr::null_mut();
        let hr = unsafe { observer_query_interface(raw, IID_IUNKNOWN_BYTES.as_ptr(), &mut out) };
        assert_eq!(hr, S_OK);
        assert_eq!(out, raw);
        // QueryInterface(other) -> E_NOINTERFACE, ppv untouched.
        let mut out2: *mut std::ffi::c_void = std::ptr::null_mut();
        let hr = unsafe { observer_query_interface(raw, [0xFFu8; 16].as_ptr(), &mut out2) };
        assert_eq!(hr, E_NOINTERFACE);
        assert!(out2.is_null());
        // Refs now 2 (initial + QI). AddRef -> 3; three Releases -> 2, 1, 0.
        assert_eq!(unsafe { observer_add_ref(raw) }, 3);
        assert_eq!(unsafe { observer_release(raw) }, 2);
        assert_eq!(unsafe { observer_release(raw) }, 1);
        assert_eq!(TEST_CALLBACK_COUNT.load(Ordering::SeqCst), 0);
        assert_eq!(unsafe { observer_release(raw) }, 0);
        assert_eq!(TEST_CALLBACK_COUNT.load(Ordering::SeqCst), 1);
        assert_eq!(TEST_CALLBACK_PTR.load(Ordering::SeqCst), 0x1000);
        assert_eq!(TEST_CALLBACK_GEN.load(Ordering::SeqCst), 42);
    }

    #[test]
    fn aba_pointer_reuse_generation_isolates_stale_views() {
        let reg = LifetimeRegistry::new();
        let (gen1, inserted) = reg.begin_registration(0x1000);
        assert!(inserted && gen1 >= 1);
        assert!(reg.is_alive_gen(0x1000, gen1));
        reg.on_resource_destroyed(0x1000, gen1);
        assert!(!reg.is_alive_gen(0x1000, gen1));
        assert!(!reg.is_alive(0x1000));
        let (gen2, inserted) = reg.begin_registration(0x1000);
        assert!(inserted && gen2 > gen1);
        assert!(!reg.is_alive_gen(0x1000, gen1), "stale gen must stay dead after reuse");
        assert!(reg.is_alive_gen(0x1000, gen2));
        // Stale observer firing late must not evict the new generation.
        reg.on_resource_destroyed(0x1000, gen1);
        assert!(reg.is_alive_gen(0x1000, gen2));
        assert_eq!(reg.mark_live(0x1000), gen2, "re-mark returns existing generation");
        assert_eq!(reg.len(), 1);
        assert!(!reg.is_empty());
        assert!(!reg.is_alive_gen(0x1000, 0), "generation 0 is never alive");
    }
}

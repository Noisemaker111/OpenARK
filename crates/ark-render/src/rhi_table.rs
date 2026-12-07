//! Swaps GDynamicRHI's vtables for copies we own, publishing the vptr atomically only after slots are filled.
//!
//! Table lengths come from the PDB (generated `rhi.rs`), not from walking memory: the
//! exe is built without RTTI, so its tables sit back to back and a walk runs from one
//! straight into the next.
use std::sync::atomic::{AtomicUsize, Ordering};

pub struct Swapped {
    /// The game's own methods, in slot order.
    pub original: &'static [usize],
    /// The copy the game calls through; Rust methods are written into its slots.
    pub table: &'static mut [usize],
}

/// Deferred atomic vptr publication handle returned by [`prepare`].
pub struct PublishHandle {
    vptr_slot: *mut usize,
    table_addr: usize,
}

impl PublishHandle {
    /// Atomically points the live object's vptr at the populated table with Release ordering.
    ///
    /// # Safety
    /// Every slot in the prepared table and any side tables it reads (e.g. `hooks::ORIGINAL`)
    /// must be completely initialized before calling `publish`.
    pub unsafe fn publish(self) {
        unsafe { (&*(self.vptr_slot as *const AtomicUsize)).store(self.table_addr, Ordering::Release) };
    }
}

/// Allocates a copy of the object's current vtable without modifying its live vptr yet.
/// Callers populate `Swapped.table` (and side tables) first, then call [`PublishHandle::publish`].
///
/// # Safety
/// `vptr_slot` must be the address of a live object's vtable pointer whose table has
/// at least `len` entries.
pub unsafe fn prepare(vptr_slot: *mut usize, len: usize) -> (Swapped, PublishHandle) {
    let old = unsafe { (&*(vptr_slot as *const AtomicUsize)).load(Ordering::Acquire) } as *const usize;
    let original: &'static [usize] = unsafe { std::slice::from_raw_parts(old, len) };
    let table: &'static mut [usize] = Box::leak(original.to_vec().into_boxed_slice());
    let table_addr = table.as_ptr() as usize;
    (Swapped { original, table }, PublishHandle { vptr_slot, table_addr })
}

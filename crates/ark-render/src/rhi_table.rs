//! Swaps GDynamicRHI's vtables for copies we own. Every slot starts as the game's own
//! D3D11 method, and Rust methods replace slots one at a time, so the game keeps
//! running the whole way through the port and each slot's gain can be measured.
//!
//! Table lengths come from the PDB (generated `rhi.rs`), not from walking memory: the
//! exe is built without RTTI, so its tables sit back to back and a walk runs from one
//! straight into the next.

pub struct Swapped {
    /// The game's own methods, in slot order.
    pub original: &'static [usize],
    /// The copy the game now calls through; Rust methods are written into its slots.
    pub table: &'static mut [usize],
}

/// Points the object's vptr at a copy of its current table and returns both.
///
/// # Safety
/// `vptr_slot` must be the address of a live object's vtable pointer whose table has
/// at least `len` entries.
pub unsafe fn swap(vptr_slot: *mut usize, len: usize) -> Swapped {
    let old = unsafe { *vptr_slot } as *const usize;
    let original: &'static [usize] = unsafe { std::slice::from_raw_parts(old, len) };
    let table: &'static mut [usize] = Box::leak(original.to_vec().into_boxed_slice());
    unsafe { *vptr_slot = table.as_ptr() as usize };
    Swapped { original, table }
}

//! Swaps GDynamicRHI's vtables for copies we own. Every slot starts as the game's own
//! D3D11 method, and Rust methods replace slots one at a time, so the game keeps
//! running the whole way through the port and each slot's gain can be measured.

/// Code ranges of the loaded exe, read from its in-memory PE headers. A vtable ends at
/// the first entry that does not point into code (the next table's RTTI pointer).
pub fn code_ranges(base: usize) -> Vec<(usize, usize)> {
    unsafe {
        let rd32 = |o: usize| *((base + o) as *const u32) as usize;
        let rd16 = |o: usize| *((base + o) as *const u16) as usize;
        let nt = rd32(0x3c);
        let n = rd16(nt + 6);
        let opt = rd16(nt + 20);
        let first = nt + 24 + opt;
        (0..n)
            .map(|i| first + i * 40)
            .filter(|&s| rd32(s + 36) & 0x2000_0000 != 0)
            .map(|s| (base + rd32(s + 12), base + rd32(s + 12) + rd32(s + 8)))
            .collect()
    }
}

pub struct Swapped {
    pub original: &'static [usize],
    /// The copy the game now calls through; Rust methods are written into its slots.
    #[allow(dead_code)]
    pub table: &'static mut [usize],
}

/// Points the object's vptr at a copy of its current table and returns both.
///
/// # Safety
/// `vptr_slot` must be the address of a live object's vtable pointer.
pub unsafe fn swap(vptr_slot: *mut usize, code: &[(usize, usize)]) -> Swapped {
    let in_code = |p: usize| code.iter().any(|&(a, b)| p >= a && p < b);
    let old = unsafe { *vptr_slot } as *const usize;
    let mut len = 0;
    while in_code(unsafe { *old.add(len) }) {
        len += 1;
    }
    let original: &'static [usize] = unsafe { std::slice::from_raw_parts(old, len) };
    let table: &'static mut [usize] = Box::leak(original.to_vec().into_boxed_slice());
    unsafe { *vptr_slot = table.as_ptr() as usize };
    Swapped { original, table }
}

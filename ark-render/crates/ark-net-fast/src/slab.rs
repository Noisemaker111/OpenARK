//! Page-aligned pre-allocated fixed-buffer slab (`PacketSlab`) for zero-allocation UDP batching and `io_uring` `IORING_REGISTER_BUFFERS`.

use std::alloc::{Layout, alloc_zeroed, dealloc};
use std::ptr::NonNull;

/// Default maximum UDP datagram slot stride (2048 B: power-of-two, cache-line aligned, holds full 1,472 B MTU + headroom).
pub const DEFAULT_SLOT_STRIDE: usize = 2048;

/// Page alignment (4 KiB) for optimal `io_uring` fixed-buffer pinning and DMA friendliness.
const PAGE_ALIGN: usize = 4096;

/// Contiguous page-aligned packet memory slab divided into `slot_count` fixed-stride slots.
/// Zero heap allocations occur after construction; slices can be registered directly with
/// `IORING_REGISTER_BUFFERS` as a contiguous registered buffer or per-chunk `iovec`s.
pub struct PacketSlab {
    ptr: NonNull<u8>,
    layout: Layout,
    slot_count: usize,
    slot_stride: usize,
}

unsafe impl Send for PacketSlab {}

impl PacketSlab {
    /// Allocates a zeroed, 4 KiB-aligned slab of `slot_count * aligned_stride` bytes.
    pub fn new(slot_count: usize, min_slot_size: usize) -> Self {
        assert!(slot_count > 0, "slot_count must be > 0");
        assert!(min_slot_size > 0, "min_slot_size must be > 0");
        // Round slot stride up to 64-byte cache line boundary to prevent false sharing.
        let slot_stride = (min_slot_size + 63) & !63;
        let total_bytes = slot_count
            .checked_mul(slot_stride)
            .expect("PacketSlab size overflow");
        let padded_bytes = (total_bytes + PAGE_ALIGN - 1) & !(PAGE_ALIGN - 1);
        let layout = Layout::from_size_align(padded_bytes, PAGE_ALIGN)
            .expect("valid page-aligned layout");
        let raw = unsafe { alloc_zeroed(layout) };
        let ptr = NonNull::new(raw).expect("PacketSlab allocation failed");
        Self {
            ptr,
            layout,
            slot_count,
            slot_stride,
        }
    }

    #[inline]
    pub fn slot_count(&self) -> usize {
        self.slot_count
    }

    #[inline]
    pub fn slot_stride(&self) -> usize {
        self.slot_stride
    }

    #[inline]
    pub fn total_bytes(&self) -> usize {
        self.layout.size()
    }

    #[inline]
    pub fn base_ptr(&self) -> *mut u8 {
        self.ptr.as_ptr()
    }

    #[inline]
    pub fn slot_ptr(&self, idx: usize) -> *mut u8 {
        debug_assert!(idx < self.slot_count);
        unsafe { self.ptr.as_ptr().add(idx * self.slot_stride) }
    }

    #[inline]
    pub fn slot(&self, idx: usize) -> &[u8] {
        assert!(idx < self.slot_count, "slot index out of bounds");
        unsafe { std::slice::from_raw_parts(self.slot_ptr(idx), self.slot_stride) }
    }

    #[inline]
    pub fn slot_mut(&mut self, idx: usize) -> &mut [u8] {
        assert!(idx < self.slot_count, "slot index out of bounds");
        unsafe { std::slice::from_raw_parts_mut(self.slot_ptr(idx), self.slot_stride) }
    }

    /// Returns a contiguous mutable slice covering the entire usable slab (`slot_count * slot_stride`).
    #[inline]
    pub fn as_mut_slice(&mut self) -> &mut [u8] {
        unsafe {
            std::slice::from_raw_parts_mut(self.ptr.as_ptr(), self.slot_count * self.slot_stride)
        }
    }

    #[cfg(target_os = "linux")]
    pub fn as_iovec(&self) -> crate::sys::IoVec {
        crate::sys::IoVec {
            iov_base: self.ptr.as_ptr().cast(),
            iov_len: self.layout.size(),
        }
    }
}

impl Drop for PacketSlab {
    fn drop(&mut self) {
        unsafe { dealloc(self.ptr.as_ptr(), self.layout) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slab_alignment_and_isolation() {
        let mut slab = PacketSlab::new(64, 1500);
        assert_eq!(slab.base_ptr() as usize % PAGE_ALIGN, 0);
        assert_eq!(slab.slot_stride() % 64, 0);
        assert!(slab.slot_stride() >= 1500);
        assert_eq!(slab.slot_count(), 64);

        for i in 0..64 {
            slab.slot_mut(i)[0] = i as u8;
            slab.slot_mut(i)[1499] = (255 - i) as u8;
        }
        for i in 0..64 {
            assert_eq!(slab.slot(i)[0], i as u8);
            assert_eq!(slab.slot(i)[1499], (255 - i) as u8);
        }
    }
}

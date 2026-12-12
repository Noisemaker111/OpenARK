//! 32-byte aligned buffer allocator and runtime CPUID AVX2+FMA dispatch helpers.

use std::alloc::{self, Layout};
use std::ops::{Deref, DerefMut};
use std::ptr::NonNull;
use std::slice;

/// Alignment in bytes required for optimal 256-bit AVX2 loads/stores (`vmovaps`).
pub const AVX2_ALIGN: usize = 32;

/// Returns `true` if the current CPU supports both `AVX2` and `FMA` (256-bit `8x f32` FMA).
///
/// Uses Rust's cached CPUID detection (`is_x86_feature_detected!`) on `x86_64`, and always
/// returns `false` on non-`x86_64` architectures (transparently selecting the scalar fallback).
#[inline(always)]
pub fn has_avx2_fma() -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        std::arch::is_x86_feature_detected!("avx2") && std::arch::is_x86_feature_detected!("fma")
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        false
    }
}

/// C-ABI probe returning `1` if the host CPU executes the AVX2+FMA fast path, or `0` for scalar.
#[no_mangle]
pub extern "C" fn ark_simd_has_avx2_fma() -> u32 {
    if has_avx2_fma() {
        1
    } else {
        0
    }
}

/// Returns `true` if `ptr` is 32-byte aligned for aligned AVX2 loads (`_mm256_load_ps`).
#[inline(always)]
pub fn is_aligned_32<T>(ptr: *const T) -> bool {
    (ptr as usize) & (AVX2_ALIGN - 1) == 0
}

/// Heap-allocated contiguous buffer guaranteed to be 32-byte aligned (`AVX2_ALIGN`).
///
/// Ideal for SoA coordinate, AABB, and bone-matrix arrays fed to AVX2+FMA kernels.
/// Elements must be `Copy` (e.g. `f32`, `u32`, `u64`, `Aabb8Soa`).
pub struct AlignedBuf<T: Copy> {
    ptr: NonNull<T>,
    len: usize,
    cap: usize,
}

// SAFETY: `AlignedBuf<T>` owns its heap allocation exclusively; `T: Copy` implies `Send`/`Sync` if `T` is.
unsafe impl<T: Copy + Send> Send for AlignedBuf<T> {}
unsafe impl<T: Copy + Sync> Sync for AlignedBuf<T> {}

impl<T: Copy> AlignedBuf<T> {
    /// Allocates a 32-byte aligned buffer of `len` elements initialized to `value`.
    pub fn filled(len: usize, value: T) -> Self {
        let mut buf = Self::with_capacity(len);
        for i in 0..len {
            // SAFETY: `i < cap == len` and `ptr` is properly aligned for `T`.
            unsafe {
                buf.ptr.as_ptr().add(i).write(value);
            }
        }
        buf.len = len;
        buf
    }

    /// Allocates a 32-byte aligned buffer with capacity for `cap` elements (length 0).
    pub fn with_capacity(cap: usize) -> Self {
        assert!(std::mem::size_of::<T>() > 0, "ZST not supported in AlignedBuf");
        if cap == 0 {
            return Self {
                ptr: NonNull::dangling(),
                len: 0,
                cap: 0,
            };
        }
        let align = AVX2_ALIGN.max(std::mem::align_of::<T>());
        let bytes = cap
            .checked_mul(std::mem::size_of::<T>())
            .expect("AlignedBuf size overflow");
        let layout = Layout::from_size_align(bytes, align).expect("invalid AlignedBuf layout");
        // SAFETY: `bytes > 0` and `align` is a power of two >= align_of::<T>().
        let raw = unsafe { alloc::alloc(layout) } as *mut T;
        let ptr = NonNull::new(raw).unwrap_or_else(|| alloc::handle_alloc_error(layout));
        Self { ptr, len: 0, cap }
    }

    /// Copies elements from `src` into a fresh 32-byte aligned buffer.
    pub fn from_slice(src: &[T]) -> Self {
        let mut buf = Self::with_capacity(src.len());
        if !src.is_empty() {
            // SAFETY: non-overlapping, capacity == src.len(), aligned.
            unsafe {
                std::ptr::copy_nonoverlapping(src.as_ptr(), buf.ptr.as_ptr(), src.len());
            }
            buf.len = src.len();
        }
        buf
    }

    /// Number of initialized elements.
    #[inline(always)]
    pub fn len(&self) -> usize {
        self.len
    }

    /// Returns `true` if empty.
    #[inline(always)]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Returns the raw const pointer (32-byte aligned when non-empty).
    #[inline(always)]
    pub fn as_ptr(&self) -> *const T {
        self.ptr.as_ptr()
    }

    /// Returns the raw mutable pointer (32-byte aligned when non-empty).
    #[inline(always)]
    pub fn as_mut_ptr(&mut self) -> *mut T {
        self.ptr.as_ptr()
    }

    /// Returns `true` if the backing pointer is 32-byte aligned.
    #[inline(always)]
    pub fn is_aligned_32(&self) -> bool {
        self.cap == 0 || is_aligned_32(self.ptr.as_ptr())
    }
}

impl<T: Copy + Default> AlignedBuf<T> {
    /// Allocates a 32-byte aligned buffer of `len` default-initialized (`0`) elements.
    pub fn zeroed(len: usize) -> Self {
        Self::filled(len, T::default())
    }
}

impl<T: Copy> Deref for AlignedBuf<T> {
    type Target = [T];

    #[inline(always)]
    fn deref(&self) -> &[T] {
        if self.len == 0 {
            &[]
        } else {
            // SAFETY: `self.len` elements are initialized at `self.ptr`.
            unsafe { slice::from_raw_parts(self.ptr.as_ptr(), self.len) }
        }
    }
}

impl<T: Copy> DerefMut for AlignedBuf<T> {
    #[inline(always)]
    fn deref_mut(&mut self) -> &mut [T] {
        if self.len == 0 {
            &mut []
        } else {
            // SAFETY: `self.len` elements are initialized at `self.ptr` and uniquely borrowed.
            unsafe { slice::from_raw_parts_mut(self.ptr.as_ptr(), self.len) }
        }
    }
}

impl<T: Copy> Clone for AlignedBuf<T> {
    fn clone(&self) -> Self {
        Self::from_slice(self)
    }
}

impl<T: Copy> Drop for AlignedBuf<T> {
    fn drop(&mut self) {
        if self.cap > 0 {
            let align = AVX2_ALIGN.max(std::mem::align_of::<T>());
            let bytes = self.cap * std::mem::size_of::<T>();
            let layout = Layout::from_size_align(bytes, align).expect("valid layout");
            // SAFETY: matches allocation layout from `with_capacity`.
            unsafe {
                alloc::dealloc(self.ptr.as_ptr() as *mut u8, layout);
            }
        }
    }
}

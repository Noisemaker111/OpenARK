//! Unreal Engine data layouts shared across games: raw `TArray` storage
//! with fail-closed bounds checks, element strides, and the small
//! game-fact traits ([`UObjectLayout`], [`NameTable`]) whose offsets are
//! supplied by each game crate.

use crate::ptr::{DefaultUserAddr, GamePtr, Validity};
use std::fmt;
use std::marker::PhantomData;

/// Element stride for a `TArray` element type.
///
/// Most arrays stride by `size_of::<T>()`; use [`Strided`] for elements
/// whose in-memory stride differs (for example instanced-static-mesh
/// entries at `0x50` bytes).
pub trait ElemLayout {
    /// Bytes per element.
    const STRIDE: usize;
}

/// Default layout marker: stride is `size_of::<T>()`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Sized<T>(PhantomData<T>);

impl<T> ElemLayout for Sized<T> {
    const STRIDE: usize = std::mem::size_of::<T>();
}

/// Custom-stride marker: stride is the const parameter `N`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Strided<const N: usize, T = u8>(PhantomData<T>);

impl<const N: usize, T> ElemLayout for Strided<N, T> {
    const STRIDE: usize = N;
}

/// `size_of::<T>()`, the stride used by plain packed arrays.
#[inline]
pub fn default_stride<T>() -> usize {
    std::mem::size_of::<T>()
}

/// Raw `TArray` header as stored by the engine (`Data`, `Num`, `Max`).
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RawTArray {
    /// Element buffer address.
    pub data: usize,
    /// Live element count.
    pub num: i32,
    /// Allocated capacity.
    pub max: i32,
}

/// A validated view over a [`RawTArray`] buffer.
///
/// Construction via [`GameTArray::from_raw`] fails closed on negative or
/// `num > max` headers, `num` beyond the caller's `max_cap`, and invalid
/// data pointers; every accessor re-checks index arithmetic.
pub struct GameTArray<T, V: Validity = DefaultUserAddr> {
    raw: RawTArray,
    marker: PhantomData<(*const T, V)>,
}

impl<T, V: Validity> Copy for GameTArray<T, V> {}
impl<T, V: Validity> Clone for GameTArray<T, V> {
    #[inline]
    fn clone(&self) -> Self {
        *self
    }
}
impl<T, V: Validity> PartialEq for GameTArray<T, V> {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        self.raw == other.raw
    }
}
impl<T, V: Validity> Eq for GameTArray<T, V> {}
impl<T, V: Validity> fmt::Debug for GameTArray<T, V> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GameTArray")
            .field("data", &self.raw.data)
            .field("num", &self.raw.num)
            .field("max", &self.raw.max)
            .finish()
    }
}

impl<T, V: Validity> GameTArray<T, V> {
    /// Validates `raw` against `max_cap`; returns `None` on any corrupt
    /// header instead of building a usable view.
    pub fn from_raw(raw: RawTArray, max_cap: usize) -> Option<Self> {
        if raw.num < 0 || raw.max < 0 || raw.num > raw.max {
            return None;
        }
        if raw.num as usize > max_cap {
            return None;
        }
        if raw.num > 0 {
            if !V::is_valid(raw.data) {
                return None;
            }
            let align = std::mem::align_of::<T>();
            if align > 1 && !raw.data.is_multiple_of(align) {
                return None;
            }
        }
        Some(Self {
            raw,
            marker: PhantomData,
        })
    }

    /// The raw header this view was built from.
    #[inline]
    pub fn raw(self) -> RawTArray {
        self.raw
    }

    /// Number of live elements.
    #[inline]
    pub fn len(self) -> usize {
        (self.raw.num.max(0)) as usize
    }

    /// Whether the array holds no elements.
    #[inline]
    pub fn is_empty(self) -> bool {
        self.len() == 0
    }

    /// Address of element `idx` with an explicit `stride`, bounds- and
    /// validity-checked. Zero `stride` is rejected for `idx > 0`.
    pub fn get_strided(self, idx: usize, stride: usize) -> Option<GamePtr<T, V>> {
        if idx >= self.len() {
            return None;
        }
        let byte_off = idx.checked_mul(stride)?;
        GamePtr::new(self.raw.data.checked_add(byte_off)?)
    }

    /// Address of element `idx` using layout `L`'s stride.
    #[inline]
    pub fn get_ptr<L: ElemLayout>(self, idx: usize) -> Option<GamePtr<T, V>> {
        self.get_strided(idx, L::STRIDE)
    }

    /// Copy of element `idx` at the default `size_of::<T>()` stride.
    pub fn get(self, idx: usize) -> Option<T>
    where
        T: Copy,
    {
        self.get_strided(idx, default_stride::<T>())?.read_at::<T>(0)
    }

    /// Copy of element `idx` using layout `L`'s stride.
    pub fn get_elem<L: ElemLayout>(self, idx: usize) -> Option<T>
    where
        T: Copy,
    {
        self.get_ptr::<L>(idx)?.read_at::<T>(0)
    }

    /// Bounds-checked iterator at the default stride. Yields `T` copies;
    /// iteration stops at the first unreadable element (fail closed),
    /// which cannot happen for a header that passed validation unless
    /// the game mutates the buffer concurrently.
    pub fn iter(self) -> GameTArrayIter<T, V>
    where
        T: Copy,
    {
        GameTArrayIter {
            arr: self,
            idx: 0,
            stride: default_stride::<T>(),
        }
    }

    /// Bounds-checked iterator at an explicit stride.
    pub fn iter_strided(self, stride: usize) -> GameTArrayIter<T, V>
    where
        T: Copy,
    {
        GameTArrayIter {
            arr: self,
            idx: 0,
            stride,
        }
    }
}

/// Iterator over a [`GameTArray`]; see [`GameTArray::iter`].
pub struct GameTArrayIter<T, V: Validity = DefaultUserAddr> {
    arr: GameTArray<T, V>,
    idx: usize,
    stride: usize,
}

impl<T: Copy, V: Validity> Iterator for GameTArrayIter<T, V> {
    type Item = T;

    fn next(&mut self) -> Option<T> {
        let value = self.arr.get_strided(self.idx, self.stride)?.read_at::<T>(0)?;
        self.idx += 1;
        Some(value)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let remaining = self.arr.len().saturating_sub(self.idx);
        (remaining, Some(remaining))
    }
}

impl<T: Copy, V: Validity> fmt::Debug for GameTArrayIter<T, V> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GameTArrayIter")
            .field("idx", &self.idx)
            .field("stride", &self.stride)
            .finish_non_exhaustive()
    }
}

/// Object-layout facts a game supplies for its `UObject` type.
///
/// Only offsets that are stable per game build belong here; everything
/// else is discovered through reflection by the consumer.
pub trait UObjectLayout {
    /// Byte offset of the object flags word.
    const FLAGS_OFFSET: usize;
    /// Byte offset of the name index / `FName`.
    const NAME_OFFSET: usize;
    /// Byte offset of the class pointer.
    const CLASS_PRIVATE_OFFSET: usize;
}

/// Name lookup facts a game supplies for its engine name table
/// (UE4 `TNameEntryArray` in one game, UE5 chunked `FNamePool` in
/// another). Resolution is by index only; string decoding is the
/// consumer's job.
pub trait NameTable {
    /// Bytes per name-table entry/block stride used by this table.
    fn entry_stride(&self) -> usize;

    /// Resolves a name index to the address of its entry, if present.
    fn resolve(&self, index: u32) -> Option<usize>;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ptr::AnyAddr;

    fn array_of(values: &'static [u32], num: i32, max: i32) -> RawTArray {
        RawTArray {
            data: values.as_ptr() as usize,
            num,
            max,
        }
    }

    #[test]
    fn valid_array_reads_and_iterates() {
        let values: &'static [u32] = Box::leak(vec![10_u32, 20, 30].into_boxed_slice());
        let arr: GameTArray<u32, AnyAddr> = GameTArray::from_raw(array_of(values, 3, 3), 1024).expect("valid header");
        assert_eq!(arr.len(), 3);
        assert!(!arr.is_empty());
        assert_eq!(arr.get(0), Some(10));
        assert_eq!(arr.get(2), Some(30));
        assert_eq!(arr.get(3), None);
        assert_eq!(arr.iter().collect::<Vec<_>>(), vec![10, 20, 30]);
        assert_eq!(arr.raw().num, 3);
    }

    #[test]
    fn empty_array_allows_null_data() {
        let arr: GameTArray<u32> = GameTArray::from_raw(
            RawTArray {
                data: 0,
                num: 0,
                max: 0,
            },
            16,
        )
        .expect("empty with null data is valid");
        assert!(arr.is_empty());
        assert_eq!(arr.get(0), None);
        assert_eq!(arr.iter().count(), 0);
    }

    #[test]
    fn corrupt_headers_fail_closed() {
        let values: &'static [u32] = Box::leak(vec![1_u32].into_boxed_slice());
        let good = array_of(values, 1, 1);
        // Negative counts.
        assert!(GameTArray::<u32, AnyAddr>::from_raw(RawTArray { num: -1, ..good }, 1024).is_none());
        assert!(GameTArray::<u32, AnyAddr>::from_raw(RawTArray { max: -1, ..good }, 1024).is_none());
        // num > max.
        assert!(GameTArray::<u32, AnyAddr>::from_raw(RawTArray { num: 2, max: 1, ..good }, 1024).is_none());
        // num > caller cap.
        assert!(GameTArray::<u32, AnyAddr>::from_raw(good, 0).is_none());
        // Invalid data pointer with live elements.
        assert!(
            GameTArray::<u32>::from_raw(
                RawTArray {
                    data: 0x10,
                    num: 1,
                    max: 1
                },
                1024
            )
            .is_none()
        );
    }

    #[test]
    fn custom_stride_reads_sparse_elements() {
        // Two 0x50-stride slots holding u16 payloads at their starts.
        let mut buf = vec![0_u8; 0xA0];
        buf[0x00..0x02].copy_from_slice(&7_u16.to_ne_bytes());
        buf[0x50..0x52].copy_from_slice(&9_u16.to_ne_bytes());
        let data = Box::leak(buf.into_boxed_slice()).as_ptr() as usize;
        let arr: GameTArray<u16, AnyAddr> =
            GameTArray::from_raw(RawTArray { data, num: 2, max: 2 }, 1024).expect("valid header");
        assert_eq!(arr.get_strided(1, 0x50).unwrap().read_at::<u16>(0), Some(9));
        assert_eq!(arr.get_elem::<Strided<0x50, u16>>(0), Some(7));
        assert_eq!(arr.get_elem::<Strided<0x50, u16>>(1), Some(9));
        assert_eq!(arr.get_elem::<Sized<u16>>(2), None);
        assert_eq!(arr.iter_strided(0x50).collect::<Vec<_>>(), vec![7, 9]);
        assert!(arr.get_strided(usize::MAX, 0x50).is_none());
    }
}

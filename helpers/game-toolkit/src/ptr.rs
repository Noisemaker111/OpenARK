//! Validity-checked typed pointers into the game address space: the only
//! module where the user-space floor, raw unaligned reads/writes, and
//! vtable function-pointer reads live.

use std::fmt;
use std::marker::PhantomData;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicUsize, Ordering};

/// Decides whether a raw address may denote a live game object.
pub trait Validity {
    /// Returns `true` when `addr` is in plausible user-space range.
    fn is_valid(addr: usize) -> bool;
}

/// Default user-space validity: `0x1_0000 <= addr < 0x0000_8000_0000_0000`
/// on 64-bit targets (below the canonical-address ceiling).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct DefaultUserAddr;

impl Validity for DefaultUserAddr {
    #[inline]
    fn is_valid(addr: usize) -> bool {
        #[cfg(target_pointer_width = "64")]
        {
            (0x1_0000..0x0000_8000_0000_0000).contains(&addr)
        }
        #[cfg(not(target_pointer_width = "64"))]
        {
            addr >= 0x1_0000
        }
    }
}

/// Permissive validity for tests and tooling: any non-zero address passes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct AnyAddr;

impl Validity for AnyAddr {
    #[inline]
    fn is_valid(addr: usize) -> bool {
        addr != 0
    }
}

/// A typed field of `Obj`, identified by a byte offset (compile-time
/// constant for ASA, lazily cached via [`CachedOffset`] for ASE).
pub trait Field<Obj> {
    /// The field's value type.
    type Value: Copy;

    /// Byte offset of the field inside `Obj`, or `None` when absent.
    fn offset() -> Option<usize>;
}

/// A single-bit boolean field of `Obj`: a byte offset plus a bit mask.
pub trait BoolField<Obj> {
    /// `(byte_offset, bit_mask)` of the flag inside `Obj`.
    fn offset_and_mask() -> Option<(usize, u8)>;
}

/// A validity-checked pointer to a game object of type `T`.
///
/// Copyable and comparable by address; construction is the only
/// fallible step, after which reads fail closed on offset overflow or
/// out-of-range results.
pub struct GamePtr<T, V: Validity = DefaultUserAddr>(NonNull<u8>, PhantomData<(*const T, V)>);

impl<T, V: Validity> Copy for GamePtr<T, V> {}
impl<T, V: Validity> Clone for GamePtr<T, V> {
    #[inline]
    fn clone(&self) -> Self {
        *self
    }
}
impl<T, V: Validity> PartialEq for GamePtr<T, V> {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        self.0.as_ptr() == other.0.as_ptr()
    }
}
impl<T, V: Validity> Eq for GamePtr<T, V> {}
impl<T, V: Validity> fmt::Debug for GamePtr<T, V> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GamePtr").field("addr", &self.addr()).finish()
    }
}

impl<T, V: Validity> GamePtr<T, V> {
    /// Wraps `addr` when [`Validity`] accepts it, else returns `None`.
    #[inline]
    pub fn new(addr: usize) -> Option<Self> {
        if V::is_valid(addr) {
            // SAFETY: validity checked above; provenance is not tracked,
            // so callers must only dereference through typed reads.
            Some(Self(NonNull::new(addr as *mut u8)?, PhantomData))
        } else {
            None
        }
    }

    /// Wraps a raw pointer when it is non-null and validity-checked.
    #[inline]
    pub fn from_ptr(p: *const T) -> Option<Self> {
        Self::new(p as usize)
    }

    /// The raw address.
    #[inline]
    pub fn addr(self) -> usize {
        self.0.as_ptr() as usize
    }

    /// The address as a shared typed pointer.
    #[inline]
    pub fn as_ptr(self) -> *const T {
        self.0.as_ptr().cast_const().cast::<T>()
    }

    /// The address as a mutable typed pointer.
    #[inline]
    pub fn as_mut_ptr(self) -> *mut T {
        self.0.as_ptr().cast::<T>()
    }

    /// Reads unaligned `U` at `off`; `None` on overflow/invalid result.
    #[inline]
    pub fn read_at<U: Copy>(self, off: usize) -> Option<U> {
        let addr = self.addr().checked_add(off)?;
        if !V::is_valid(addr) {
            return None;
        }
        // SAFETY: address validity-checked; unaligned read tolerates
        // offsets that are not multiples of `align_of::<U>()`.
        Some(unsafe { std::ptr::read_unaligned(addr as *const U) })
    }

    /// Writes unaligned `U` at `off`; `false` on overflow/invalid result.
    #[inline]
    pub fn write_at<U: Copy>(self, off: usize, val: U) -> bool {
        let Some(addr) = self.addr().checked_add(off) else {
            return false;
        };
        if !V::is_valid(addr) {
            return false;
        }
        // SAFETY: address validity-checked; unaligned write as above.
        unsafe { std::ptr::write_unaligned(addr as *mut U, val) }
        true
    }

    /// Reads field `F` of this object, or `None` when it has no offset.
    #[inline]
    pub fn read<F: Field<T>>(self) -> Option<F::Value> {
        self.read_at(F::offset()?)
    }

    /// Writes field `F` of this object. Returns `false` on any failure.
    #[inline]
    pub fn write<F: Field<T>>(self, val: F::Value) -> bool {
        match F::offset() {
            Some(off) => self.write_at(off, val),
            None => false,
        }
    }

    /// A typed pointer to field `F` inside this object.
    #[inline]
    pub fn field_ptr<F: Field<T>>(self) -> Option<GamePtr<F::Value, V>> {
        GamePtr::new(self.addr().checked_add(F::offset()?)?)
    }

    /// Reads boolean field `B` of this object.
    #[inline]
    pub fn bit<B: BoolField<T>>(self) -> Option<bool> {
        let (off, mask) = B::offset_and_mask()?;
        self.read_at::<u8>(off).map(|byte| byte & mask != 0)
    }

    /// Sets boolean field `B` of this object. Returns `false` on failure.
    #[inline]
    pub fn set_bit<B: BoolField<T>>(self, value: bool) -> bool {
        let Some((off, mask)) = B::offset_and_mask() else {
            return false;
        };
        let Some(byte) = self.read_at::<u8>(off) else {
            return false;
        };
        let new = if value { byte | mask } else { byte & !mask };
        self.write_at(off, new)
    }

    /// The object's vtable pointer (first word), when readable.
    #[inline]
    pub fn vtable(self) -> Option<usize> {
        self.read_at(0)
    }

    /// Reads the function pointer at `vtable + byte_off`; `FnTy` must be
    /// a valid pointer-sized type for the bits stored in the slot.
    #[inline]
    pub fn vcall<FnTy: Copy>(self, byte_off: usize) -> Option<FnTy> {
        let slot = self.vtable()?.checked_add(byte_off)?;
        if !V::is_valid(slot) {
            return None;
        }
        // SAFETY: slot validity-checked; `FnTy` validity is the caller's
        // contract (see the `vmethod!` macro for the typed form).
        Some(unsafe { std::ptr::read_unaligned(slot as *const FnTy) })
    }
}

/// Lazily resolved offset cache: `0` = unresolved, `usize::MAX` = absent,
/// so after first resolution lookup is one relaxed load. Resolvers must
/// not return `Some(0)` (offset zero cannot be cached).
#[derive(Debug)]
pub struct CachedOffset(AtomicUsize);

impl CachedOffset {
    /// An unresolved cache.
    pub const fn new() -> Self {
        Self(AtomicUsize::new(0))
    }

    /// The cached offset, if resolution already happened.
    #[inline]
    pub fn get(&self) -> Option<usize> {
        match self.0.load(Ordering::Relaxed) {
            0 => None,
            usize::MAX => None,
            v => Some(v),
        }
    }

    /// Forcibly stores a resolved offset (`None` caches as absent).
    #[inline]
    pub fn set(&self, value: Option<usize>) {
        self.0.store(value.unwrap_or(usize::MAX), Ordering::Relaxed);
    }

    /// Returns the cached offset, resolving via `f` on first use only
    /// (racing resolvers may both run `f`; harmless for pure resolvers).
    pub fn get_or_resolve(&self, f: impl FnOnce() -> Option<usize>) -> Option<usize> {
        match self.0.load(Ordering::Relaxed) {
            0 => {
                let resolved = f();
                self.set(resolved);
                resolved
            }
            usize::MAX => None,
            v => Some(v),
        }
    }
}

impl Default for CachedOffset {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[repr(C)]
    struct Obj {
        a: u32,
        b: u16,
        flag: u8,
    }

    struct AField;
    impl Field<Obj> for AField {
        type Value = u32;
        fn offset() -> Option<usize> {
            Some(std::mem::offset_of!(Obj, a))
        }
    }
    struct MissingField;
    impl Field<Obj> for MissingField {
        type Value = u32;
        fn offset() -> Option<usize> {
            None
        }
    }
    struct FlagField;
    impl BoolField<Obj> for FlagField {
        fn offset_and_mask() -> Option<(usize, u8)> {
            Some((std::mem::offset_of!(Obj, flag), 0b0000_0100))
        }
    }
    fn boxed_obj() -> GamePtr<Obj> {
        let obj = Box::new(Obj {
            a: 0xDEAD_BEEF,
            b: 0x1234,
            flag: 0b0000_0100,
        });
        let raw = Box::leak(obj) as *mut Obj as *const Obj;
        GamePtr::from_ptr(raw).expect("heap addr valid")
    }
    #[test]
    fn validity_and_construction() {
        assert!(DefaultUserAddr::is_valid(0x1_0000));
        assert!(!DefaultUserAddr::is_valid(0));
        assert!(!DefaultUserAddr::is_valid(0xFFFF));
        #[cfg(target_pointer_width = "64")]
        assert!(!DefaultUserAddr::is_valid(0x0000_8000_0000_0000));
        assert!(AnyAddr::is_valid(0x10));
        assert!(!AnyAddr::is_valid(0));
        assert!(GamePtr::<Obj>::new(0).is_none());
        assert!(GamePtr::<Obj>::new(0x1000).is_none());
        assert!(GamePtr::<Obj>::from_ptr(std::ptr::null()).is_none());
    }

    #[test]
    fn read_write_at_and_fields() {
        let gp = boxed_obj();
        assert_eq!(gp.read_at::<u32>(0), Some(0xDEAD_BEEF));
        assert_eq!(gp.read::<AField>(), Some(0xDEAD_BEEF));
        assert!(gp.write::<AField>(7));
        assert_eq!(gp.read::<AField>(), Some(7));
        assert_eq!(gp.read::<MissingField>(), None);
        assert!(!gp.write::<MissingField>(1));
        assert!(gp.field_ptr::<AField>().is_some());
        assert_eq!(gp.field_ptr::<AField>().unwrap().addr(), gp.addr());
        assert!(gp.write_at(std::mem::offset_of!(Obj, b), 0xABCD_u16));
        assert_eq!(gp.read_at::<u16>(std::mem::offset_of!(Obj, b)), Some(0xABCD));
        assert!(!gp.write_at(usize::MAX, 1_u8));
        assert_eq!(gp.as_ptr() as usize, gp.addr());
        assert_eq!(gp.as_mut_ptr() as usize, gp.addr());
        assert_eq!(gp.bit::<FlagField>(), Some(true));
        assert!(gp.set_bit::<FlagField>(false));
        assert_eq!(gp.bit::<FlagField>(), Some(false));
        assert!(gp.set_bit::<FlagField>(true));
        assert_eq!(gp.bit::<FlagField>(), Some(true));
    }

    #[test]
    fn cached_offset_resolves_once() {
        let cache = CachedOffset::new();
        let calls = AtomicUsize::new(0);
        let first = cache.get_or_resolve(|| {
            calls.fetch_add(1, Ordering::Relaxed);
            Some(0x40)
        });
        let second = cache.get_or_resolve(|| {
            calls.fetch_add(1, Ordering::Relaxed);
            Some(0x80)
        });
        assert_eq!(first, Some(0x40));
        assert_eq!(second, Some(0x40));
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        assert_eq!(cache.get(), Some(0x40));
        // Absent resolutions are cached too: the resolver runs once.
        let absent = CachedOffset::new();
        let absent_calls = AtomicUsize::new(0);
        for _ in 0..3 {
            assert_eq!(
                absent.get_or_resolve(|| {
                    absent_calls.fetch_add(1, Ordering::Relaxed);
                    None
                }),
                None
            );
        }
        assert_eq!(absent_calls.load(Ordering::Relaxed), 1);
        assert_eq!(absent.get(), None);
    }

    #[test]
    fn vcall_reads_vtable_slot() {
        type Bump = unsafe extern "system" fn(*mut u32) -> u32;
        unsafe extern "system" fn bump(p: *mut u32) -> u32 {
            unsafe {
                *p += 1;
                *p
            }
        }
        let vtable = Box::new([crate::call::fn_addr(bump as Bump)]);
        let vtable_addr = Box::leak(vtable).as_ptr() as usize;
        // Object layout: word0 = vtable, word1 = payload.
        let obj = Box::new([vtable_addr, 41_usize]);
        let obj_ptr = Box::leak(obj).as_mut_ptr();
        let gp: GamePtr<usize> = GamePtr::new(obj_ptr as usize).unwrap();
        assert_eq!(gp.vtable(), Some(vtable_addr));
        let f: Bump = gp.vcall(0).expect("slot readable");
        let result = unsafe { f(obj_ptr.add(1).cast::<u32>()) };
        assert_eq!(result, 42);
    }
}

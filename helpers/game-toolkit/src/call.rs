//! Typed function pointers into the game.
//!
//! Address-to-function transmutes and stored-original slots live here
//! only, so consumer code never writes `transmute` or maintains its own
//! `static *_ORIG: AtomicUsize` pairs. Use [`game_fn!`] to resolve a
//! module base plus RVA and [`vmethod!`] for one-line vtable wrappers.

use crate::ptr::{DefaultUserAddr, Validity};
use std::fmt;
use std::marker::PhantomData;
use std::sync::atomic::{AtomicUsize, Ordering};

/// Reinterprets `addr` as `F`. The caller must guarantee that `F` and
/// `usize` have the same size and that the bits at `addr` are a valid
/// `F` (for function pointers, that `addr` is a real code address).
///
/// # Safety
/// See the type-level contract above.
#[inline]
pub unsafe fn transmute_addr<F: Copy>(addr: usize) -> F {
    // SAFETY: delegated to the caller's contract; `transmute_copy`
    // never reads beyond `size_of::<F>()` bytes of the source value.
    unsafe { std::mem::transmute_copy::<usize, F>(&addr) }
}

/// Address of a function pointer value.
///
/// `F` must be a pointer-sized fn pointer (`hook as HookFn`). A bare fn item (`hook`)
/// is zero-sized in Rust; it once returned 0 here and a detour jumped to address 0 at
/// ARK startup (2026-12-13), so anything not pointer-sized is now a compile error.
#[inline]
pub fn fn_addr<F>(f: F) -> usize {
    const {
        assert!(
            std::mem::size_of::<F>() == std::mem::size_of::<usize>(),
            "fn_addr needs a fn pointer: cast the fn item first (`hook as HookFn`)"
        )
    };
    // SAFETY: sizes are equal (checked at compile time above).
    unsafe { std::mem::transmute_copy::<F, usize>(&f) }
}

/// A typed game function resolved from a validity-checked address.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GameFn<F: Copy>(F);

impl<F: Copy> GameFn<F> {
    /// Resolves `addr` when [`DefaultUserAddr`] accepts it. No code at
    /// `addr` is dereferenced; validity of `F` for those bits is the
    /// caller's contract.
    #[inline]
    pub fn from_addr(addr: usize) -> Option<Self> {
        Self::from_addr_validated::<DefaultUserAddr>(addr)
    }

    /// Resolves `addr` when `V` accepts it.
    #[inline]
    pub fn from_addr_validated<V: Validity>(addr: usize) -> Option<Self> {
        if !V::is_valid(addr) || std::mem::size_of::<F>() != std::mem::size_of::<usize>() {
            return None;
        }
        // SAFETY: `F` is pointer-sized and `addr` validity-checked;
        // bit validity for `F` is the caller's contract.
        Some(Self(unsafe { transmute_addr(addr) }))
    }

    /// The wrapped function pointer.
    #[inline]
    pub fn as_fn(self) -> F {
        self.0
    }

    /// The address this function was resolved from (`0` if `F` is not
    /// pointer-sized).
    #[inline]
    pub fn addr(self) -> usize {
        fn_addr(self.0)
    }
}

/// Storage for a hook's original function address.
///
/// Replaces the per-hook `static ORIG: AtomicUsize` plus casts scattered
/// at every call site: [`OrigSlot::load`] returns a typed callable.
///
/// [`OrigSlot::load`]: OrigSlot::load
pub struct OrigSlot<F: Copy>(AtomicUsize, PhantomData<F>);

impl<F: Copy> OrigSlot<F> {
    /// An empty slot (no original stored).
    pub const fn new() -> Self {
        Self(AtomicUsize::new(0), PhantomData)
    }

    /// Stores an original-function address (installed by a hook backend
    /// through [`OrigSlot::slot`], or directly in tests).
    #[inline]
    pub fn store(&self, addr: usize) {
        self.0.store(addr, Ordering::Relaxed);
    }

    /// The raw stored address (`0` when empty).
    #[inline]
    pub fn addr(&self) -> usize {
        self.0.load(Ordering::Relaxed)
    }

    /// Typed access to the underlying atomic, for hook backends.
    #[inline]
    pub const fn slot(&self) -> &AtomicUsize {
        &self.0
    }

    /// Clears the slot back to empty.
    #[inline]
    pub fn clear(&self) {
        self.store(0);
    }

    /// The stored function, when a validity-checked address is present.
    /// Calling it is the caller's contract, as with [`GameFn`].
    #[inline]
    pub fn load(&self) -> Option<F> {
        let addr = self.addr();
        if addr == 0 || !DefaultUserAddr::is_valid(addr) {
            return None;
        }
        GameFn::from_addr(addr).map(GameFn::as_fn)
    }
}

impl<F: Copy> Default for OrigSlot<F> {
    fn default() -> Self {
        Self::new()
    }
}

impl<F: Copy> fmt::Debug for OrigSlot<F> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OrigSlot").field("addr", &self.addr()).finish()
    }
}

/// Resolves `base + rva` or an absolute address into `Option<GameFn<Ty>>`.
///
/// ```ignore
/// let f: Option<GameFn<unsafe extern "system" fn(*mut Actor)>> =
///     game_fn!(module_base, 0x1A2B3C0, unsafe extern "system" fn(*mut Actor));
/// let g: Option<GameFn<FnTy>> = game_fn!(absolute_addr, FnTy);
/// ```
#[macro_export]
macro_rules! game_fn {
    ($base:expr, $rva:expr, $ty:ty) => {{
        match ($base).checked_add($rva as usize) {
            Some(addr) => $crate::call::GameFn::from_addr(addr),
            None => None,
        }
    }};
    ($addr:expr, $ty:ty) => {{ $crate::call::GameFn::<$ty>::from_addr($addr) }};
}

/// Defines a one-line typed vtable wrapper, or a vtable-slot getter.
///
/// Signature form (calls through the object's vtable and returns
/// `Option<Ret>`, `None` when the object or slot is invalid):
///
/// ```ignore
/// vmethod! {
///     pub fn get_tick(obj: *mut Actor, dt: f32) -> f32 = 0x1A8usize;
/// }
/// ```
///
/// Getter form (returns the raw slot function for later calls):
///
/// ```ignore
/// vmethod!(get_tick_fn, unsafe extern "system" fn(*mut Actor, f32) -> f32, 0x1A8usize);
/// // expands to: pub fn get_tick_fn<T>(obj: GamePtr<T>) -> Option<...>
/// ```
#[macro_export]
macro_rules! vmethod {
    ($vis:vis fn $name:ident($obj:ident : $obj_ty:ty $(, $arg:ident : $arg_ty:ty)* $(,)?) -> $ret:ty = $off:expr $(;)?) => {
        $vis fn $name($obj: $obj_ty $(, $arg: $arg_ty)*) -> ::core::option::Option<$ret> {
            let gp: $crate::ptr::GamePtr<_> = $crate::ptr::GamePtr::from_ptr($obj.cast_const())?;
            let f: unsafe extern "system" fn($obj_ty $(, $arg_ty)*) -> $ret =
                gp.vcall($off)?;
            // SAFETY: `f` came from the object's own vtable slot.
            ::core::option::Option::Some(unsafe { f($obj $(, $arg)*) })
        }
    };
    ($vis:vis fn $name:ident($obj:ident : $obj_ty:ty $(, $arg:ident : $arg_ty:ty)* $(,)?) = $off:expr $(;)?) => {
        $vis fn $name($obj: $obj_ty $(, $arg: $arg_ty)*) -> ::core::option::Option<()> {
            let gp: $crate::ptr::GamePtr<_> = $crate::ptr::GamePtr::from_ptr($obj.cast_const())?;
            let f: unsafe extern "system" fn($obj_ty $(, $arg_ty)*) =
                gp.vcall($off)?;
            // SAFETY: `f` came from the object's own vtable slot.
            unsafe { f($obj $(, $arg)*) }
            ::core::option::Option::Some(())
        }
    };
    ($name:ident, $fn_ty:ty, $off:expr) => {
        pub fn $name<T>(obj: $crate::ptr::GamePtr<T>) -> ::core::option::Option<$fn_ty> {
            obj.vcall($off)
        }
    };
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ptr::GamePtr;
    use std::sync::atomic::{AtomicU32, Ordering};

    type AddFn = unsafe extern "system" fn(*mut u32, u32) -> u32;

    static CALLS: AtomicU32 = AtomicU32::new(0);

    unsafe extern "system" fn add(p: *mut u32, n: u32) -> u32 {
        CALLS.fetch_add(1, Ordering::Relaxed);
        unsafe {
            *p += n;
            *p
        }
    }

    #[test]
    fn fn_addr_round_trip() {
        assert_eq!(fn_addr(add as AddFn), fn_addr(add as AddFn));
        assert_ne!(fn_addr(add as AddFn), 0);
    }

    #[test]
    fn game_fn_validates_address() {
        let addr = fn_addr(add as AddFn);
        let resolved = GameFn::<AddFn>::from_addr(addr).expect("valid");
        assert_eq!(resolved.addr(), addr);
        assert!(GameFn::<AddFn>::from_addr(0).is_none());
        assert!(GameFn::<AddFn>::from_addr(0x10).is_none());
        // Macro forms resolve the same checked address.
        let via_rva: Option<GameFn<AddFn>> = crate::game_fn!(0x1_0000usize, addr - 0x1_0000, AddFn);
        assert_eq!(via_rva.unwrap().addr(), addr);
        let via_abs: Option<GameFn<AddFn>> = crate::game_fn!(addr, AddFn);
        assert_eq!(via_abs.unwrap().addr(), addr);
        let overflow: Option<GameFn<AddFn>> = crate::game_fn!(usize::MAX - 1, 0x100usize, AddFn);
        assert!(overflow.is_none());
    }

    #[test]
    fn orig_slot_stores_and_loads_typed_fn() {
        static ORIG: OrigSlot<AddFn> = OrigSlot::new();
        assert!(ORIG.load().is_none());
        let addr = fn_addr(add as AddFn);
        ORIG.store(addr);
        assert_eq!(ORIG.addr(), addr);
        let f = ORIG.load().expect("stored");
        let mut value = 40_u32;
        let before = CALLS.load(Ordering::Relaxed);
        assert_eq!(unsafe { f(&mut value, 2) }, 42);
        assert_eq!(CALLS.load(Ordering::Relaxed), before + 1);
        ORIG.clear();
        assert_eq!(ORIG.addr(), 0);
        assert!(ORIG.load().is_none());
        ORIG.store(0x10);
        assert!(ORIG.load().is_none(), "invalid addr must not load");
    }

    #[repr(C)]
    pub(crate) struct Probe {
        vtable: usize,
        value: u32,
    }

    unsafe extern "system" fn probe_add(p: *mut Probe, n: u32) -> u32 {
        unsafe {
            (*p).value += n;
            (*p).value
        }
    }

    crate::vmethod! {
        pub fn probe_add_via(obj: *mut Probe, n: u32) -> u32 = 0usize;
    }
    crate::vmethod!(
        probe_add_slot,
        unsafe extern "system" fn(*mut Probe, u32) -> u32,
        0usize
    );

    fn boxed_probe() -> *mut Probe {
        let vtable = Box::new([fn_addr(probe_add as unsafe extern "system" fn(*mut Probe, u32) -> u32)]);
        let vtable_addr = Box::leak(vtable).as_ptr() as usize;
        Box::leak(Box::new(Probe {
            vtable: vtable_addr,
            value: 40,
        }))
    }

    #[test]
    fn vmethod_signature_form_calls_through() {
        let probe = boxed_probe();
        assert_eq!(probe_add_via(probe, 2), Some(42));
        assert_eq!(unsafe { (*probe).value }, 42);
        assert_eq!(probe_add_via(std::ptr::null_mut(), 1), None);
    }

    #[test]
    fn vmethod_getter_form_returns_slot() {
        let probe = boxed_probe();
        let gp: GamePtr<Probe> = GamePtr::from_ptr(probe).unwrap();
        let f = probe_add_slot(gp).expect("slot");
        assert_eq!(unsafe { f(probe, 5) }, 45);
    }
}

//! FString and TArray<T> FFI definitions plus UTF-16 string read/borrow helpers.
//!
//! An `FString` handed to the game is one of three things, and these are the only places that
//! build one with a buffer (`openark hygiene-check` fails an `FString { data: <non-null> .. }`
//! literal anywhere else):
//! - [`FString::empty`]: no buffer. Safe for every parameter.
//! - [`FString::borrowed`]: a Rust buffer, only for `const FString&` parameters (mangled
//!   `AEBVFString@@`). The game reads it and copies what it keeps.
//! - [`OwnedFString`]: a buffer from the game's own `FMemory::Malloc`. Required for by-value
//!   `FString` parameters (mangled `VFString@@` without `AEB`/`PEA`): MSVC x64 passes those by
//!   pointer to a caller temporary that the callee destroys, so the game frees the buffer with
//!   `FMemory::Free`. A Rust buffer there crashed the loading screen in
//!   `FMallocBinned::FreeInternal` (mod_panel, `FText::FromString`, 2026-12-13).

use core::ffi::c_void;
use std::sync::OnceLock;

use game_toolkit::call::GameFn;

pub use ark_loader_abi::shared::wide;

#[repr(C)]
pub struct FString {
    pub data: *mut u16,
    pub num: i32,
    pub max: i32,
}

impl FString {
    pub const fn empty() -> Self {
        Self { data: std::ptr::null_mut(), num: 0, max: 0 }
    }

    /// Borrows a NUL-terminated UTF-16 buffer as a read-only UE4 `FString`.
    ///
    /// Only for `const FString&` parameters (mangled `AEBVFString@@`): the callee must not free
    /// or keep the buffer. A by-value `FString` parameter frees it: use
    /// [`OwnedFString::into_by_value`] there.
    pub fn borrowed(buf: &[u16]) -> Self {
        debug_assert!(buf.last() == Some(&0), "FString::borrowed needs a NUL-terminated buffer");
        Self { data: buf.as_ptr().cast_mut(), num: buf.len() as i32, max: buf.len() as i32 }
    }

    /// Replaces this string's buffer with a game-heap-owned one (the pattern stock code uses
    /// when it steals a freshly built candidate into an out-parameter): the old buffer is freed
    /// with the game allocator, exactly once. Returns false — leaving `self` untouched — when
    /// the replacement could not be allocated, so callers can fall back to the original code.
    pub fn replace_with_owned(&mut self, owned: OwnedFString) -> bool {
        let new = owned.into_by_value();
        if new.data.is_null() {
            return false;
        }
        if let Some(heap) = game_heap().filter(|_| !self.data.is_null()) {
            unsafe { (heap.free)(self.data.cast()) };
        }
        *self = new;
        true
    }
}

/// `FMemory::Malloc(size, align)` and `FMemory::Free(ptr)`: the allocator the game frees
/// `FString` buffers with.
struct GameHeap {
    malloc: unsafe extern "system" fn(usize, u32) -> *mut c_void,
    free: unsafe extern "system" fn(*mut c_void),
}

pub const SYM_FMEMORY_MALLOC: &str = "?Malloc@FMemory@@SAPEAX_KI@Z";
pub const SYM_FMEMORY_FREE: &str = "?Free@FMemory@@SAXPEAX@Z";

fn game_heap() -> Option<&'static GameHeap> {
    static HEAP: OnceLock<Option<GameHeap>> = OnceLock::new();
    HEAP.get_or_init(|| if cfg!(test) { test_heap() } else { resolve_game_heap() }).as_ref()
}

fn resolve_game_heap() -> Option<GameHeap> {
    Some(GameHeap {
        malloc: super::sym(SYM_FMEMORY_MALLOC).and_then(GameFn::from_addr).map(GameFn::as_fn)?,
        free: super::sym(SYM_FMEMORY_FREE).and_then(GameFn::from_addr).map(GameFn::as_fn)?,
    })
}

#[cfg(not(test))]
fn test_heap() -> Option<GameHeap> {
    None
}
#[cfg(test)]
use tests::rust_heap as test_heap;

/// An `FString` whose buffer the game's `FMemory::Malloc` allocated.
///
/// Pass [`as_ptr`](Self::as_ptr) to a `const FString&` parameter (the buffer is freed on drop),
/// or [`into_by_value`](Self::into_by_value) to a by-value `FString` parameter (the callee frees
/// it). Empty text, or an allocator missing from the PDB, gives an empty `FString` (no buffer).
pub struct OwnedFString(FString);

impl OwnedFString {
    pub fn new(text: &str) -> Self {
        let units: Vec<u16> = text.encode_utf16().collect();
        Self::from_utf16(&units)
    }

    /// `units` without the terminating NUL (one is added).
    pub fn from_utf16(units: &[u16]) -> Self {
        let Some(heap) = game_heap().filter(|_| !units.is_empty()) else {
            return Self(FString::empty());
        };
        let len = units.len() + 1;
        let data: *mut u16 = unsafe { (heap.malloc)(len * 2, 0) }.cast();
        if data.is_null() {
            return Self(FString::empty());
        }
        unsafe {
            std::ptr::copy_nonoverlapping(units.as_ptr(), data, units.len());
            *data.add(units.len()) = 0;
        }
        Self(FString { data, num: len as i32, max: len as i32 })
    }

    pub fn as_ptr(&self) -> *const FString {
        &self.0
    }

    /// Hands the buffer to a callee that takes `FString` by value and frees it.
    pub fn into_by_value(self) -> FString {
        let this = std::mem::ManuallyDrop::new(self);
        FString { data: this.0.data, num: this.0.num, max: this.0.max }
    }
}

impl Drop for OwnedFString {
    fn drop(&mut self) {
        if let Some(heap) = game_heap().filter(|_| !self.0.data.is_null()) {
            unsafe { (heap.free)(self.0.data.cast()) };
        }
    }
}

#[repr(C)]
pub struct TArray<T = u8> {
    pub data: *mut T,
    pub num: i32,
    pub max: i32,
}

impl<T> TArray<T> {
    pub const fn empty() -> Self {
        Self { data: std::ptr::null_mut(), num: 0, max: 0 }
    }
}

pub fn read_fstring(s: *const FString) -> String {
    if s.is_null() {
        return String::new();
    }
    let (data, num) = unsafe { ((*s).data, (*s).num) };
    if data.is_null() || num <= 1 {
        return String::new();
    }
    let n = (num - 1).min(1024) as usize;
    String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(data, n) })
}

pub fn wide_ptr_to_string(p: *const u16, max_len: usize) -> Option<String> {
    if p.is_null() {
        return None;
    }
    let len = (0..max_len).take_while(|&i| unsafe { *p.add(i) } != 0).count();
    if len == 0 || len == max_len {
        return None;
    }
    Some(String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(p, len) }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::alloc::{Layout, alloc, dealloc};
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};

    static LIVE: AtomicUsize = AtomicUsize::new(0);

    /// Serializes the LIVE-counter tests: the counter is process-global, so two of these
    /// tests holding buffers at once would corrupt each other's relative assertions.
    static HEAP_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    fn heap_guard() -> std::sync::MutexGuard<'static, ()> {
        HEAP_LOCK.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Stand-in for `FMemory` in unit tests: a size header in front of each block.
    pub(super) fn rust_heap() -> Option<GameHeap> {
        unsafe extern "system" fn malloc(size: usize, _align: u32) -> *mut c_void {
            let block = unsafe { alloc(Layout::from_size_align(size + 16, 16).unwrap()) };
            unsafe { block.cast::<usize>().write(size) };
            LIVE.fetch_add(1, SeqCst);
            unsafe { block.add(16) }.cast()
        }
        unsafe extern "system" fn free(p: *mut c_void) {
            let block = unsafe { p.cast::<u8>().sub(16) };
            let size = unsafe { block.cast::<usize>().read() };
            unsafe { dealloc(block, Layout::from_size_align(size + 16, 16).unwrap()) };
            LIVE.fetch_sub(1, SeqCst);
        }
        Some(GameHeap { malloc, free })
    }

    #[test]
    fn owned_fstring_holds_nul_terminated_text_from_the_game_heap_and_frees_it() {
        let _guard = heap_guard();
        let before = LIVE.load(SeqCst);
        {
            let s = OwnedFString::new("Hello Ä");
            assert_eq!(read_fstring(s.as_ptr()), "Hello Ä");
            assert_eq!(unsafe { (*s.as_ptr()).num }, 8);
            assert_eq!(LIVE.load(SeqCst), before + 1);
        }
        assert_eq!(LIVE.load(SeqCst), before);
    }

    #[test]
    fn by_value_hands_ownership_to_the_callee() {
        let _guard = heap_guard();
        let before = LIVE.load(SeqCst);
        let raw = OwnedFString::new("arkmods").into_by_value();
        assert_eq!(read_fstring(&raw), "arkmods");
        assert_eq!(LIVE.load(SeqCst), before + 1, "into_by_value must not free");
        // The callee's destructor: FMemory::Free.
        unsafe { (game_heap().unwrap().free)(raw.data.cast()) };
        assert_eq!(LIVE.load(SeqCst), before);
    }

    #[test]
    fn replace_with_owned_frees_the_old_buffer_exactly_once() {
        let _guard = heap_guard();
        let before = LIVE.load(SeqCst);
        let mut target = OwnedFString::new("old").into_by_value();
        assert_eq!(LIVE.load(SeqCst), before + 1);
        assert!(target.replace_with_owned(OwnedFString::new("new candidate")));
        assert_eq!(read_fstring(&target), "new candidate");
        assert_eq!(LIVE.load(SeqCst), before + 1, "old buffer freed, new buffer owned");
        // Failed replacement (empty owned = no allocation) leaves the target untouched.
        assert!(!target.replace_with_owned(OwnedFString::new("")));
        assert_eq!(read_fstring(&target), "new candidate");
        unsafe { (game_heap().unwrap().free)(target.data.cast()) };
        assert_eq!(LIVE.load(SeqCst), before);
    }

    #[test]
    fn empty_text_has_no_buffer_and_borrowed_counts_the_nul() {
        assert!(OwnedFString::new("").into_by_value().data.is_null());
        let w = wide("ok");
        let b = FString::borrowed(&w);
        assert_eq!((b.num, read_fstring(&b).as_str()), (3, "ok"));
    }
}

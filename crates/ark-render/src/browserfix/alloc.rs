//! UE4 FMemory allocator wrappers, FString/TArray in-place writers, and owned FOnlineSessionSearchResult.
use super::*;

// ---------------------------------------------------------------------------
#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct RawTArray {
    pub(super) data: *mut c_void,
    pub(super) num: i32,
    pub(super) max: i32,
}

#[repr(C)]
pub(super) struct RawFText {
    pub(super) _opaque: [u8; 0x28],
}

#[repr(C)]
pub(super) struct RawFName {
    pub(super) index: i32,
    pub(super) number: i32,
}

#[inline]
pub(super) unsafe fn fmemory_malloc(size: usize) -> *mut c_void {
    let Some(h) = HELPERS.get() else {
        return std::ptr::null_mut();
    };
    let f: unsafe extern "system" fn(usize, u32) -> *mut c_void = unsafe { std::mem::transmute(h.fmemory_malloc) };
    unsafe { f(size, 0) }
}

#[inline]
pub(super) unsafe fn fmemory_free(ptr: *mut c_void) {
    if ptr.is_null() {
        return;
    }
    let Some(h) = HELPERS.get() else {
        return;
    };
    let f: unsafe extern "system" fn(*mut c_void) = unsafe { std::mem::transmute(h.fmemory_free) };
    unsafe { f(ptr) }
}

#[inline]
pub(super) unsafe fn free_fstring_in_place(s: *mut FString) {
    if s.is_null() {
        return;
    }
    let data = unsafe { (*s).data };
    if !data.is_null() {
        unsafe {
            fmemory_free(data.cast());
            (*s).data = std::ptr::null_mut();
            (*s).num = 0;
            (*s).max = 0;
        }
    }
}

#[inline]
pub(super) unsafe fn fstring_u16_slice<'a>(s: *const FString) -> &'a [u16] {
    if s.is_null() {
        return &[];
    }
    let (data, num) = unsafe { ((*s).data, (*s).num) };
    if data.is_null() || num <= 1 {
        return &[];
    }
    unsafe { std::slice::from_raw_parts(data, (num - 1) as usize) }
}

pub(super) unsafe fn write_fstring_str(dst: *mut FString, val: &str) {
    if dst.is_null() {
        return;
    }
    if val.is_empty() {
        unsafe { free_fstring_in_place(dst) };
        return;
    }
    let utf16: Vec<u16> = val.encode_utf16().chain(std::iter::once(0)).collect();
    let need = utf16.len() as i32;
    let cur_data = unsafe { (*dst).data };
    let cur_max = unsafe { (*dst).max };
    if !cur_data.is_null() && cur_max >= need {
        unsafe {
            std::ptr::copy_nonoverlapping(utf16.as_ptr(), cur_data, utf16.len());
            (*dst).num = need;
        }
        return;
    }
    let new_buf = unsafe { fmemory_malloc(utf16.len() * 2) } as *mut u16;
    if new_buf.is_null() {
        return;
    }
    unsafe {
        std::ptr::copy_nonoverlapping(utf16.as_ptr(), new_buf, utf16.len());
        if !cur_data.is_null() {
            fmemory_free(cur_data.cast());
        }
        (*dst).data = new_buf;
        (*dst).num = need;
        (*dst).max = need;
    }
}

pub(super) unsafe fn write_fstring_u16(dst: *mut FString, src: &[u16]) {
    if dst.is_null() {
        return;
    }
    if src.is_empty() {
        unsafe { free_fstring_in_place(dst) };
        return;
    }
    let need_len = src.len() + 1;
    let need = need_len as i32;
    let cur_data = unsafe { (*dst).data };
    let cur_max = unsafe { (*dst).max };
    if !cur_data.is_null() && cur_max >= need {
        unsafe {
            std::ptr::copy_nonoverlapping(src.as_ptr(), cur_data, src.len());
            *cur_data.add(src.len()) = 0;
            (*dst).num = need;
        }
        return;
    }
    let new_buf = unsafe { fmemory_malloc(need_len * 2) } as *mut u16;
    if new_buf.is_null() {
        return;
    }
    unsafe {
        std::ptr::copy_nonoverlapping(src.as_ptr(), new_buf, src.len());
        *new_buf.add(src.len()) = 0;
        if !cur_data.is_null() {
            fmemory_free(cur_data.cast());
        }
        (*dst).data = new_buf;
        (*dst).num = need;
        (*dst).max = need;
    }
}

pub(super) struct OwnedUeFString(FString);

impl OwnedUeFString {
    pub(super) unsafe fn from_str(s: &str) -> Self {
        let mut inner = FString {
            data: std::ptr::null_mut(),
            num: 0,
            max: 0,
        };
        unsafe { write_fstring_str(&mut inner, s) };
        Self(inner)
    }

    pub(super) fn as_ptr(&self) -> *const FString {
        &self.0
    }
}

impl Drop for OwnedUeFString {
    fn drop(&mut self) {
        unsafe { free_fstring_in_place(&mut self.0) };
    }
}

/// A copy of one `FShooterSessionData`, so row widgets are built after `SearchResultsCS` is
/// released: building them takes ~1.5 ms a row, and while the game thread held the lock the
/// online thread (Steam's callbacks, the next results) stood still for up to 0.7 s.
pub(super) struct OwnedSession(Box<[u64; SESSION_DATA_SIZE / 8]>);

impl OwnedSession {
    pub(super) unsafe fn copy_of(h: &Helpers, src: *const c_void) -> Self {
        let mut buf = Box::new([0u64; SESSION_DATA_SIZE / 8]);
        let copy: unsafe extern "system" fn(*mut c_void, *const c_void) -> *mut c_void =
            unsafe { std::mem::transmute(h.session_data_copy) };
        unsafe { copy(buf.as_mut_ptr().cast(), src) };
        Self(buf)
    }

    pub(super) fn as_ptr(&self) -> *const c_void {
        self.0.as_ptr().cast()
    }
}

impl Drop for OwnedSession {
    fn drop(&mut self) {
        if let Some(h) = HELPERS.get() {
            let dtor: unsafe extern "system" fn(*mut c_void) = unsafe { std::mem::transmute(h.session_data_dtor) };
            unsafe { dtor(self.0.as_mut_ptr().cast()) };
        }
    }
}

/// Ensures `arr` has capacity for at least `min_cap` elements of `elem_size` bytes.
pub(super) unsafe fn raw_tarray_reserve(arr: *mut RawTArray, min_cap: i32, elem_size: usize) -> bool {
    let cur_max = unsafe { (*arr).max };
    if cur_max >= min_cap {
        return true;
    }
    let new_max = (cur_max + (cur_max / 2).max(16)).max(min_cap);
    let new_buf = unsafe { fmemory_malloc(new_max as usize * elem_size) };
    if new_buf.is_null() {
        return false;
    }
    let cur_data = unsafe { (*arr).data };
    let cur_num = unsafe { (*arr).num }.max(0) as usize;
    if !cur_data.is_null() && cur_num > 0 {
        unsafe { std::ptr::copy_nonoverlapping(cur_data as *const u8, new_buf as *mut u8, cur_num * elem_size) };
    }
    if !cur_data.is_null() {
        unsafe { fmemory_free(cur_data) };
    }
    unsafe {
        (*arr).data = new_buf;
        (*arr).max = new_max;
    }
    true
}

// ---------------------------------------------------------------------------
// Pure Rust logic (100% unit-testable offline)
// ---------------------------------------------------------------------------


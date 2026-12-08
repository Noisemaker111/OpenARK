//! FString and TArray<T> FFI definitions plus UTF-16 string read/borrow helpers.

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
    pub fn from_wide_buf(buf: &[u16]) -> Self {
        Self { data: buf.as_ptr() as *mut u16, num: buf.len() as i32, max: buf.len() as i32 }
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

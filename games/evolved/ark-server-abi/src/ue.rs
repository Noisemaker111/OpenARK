//! UE4 C-ABI data types (FString, TArray, SharedPtr, WeakPtr, FVector, FRotator, FActorSpawnParameters) and pure 3D transforms.
#[cfg(target_os = "linux")]
use crate::offsets::{FMEMORY_FREE, FMEMORY_FREE_PROLOGUE, FMEMORY_REALLOC, FMEMORY_REALLOC_PROLOGUE, GFRAME_COUNTER};
use crate::offsets::{INVALID_OBJ_FLAGS, OBJ_CLASS, OBJ_FLAGS};
#[cfg(target_os = "linux")]
use crate::offsets::{WEAK_PTR_ASSIGN, WEAK_PTR_GET, WEAK_PTR_GET_PROLOGUE, prologue_ok};
use std::sync::atomic::{AtomicI32, Ordering};

/// Bytes per `TCHAR` on the Linux server: GCC's `wchar_t` is 4 bytes, so every `FString` and every
/// `TEXT("...")` literal in the Linux exe is UTF-32LE (the Windows client and server use UTF-16LE).
/// Decoding a Linux FString as UTF-16 reads `7\0 6\0`; grep the Linux exe for 4-byte characters.
pub const LINUX_TCHAR_BYTES: usize = 4;

#[repr(C)]
pub struct FString {
    pub data: *const u32,
    pub num: i32,
    pub max: i32,
}

#[repr(C)]
pub struct TArray<T> {
    pub data: *mut T,
    pub num: i32,
    pub max: i32,
}

#[repr(C)]
pub struct SharedPtr {
    pub obj: usize,
    pub rc: *mut i32,
}

impl SharedPtr {
    /// Drops a borrowed reference returned by `IOnlineSubsystem::Get`.
    pub fn release(&self) {
        if !self.rc.is_null() {
            unsafe { (*(self.rc as *const AtomicI32)).fetch_sub(1, Ordering::AcqRel) };
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub struct WeakPtr {
    pub object_index: i32,
    pub serial_number: i32,
}

impl WeakPtr {
    #[inline]
    pub fn key(self) -> u64 {
        ((self.serial_number as u32 as u64) << 32) | (self.object_index as u32 as u64)
    }

    #[inline]
    pub fn from_key(key: u64) -> Self {
        Self {
            object_index: (key & 0xffff_ffff) as u32 as i32,
            serial_number: (key >> 32) as u32 as i32,
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct FVector {
    pub x: f32,
    pub y: f32,
    pub z: f32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct FRotator {
    pub pitch: f32,
    pub yaw: f32,
    pub roll: f32,
}

/// Verified from `ShooterGameServer.pdb` (`FActorSpawnParameters`, 72 bytes).
#[repr(C)]
pub struct FActorSpawnParameters {
    pub name: [i32; 2],
    pub template: usize,
    pub owner: usize,
    pub instigator: usize,
    pub override_level: usize,
    /// bit 0 = `bNoCollisionFail`, bit 2 = `bNoFail`.
    pub flags: u32,
    pub extra_spawn_data: i32,
    pub object_flags: u32,
    pub _pad34: u32,
    pub attach_comp: usize,
    pub attach_bone: [i32; 2],
}

impl FActorSpawnParameters {
    pub fn no_fail(object_flags: u32) -> Self {
        Self {
            name: [0, 0],
            template: 0,
            owner: 0,
            instigator: 0,
            override_level: 0,
            flags: 0x05,
            extra_spawn_data: 0,
            object_flags,
            _pad34: 0,
            attach_comp: 0,
            attach_bone: [0, 0],
        }
    }
}

pub fn to_wide(s: &str) -> Vec<u32> {
    s.chars().map(|c| c as u32).chain([0]).collect()
}

/// Borrows a Rust buffer as an `FString`: only for `const FString&` parameters. A by-value
/// `FString` parameter is freed by the server's `FMemory::Free` (see ark-render `ue/fstring.rs`).
pub fn make_fstring(s: &str) -> (Vec<u32>, FString) {
    let wide = to_wide(s);
    let num = wide.len() as i32;
    let fs = FString { data: wide.as_ptr(), num, max: num };
    (wide, fs)
}

/// Reads an `FString` (4-byte UTF-32 `TCHAR` on Linux) up to `max_chars` characters.
///
/// # Safety
/// `addr` must point to a readable UE4 `FString` struct.
pub unsafe fn read_fstring_max(addr: usize, max_chars: i32) -> String {
    if addr < 0x10000 {
        return String::new();
    }
    let data = unsafe { *(addr as *const *const u32) };
    let num = unsafe { *((addr + 8) as *const i32) };
    if data.is_null() || (data as usize) % 4 != 0 || num <= 1 || num > max_chars {
        return String::new();
    }
    (0..(num - 1) as usize)
        .filter_map(|i| char::from_u32(unsafe { *data.add(i) }))
        .collect()
}

/// # Safety
/// `addr` must point to a readable UE4 `FString` struct.
pub unsafe fn read_fstring(addr: usize) -> String {
    unsafe { read_fstring_max(addr, 8192) }
}

/// # Safety
/// `addr` must point to a readable UE4 `FString` struct.
#[inline]
pub unsafe fn fstring_non_empty(addr: usize) -> bool {
    let data = unsafe { *(addr as *const *const u32) };
    let num = unsafe { *((addr + 8) as *const i32) };
    !data.is_null() && num > 1
}

/// Reads a `T` at `addr` in game memory.
///
/// # Safety
/// `addr` must be mapped, readable and aligned for `T`.
#[inline]
pub unsafe fn read<T: Copy>(addr: usize) -> T {
    unsafe { *(addr as *const T) }
}

/// Writes a `T` at `addr` in game memory.
///
/// # Safety
/// `addr` must be mapped, writable and aligned for `T`.
#[inline]
pub unsafe fn write<T: Copy>(addr: usize, val: T) {
    unsafe { *(addr as *mut T) = val }
}

/// # Safety
/// `base` must point to a readable UE4 `TArray<T>` header.
#[inline]
pub unsafe fn read_tarray(base: usize) -> (*const u8, usize) {
    let data = unsafe { *(base as *const *const u8) };
    let num = unsafe { *((base + 8) as *const i32) };
    if data.is_null() || num <= 0 || num > 2_000_000 {
        (std::ptr::null(), 0)
    } else {
        (data, num as usize)
    }
}

/// True when `ptr` is a non-null, 8-byte-aligned canonical user-space 64-bit address.
#[inline]
pub fn is_canonical_ptr(ptr: usize) -> bool {
    ptr >= 0x10000 && ptr < 0x0000_8000_0000_0000 && (ptr & 0x7) == 0
}

/// True when `obj` is a non-null, non-CDO, live `UObject` with a valid `UClass*`.
///
/// # Safety
/// `obj` must be 0 or point to readable object memory.
#[inline]
pub unsafe fn is_valid_uobj(obj: usize) -> bool {
    if !is_canonical_ptr(obj) {
        return false;
    }
    let flags = unsafe { *((obj + OBJ_FLAGS) as *const u32) };
    if (flags & INVALID_OBJ_FLAGS) != 0 {
        return false;
    }
    is_canonical_ptr(unsafe { *((obj + OBJ_CLASS) as *const usize) })
}

/// True when `obj` is invalid, pending kill, unreachable, or already being destroyed.
///
/// # Safety
/// `obj` must be 0 or point to readable object memory.
#[inline]
pub unsafe fn is_pending_kill(obj: usize) -> bool {
    if !is_canonical_ptr(obj) {
        return true;
    }
    let flags = unsafe { *((obj + OBJ_FLAGS) as *const u32) };
    (flags & INVALID_OBJ_FLAGS) != 0
}

#[cfg(target_os = "linux")]
#[inline]
pub fn gframe_counter() -> u64 {
    unsafe { *(GFRAME_COUNTER as *const u64) }
}

/// Resolves an `FWeakObjectPtr` to its `UObject*` (0 if stale or pending kill).
#[cfg(target_os = "linux")]
pub fn weak_get(wp: &WeakPtr) -> usize {
    static OK: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let ok = *OK.get_or_init(|| unsafe { prologue_ok(WEAK_PTR_GET, WEAK_PTR_GET_PROLOGUE) });
    if !ok || wp.serial_number == 0 || wp.object_index < 0 {
        return 0;
    }
    let f: extern "C" fn(*const WeakPtr) -> usize = unsafe { std::mem::transmute(WEAK_PTR_GET) };
    f(wp)
}

/// Allocates or frees UE4-owned `FString` storage at `addr` via `FMemory::Realloc`/`Free`.
///
/// # Safety
/// `addr` must point to a writable, initialized UE4 `FString` (`data`, `num`, `max`).
#[cfg(target_os = "linux")]
pub unsafe fn write_ue_fstring(addr: usize, s: &str) -> Result<(), String> {
    static OK: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let ok = *OK.get_or_init(|| unsafe {
        prologue_ok(FMEMORY_REALLOC, FMEMORY_REALLOC_PROLOGUE) && prologue_ok(FMEMORY_FREE, FMEMORY_FREE_PROLOGUE)
    });
    if !ok {
        return Err("FMemory::Realloc/Free prologue mismatch".into());
    }
    let old_data = unsafe { *(addr as *const usize) };
    let free_fn: extern "C" fn(usize) = unsafe { std::mem::transmute(FMEMORY_FREE) };
    if s.is_empty() {
        if old_data != 0 {
            free_fn(old_data);
        }
        unsafe {
            *(addr as *mut usize) = 0;
            *((addr + 8) as *mut i32) = 0;
            *((addr + 12) as *mut i32) = 0;
        }
        return Ok(());
    }
    let wide = to_wide(s);
    let bytes = wide.len() * std::mem::size_of::<u32>();
    let realloc_fn: extern "C" fn(usize, usize, u32) -> usize = unsafe { std::mem::transmute(FMEMORY_REALLOC) };
    let buf = realloc_fn(old_data, bytes, 4);
    if buf == 0 {
        return Err("FMemory::Realloc returned null".into());
    }
    unsafe {
        std::ptr::copy_nonoverlapping(wide.as_ptr(), buf as *mut u32, wide.len());
        *(addr as *mut usize) = buf;
        *((addr + 8) as *mut i32) = wide.len() as i32;
        *((addr + 12) as *mut i32) = wide.len() as i32;
    }
    Ok(())
}

/// Frees UE4-owned `FString` storage at `addr` via `FMemory::Free` and zeros the header.
///
/// # Safety
/// `addr` must point to a writable UE4 `FString`.
#[cfg(target_os = "linux")]
pub unsafe fn free_ue_fstring(addr: usize) {
    static OK: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let ok = *OK.get_or_init(|| unsafe { prologue_ok(FMEMORY_FREE, FMEMORY_FREE_PROLOGUE) });
    if !ok || addr < 0x10000 {
        return;
    }
    let data = unsafe { *(addr as *const usize) };
    if data != 0 {
        let free_fn: extern "C" fn(usize) = unsafe { std::mem::transmute(FMEMORY_FREE) };
        free_fn(data);
    }
    unsafe {
        *(addr as *mut usize) = 0;
        *((addr + 8) as *mut i32) = 0;
        *((addr + 12) as *mut i32) = 0;
    }
}

/// Appends `obj` to the game-owned `TArray<UObject*>` at `addr`, growing it through
/// `FMemory::Realloc` the way `TArray::Add` does. False (and nothing written) when the header
/// looks wrong or the allocator's prologue does not match. Game thread only.
#[cfg(target_os = "linux")]
pub fn tarray_push_obj(addr: usize, obj: usize) -> bool {
    static OK: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let ok = *OK.get_or_init(|| unsafe { prologue_ok(FMEMORY_REALLOC, FMEMORY_REALLOC_PROLOGUE) });
    if !ok || !is_canonical_ptr(addr) || !is_canonical_ptr(obj) {
        return false;
    }
    let arr = addr as *mut TArray<usize>;
    let (num, max) = unsafe { ((*arr).num, (*arr).max) };
    if num < 0 || max < num || max > 1_000_000 {
        return false;
    }
    if num == max {
        let grown = (max + max / 2).max(max + 4);
        let realloc_fn: extern "C" fn(usize, usize, u32) -> usize = unsafe { std::mem::transmute(FMEMORY_REALLOC) };
        let buf = realloc_fn(unsafe { (*arr).data } as usize, grown as usize * std::mem::size_of::<usize>(), 0);
        if buf == 0 {
            return false;
        }
        unsafe {
            (*arr).data = buf as *mut usize;
            (*arr).max = grown;
        }
    }
    unsafe {
        *(*arr).data.add(num as usize) = obj;
        (*arr).num = num + 1;
    }
    true
}

/// Constructs an `FWeakObjectPtr` to `obj` via `FWeakObjectPtr::operator=(const UObject*)`.
#[cfg(target_os = "linux")]
pub fn weak_of(obj: usize) -> WeakPtr {
    let mut w = WeakPtr::default();
    let assign: extern "C" fn(*mut WeakPtr, usize) = unsafe { std::mem::transmute(WEAK_PTR_ASSIGN) };
    assign(&mut w, obj);
    w
}

/// Transforms a local point (rotated by actor `yaw_deg` around Z) back to world coordinates.
pub fn to_world(at: [f32; 3], yaw_deg: f32, local: [f32; 3]) -> [f32; 3] {
    let (s, c) = yaw_deg.to_radians().sin_cos();
    [at[0] + local[0] * c - local[1] * s, at[1] + local[0] * s + local[1] * c, at[2] + local[2]]
}

/// Transforms a world point into an actor's local frame at `at` with yaw `yaw_deg`.
pub fn to_local(at: [f32; 3], yaw_deg: f32, world: [f32; 3]) -> [f32; 3] {
    let (s, c) = yaw_deg.to_radians().sin_cos();
    let d = [world[0] - at[0], world[1] - at[1], world[2] - at[2]];
    [d[0] * c + d[1] * s, -d[0] * s + d[1] * c, d[2]]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn linux_tchar_is_utf32_and_fstring_data_is_u32() {
        assert_eq!(LINUX_TCHAR_BYTES, std::mem::size_of::<u32>());
        assert_eq!(to_wide("76"), vec![0x37, 0x36, 0]);
    }

    #[test]
    fn canonical_ptr_rejects_null_low_unaligned_and_kernel_addrs() {
        assert!(!is_canonical_ptr(0));
        assert!(!is_canonical_ptr(0x1000));
        assert!(!is_canonical_ptr(0x10004));
        assert!(!is_canonical_ptr(0xffff_8000_0000_0000));
        assert!(is_canonical_ptr(0x0000_7fff_1234_5670));
        assert!(is_canonical_ptr(0x0000_0000_0595_7488));
    }
}

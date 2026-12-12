//! UE4 IFileHandle vtable shim (FStreamFileHandle) for ark_stream OriginFileHandle.

use std::ffi::c_void;
use std::sync::atomic::{AtomicUsize, Ordering};

use ark_stream::origin::{OriginFileHandle, ORIGIN_BLOCK_SIZE};

use super::prefetch::{EVICTION_GEN, THRASH_TRACKER, record_stream_read_outcome};
use super::client;

// ---------------------------------------------------------------------------
// Exact 7-slot MSVC x64 `IFileHandle` vtable (verified via `pdbscan client vtable`)
//
// `??_7FFileHandleWindows@@6B@` (`0x04825d50`, 56 bytes = 7 slots):
//   [0] void*   __vecDelDtor(unsigned int flags)
//   [1] int64   Tell()
//   [2] bool    Seek(int64 new_position)
//   [3] bool    SeekFromEnd(int64 new_position_relative_to_end)
//   [4] bool    Read(uint8* destination, int64 bytes_to_read)
//   [5] bool    Write(const uint8* source, int64 bytes_to_write)
//   [6] int64   Size()
// ---------------------------------------------------------------------------

#[repr(C)]
pub(super) struct IFileHandleVtable {
    pub(super) scalar_deleting_dtor: unsafe extern "system" fn(*mut FStreamFileHandle, u32) -> *mut c_void,
    pub(super) tell: unsafe extern "system" fn(*mut FStreamFileHandle) -> i64,
    pub(super) seek: unsafe extern "system" fn(*mut FStreamFileHandle, i64) -> bool,
    pub(super) seek_from_end: unsafe extern "system" fn(*mut FStreamFileHandle, i64) -> bool,
    pub(super) read: unsafe extern "system" fn(*mut FStreamFileHandle, *mut u8, i64) -> bool,
    pub(super) write: unsafe extern "system" fn(*mut FStreamFileHandle, *const u8, i64) -> bool,
    pub(super) size: unsafe extern "system" fn(*mut FStreamFileHandle) -> i64,
}

const _: () =
    assert!(core::mem::size_of::<IFileHandleVtable>() == 7 * core::mem::size_of::<usize>());

static STREAM_FILE_VTABLE: IFileHandleVtable = IFileHandleVtable {
    scalar_deleting_dtor: stream_file_dtor,
    tell: stream_file_tell,
    seek: stream_file_seek,
    seek_from_end: stream_file_seek_from_end,
    read: stream_file_read,
    write: stream_file_write,
    size: stream_file_size,
};

static LIVE_STREAM_HANDLES: AtomicUsize = AtomicUsize::new(0);

/// Rust-owned UE4 `IFileHandle` backed by `ark_stream::origin::OriginFileHandle`.
///
/// Matches the exact 7-slot MSVC x64 `FFileHandleWindows` ABI (`vtable` at offset 0).
/// Live handles hold an `Arc<OriginClient>` inside `OriginFileHandle` so cache evictions
/// or hot-swap deactivation never invalidate an in-flight UE4 reader.
#[repr(C)]
pub(crate) struct FStreamFileHandle {
    pub(super) vtable: *const IFileHandleVtable,
    inner: Option<OriginFileHandle>,
    file_hash: u64,
    last_tracked_blk: u32,
    counted: bool,
}

const _: () = assert!(core::mem::offset_of!(FStreamFileHandle, vtable) == 0);

#[inline]
pub(super) fn fnv1a_path_hash(path: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in path.as_bytes() {
        h ^= b.to_ascii_lowercase() as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

impl FStreamFileHandle {
    #[cfg(test)]
    pub(crate) fn into_raw(handle: OriginFileHandle) -> *mut c_void {
        Self::into_raw_with_hash(handle, 0)
    }

    pub(crate) fn into_raw_with_hash(handle: OriginFileHandle, file_hash: u64) -> *mut c_void {
        LIVE_STREAM_HANDLES.fetch_add(1, Ordering::Relaxed);
        let boxed = Box::new(Self {
            vtable: &STREAM_FILE_VTABLE,
            inner: Some(handle),
            file_hash,
            last_tracked_blk: u32::MAX,
            counted: true,
        });
        Box::into_raw(boxed).cast::<c_void>()
    }

    #[inline]
    fn release_accounting(&mut self) {
        if self.counted {
            self.counted = false;
            LIVE_STREAM_HANDLES.fetch_sub(1, Ordering::Relaxed);
        }
    }
}

impl Drop for FStreamFileHandle {
    fn drop(&mut self) {
        self.release_accounting();
    }
}

pub(crate) fn live_handle_count() -> usize {
    LIVE_STREAM_HANDLES.load(Ordering::Relaxed)
}

unsafe extern "system" fn stream_file_dtor(this: *mut FStreamFileHandle, flags: u32) -> *mut c_void {
    if this.is_null() {
        return std::ptr::null_mut();
    }
    if (flags & 1) != 0 {
        let boxed = unsafe { Box::from_raw(this) };
        drop(boxed);
    } else {
        let h = unsafe { &mut *this };
        h.inner = None;
        h.release_accounting();
    }
    this.cast::<c_void>()
}

unsafe extern "system" fn stream_file_tell(this: *mut FStreamFileHandle) -> i64 {
    if this.is_null() {
        return -1;
    }
    unsafe { (*this).inner.as_ref().map_or(-1, OriginFileHandle::tell) }
}

unsafe extern "system" fn stream_file_seek(this: *mut FStreamFileHandle, new_pos: i64) -> bool {
    if this.is_null() {
        return false;
    }
    unsafe { (*this).inner.as_mut().is_some_and(|h| h.seek(new_pos)) }
}

unsafe extern "system" fn stream_file_seek_from_end(
    this: *mut FStreamFileHandle,
    rel_end: i64,
) -> bool {
    if this.is_null() {
        return false;
    }
    unsafe { (*this).inner.as_mut().is_some_and(|h| h.seek_from_end(rel_end)) }
}

unsafe extern "system" fn stream_file_read(
    this: *mut FStreamFileHandle,
    dst: *mut u8,
    bytes_to_read: i64,
) -> bool {
    if this.is_null() {
        return false;
    }
    // Exact `FFileHandleWindows::Read` semantics: 0-byte read succeeds even with null dst.
    if bytes_to_read == 0 {
        return true;
    }
    if bytes_to_read < 0 || dst.is_null() {
        return false;
    }
    let slice = unsafe { std::slice::from_raw_parts_mut(dst, bytes_to_read as usize) };
    let file_hash = unsafe { (*this).file_hash };
    let prev_tracked_blk = unsafe { (*this).last_tracked_blk };
    let (in_bounds, ok, block_idx) = unsafe {
        match (*this).inner.as_mut() {
            Some(h) => {
                let pos = h.tell();
                let size = h.size();
                let in_bounds = pos >= 0
                    && size >= 0
                    && (pos as u64).saturating_add(bytes_to_read as u64) <= size as u64;
                let blk = (pos.max(0) as u64 / ORIGIN_BLOCK_SIZE as u64) as u32;
                let ok = h.read(slice);
                (in_bounds, ok, blk)
            }
            None => (false, false, u32::MAX),
        }
    };
    if in_bounds && !ok {
        let (in_world, world_frames) = crate::diag::world_frame_state();
        record_stream_read_outcome(in_bounds, ok, in_world, world_frames);
    } else if ok && block_idx != prev_tracked_blk {
        unsafe { (*this).last_tracked_blk = block_idx };
        if EVICTION_GEN.load(Ordering::Relaxed) > 0 {
            if let Some(c) = client() {
                let net_misses = c.metrics().net_misses;
                if let Some(tracker) = THRASH_TRACKER.get() {
                    if let Ok(mut g) = tracker.try_lock() {
                        g.record_chunk_fetch(
                            crate::diag::elapsed_ms(),
                            file_hash,
                            block_idx,
                            ORIGIN_BLOCK_SIZE as u32,
                            net_misses,
                        );
                    }
                }
            }
        }
    }
    ok
}

unsafe extern "system" fn stream_file_write(
    _this: *mut FStreamFileHandle,
    _src: *const u8,
    _bytes_to_write: i64,
) -> bool {
    false
}

unsafe extern "system" fn stream_file_size(this: *mut FStreamFileHandle) -> i64 {
    if this.is_null() {
        return -1;
    }
    unsafe { (*this).inner.as_ref().map_or(-1, OriginFileHandle::size) }
}

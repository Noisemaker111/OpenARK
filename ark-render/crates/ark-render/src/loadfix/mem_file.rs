//! Verified 7-slot UE4 `IFileHandle` in-memory reader (`FMemFileHandle`) and bounded LRU RAM cache.
//!
//! `FArchiveFileReaderGeneric::InternalPrecache` (`0x021f4eb0`) reads `.uasset` files in 1 KiB
//! (`0x400`) chunks via `IFileHandle::Read`, causing millions of Win32 `ReadFile` syscalls during
//! `UShooterEngine::LoadGameMods`. Serving pre-read or one-shot bulk-read `.uasset`/`.umap`/`.uexp`
//! buffers through `FMemFileHandle` turns every `Read`/`Seek`/`Tell`/`Size` into zero-syscall
//! memory operations while automatically evicting the cache to 0 bytes once gameplay begins.

use std::collections::{HashMap, VecDeque};
use std::ffi::c_void;
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

/// Maximum RAM budget for cached read-only asset buffers during loading (768 MiB).
pub(crate) const DEFAULT_MEM_CACHE_MAX_BYTES: usize = 768 * 1024 * 1024;
/// Individual files larger than 32 MiB are skipped from the RAM cache so a single huge archive
/// never evicts hundreds of smaller `.uasset` dependencies.
pub(crate) const MAX_CACHED_FILE_BYTES: usize = 32 * 1024 * 1024;
/// Maximum file size for synchronous one-shot bulk `ReadFile` on a cache miss in `open_read_hook`.
pub(crate) const SYNC_BULK_READ_MAX_BYTES: usize = 16 * 1024 * 1024;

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
struct IFileHandleVtable {
    scalar_deleting_dtor: unsafe extern "system" fn(*mut FMemFileHandle, u32) -> *mut c_void,
    tell: unsafe extern "system" fn(*mut FMemFileHandle) -> i64,
    seek: unsafe extern "system" fn(*mut FMemFileHandle, i64) -> bool,
    seek_from_end: unsafe extern "system" fn(*mut FMemFileHandle, i64) -> bool,
    read: unsafe extern "system" fn(*mut FMemFileHandle, *mut u8, i64) -> bool,
    write: unsafe extern "system" fn(*mut FMemFileHandle, *const u8, i64) -> bool,
    size: unsafe extern "system" fn(*mut FMemFileHandle) -> i64,
}

const _: () = assert!(core::mem::size_of::<IFileHandleVtable>() == 7 * core::mem::size_of::<usize>());

static MEM_FILE_VTABLE: IFileHandleVtable = IFileHandleVtable {
    scalar_deleting_dtor: mem_file_dtor,
    tell: mem_file_tell,
    seek: mem_file_seek,
    seek_from_end: mem_file_seek_from_end,
    read: mem_file_read,
    write: mem_file_write,
    size: mem_file_size,
};

static LIVE_MEM_HANDLES: AtomicUsize = AtomicUsize::new(0);

// Limit read-ahead to 64 MiB across live handles. A busy loader can have
// thousands of packages open concurrently, some just to read their headers.
const WINDOW_BYTES: usize = 16 * 1024;
const MAX_WINDOWS: usize = 64 * 1024 * 1024 / WINDOW_BYTES;
static LIVE_WINDOWS: AtomicUsize = AtomicUsize::new(0);

enum Source {
    Memory(Arc<Vec<u8>>),
    Local(LocalWindow),
}

struct LocalWindow {
    file: File,
    // Only [end - valid, end) is initialized with file bytes. The OS cursor
    // stays at end, even as UE seeks within that range.
    bytes: Vec<u8>,
    valid: usize,
    end: usize,
}

impl LocalWindow {
    fn seek(&mut self, pos: usize) -> bool {
        if (self.end - self.valid..=self.end).contains(&pos) {
            return true;
        }
        if self.file.seek(SeekFrom::Start(pos as u64)).is_err() {
            return false;
        }
        self.valid = 0;
        self.end = pos;
        true
    }

    /// The caller provides space for want bytes, potentially uninitialized.
    unsafe fn read(&mut self, pos: usize, dst: *mut u8, want: usize) -> usize {
        if pos == self.end {
            if want >= WINDOW_BYTES {
                // Like stock, pass large reads straight through in up to 1 MiB
                // pieces. Splitting 64 KiB requests into four copies regressed
                // the local 128 MiB microbench from 34 to 53 ms.
                let mut got = 0;
                let ok = unsafe {
                    super::file_index::ReadFile(
                        self.file.as_raw_handle(), dst, want.min(1024 * 1024) as u32,
                        &mut got, std::ptr::null_mut(),
                    )
                };
                if ok == 0 { return 0 }
                self.valid = 0;
                self.end += got as usize;
                record_sync_bulk_read(got as usize);
                return got as usize;
            }
            self.bytes.resize(WINDOW_BYTES, 0);
            self.valid = 0;
            let Ok(n) = self.file.read(&mut self.bytes) else { return 0 };
            self.valid = n;
            self.end += n;
            record_sync_bulk_read(n);
        }
        let remaining = self.end - pos;
        let n = want.min(remaining);
        let bytes = &self.bytes[self.valid - remaining..self.valid];
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), dst, n) };
        n
    }
}

/// Rust-owned UE4 `IFileHandle` backed by cached bytes or one open local file.
///
/// Safe across cache eviction and payload hot-swap: each handle owns its source
/// until UE4 invokes `delete Handle` (`vtable[0]`), and `ark-loader`
/// keeps previous payload DLL code pages mapped for the process lifetime.
#[repr(C)]
pub(crate) struct FMemFileHandle {
    vtable: *const IFileHandleVtable,
    data: Option<Source>,
    len: usize,
    pos: usize,
}

const _: () = assert!(core::mem::offset_of!(FMemFileHandle, vtable) == 0);

impl FMemFileHandle {
    /// Allocates a new `FMemFileHandle` on the heap and returns it as a raw UE4 `IFileHandle*`.
    pub(crate) fn into_raw(data: Arc<Vec<u8>>) -> *mut c_void {
        LIVE_MEM_HANDLES.fetch_add(1, Ordering::Relaxed);
        let len = data.len();
        Self::new_handle(Source::Memory(data), len)
    }

    /// Match FWindowsPlatformFile::OpenRead (client RVA 0x22a3320):
    /// GENERIC_READ, FILE_SHARE_READ, OPEN_EXISTING. Hold that same file until
    /// destruction so a simultaneous write or replacement cannot tear a window.
    pub(crate) fn open_buffered(path: &str) -> Option<*mut c_void> {
        const FILE_SHARE_READ: u32 = 1;
        let file = OpenOptions::new().read(true).share_mode(FILE_SHARE_READ).open(path).ok()?;
        let mut len = 0;
        if unsafe { super::file_index::GetFileSizeEx(file.as_raw_handle(), &mut len) } == 0 || len < 0 {
            return None;
        }
        LIVE_WINDOWS.try_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
            (n < MAX_WINDOWS).then_some(n + 1)
        }).ok()?;
        let local = LocalWindow { file, bytes: Vec::new(), valid: 0, end: 0 };
        Some(Self::new_handle(Source::Local(local), len as usize))
    }

    fn new_handle(data: Source, len: usize) -> *mut c_void {
        Box::into_raw(Box::new(Self {
            vtable: &MEM_FILE_VTABLE,
            data: Some(data),
            len,
            pos: 0,
        })).cast()
    }

    fn seek(&mut self, pos: usize) -> bool {
        if let Some(Source::Local(reader)) = &mut self.data
            && !reader.seek(pos)
        {
            return false;
        }
        self.pos = pos;
        true
    }

    fn release(&mut self) {
        match self.data.take() {
            Some(Source::Memory(_)) => LIVE_MEM_HANDLES.fetch_sub(1, Ordering::Relaxed),
            Some(Source::Local(_)) => LIVE_WINDOWS.fetch_sub(1, Ordering::Relaxed),
            None => return,
        };
        self.len = 0;
        self.pos = 0;
    }
}

impl Drop for FMemFileHandle {
    fn drop(&mut self) {
        self.release();
    }
}

pub(crate) fn live_handle_count() -> usize {
    LIVE_MEM_HANDLES.load(Ordering::Relaxed)
}

unsafe extern "system" fn mem_file_dtor(this: *mut FMemFileHandle, flags: u32) -> *mut c_void {
    if this.is_null() {
        return std::ptr::null_mut();
    }
    if (flags & 1) != 0 {
        let boxed = unsafe { Box::from_raw(this) };
        drop(boxed);
    } else {
        unsafe { (*this).release() };
    }
    this.cast::<c_void>()
}

unsafe extern "system" fn mem_file_tell(this: *mut FMemFileHandle) -> i64 {
    if this.is_null() {
        return -1;
    }
    unsafe { (*this).pos as i64 }
}

unsafe extern "system" fn mem_file_seek(this: *mut FMemFileHandle, new_pos: i64) -> bool {
    if this.is_null() || new_pos < 0 {
        return false;
    }
    unsafe { (*this).seek(new_pos as usize) }
}

unsafe extern "system" fn mem_file_seek_from_end(
    this: *mut FMemFileHandle,
    rel_end: i64,
) -> bool {
    if this.is_null() || rel_end > 0 {
        return false;
    }
    let h = unsafe { &mut *this };
    let len = h.len as i64;
    let Some(target) = len.checked_add(rel_end) else {
        return false;
    };
    if target < 0 {
        return false;
    }
    h.seek(target as usize)
}

unsafe extern "system" fn mem_file_read(
    this: *mut FMemFileHandle,
    dst: *mut u8,
    bytes_to_read: i64,
) -> bool {
    if this.is_null() {
        return false;
    }
    // Matches `FFileHandleWindows::Read` (`0x022a237f`): 0-byte read returns true immediately.
    if bytes_to_read == 0 {
        return true;
    }
    if bytes_to_read < 0 || dst.is_null() {
        return false;
    }
    let h = unsafe { &mut *this };
    let want = bytes_to_read as usize;
    let mut copied = 0;
    while copied < want && h.pos < h.len {
        let remaining = (want - copied).min(h.len - h.pos);
        let out = unsafe { dst.add(copied) };
        let n = match &mut h.data {
            Some(Source::Memory(data)) => {
                unsafe { std::ptr::copy_nonoverlapping(data.as_ptr().add(h.pos), out, remaining) };
                remaining
            }
            Some(Source::Local(reader)) => unsafe { reader.read(h.pos, out, remaining) },
            None => return false,
        };
        if n == 0 { return false }
        h.pos += n;
        copied += n;
    }
    // Matches `FFileHandleWindows::Read` (`0x022a2406`): returns true only if all requested bytes were read.
    copied == want
}

unsafe extern "system" fn mem_file_write(
    _this: *mut FMemFileHandle,
    _src: *const u8,
    _bytes_to_write: i64,
) -> bool {
    false
}

unsafe extern "system" fn mem_file_size(this: *mut FMemFileHandle) -> i64 {
    if this.is_null() {
        return -1;
    }
    unsafe { (*this).len as i64 }
}

// ---------------------------------------------------------------------------
// Bounded O(1) LRU RAM cache for read-only `.uasset`/`.umap`/`.uexp`/`.sm4`
// ---------------------------------------------------------------------------

struct CacheEntry {
    data: Arc<Vec<u8>>,
    generation: u64,
}

pub(crate) struct MemFileCache {
    entries: HashMap<String, CacheEntry>,
    lru: VecDeque<(String, u64)>,
    next_gen: u64,
    current_bytes: usize,
    max_bytes: usize,
    max_file_bytes: usize,
    #[cfg(test)]
    hits: u64,
    #[cfg(test)]
    misses: u64,
}

impl MemFileCache {
    pub(crate) fn new(max_bytes: usize, max_file_bytes: usize) -> Self {
        Self {
            entries: HashMap::with_capacity(2048),
            lru: VecDeque::with_capacity(4096),
            next_gen: 1,
            current_bytes: 0,
            max_bytes,
            max_file_bytes,
            #[cfg(test)]
            hits: 0,
            #[cfg(test)]
            misses: 0,
        }
    }

    pub(crate) fn contains(&self, key: &str) -> bool {
        self.entries.contains_key(key)
    }

    pub(crate) fn len_of(&self, key: &str) -> Option<usize> {
        self.entries.get(key).map(|e| e.data.len())
    }

    pub(crate) fn get(&mut self, key: &str) -> Option<Arc<Vec<u8>>> {
        let gen_id = self.next_gen;
        let data = match self.entries.get_mut(key) {
            Some(entry) => {
                self.next_gen = self.next_gen.wrapping_add(1).max(1);
                entry.generation = gen_id;
                Arc::clone(&entry.data)
            }
            None => {
                #[cfg(test)]
                {
                    self.misses += 1;
                }
                return None;
            }
        };
        #[cfg(test)]
        {
            self.hits += 1;
        }
        self.lru.push_back((key.to_string(), gen_id));
        self.compact_lru_if_bloated();
        Some(data)
    }

    pub(crate) fn insert(&mut self, key: String, data: Arc<Vec<u8>>) -> bool {
        let len = data.len();
        if len == 0 || len > self.max_file_bytes || len > self.max_bytes {
            return false;
        }
        if let Some(prev) = self.entries.remove(&key) {
            self.current_bytes = self.current_bytes.saturating_sub(prev.data.len());
        }
        while self.current_bytes.saturating_add(len) > self.max_bytes {
            if !self.evict_one() {
                break;
            }
        }
        if self.current_bytes.saturating_add(len) > self.max_bytes {
            return false;
        }
        let gen_id = self.next_gen;
        self.next_gen = self.next_gen.wrapping_add(1).max(1);
        self.current_bytes += len;
        self.lru.push_back((key.clone(), gen_id));
        self.entries.insert(key, CacheEntry { data, generation: gen_id });
        self.compact_lru_if_bloated();
        true
    }

    fn evict_one(&mut self) -> bool {
        while let Some((k, g)) = self.lru.pop_front() {
            let matches = self.entries.get(&k).is_some_and(|e| e.generation == g);
            if matches {
                if let Some(removed) = self.entries.remove(&k) {
                    let sz = removed.data.len();
                    self.current_bytes = self.current_bytes.saturating_sub(sz);
                    return true;
                }
            }
        }
        false
    }

    fn compact_lru_if_bloated(&mut self) {
        let limit = self.entries.len().saturating_mul(4).max(1024);
        if self.lru.len() <= limit {
            return;
        }
        let entries = &self.entries;
        self.lru.retain(|(k, g)| entries.get(k).is_some_and(|e| e.generation == *g));
    }

    pub(crate) fn clear(&mut self) -> usize {
        let freed = self.current_bytes;
        self.entries.clear();
        self.lru.clear();
        self.current_bytes = 0;
        freed
    }

    pub(crate) fn current_bytes(&self) -> usize {
        self.current_bytes
    }

    #[cfg(test)]
    pub(crate) fn entry_count(&self) -> usize {
        self.entries.len()
    }

    #[cfg(test)]
    pub(crate) fn stats_pair(&self) -> (u64, u64) {
        (self.hits, self.misses)
    }
}

static GLOBAL_CACHE: OnceLock<Mutex<MemFileCache>> = OnceLock::new();
static CACHE_ENABLED: AtomicBool = AtomicBool::new(true);
static CACHE_HITS: AtomicU64 = AtomicU64::new(0);
static CACHE_MISSES: AtomicU64 = AtomicU64::new(0);
static CACHE_SYNC_READS: AtomicU64 = AtomicU64::new(0);
static CACHE_BYTES_CURRENT: AtomicU64 = AtomicU64::new(0);
static TOTAL_BYTES_READ: AtomicU64 = AtomicU64::new(0);

fn global_cache() -> &'static Mutex<MemFileCache> {
    GLOBAL_CACHE.get_or_init(|| {
        Mutex::new(MemFileCache::new(DEFAULT_MEM_CACHE_MAX_BYTES, MAX_CACHED_FILE_BYTES))
    })
}

#[inline]
pub fn is_enabled() -> bool {
    CACHE_ENABLED.load(Ordering::Acquire)
}

/// Enables or disables the loading RAM cache. Disabling immediately evicts all cached buffers
/// so the cache holds **0 bytes** during live gameplay.
pub fn set_enabled(enabled: bool) {
    let prev = CACHE_ENABLED.swap(enabled, Ordering::AcqRel);
    if !enabled {
        let freed = evict_all();
        if prev && freed > 0 {
            crate::log(&format!(
                "loadfix: evicted loading RAM cache ({:.1} MiB freed -> 0 MiB during gameplay; {} live handles)",
                freed as f64 / (1024.0 * 1024.0),
                live_handle_count()
            ));
        }
    }
}

/// Immediately drops all cached asset buffers from RAM (live `FMemFileHandle`s retain their own `Arc`).
pub fn evict_all() -> usize {
    let Some(lock) = GLOBAL_CACHE.get() else {
        CACHE_BYTES_CURRENT.store(0, Ordering::Relaxed);
        return 0;
    };
    let freed = lock.lock().map(|mut c| c.clear()).unwrap_or(0);
    CACHE_BYTES_CURRENT.store(0, Ordering::Relaxed);
    freed
}

pub(crate) fn contains_cached(norm_lower: &str) -> bool {
    if !is_enabled() {
        return false;
    }
    let Some(lock) = GLOBAL_CACHE.get() else {
        return false;
    };
    lock.lock().map(|c| c.contains(norm_lower)).unwrap_or(false)
}

pub(crate) fn cached_len(norm_lower: &str) -> Option<i64> {
    if !is_enabled() {
        return None;
    }
    let lock = GLOBAL_CACHE.get()?;
    lock.lock().ok()?.len_of(norm_lower).map(|n| n as i64)
}

pub(crate) fn get_cached(norm_lower: &str) -> Option<Arc<Vec<u8>>> {
    if !is_enabled() {
        return None;
    }
    let lock = GLOBAL_CACHE.get()?;
    let res = lock.lock().ok()?.get(norm_lower);
    if res.is_some() {
        CACHE_HITS.fetch_add(1, Ordering::Relaxed);
    } else {
        CACHE_MISSES.fetch_add(1, Ordering::Relaxed);
    }
    res
}

pub(crate) fn put_cached(norm_lower: String, data: Arc<Vec<u8>>) -> bool {
    if !is_enabled() {
        return false;
    }
    let Ok(mut c) = global_cache().lock() else {
        return false;
    };
    let ok = c.insert(norm_lower, data);
    CACHE_BYTES_CURRENT.store(c.current_bytes() as u64, Ordering::Relaxed);
    ok
}

pub(crate) fn record_sync_bulk_read(bytes: usize) {
    CACHE_SYNC_READS.fetch_add(1, Ordering::Relaxed);
    TOTAL_BYTES_READ.fetch_add(bytes as u64, Ordering::Relaxed);
}

pub(crate) fn record_prewarm_read(bytes: usize) {
    TOTAL_BYTES_READ.fetch_add(bytes as u64, Ordering::Relaxed);
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct MemCacheMetrics {
    pub hits: u64,
    pub misses: u64,
    pub sync_reads: u64,
    pub cached_bytes: u64,
    pub total_bytes_read: u64,
}

pub(crate) fn metrics() -> MemCacheMetrics {
    MemCacheMetrics {
        hits: CACHE_HITS.load(Ordering::Relaxed),
        misses: CACHE_MISSES.load(Ordering::Relaxed),
        sync_reads: CACHE_SYNC_READS.load(Ordering::Relaxed),
        cached_bytes: CACHE_BYTES_CURRENT.load(Ordering::Relaxed),
        total_bytes_read: TOTAL_BYTES_READ.load(Ordering::Relaxed),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    unsafe fn vtable_of(raw: *mut c_void) -> &'static IFileHandleVtable {
        let h = raw.cast::<FMemFileHandle>();
        unsafe { &*(*h).vtable }
    }

    #[test]
    fn buffered_local_file_preserves_seek_short_reads_and_open_lifetime() {
        let path = std::env::temp_dir().join(format!("ark-read-window-{}.uasset", std::process::id()));
        let src: Vec<u8> = (0..=250).cycle().take(3 * WINDOW_BYTES + 17).collect();
        std::fs::write(&path, &src).unwrap();
        let raw = FMemFileHandle::open_buffered(path.to_str().unwrap()).unwrap();
        let h = raw.cast::<FMemFileHandle>();
        let vt = unsafe { vtable_of(raw) };
        assert!(OpenOptions::new().write(true).open(&path).is_err());
        unsafe {
            assert_eq!((vt.size)(h), src.len() as i64);
            assert!((vt.read)(h, std::ptr::null_mut(), 0));
            assert!(!(vt.seek)(h, -1));
            let mut out = vec![0; 2 * WINDOW_BYTES + 7];
            for (start, len) in [
                (0, 1024), (1024, 1024), (23, 17), (WINDOW_BYTES - 5, out.len()),
                (3 * WINDOW_BYTES - 13, 27), (1, 13), (0, 2 * WINDOW_BYTES), (WINDOW_BYTES, 32),
            ] {
                assert!((vt.seek)(h, start as i64));
                assert!((vt.read)(h, out.as_mut_ptr(), len as i64));
                assert_eq!(&out[..len], &src[start..start + len]);
                assert_eq!((vt.tell)(h), (start + len) as i64);
            }
            assert!((vt.seek)(h, src.len() as i64 + 10));
            assert!(!(vt.read)(h, out.as_mut_ptr(), 1));
            assert!((vt.seek_from_end)(h, -7));
            out.fill(0xff);
            assert!(!(vt.read)(h, out.as_mut_ptr(), 10));
            assert_eq!(&out[..7], &src[src.len() - 7..]);
            assert_eq!(out[7], 0xff);
            assert_eq!((vt.tell)(h), src.len() as i64);
            (vt.scalar_deleting_dtor)(h, 1);
        }
        // A new open must see a replaced file, even with the same path and size.
        std::fs::write(&path, vec![0xab; src.len()]).unwrap();
        let raw = FMemFileHandle::open_buffered(path.to_str().unwrap()).unwrap();
        let h = raw.cast::<FMemFileHandle>();
        let mut byte = 0;
        unsafe {
            assert!((vt.read)(h, &mut byte, 1));
            assert_eq!(byte, 0xab);
            (vt.scalar_deleting_dtor)(h, 1);
        }
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    #[ignore = "Windows I/O microbenchmark, run alone with --ignored --nocapture"]
    fn bench_buffered_local_package_reads() {
        use std::time::Instant;
        let path = std::env::temp_dir().join(format!("ark-bench-window-{}.uasset", std::process::id()));
        let src: Vec<u8> = (0..=250).cycle().take(256 * 1024).collect();
        std::fs::write(&path, &src).unwrap();
        let mut dst = vec![0; src.len()];
        for chunk in [1024, 64 * 1024] {
            for buffered in [false, true, true, false] {
                let start = Instant::now();
                for _ in 0..512 {
                    if buffered {
                        let raw = FMemFileHandle::open_buffered(path.to_str().unwrap()).unwrap();
                        let h = raw.cast::<FMemFileHandle>();
                        let vt = unsafe { vtable_of(raw) };
                        for part in dst.chunks_mut(chunk) {
                            assert!(unsafe { (vt.read)(h, part.as_mut_ptr(), part.len() as i64) });
                        }
                        unsafe { (vt.scalar_deleting_dtor)(h, 1) };
                    } else {
                        let mut file = OpenOptions::new().read(true).share_mode(1).open(&path).unwrap();
                        for part in dst.chunks_mut(chunk) {
                            file.read_exact(part).unwrap();
                        }
                    }
                    assert_eq!(dst, src);
                }
                eprintln!("128 MiB, {chunk} B reads, buffered={buffered}, {:?}", start.elapsed());
            }
        }
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn mem_file_handle_vtable_matches_ue4_ifilehandle_semantics() {
        let payload: Vec<u8> = (0u8..=255).cycle().take(4096).collect();
        let data = Arc::new(payload.clone());
        let before_live = live_handle_count();
        let raw = FMemFileHandle::into_raw(Arc::clone(&data));
        assert_eq!(live_handle_count(), before_live + 1);

        let h = raw.cast::<FMemFileHandle>();
        let vt = unsafe { vtable_of(raw) };

        // Size and initial Tell
        assert_eq!(unsafe { (vt.size)(h) }, 4096);
        assert_eq!(unsafe { (vt.tell)(h) }, 0);

        // Read-only: Write must always fail without mutating pos or buffer.
        let src = [1u8, 2, 3, 4];
        assert!(!unsafe { (vt.write)(h, src.as_ptr(), src.len() as i64) });
        assert_eq!(unsafe { (vt.tell)(h) }, 0);

        // Zero-length read succeeds even with null dst.
        assert!(unsafe { (vt.read)(h, std::ptr::null_mut(), 0) });
        assert_eq!(unsafe { (vt.tell)(h) }, 0);

        // Negative or null non-zero read fails.
        let mut buf = [0u8; 64];
        assert!(!unsafe { (vt.read)(h, buf.as_mut_ptr(), -1) });
        assert!(!unsafe { (vt.read)(h, std::ptr::null_mut(), 4) });

        // Normal sequential reads.
        assert!(unsafe { (vt.read)(h, buf.as_mut_ptr(), 64) });
        assert_eq!(&buf[..], &payload[0..64]);
        assert_eq!(unsafe { (vt.tell)(h) }, 64);

        // Seek and verify.
        assert!(!unsafe { (vt.seek)(h, -5) });
        assert_eq!(unsafe { (vt.tell)(h) }, 64);
        assert!(unsafe { (vt.seek)(h, 1000) });
        assert_eq!(unsafe { (vt.tell)(h) }, 1000);
        assert!(unsafe { (vt.read)(h, buf.as_mut_ptr(), 32) });
        assert_eq!(&buf[..32], &payload[1000..1032]);

        // SeekFromEnd: positive fails, before-start fails, 0 goes to EOF, negative works.
        assert!(!unsafe { (vt.seek_from_end)(h, 1) });
        assert!(!unsafe { (vt.seek_from_end)(h, -4097) });
        assert!(unsafe { (vt.seek_from_end)(h, 0) });
        assert_eq!(unsafe { (vt.tell)(h) }, 4096);
        // Reading past EOF fails; zero-len read at EOF still succeeds.
        assert!(unsafe { (vt.read)(h, buf.as_mut_ptr(), 0) });
        assert!(!unsafe { (vt.read)(h, buf.as_mut_ptr(), 1) });

        // Partial read near EOF copies remaining bytes and returns false (matching FFileHandleWindows::Read).
        assert!(unsafe { (vt.seek_from_end)(h, -10) });
        assert_eq!(unsafe { (vt.tell)(h) }, 4086);
        let mut tail = [0xAAu8; 16];
        assert!(!unsafe { (vt.read)(h, tail.as_mut_ptr(), 16) });
        assert_eq!(&tail[..10], &payload[4086..4096]);
        assert_eq!(&tail[10..], &[0xAAu8; 6]);
        assert_eq!(unsafe { (vt.tell)(h) }, 4096);

        // Scalar deleting destructor with flags = 1 drops Arc and frees Box.
        let ret = unsafe { (vt.scalar_deleting_dtor)(h, 1) };
        assert_eq!(ret, raw);
        assert_eq!(live_handle_count(), before_live);
        assert_eq!(Arc::strong_count(&data), 1);
    }

    #[test]
    fn mem_file_cache_enforces_budget_lru_and_evicts_to_zero_while_live_handle_survives() {
        let mut cache = MemFileCache::new(100, 60);
        let a = Arc::new(vec![1u8; 40]);
        let b = Arc::new(vec![2u8; 40]);
        let c = Arc::new(vec![3u8; 40]);
        let too_big = Arc::new(vec![9u8; 61]);

        // Oversized file is rejected.
        assert!(!cache.insert("big.uasset".into(), too_big));
        assert_eq!(cache.current_bytes(), 0);

        // Insert A (40B) and B (40B) -> 80B used.
        assert!(cache.insert("a.uasset".into(), Arc::clone(&a)));
        assert!(cache.insert("b.uasset".into(), Arc::clone(&b)));
        assert_eq!(cache.current_bytes(), 80);
        assert_eq!(cache.entry_count(), 2);

        // Touch A so B becomes least-recently-used; also hand A to a live FMemFileHandle.
        let hit_a = cache.get("a.uasset").unwrap();
        let raw = FMemFileHandle::into_raw(hit_a);
        assert!(cache.get("missing.uasset").is_none());
        assert_eq!(cache.stats_pair(), (1, 1));

        // Insert C (40B) -> exceeds 100B cap -> evicts LRU entry B (40B), leaving A + C = 80B.
        assert!(cache.insert("c.uasset".into(), Arc::clone(&c)));
        assert_eq!(cache.current_bytes(), 80);
        assert!(cache.contains("a.uasset"));
        assert!(!cache.contains("b.uasset"));
        assert!(cache.contains("c.uasset"));

        // Post-join eviction drops cache RAM to exactly 0 bytes.
        let freed = cache.clear();
        assert_eq!(freed, 80);
        assert_eq!(cache.current_bytes(), 0);
        assert_eq!(cache.entry_count(), 0);

        // Live FMemFileHandle still reads its Arc<Vec<u8>> safely after cache eviction!
        let h = raw.cast::<FMemFileHandle>();
        let vt = unsafe { vtable_of(raw) };
        let mut out = [0u8; 40];
        assert!(unsafe { (vt.read)(h, out.as_mut_ptr(), 40) });
        assert_eq!(&out[..], &[1u8; 40]);
        unsafe { (vt.scalar_deleting_dtor)(h, 1) };
        assert_eq!(Arc::strong_count(&a), 1);
    }
}

//! Content-addressed file-backed `MAP_PRIVATE` asset store (`ArkCas`) for cross-server sharing and demand paging.
//!
//! Stores read-only/mostly-read-only cooked buffers (`UAnimSequence`, `PxHeightField`, HISM `Octree`/`ClusterTree`,
//! `PerInstanceSMData`, `UStruct::Script`) in a single shared append-only file (`/srv/ark/cache/ark-cas-v1.bin`).
//! Mapped `PROT_READ | PROT_WRITE, MAP_PRIVATE` into a reserved 4 GiB virtual window:
//! - Unread pages occupy 0 bytes of RSS, 0 bytes of swap, and 0 bytes of zswap.
//! - Read pages are backed by the kernel's shared clean page cache across ALL server processes on the host.
//! - Any unexpected in-place write transparently triggers hardware CoW on that 4 KB page instead of SIGSEGV,
//!   and dropping cold pages never discards such a page (`pages`).
//! - `is_cas_ptr(ptr)` is a 2-instruction lock-free range check; `alloc_size(ptr)` reads a 16-byte inline header.
use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::Result as IoResult;
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};

#[path = "cas_pages.rs"]
pub mod pages;

pub const CAS_RESERVE_LEN: usize = 16 * 1024 * 1024 * 1024; // 16 GiB virtual reservation (0 bytes RSS)
/// Top 256 MiB of the 16 GiB CAS window is reserved for process-local anonymous CoW dedup pools
/// (arrays containing process-specific heap pointers such as `ANPCZoneManager` floor lists).
/// Shares the exact same `is_cas_ptr(ptr)` + 16-byte `[CAS_MAGIC, len]` inline header ABI so
/// `fast_ansi_free` (no-op) and `fast_ansi_realloc` (CoW to jemalloc) work with zero hot-path overhead.
pub const LOCAL_DEDUP_RESERVE_LEN: usize = 256 * 1024 * 1024;
pub const CAS_FILE_LIMIT: usize = CAS_RESERVE_LEN - LOCAL_DEDUP_RESERVE_LEN;
const LEGACY_CAS_RESERVE_LEN: usize = 4 * 1024 * 1024 * 1024;
const CAS_CHUNK_SIZE: usize = 64 * 1024 * 1024; // map growth granularity (64 MiB)
const CAS_PAGE_SIZE: usize = 4096;
const CAS_HEADER_LEN: usize = 16;
const CAS_MAGIC: u64 = 0x4152_4B43_4153_3031; // "ARKCAS01"
const IDX_REC_LEN: usize = 32; // (h1: u64, h2: u64, data_off: u64, len: u64)

/// Process-wide CAS window base & reserve length exported by gen 1 so hot-swapped generations share the exact same window.
#[unsafe(no_mangle)]
pub static arkfix_cas_base: AtomicUsize = AtomicUsize::new(0);
#[unsafe(no_mangle)]
pub static arkfix_cas_reserve_len: AtomicUsize = AtomicUsize::new(0);

static LOCAL_CAS_BASE: AtomicUsize = AtomicUsize::new(0);
static LOCAL_CAS_RESERVE_LEN: AtomicUsize = AtomicUsize::new(0);
static STAT_STORE_CALLS: AtomicU64 = AtomicU64::new(0);
static STAT_STORE_HITS: AtomicU64 = AtomicU64::new(0);
static STAT_OFFLOADED_BYTES: AtomicU64 = AtomicU64::new(0);

#[inline]
pub fn cas_base_ptr() -> usize {
    let local = LOCAL_CAS_BASE.load(Ordering::Relaxed);
    if local != 0 {
        return local;
    }
    let sym = unsafe { libc::dlsym(libc::RTLD_DEFAULT, c"arkfix_cas_base".as_ptr()) };
    let val = if !sym.is_null() {
        unsafe { (*(sym as *const AtomicUsize)).load(Ordering::Acquire) }
    } else {
        arkfix_cas_base.load(Ordering::Acquire)
    };
    if val != 0 {
        LOCAL_CAS_BASE.store(val, Ordering::Relaxed);
    }
    val
}

#[inline]
pub fn cas_reserve_len() -> usize {
    let local = LOCAL_CAS_RESERVE_LEN.load(Ordering::Relaxed);
    if local != 0 {
        return local;
    }
    let sym = unsafe { libc::dlsym(libc::RTLD_DEFAULT, c"arkfix_cas_reserve_len".as_ptr()) };
    let val = if !sym.is_null() {
        unsafe { (*(sym as *const AtomicUsize)).load(Ordering::Acquire) }
    } else {
        arkfix_cas_reserve_len.load(Ordering::Acquire)
    };
    let eff = if val != 0 { val } else { LEGACY_CAS_RESERVE_LEN };
    if val != 0 {
        LOCAL_CAS_RESERVE_LEN.store(eff, Ordering::Relaxed);
    }
    eff
}

fn publish_cas_base(base: usize, reserve_len: usize) {
    let sym = unsafe { libc::dlsym(libc::RTLD_DEFAULT, c"arkfix_cas_base".as_ptr()) };
    if !sym.is_null() {
        unsafe { (*(sym as *const AtomicUsize)).store(base, Ordering::Release) };
    }
    let sym_len = unsafe { libc::dlsym(libc::RTLD_DEFAULT, c"arkfix_cas_reserve_len".as_ptr()) };
    if !sym_len.is_null() {
        unsafe { (*(sym_len as *const AtomicUsize)).store(reserve_len, Ordering::Release) };
    }
    arkfix_cas_base.store(base, Ordering::Release);
    arkfix_cas_reserve_len.store(reserve_len, Ordering::Release);
    LOCAL_CAS_BASE.store(base, Ordering::Release);
    LOCAL_CAS_RESERVE_LEN.store(reserve_len, Ordering::Release);
}

#[inline]
pub fn is_cas_ptr(ptr: usize) -> bool {
    let base = cas_base_ptr();
    base != 0 && ptr.wrapping_sub(base) < cas_reserve_len()
}

/// Returns the original byte length of a CAS-backed pointer from its inline 16-byte header.
#[inline]
pub unsafe fn alloc_size(ptr: usize) -> Option<usize> {
    if !is_cas_ptr(ptr) || ptr < cas_base_ptr() + CAS_HEADER_LEN {
        return None;
    }
    let magic = unsafe { *((ptr - 16) as *const u64) };
    if magic != CAS_MAGIC {
        return None;
    }
    Some(unsafe { *((ptr - 8) as *const u64) } as usize)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ContentKey {
    pub h1: u64,
    pub h2: u64,
    pub len: u64,
}

/// Fast, deterministic 128-bit content fingerprint (splitmix-mixed dual FNV/WY-style lanes) for CAS keys.
pub fn hash_bytes(data: &[u8]) -> ContentKey {
    let mut h1: u64 = 0xcbf2_9ce4_8422_2325 ^ (data.len() as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    let mut h2: u64 = 0x517c_c1b7_2722_0a95 ^ (data.len() as u64).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    let mut chunks = data.chunks_exact(8);
    for c in &mut chunks {
        let v = u64::from_le_bytes([c[0], c[1], c[2], c[3], c[4], c[5], c[6], c[7]]);
        h1 = (h1 ^ v).wrapping_mul(0x1000_0000_01b3).rotate_left(27);
        h2 = (h2.wrapping_add(v)).wrapping_mul(0x94d0_49bb_1331_11eb).rotate_right(31);
    }
    let rem = chunks.remainder();
    if !rem.is_empty() {
        let mut tail = 0u64;
        for (i, &b) in rem.iter().enumerate() {
            tail |= (b as u64) << (i * 8);
        }
        h1 = (h1 ^ tail).wrapping_mul(0x1000_0000_01b3).rotate_left(19);
        h2 = (h2.wrapping_add(tail ^ 0xa5a5_a5a5_a5a5_a5a5)).wrapping_mul(0x94d0_49bb_1331_11eb);
    }
    // Final avalanche
    h1 ^= h1 >> 30;
    h1 = h1.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    h1 ^= h1 >> 27;
    h1 = h1.wrapping_mul(0x94d0_49bb_1331_11eb);
    h1 ^= h1 >> 31;

    h2 ^= h2 >> 33;
    h2 = h2.wrapping_mul(0xff51_afd7_ed55_8ccd);
    h2 ^= h2 >> 33;
    h2 = h2.wrapping_mul(0xc4ce_b9fe_1a85_ec53);
    h2 ^= h2 >> 33;

    ContentKey { h1, h2, len: data.len() as u64 }
}

pub struct CasStore {
    base: usize,
    mapped_len: usize,
    data_file: File,
    idx_file: File,
    data_len: u64,
    idx_loaded_bytes: u64,
    index: HashMap<ContentKey, u64>, // ContentKey -> data_offset (pointing at payload, right after 16B header)
}

impl CasStore {
    pub fn open_in(dir: &Path) -> IoResult<Self> {
        std::fs::create_dir_all(dir)?;
        let bin_path = dir.join("ark-cas-v1.bin");
        let idx_path = dir.join("ark-cas-v1.idx");
        let data_file = OpenOptions::new().read(true).write(true).create(true).truncate(false).open(&bin_path)?;
        let idx_file = OpenOptions::new().read(true).write(true).create(true).truncate(false).open(&idx_path)?;

        let reserve = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                CAS_RESERVE_LEN,
                libc::PROT_NONE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_NORESERVE,
                -1,
                0,
            )
        };
        if reserve == libc::MAP_FAILED {
            return Err(std::io::Error::last_os_error());
        }
        let mut store = Self {
            base: reserve as usize,
            mapped_len: 0,
            data_file,
            idx_file,
            data_len: 0,
            idx_loaded_bytes: 0,
            index: HashMap::with_capacity(16_384),
        };
        store.lock_shared()?;
        let res = store.sync_from_disk_locked();
        store.unlock();
        res?;
        Ok(store)
    }

    pub fn base(&self) -> usize {
        self.base
    }

    pub fn data_len(&self) -> u64 {
        self.data_len
    }

    pub fn entry_count(&self) -> usize {
        self.index.len()
    }

    fn lock_shared(&self) -> IoResult<()> {
        if unsafe { libc::flock(self.idx_file.as_raw_fd(), libc::LOCK_SH) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }

    fn lock_exclusive(&self) -> IoResult<()> {
        if unsafe { libc::flock(self.idx_file.as_raw_fd(), libc::LOCK_EX) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }

    fn unlock(&self) {
        unsafe { libc::flock(self.idx_file.as_raw_fd(), libc::LOCK_UN) };
    }

    fn sync_from_disk_locked(&mut self) -> IoResult<()> {
        let bin_len = self.data_file.metadata()?.len();
        self.data_len = bin_len.max(CAS_PAGE_SIZE as u64);
        let idx_len = self.idx_file.metadata()?.len();
        let aligned_idx = idx_len - (idx_len % IDX_REC_LEN as u64);
        if aligned_idx > self.idx_loaded_bytes {
            let delta = (aligned_idx - self.idx_loaded_bytes) as usize;
            let mut buf = vec![0u8; delta];
            pread_all(self.idx_file.as_raw_fd(), &mut buf, self.idx_loaded_bytes)?;
            for rec in buf.chunks_exact(IDX_REC_LEN) {
                let h1 = u64::from_le_bytes(rec[0..8].try_into().unwrap());
                let h2 = u64::from_le_bytes(rec[8..16].try_into().unwrap());
                let off = u64::from_le_bytes(rec[16..24].try_into().unwrap());
                let len = u64::from_le_bytes(rec[24..32].try_into().unwrap());
                if off + len <= self.data_len {
                    self.index.insert(ContentKey { h1, h2, len }, off);
                }
            }
            self.idx_loaded_bytes = aligned_idx;
        }
        if bin_len > 0 {
            self.ensure_mapped(bin_len as usize)?;
        }
        Ok(())
    }

    fn ensure_mapped(&mut self, needed: usize) -> IoResult<()> {
        if needed <= self.mapped_len {
            return Ok(());
        }
        let target = ((needed + CAS_CHUNK_SIZE - 1) / CAS_CHUNK_SIZE) * CAS_CHUNK_SIZE;
        let target = target.min(CAS_RESERVE_LEN);
        if target <= self.mapped_len {
            return Err(std::io::Error::new(std::io::ErrorKind::OutOfMemory, "ArkCas virtual window full"));
        }
        let delta = target - self.mapped_len;
        let addr = (self.base + self.mapped_len) as *mut libc::c_void;
        let p = unsafe {
            libc::mmap(
                addr,
                delta,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_FIXED,
                self.data_file.as_raw_fd(),
                self.mapped_len as libc::off_t,
            )
        };
        if p == libc::MAP_FAILED {
            return Err(std::io::Error::last_os_error());
        }
        self.mapped_len = target;
        Ok(())
    }

    /// Stores `bytes` into the content-addressed file (deduplicated across processes) and returns
    /// a 16-byte-aligned pointer inside the `MAP_PRIVATE` window.
    pub fn store(&mut self, bytes: &[u8]) -> IoResult<*mut u8> {
        self.store_aligned(bytes, 16)
    }

    /// Stores `bytes` into the content-addressed file with `align`-byte payload alignment
    /// (power of two, >= 16; e.g. 128 for PhysX SIMD `RTreePage` arrays).
    pub fn store_aligned(&mut self, bytes: &[u8], align: usize) -> IoResult<*mut u8> {
        if bytes.is_empty() {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "empty slice"));
        }
        let req_align = align.max(16).next_power_of_two() as u64;
        let key = hash_bytes(bytes);
        if let Some(&off) = self.index.get(&key)
            && (off & (req_align - 1)) == 0
        {
            self.ensure_mapped((off + key.len) as usize)?;
            STAT_STORE_CALLS.fetch_add(1, Ordering::Relaxed);
            STAT_STORE_HITS.fetch_add(1, Ordering::Relaxed);
            STAT_OFFLOADED_BYTES.fetch_add(bytes.len() as u64, Ordering::Relaxed);
            return Ok((self.base + off as usize) as *mut u8);
        }

        self.lock_exclusive()?;
        let res = (|| -> IoResult<*mut u8> {
            self.sync_from_disk_locked()?;
            if let Some(&off) = self.index.get(&key)
                && (off & (req_align - 1)) == 0
            {
                self.ensure_mapped((off + key.len) as usize)?;
                STAT_STORE_CALLS.fetch_add(1, Ordering::Relaxed);
                STAT_STORE_HITS.fetch_add(1, Ordering::Relaxed);
                STAT_OFFLOADED_BYTES.fetch_add(bytes.len() as u64, Ordering::Relaxed);
                return Ok((self.base + off as usize) as *mut u8);
            }

            // Entries >= 4 KB start in a fresh 4 KB page so unread entries never share a page with hot ones.
            // Both the 16-byte CAS header (`data_off - 16`) and the `req_align`-aligned payload sit in that page.
            let data_off = if bytes.len() >= CAS_PAGE_SIZE {
                let page_off = (self.data_len.max(CAS_PAGE_SIZE as u64) + CAS_PAGE_SIZE as u64 - 1) & !(CAS_PAGE_SIZE as u64 - 1);
                let hdr_pad = req_align.max(CAS_HEADER_LEN as u64);
                page_off + hdr_pad
            } else {
                let min_data = self.data_len.max(CAS_PAGE_SIZE as u64) + CAS_HEADER_LEN as u64;
                (min_data + req_align - 1) & !(req_align - 1)
            };
            let hdr_off = data_off - CAS_HEADER_LEN as u64;
            let end_off = data_off + bytes.len() as u64;
            if end_off as usize > CAS_FILE_LIMIT {
                return Err(std::io::Error::new(std::io::ErrorKind::OutOfMemory, "ArkCas full"));
            }

            let mut hdr = [0u8; CAS_HEADER_LEN];
            hdr[0..8].copy_from_slice(&CAS_MAGIC.to_le_bytes());
            hdr[8..16].copy_from_slice(&(bytes.len() as u64).to_le_bytes());
            pwrite_all(self.data_file.as_raw_fd(), &hdr, hdr_off)?;
            pwrite_all(self.data_file.as_raw_fd(), bytes, data_off)?;

            // Pad end of file to at least end_off so reads never hit SIGBUS on short file tail.
            let padded_end = (end_off + 15) & !15;
            if padded_end > end_off {
                let zeros = [0u8; 16];
                pwrite_all(self.data_file.as_raw_fd(), &zeros[..(padded_end - end_off) as usize], end_off)?;
            }
            self.data_len = padded_end;

            let mut rec = [0u8; IDX_REC_LEN];
            rec[0..8].copy_from_slice(&key.h1.to_le_bytes());
            rec[8..16].copy_from_slice(&key.h2.to_le_bytes());
            rec[16..24].copy_from_slice(&data_off.to_le_bytes());
            rec[24..32].copy_from_slice(&key.len.to_le_bytes());
            pwrite_all(self.idx_file.as_raw_fd(), &rec, self.idx_loaded_bytes)?;
            self.idx_loaded_bytes += IDX_REC_LEN as u64;

            self.index.insert(key, data_off);
            self.ensure_mapped(padded_end as usize)?;
            STAT_STORE_CALLS.fetch_add(1, Ordering::Relaxed);
            STAT_OFFLOADED_BYTES.fetch_add(bytes.len() as u64, Ordering::Relaxed);
            Ok((self.base + data_off as usize) as *mut u8)
        })();
        self.unlock();
        res
    }

    /// Batch-stores many slices (e.g. 230k Detour NavMesh tiles) with ONE exclusive `flock`,
    /// buffered sequential `pwrite`s, and ONE `ensure_mapped` call at the end.
    pub fn store_batch(&mut self, slices: &[&[u8]], align: usize) -> IoResult<Vec<Option<*mut u8>>> {
        if slices.is_empty() {
            return Ok(Vec::new());
        }
        let req_align = align.max(16).next_power_of_two() as u64;
        let mut results: Vec<Option<*mut u8>> = vec![None; slices.len()];
        let mut misses: Vec<(usize, ContentKey)> = Vec::new();
        let mut max_hit_end: usize = 0;
        let mut hit_count: u64 = 0;
        let mut hit_bytes: u64 = 0;

        // Pass 1: fast in-memory lookup (0 syscalls on warm cache!).
        for (i, &bytes) in slices.iter().enumerate() {
            if bytes.is_empty() {
                continue;
            }
            let key = hash_bytes(bytes);
            if let Some(&off) = self.index.get(&key)
                && (off & (req_align - 1)) == 0
            {
                results[i] = Some((self.base + off as usize) as *mut u8);
                max_hit_end = max_hit_end.max((off + key.len) as usize);
                hit_count += 1;
                hit_bytes += bytes.len() as u64;
            } else {
                misses.push((i, key));
            }
        }
        if max_hit_end > 0 {
            self.ensure_mapped(max_hit_end)?;
        }
        if hit_count > 0 {
            STAT_STORE_CALLS.fetch_add(hit_count, Ordering::Relaxed);
            STAT_STORE_HITS.fetch_add(hit_count, Ordering::Relaxed);
            STAT_OFFLOADED_BYTES.fetch_add(hit_bytes, Ordering::Relaxed);
        }
        if misses.is_empty() {
            return Ok(results);
        }

        // Pass 2: single exclusive lock + buffered sequential writes for all cache misses.
        self.lock_exclusive()?;
        let res = (|| -> IoResult<()> {
            self.sync_from_disk_locked()?;
            let mut data_buf: Vec<u8> = Vec::with_capacity(4 * 1024 * 1024);
            let mut data_buf_start: u64 = self.data_len.max(CAS_PAGE_SIZE as u64);
            let mut cur_data_pos: u64 = data_buf_start;
            let mut idx_buf: Vec<u8> = Vec::with_capacity(64 * 1024);
            let mut idx_buf_start: u64 = self.idx_loaded_bytes;

            let flush_data = |fd: libc::c_int, buf: &mut Vec<u8>, start: &mut u64, cur: u64| -> IoResult<()> {
                if !buf.is_empty() {
                    pwrite_all(fd, buf, *start)?;
                    buf.clear();
                }
                *start = cur;
                Ok(())
            };
            let flush_idx = |fd: libc::c_int, buf: &mut Vec<u8>, start: &mut u64| -> IoResult<()> {
                if !buf.is_empty() {
                    pwrite_all(fd, buf, *start)?;
                    *start += buf.len() as u64;
                    buf.clear();
                }
                Ok(())
            };

            let data_fd = self.data_file.as_raw_fd();
            let idx_fd = self.idx_file.as_raw_fd();
            let mut batch_calls: u64 = 0;
            let mut batch_hits: u64 = 0;
            let mut batch_bytes: u64 = 0;
            let mut max_end: usize = 0;

            for (i, key) in misses {
                let bytes = slices[i];
                if let Some(&off) = self.index.get(&key)
                    && (off & (req_align - 1)) == 0
                {
                    results[i] = Some((self.base + off as usize) as *mut u8);
                    max_end = max_end.max((off + key.len) as usize);
                    batch_calls += 1;
                    batch_hits += 1;
                    batch_bytes += bytes.len() as u64;
                    continue;
                }
                let data_off = if bytes.len() >= CAS_PAGE_SIZE {
                    let page_off = (cur_data_pos + CAS_PAGE_SIZE as u64 - 1) & !(CAS_PAGE_SIZE as u64 - 1);
                    let hdr_pad = req_align.max(CAS_HEADER_LEN as u64);
                    page_off + hdr_pad
                } else {
                    let min_data = cur_data_pos + CAS_HEADER_LEN as u64;
                    (min_data + req_align - 1) & !(req_align - 1)
                };
                let hdr_off = data_off - CAS_HEADER_LEN as u64;
                let end_off = data_off + bytes.len() as u64;
                let padded_end = (end_off + 15) & !15;
                if padded_end as usize > CAS_FILE_LIMIT {
                    // Stop storing further misses cleanly instead of aborting already-stored items.
                    break;
                }
                // Pad gap inside buffer up to hdr_off (if gap > 1 MiB or buffer full, flush first).
                let needed_total = (padded_end - cur_data_pos) as usize;
                if !data_buf.is_empty() && data_buf.len() + needed_total > 4 * 1024 * 1024 {
                    flush_data(data_fd, &mut data_buf, &mut data_buf_start, cur_data_pos)?;
                }
                if hdr_off > cur_data_pos {
                    let gap = (hdr_off - cur_data_pos) as usize;
                    if data_buf.is_empty() {
                        data_buf_start = hdr_off;
                    } else {
                        data_buf.resize(data_buf.len() + gap, 0);
                    }
                }
                let mut hdr = [0u8; CAS_HEADER_LEN];
                hdr[0..8].copy_from_slice(&CAS_MAGIC.to_le_bytes());
                hdr[8..16].copy_from_slice(&(bytes.len() as u64).to_le_bytes());
                data_buf.extend_from_slice(&hdr);
                data_buf.extend_from_slice(bytes);
                if padded_end > end_off {
                    data_buf.resize(data_buf.len() + (padded_end - end_off) as usize, 0);
                }
                cur_data_pos = padded_end;

                let mut rec = [0u8; IDX_REC_LEN];
                rec[0..8].copy_from_slice(&key.h1.to_le_bytes());
                rec[8..16].copy_from_slice(&key.h2.to_le_bytes());
                rec[16..24].copy_from_slice(&data_off.to_le_bytes());
                rec[24..32].copy_from_slice(&key.len.to_le_bytes());
                idx_buf.extend_from_slice(&rec);
                if idx_buf.len() >= 64 * 1024 {
                    flush_idx(idx_fd, &mut idx_buf, &mut idx_buf_start)?;
                }

                self.index.insert(key, data_off);
                results[i] = Some((self.base + data_off as usize) as *mut u8);
                max_end = max_end.max(padded_end as usize);
                batch_calls += 1;
                batch_bytes += bytes.len() as u64;
            }

            flush_data(data_fd, &mut data_buf, &mut data_buf_start, cur_data_pos)?;
            flush_idx(idx_fd, &mut idx_buf, &mut idx_buf_start)?;
            self.data_len = self.data_len.max(cur_data_pos);
            self.idx_loaded_bytes = idx_buf_start;
            if max_end > 0 {
                self.ensure_mapped(max_end)?;
            }
            if batch_calls > 0 {
                STAT_STORE_CALLS.fetch_add(batch_calls, Ordering::Relaxed);
                STAT_STORE_HITS.fetch_add(batch_hits, Ordering::Relaxed);
                STAT_OFFLOADED_BYTES.fetch_add(batch_bytes, Ordering::Relaxed);
            }
            Ok(())
        })();
        self.unlock();
        res?;
        Ok(results)
    }

    /// Advises the kernel to drop clean PTEs & page-cache pages from the backing file so unused
    /// entries cost 0 bytes RSS until actually read by gameplay. Pages the game wrote stay.
    pub fn drop_cold_pages(&self) {
        if self.mapped_len > 0 {
            match pages::drop_clean_pages(self.base, self.mapped_len) {
                Some(0) => {}
                Some(n) => eprintln!("arkfix: ram/cas kept {n} written pages ({} KB) while dropping cold pages", n * 4),
                None => eprintln!("arkfix: ram/cas pagemap unreadable; cold CAS pages not dropped"),
            }
        }
        unsafe {
            libc::posix_fadvise(self.data_file.as_raw_fd(), 0, 0, libc::POSIX_FADV_DONTNEED);
        }
    }
}

fn pread_all(fd: libc::c_int, mut buf: &mut [u8], mut off: u64) -> IoResult<()> {
    while !buf.is_empty() {
        let n = unsafe { libc::pread(fd, buf.as_mut_ptr() as *mut libc::c_void, buf.len(), off as libc::off_t) };
        if n < 0 {
            let e = std::io::Error::last_os_error();
            if e.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return Err(e);
        }
        if n == 0 {
            return Err(std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "short pread"));
        }
        let n = n as usize;
        buf = &mut buf[n..];
        off += n as u64;
    }
    Ok(())
}

fn pwrite_all(fd: libc::c_int, mut buf: &[u8], mut off: u64) -> IoResult<()> {
    while !buf.is_empty() {
        let n = unsafe { libc::pwrite(fd, buf.as_ptr() as *const libc::c_void, buf.len(), off as libc::off_t) };
        if n < 0 {
            let e = std::io::Error::last_os_error();
            if e.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return Err(e);
        }
        let n = n as usize;
        buf = &buf[n..];
        off += n as u64;
    }
    Ok(())
}

static GLOBAL_CAS: OnceLock<Option<Mutex<CasStore>>> = OnceLock::new();

fn default_cas_dir() -> PathBuf {
    if let Some(d) = std::env::var_os("ARKFIX_CAS_DIR").filter(|s| !s.is_empty()) {
        return PathBuf::from(d);
    }
    let srv_cache = PathBuf::from("/srv/ark/cache");
    if srv_cache.parent().is_some_and(|p| p.exists()) {
        return srv_cache;
    }
    std::env::temp_dir().join("ark-cas")
}

pub fn init_global() -> bool {
    GLOBAL_CAS
        .get_or_init(|| {
            let dir = default_cas_dir();
            match CasStore::open_in(&dir) {
                Ok(store) => {
                    publish_cas_base(store.base(), CAS_RESERVE_LEN);
                    eprintln!(
                        "arkfix: ram/cas ready at {} (base={:#x}, reserve={:.0} GB, existing={} entries, {:.1} MB)",
                        dir.display(),
                        store.base(),
                        CAS_RESERVE_LEN as f64 / (1024.0 * 1024.0 * 1024.0),
                        store.entry_count(),
                        store.data_len() as f64 / (1024.0 * 1024.0)
                    );
                    Some(Mutex::new(store))
                }
                Err(e) => {
                    eprintln!("arkfix: ram/cas init failed at {}: {e}", dir.display());
                    None
                }
            }
        })
        .is_some()
}

pub fn store_global(bytes: &[u8]) -> Option<*mut u8> {
    if !init_global() {
        return None;
    }
    let lock = GLOBAL_CAS.get()?.as_ref()?;
    let mut g = lock.lock().ok()?;
    g.store(bytes).ok()
}

pub fn store_aligned_global(bytes: &[u8], align: usize) -> Option<*mut u8> {
    if !init_global() {
        return None;
    }
    let lock = GLOBAL_CAS.get()?.as_ref()?;
    let mut g = lock.lock().ok()?;
    g.store_aligned(bytes, align).ok()
}

pub fn store_batch_global(slices: &[&[u8]], align: usize) -> Option<Vec<Option<*mut u8>>> {
    if !init_global() {
        return None;
    }
    let lock = GLOBAL_CAS.get()?.as_ref()?;
    let mut g = lock.lock().ok()?;
    g.store_batch(slices, align).ok()
}

pub fn drop_cold_pages_global() {
    if let Some(Some(lock)) = GLOBAL_CAS.get()
        && let Ok(g) = lock.lock()
    {
        g.drop_cold_pages();
    }
}

#[derive(Default, Clone, Copy)]
pub struct CasStats {
    pub active: bool,
    pub calls: u64,
    pub hits: u64,
    pub offloaded_bytes: u64,
    pub entries: usize,
    pub file_bytes: u64,
}

pub fn stats() -> CasStats {
    let mut st = CasStats {
        active: cas_base_ptr() != 0,
        calls: STAT_STORE_CALLS.load(Ordering::Relaxed),
        hits: STAT_STORE_HITS.load(Ordering::Relaxed),
        offloaded_bytes: STAT_OFFLOADED_BYTES.load(Ordering::Relaxed),
        entries: 0,
        file_bytes: 0,
    };
    if let Some(Some(lock)) = GLOBAL_CAS.get()
        && let Ok(g) = lock.lock()
    {
        st.entries = g.entry_count();
        st.file_bytes = g.data_len();
    }
    st
}

// ---------------------------------------------------------------------------
// Process-local anonymous CoW dedup pool (top 256 MiB of 16 GiB CAS window)
// ---------------------------------------------------------------------------

const LOCAL_DEDUP_CHUNK: usize = 4 * 1024 * 1024; // 4 MiB map growth granularity

struct LocalDedupPool {
    base: usize,
    limit: usize,
    mapped: usize,
    cursor: usize,
    /// Maps 128-bit content hash -> list of payload offsets (verified by exact byte equality).
    index: HashMap<ContentKey, Vec<usize>>,
    calls: u64,
    hits: u64,
    unique_bytes: u64,
    saved_bytes: u64,
}

impl LocalDedupPool {
    fn new(base: usize, limit: usize) -> Self {
        Self {
            base,
            limit,
            mapped: 0,
            cursor: 0,
            index: HashMap::with_capacity(2048),
            calls: 0,
            hits: 0,
            unique_bytes: 0,
            saved_bytes: 0,
        }
    }

    fn ensure_mapped(&mut self, needed: usize) -> bool {
        if needed > self.limit {
            return false;
        }
        if needed <= self.mapped {
            return true;
        }
        let target = ((needed + LOCAL_DEDUP_CHUNK - 1) / LOCAL_DEDUP_CHUNK)
            .saturating_mul(LOCAL_DEDUP_CHUNK)
            .min(self.limit);
        let add = target - self.mapped;
        let ptr = unsafe {
            libc::mmap(
                (self.base + self.mapped) as *mut libc::c_void,
                add,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_FIXED,
                -1,
                0,
            )
        };
        if ptr == libc::MAP_FAILED || (ptr as usize) != self.base + self.mapped {
            return false;
        }
        self.mapped = target;
        true
    }

    fn store(&mut self, bytes: &[u8]) -> Option<*mut u8> {
        if bytes.is_empty() {
            return None;
        }
        self.calls += 1;
        let key = hash_bytes(bytes);
        if let Some(offsets) = self.index.get(&key) {
            for &off in offsets {
                let existing = unsafe { std::slice::from_raw_parts((self.base + off) as *const u8, bytes.len()) };
                if existing == bytes {
                    self.hits += 1;
                    self.saved_bytes += bytes.len() as u64;
                    return Some((self.base + off) as *mut u8);
                }
            }
        }
        let data_off = (self.cursor + CAS_HEADER_LEN + 15) & !15;
        let hdr_off = data_off - CAS_HEADER_LEN;
        let end_off = (data_off + bytes.len() + 15) & !15;
        if !self.ensure_mapped(end_off) {
            return None;
        }
        unsafe {
            *((self.base + hdr_off) as *mut u64) = CAS_MAGIC;
            *((self.base + hdr_off + 8) as *mut u64) = bytes.len() as u64;
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), (self.base + data_off) as *mut u8, bytes.len());
        }
        self.cursor = end_off;
        self.unique_bytes += bytes.len() as u64;
        self.index.entry(key).or_default().push(data_off);
        Some((self.base + data_off) as *mut u8)
    }
}

/// Gen-1 exported pointer to `Mutex<LocalDedupPool>` so hot-swaps reuse the exact same pool.
#[unsafe(no_mangle)]
pub static arkfix_local_dedup_state: AtomicUsize = AtomicUsize::new(0);

fn local_dedup_mutex() -> Option<&'static Mutex<LocalDedupPool>> {
    let sym = unsafe { libc::dlsym(libc::RTLD_DEFAULT, c"arkfix_local_dedup_state".as_ptr()) };
    let slot = if !sym.is_null() {
        unsafe { &*(sym as *const AtomicUsize) }
    } else {
        &arkfix_local_dedup_state
    };
    let cur = slot.load(Ordering::Acquire);
    if cur != 0 {
        return Some(unsafe { &*(cur as *const Mutex<LocalDedupPool>) });
    }
    if !init_global() {
        return None;
    }
    let base = cas_base_ptr();
    let reserve = cas_reserve_len();
    if base == 0 || reserve < CAS_RESERVE_LEN {
        return None;
    }
    let pool_base = base + CAS_FILE_LIMIT;
    let boxed = Box::into_raw(Box::new(Mutex::new(LocalDedupPool::new(pool_base, LOCAL_DEDUP_RESERVE_LEN)))) as usize;
    match slot.compare_exchange(0, boxed, Ordering::AcqRel, Ordering::Acquire) {
        Ok(_) => Some(unsafe { &*(boxed as *const Mutex<LocalDedupPool>) }),
        Err(existing) => {
            unsafe { drop(Box::from_raw(boxed as *mut Mutex<LocalDedupPool>)) };
            Some(unsafe { &*(existing as *const Mutex<LocalDedupPool>) })
        }
    }
}

/// Interns `bytes` into the process-local anonymous CoW dedup pool (inside the 16 GiB `ArkCas`
/// window, so `is_cas_ptr(ptr)` is true, `Free` is a no-op, and `Realloc` copies-on-write to jemalloc).
pub fn store_local_dedup(bytes: &[u8]) -> Option<*mut u8> {
    let lock = local_dedup_mutex()?;
    let mut g = lock.lock().ok()?;
    g.store(bytes)
}

/// Returns `(calls, hits, unique_bytes, saved_bytes)` for the process-local dedup pool.
pub fn local_dedup_stats() -> (u64, u64, u64, u64) {
    let sym = unsafe { libc::dlsym(libc::RTLD_DEFAULT, c"arkfix_local_dedup_state".as_ptr()) };
    let ptr = if !sym.is_null() {
        unsafe { (*(sym as *const AtomicUsize)).load(Ordering::Acquire) }
    } else {
        arkfix_local_dedup_state.load(Ordering::Acquire)
    };
    if ptr == 0 {
        return (0, 0, 0, 0);
    }
    let lock = unsafe { &*(ptr as *const Mutex<LocalDedupPool>) };
    if let Ok(g) = lock.lock() {
        (g.calls, g.hits, g.unique_bytes, g.saved_bytes)
    } else {
        (0, 0, 0, 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cas_deduplicates_across_stores_and_preserves_cow_isolation() {
        let dir = std::env::temp_dir().join(format!("ark-cas-test-{}-{}", std::process::id(), line!()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut s1 = CasStore::open_in(&dir).expect("open s1");
        let payload: Vec<u8> = (0..8192u32).map(|i| (i.wrapping_mul(31) ^ (i >> 3)) as u8).collect();
        let p1 = s1.store(&payload).expect("store p1");
        assert_eq!((p1 as usize) & 15, 0, "pointer must be 16-byte aligned");
        assert_eq!(unsafe { std::slice::from_raw_parts(p1, payload.len()) }, payload.as_slice());
        // Verify inline header
        let hdr_magic = unsafe { *((p1 as usize - 16) as *const u64) };
        let hdr_len = unsafe { *((p1 as usize - 8) as *const u64) };
        assert_eq!(hdr_magic, CAS_MAGIC);
        assert_eq!(hdr_len as usize, payload.len());

        // Second store in same dir deduplicates to identical file offset
        let mut s2 = CasStore::open_in(&dir).expect("open s2");
        let file_len_before = s2.data_len();
        let p2 = s2.store(&payload).expect("store p2");
        assert_eq!(s2.data_len(), file_len_before, "duplicate payload must not grow backing file");
        assert_eq!(p1 as usize - s1.base(), p2 as usize - s2.base());
        assert_eq!(unsafe { std::slice::from_raw_parts(p2, payload.len()) }, payload.as_slice());

        // MAP_PRIVATE CoW isolation: mutating p1 must not mutate p2 or backing file
        unsafe { *p1 = payload[0].wrapping_add(1) };
        assert_eq!(unsafe { *p2 }, payload[0], "CoW write in s1 must not leak to s2");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cas_store_aligned_enforces_128_byte_alignment_and_deduplicates() {
        let dir = std::env::temp_dir().join(format!("ark-cas-align-test-{}-{}", std::process::id(), line!()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut s1 = CasStore::open_in(&dir).expect("open s1");
        let small: Vec<u8> = (0..560u32).map(|i| (i * 13) as u8).collect();
        let big: Vec<u8> = (0..11200u32).map(|i| (i * 17) as u8).collect();
        let p_small = s1.store_aligned(&small, 128).expect("store small");
        let p_big = s1.store_aligned(&big, 128).expect("store big");
        assert_eq!((p_small as usize) & 127, 0, "small aligned entry must be 128B aligned");
        assert_eq!((p_big as usize) & 127, 0, "big aligned entry must be 128B aligned");
        assert_eq!(unsafe { *((p_small as usize - 16) as *const u64) }, CAS_MAGIC);
        assert_eq!(unsafe { *((p_big as usize - 8) as *const u64) } as usize, big.len());
        assert_eq!(unsafe { std::slice::from_raw_parts(p_big, big.len()) }, big.as_slice());

        // Second store reuses the exact same 128-byte aligned offset.
        let mut s2 = CasStore::open_in(&dir).expect("open s2");
        let len_before = s2.data_len();
        let p_big2 = s2.store_aligned(&big, 128).expect("store big2");
        assert_eq!(s2.data_len(), len_before);
        assert_eq!((p_big2 as usize) & 127, 0);
        assert_eq!(p_big as usize - s1.base(), p_big2 as usize - s2.base());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cas_store_batch_deduplicates_within_batch_and_across_stores() {
        let dir = std::env::temp_dir().join(format!("ark-cas-batch-test-{}-{}", std::process::id(), line!()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut s1 = CasStore::open_in(&dir).expect("open s1");
        let a: Vec<u8> = (0..5000u32).map(|i| (i * 11) as u8).collect();
        let b: Vec<u8> = (0..300u32).map(|i| (i * 7 + 3) as u8).collect();
        let c: Vec<u8> = (0..12000u32).map(|i| (i * 29) as u8).collect();
        let ptrs1 = s1.store_batch(&[&a, &b, &a, &c], 16).expect("batch 1");
        assert_eq!(ptrs1.len(), 4);
        let (p0, p1, p2, p3) = (ptrs1[0].unwrap(), ptrs1[1].unwrap(), ptrs1[2].unwrap(), ptrs1[3].unwrap());
        assert_eq!(p0, p2, "duplicate inside same batch must share identical CAS pointer");
        assert_eq!(unsafe { std::slice::from_raw_parts(p0, a.len()) }, a.as_slice());
        assert_eq!(unsafe { std::slice::from_raw_parts(p1, b.len()) }, b.as_slice());
        assert_eq!(unsafe { std::slice::from_raw_parts(p3, c.len()) }, c.as_slice());

        let len_after_1 = s1.data_len();
        let mut s2 = CasStore::open_in(&dir).expect("open s2");
        let ptrs2 = s2.store_batch(&[&a, &b, &c], 16).expect("batch 2");
        assert_eq!(s2.data_len(), len_after_1, "warm batch must not grow backing file");
        assert_eq!(ptrs2[0].unwrap() as usize - s2.base(), p0 as usize - s1.base());
        assert_eq!(ptrs2[1].unwrap() as usize - s2.base(), p1 as usize - s1.base());
        assert_eq!(ptrs2[2].unwrap() as usize - s2.base(), p3 as usize - s1.base());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn local_dedup_pool_deduplicates_aligns_and_reads_header() {
        let reserve = 16 * 1024 * 1024;
        let base = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                reserve,
                libc::PROT_NONE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
                -1,
                0,
            )
        };
        assert_ne!(base, libc::MAP_FAILED);
        let mut pool = LocalDedupPool::new(base as usize, reserve);
        let a: Vec<u8> = (0..4096u32).flat_map(|i| (i as u64 | 0x7f00_0000_0000).to_le_bytes()).collect();
        let b: Vec<u8> = (0..1024u32).flat_map(|i| ((i + 7) as u64).to_le_bytes()).collect();

        let p1 = pool.store(&a).expect("store a1");
        let p2 = pool.store(&a).expect("store a2");
        let p3 = pool.store(&b).expect("store b");
        assert_eq!(p1, p2, "identical byte slice must return identical pointer");
        assert_ne!(p1, p3, "distinct slice must return distinct pointer");
        assert_eq!((p1 as usize) & 15, 0, "must be 16-byte aligned");
        assert_eq!((p3 as usize) & 15, 0, "must be 16-byte aligned");
        assert_eq!(unsafe { *((p1 as usize - 16) as *const u64) }, CAS_MAGIC);
        assert_eq!(unsafe { *((p1 as usize - 8) as *const u64) } as usize, a.len());
        assert_eq!(unsafe { std::slice::from_raw_parts(p1, a.len()) }, a.as_slice());
        assert_eq!(unsafe { std::slice::from_raw_parts(p3, b.len()) }, b.as_slice());
        assert_eq!(pool.calls, 3);
        assert_eq!(pool.hits, 1);
        assert_eq!(pool.saved_bytes as usize, a.len());
        assert_eq!(pool.unique_bytes as usize, a.len() + b.len());
        unsafe { libc::munmap(base, reserve) };
    }
}

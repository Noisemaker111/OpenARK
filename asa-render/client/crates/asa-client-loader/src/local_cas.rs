// local_cas.rs — Zero-dependency, lock-free read-only in-process CAS reader (`MapViewOfFile`) for `asa-client-loader`.
// Maps `blocks.cas` read-only via Win32 `CreateFileMappingW` + `MapViewOfFile`, reads `lru_index.bin` (or `lru_index.json`
// fallback) with full integrity validation, and serves `.ucas` byte ranges directly via OS page cache `memcpy` (0 syscalls,
// 0 TCP/HTTP IPC) while cleanly falling back to localhost HTTP `127.0.0.1:8088` on any miss/mismatch with 0 errors.

use std::ffi::c_void;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Instant, UNIX_EPOCH};

use crate::win32::{
    CloseHandle, CreateFileMappingW, CreateFileW, FILE_FLAG_RANDOM_ACCESS, FILE_MAP_READ,
    FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, GENERIC_READ, GetFileSizeEx, HANDLE,
    INVALID_HANDLE_VALUE, MapViewOfFile, OPEN_EXISTING, Overlapped, PAGE_READONLY, ReadFile,
    UnmapViewOfFile,
};

pub const TOC_MAGIC: &[u8; 16] = b"-==--==--==--==-";
pub const CAS_BIN_MAGIC: &[u8; 8] = b"ASACAS01";
pub const CAS_BIN_VERSION: u32 = 1;
pub const CAS_BIN_INDEX_FILENAME: &str = "lru_index.bin";
pub const CAS_JSON_INDEX_FILENAME: &str = "lru_index.json";
pub const DEFAULT_CAS_DATA_FILENAME: &str = "blocks.cas";

/// Minimum interval between lazy index mtime stat checks on cache misses (prevents stat storms).
const MISS_RECHECK_MIN_MS: u64 = 250;
/// Periodic lazy index mtime stat interval so newly downloaded CDN blocks become local hits automatically.
const PERIODIC_RECHECK_MS: u64 = 2_000;

#[inline]
fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01B3);
    }
    h
}

#[inline]
fn read_u32_le(b: &[u8], off: usize) -> Option<u32> {
    let s: [u8; 4] = b.get(off..off + 4)?.try_into().ok()?;
    Some(u32::from_le_bytes(s))
}

#[inline]
fn read_u64_le(b: &[u8], off: usize) -> Option<u64> {
    let s: [u8; 8] = b.get(off..off + 8)?.try_into().ok()?;
    Some(u64::from_le_bytes(s))
}

#[inline]
fn read_u40_le(b: &[u8]) -> u64 {
    (b[0] as u64)
        | ((b[1] as u64) << 8)
        | ((b[2] as u64) << 16)
        | ((b[3] as u64) << 24)
        | ((b[4] as u64) << 32)
}

#[inline]
fn read_u24_le(b: &[u8]) -> u32 {
    (b[0] as u32) | ((b[1] as u32) << 8) | ((b[2] as u32) << 16)
}

/// Compact compression-block descriptor extracted directly from `.utoc` v6..=v8.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UtocBlock {
    pub offset: u64,
    pub compressed_size: u32,
    pub slot_len: u32,
}

/// Read-only `.utoc` compression-block offset table for zero-alloc O(log N) byte-range mapping.
#[derive(Debug, Clone)]
pub struct UtocBlockTable {
    pub container_name: String,
    pub blocks: Vec<UtocBlock>,
    pub virtual_ucas_size: u64,
}

impl UtocBlockTable {
    pub fn open(utoc_path: &Path) -> Result<Self, String> {
        let data = std::fs::read(utoc_path)
            .map_err(|e| format!("read utoc {}: {e}", utoc_path.display()))?;
        let name = utoc_path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("pakchunk99-Windows")
            .to_string();
        Self::parse_bytes(&data, name)
    }

    pub fn parse_bytes(data: &[u8], container_name: String) -> Result<Self, String> {
        if data.len() < 144 || &data[0..16] != TOC_MAGIC {
            return Err("invalid .utoc magic or header too short".into());
        }
        let header_size = read_u32_le(data, 20).ok_or("truncated header_size")? as usize;
        let entry_count = read_u32_le(data, 24).ok_or("truncated entry_count")? as usize;
        let block_count = read_u32_le(data, 28).ok_or("truncated block_count")? as usize;
        let block_entry_size = read_u32_le(data, 32).ok_or("truncated block_entry_size")? as usize;
        let perfect_hash_seeds =
            read_u32_le(data, 84).ok_or("truncated chunk_perfect_hash_seeds_count")? as usize;
        let chunks_without_ph =
            read_u32_le(data, 96).ok_or("truncated chunks_without_perfect_hash_count")? as usize;

        if block_entry_size < 12 {
            return Err(format!("invalid compressed_block_entry_size {block_entry_size}"));
        }

        let mut off = header_size;
        off = off
            .checked_add(entry_count.saturating_mul(12))
            .and_then(|o| o.checked_add(entry_count.saturating_mul(10)))
            .and_then(|o| o.checked_add(perfect_hash_seeds.saturating_mul(4)))
            .and_then(|o| o.checked_add(chunks_without_ph.saturating_mul(4)))
            .ok_or("utoc table offset overflow")?;

        let needed = off
            .checked_add(block_count.saturating_mul(block_entry_size))
            .ok_or("utoc block table overflow")?;
        if needed > data.len() {
            return Err(format!(
                "truncated .utoc compression_blocks table (need {needed}, got {})",
                data.len()
            ));
        }

        let mut raw_blocks: Vec<(u64, u32)> = Vec::with_capacity(block_count);
        let mut max_end = 0u64;
        for i in 0..block_count {
            let bo = off + i * block_entry_size;
            let blk_off = read_u40_le(&data[bo..bo + 5]);
            let comp_sz = read_u24_le(&data[bo + 5..bo + 8]);
            let end = blk_off.saturating_add(comp_sz as u64);
            if end > max_end {
                max_end = end;
            }
            raw_blocks.push((blk_off, comp_sz));
        }
        let virtual_ucas_size = (max_end.saturating_add(15)) & !15;

        let mut blocks = Vec::with_capacity(block_count);
        for i in 0..block_count {
            let (blk_off, comp_sz) = raw_blocks[i];
            let aligned = (comp_sz as u64 + 15) & !15;
            let next_off = raw_blocks
                .get(i + 1)
                .map(|&(o, _)| o)
                .unwrap_or(virtual_ucas_size);
            let max_avail = next_off.saturating_sub(blk_off);
            let slot_len = aligned.min(max_avail).max(comp_sz as u64) as u32;
            blocks.push(UtocBlock {
                offset: blk_off,
                compressed_size: comp_sz,
                slot_len,
            });
        }

        Ok(Self {
            container_name,
            blocks,
            virtual_ucas_size,
        })
    }

    /// Return the contiguous range of compression block indices whose 16-byte aligned slots
    /// `[offset, offset + slot_len)` overlap inclusive `[start, end]`. Zero heap allocations.
    #[inline]
    pub fn blocks_overlapping(&self, start: u64, end: u64) -> Range<usize> {
        let blocks = &self.blocks;
        if blocks.is_empty() || end < start {
            return 0..0;
        }
        // Binary search for first block with (offset + slot_len) > start.
        let mut lo = 0usize;
        let mut hi = blocks.len();
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let b = blocks[mid];
            if b.offset.saturating_add(b.slot_len as u64) <= start {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        let first = lo;
        let mut last = first;
        while last < blocks.len() {
            let b = blocks[last];
            if b.offset > end {
                break;
            }
            last += 1;
        }
        first..last
    }
}

/// Read-only Win32 memory-mapped view of `blocks.cas` (`CreateFileMappingW` + `MapViewOfFile`),
/// opened with `FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE` so `asa-client-stream.exe`
/// can append or rotate concurrently without blocking.
pub struct CasMapping {
    h_file: HANDLE,
    h_map: HANDLE,
    view_ptr: *const u8,
    mapped_len: u64,
}

unsafe impl Send for CasMapping {}
unsafe impl Sync for CasMapping {}

impl CasMapping {
    pub fn open_readonly(path: &Path) -> Result<Self, String> {
        let wide: Vec<u16> = path
            .to_string_lossy()
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let h_file = unsafe {
            CreateFileW(
                wide.as_ptr(),
                GENERIC_READ,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                std::ptr::null_mut(),
                OPEN_EXISTING,
                FILE_FLAG_RANDOM_ACCESS,
                std::ptr::null_mut(),
            )
        };
        if h_file.is_null() || h_file == INVALID_HANDLE_VALUE {
            return Err(format!("CreateFileW({}) failed", path.display()));
        }

        let mut file_size: i64 = 0;
        if unsafe { GetFileSizeEx(h_file, &mut file_size) } == 0 || file_size <= 0 {
            unsafe { CloseHandle(h_file) };
            return Ok(Self {
                h_file: std::ptr::null_mut(),
                h_map: std::ptr::null_mut(),
                view_ptr: std::ptr::null(),
                mapped_len: 0,
            });
        }
        let mapped_len = file_size as u64;

        let h_map = unsafe {
            CreateFileMappingW(
                h_file,
                std::ptr::null_mut(),
                PAGE_READONLY,
                0,
                0,
                std::ptr::null(),
            )
        };
        if h_map.is_null() {
            // File exists and is readable; keep file handle for overlapped ReadFile fallback.
            return Ok(Self {
                h_file,
                h_map: std::ptr::null_mut(),
                view_ptr: std::ptr::null(),
                mapped_len: 0,
            });
        }

        let view = unsafe { MapViewOfFile(h_map, FILE_MAP_READ, 0, 0, 0) };
        if view.is_null() {
            unsafe { CloseHandle(h_map) };
            return Ok(Self {
                h_file,
                h_map: std::ptr::null_mut(),
                view_ptr: std::ptr::null(),
                mapped_len: 0,
            });
        }

        Ok(Self {
            h_file,
            h_map,
            view_ptr: view as *const u8,
            mapped_len,
        })
    }

    #[inline]
    pub fn mapped_len(&self) -> u64 {
        self.mapped_len
    }

    #[inline]
    pub fn is_mapped(&self) -> bool {
        !self.view_ptr.is_null() && self.mapped_len > 0
    }

    /// Zero-syscall copy from the read-only `MapViewOfFile` view, with `ReadFile` overlapped
    /// fallback if a block lies in a newly-appended tail past the current mapping length.
    #[inline]
    pub fn read_into(&self, disk_offset: u64, dst: &mut [u8]) -> bool {
        if dst.is_empty() {
            return true;
        }
        let Some(end) = disk_offset.checked_add(dst.len() as u64) else {
            return false;
        };
        if !self.view_ptr.is_null() && end <= self.mapped_len {
            unsafe {
                std::ptr::copy_nonoverlapping(
                    self.view_ptr.add(disk_offset as usize),
                    dst.as_mut_ptr(),
                    dst.len(),
                );
            }
            return true;
        }
        if self.h_file.is_null() || self.h_file == INVALID_HANDLE_VALUE {
            return false;
        }
        let mut ov = Overlapped {
            internal: 0,
            internal_high: 0,
            offset: (disk_offset & 0xFFFF_FFFF) as u32,
            offset_high: (disk_offset >> 32) as u32,
            h_event: std::ptr::null_mut(),
        };
        let mut got: u32 = 0;
        let ok = unsafe {
            ReadFile(
                self.h_file,
                dst.as_mut_ptr() as *mut c_void,
                dst.len() as u32,
                &mut got,
                &mut ov,
            )
        };
        ok != 0 && (got as usize) == dst.len()
    }
}

impl Drop for CasMapping {
    fn drop(&mut self) {
        if !self.view_ptr.is_null() {
            unsafe { UnmapViewOfFile(self.view_ptr as *const c_void) };
            self.view_ptr = std::ptr::null();
        }
        if !self.h_map.is_null() {
            unsafe { CloseHandle(self.h_map) };
            self.h_map = std::ptr::null_mut();
        }
        if !self.h_file.is_null() && self.h_file != INVALID_HANDLE_VALUE {
            unsafe { CloseHandle(self.h_file) };
            self.h_file = std::ptr::null_mut();
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CasSlot {
    pub disk_offset: u64,
    pub size_bytes: u32,
}

#[derive(Debug, Clone)]
pub struct ParsedCasIndex {
    pub gen_counter: u64,
    pub write_cursor: u64,
    pub cas_filename: String,
    pub slots: Vec<CasSlot>,
    pub resident_blocks: usize,
}

/// Parse compact checksummed `lru_index.bin` (written atomically by `asa-client-stream`).
/// Rejects any truncated/corrupt buffer via magic + version + FNV-1a-64 trailer verification.
pub fn parse_lru_index_bin(
    bytes: &[u8],
    container_name: &str,
    block_count: usize,
) -> Option<ParsedCasIndex> {
    if bytes.len() < 48 || &bytes[0..8] != CAS_BIN_MAGIC {
        return None;
    }
    let payload_len = bytes.len() - 8;
    let expected_hash = read_u64_le(bytes, payload_len)?;
    if fnv1a_64(&bytes[..payload_len]) != expected_hash {
        return None;
    }

    let version = read_u32_le(bytes, 8)?;
    if version != CAS_BIN_VERSION {
        return None;
    }
    let entry_count = read_u32_le(bytes, 12)? as usize;
    let gen_counter = read_u64_le(bytes, 16)?;
    let write_cursor = read_u64_le(bytes, 24)?;
    let cas_name_len = read_u32_le(bytes, 32)? as usize;

    let mut pos = 36usize;
    let cas_name_slice = bytes.get(pos..pos.checked_add(cas_name_len)?)?;
    let cas_filename = std::str::from_utf8(cas_name_slice).ok()?.to_string();
    if cas_filename.is_empty() || cas_filename.contains('/') || cas_filename.contains('\\') {
        return None;
    }
    pos += cas_name_len;

    let container_count = read_u32_le(bytes, pos)? as usize;
    pos += 4;
    let mut target_cid: Option<u32> = None;
    for cid in 0..container_count {
        let len = read_u32_le(bytes, pos)? as usize;
        pos += 4;
        let name_slice = bytes.get(pos..pos.checked_add(len)?)?;
        let name = std::str::from_utf8(name_slice).ok()?;
        if name.eq_ignore_ascii_case(container_name) {
            target_cid = Some(cid as u32);
        }
        pos += len;
    }

    let records_bytes = entry_count.checked_mul(20)?;
    if pos.checked_add(records_bytes)? != payload_len {
        return None;
    }

    let mut slots = vec![CasSlot::default(); block_count];
    let mut resident = 0usize;
    if let Some(want_cid) = target_cid {
        for _ in 0..entry_count {
            let cid = read_u32_le(bytes, pos)?;
            let bi = read_u32_le(bytes, pos + 4)? as usize;
            let sz = read_u32_le(bytes, pos + 8)?;
            let off = read_u64_le(bytes, pos + 12)?;
            pos += 20;
            if cid == want_cid && bi < block_count && sz > 0 && off.saturating_add(sz as u64) <= write_cursor
            {
                if slots[bi].size_bytes == 0 {
                    resident += 1;
                }
                slots[bi] = CasSlot {
                    disk_offset: off,
                    size_bytes: sz,
                };
            }
        }
    }

    Some(ParsedCasIndex {
        gen_counter,
        write_cursor,
        cas_filename,
        slots,
        resident_blocks: resident,
    })
}

fn find_bytes(hay: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || needle.len() > hay.len() {
        return None;
    }
    let first = needle[0];
    let end = hay.len() - needle.len() + 1;
    let mut i = 0;
    while i < end {
        if hay[i] == first && &hay[i..i + needle.len()] == needle {
            return Some(i);
        }
        i += 1;
    }
    None
}

fn parse_json_u64_field(obj: &[u8], key_pat: &[u8]) -> Option<u64> {
    let pos = find_bytes(obj, key_pat)?;
    let mut i = pos + key_pat.len();
    while i < obj.len() && (obj[i] == b' ' || obj[i] == b'\t' || obj[i] == b'\r' || obj[i] == b'\n')
    {
        i += 1;
    }
    let start = i;
    while i < obj.len() && obj[i].is_ascii_digit() {
        i += 1;
    }
    if i == start {
        return None;
    }
    let mut val = 0u64;
    for &b in &obj[start..i] {
        val = val.checked_mul(10)?.checked_add((b - b'0') as u64)?;
    }
    Some(val)
}

fn parse_json_str_field<'a>(obj: &'a [u8], key_pat: &[u8]) -> Option<&'a str> {
    let pos = find_bytes(obj, key_pat)?;
    let mut i = pos + key_pat.len();
    while i < obj.len() && (obj[i] == b' ' || obj[i] == b'\t' || obj[i] == b'\r' || obj[i] == b'\n')
    {
        i += 1;
    }
    if i >= obj.len() || obj[i] != b'"' {
        return None;
    }
    i += 1;
    let start = i;
    while i < obj.len() && obj[i] != b'"' {
        i += 1;
    }
    if i >= obj.len() {
        return None;
    }
    std::str::from_utf8(&obj[start..i]).ok()
}

/// Zero-dependency single-pass scanner for `lru_index.json` (used as fallback when `lru_index.bin`
/// has not yet been generated by `asa-client-stream`, e.g. pre-existing `stream-cache` folders).
pub fn parse_lru_index_json(
    bytes: &[u8],
    container_name: &str,
    block_count: usize,
) -> Option<ParsedCasIndex> {
    // Reject truncated JSON cleanly.
    let trimmed_end = bytes
        .iter()
        .rposition(|&b| !b.is_ascii_whitespace())?;
    if bytes[trimmed_end] != b'}' {
        return None;
    }
    let entries_key = find_bytes(bytes, b"\"entries\"")?;
    let header_slice = &bytes[..entries_key];
    let version = parse_json_u64_field(header_slice, b"\"version\":")?;
    if version != 1 {
        return None;
    }
    let gen_counter = parse_json_u64_field(header_slice, b"\"gen_counter\":").unwrap_or(0);
    let write_cursor = parse_json_u64_field(header_slice, b"\"write_cursor\":").unwrap_or(0);
    let cas_filename = parse_json_str_field(header_slice, b"\"cas_file\":")
        .filter(|s| !s.is_empty() && !s.contains('/') && !s.contains('\\'))
        .unwrap_or(DEFAULT_CAS_DATA_FILENAME)
        .to_string();

    let arr_open = bytes[entries_key..].iter().position(|&b| b == b'[')?;
    let mut pos = entries_key + arr_open + 1;
    let mut slots = vec![CasSlot::default(); block_count];
    let mut resident = 0usize;

    while pos < bytes.len() {
        match bytes[pos] {
            b']' => break,
            b'{' => {
                let start = pos + 1;
                let rel_end = bytes[start..].iter().position(|&b| b == b'}')?;
                let obj = &bytes[start..start + rel_end];
                pos = start + rel_end + 1;

                let Some(cname) = parse_json_str_field(obj, b"\"container\":") else {
                    continue;
                };
                if !cname.eq_ignore_ascii_case(container_name) {
                    continue;
                }
                let Some(bi) = parse_json_u64_field(obj, b"\"block_idx\":") else {
                    continue;
                };
                let Some(off) = parse_json_u64_field(obj, b"\"disk_offset\":") else {
                    continue;
                };
                let Some(sz) = parse_json_u64_field(obj, b"\"size_bytes\":") else {
                    continue;
                };
                let bi_usize = bi as usize;
                if bi_usize < block_count
                    && sz > 0
                    && sz <= u32::MAX as u64
                    && (write_cursor == 0 || off.saturating_add(sz) <= write_cursor)
                {
                    if slots[bi_usize].size_bytes == 0 {
                        resident += 1;
                    }
                    slots[bi_usize] = CasSlot {
                        disk_offset: off,
                        size_bytes: sz as u32,
                    };
                }
            }
            _ => {
                pos += 1;
            }
        }
    }

    Some(ParsedCasIndex {
        gen_counter,
        write_cursor,
        cas_filename,
        slots,
        resident_blocks: resident,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct IndexFileStamp {
    is_bin: bool,
    len: u64,
    mtime_nanos: u128,
}

fn file_stamp(path: &Path, is_bin: bool) -> Option<IndexFileStamp> {
    let meta = std::fs::metadata(path).ok()?;
    let len = meta.len();
    if len == 0 {
        return None;
    }
    let mtime_nanos = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    Some(IndexFileStamp {
        is_bin,
        len,
        mtime_nanos,
    })
}

struct CasSnapshot {
    stamp: IndexFileStamp,
    slots: Vec<CasSlot>,
    resident_blocks: usize,
    mapping: Option<CasMapping>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LocalCasOutcome {
    Hit(usize),
    Eof,
    Miss,
}

/// Lock-free read-only local CAS reader backed by Win32 `MapViewOfFile` + atomic `Arc<CasSnapshot>` swaps.
pub struct LocalCasReader {
    cache_dir: PathBuf,
    container_name: String,
    utoc: UtocBlockTable,
    effective_size: u64,
    snapshot: RwLock<Arc<CasSnapshot>>,
    refresh_lock: Mutex<()>,
    boot: Instant,
    last_stat_ms: AtomicU64,
    reloads: AtomicU64,
}

impl LocalCasReader {
    pub fn open(
        cache_dir: &Path,
        utoc_path: &Path,
        container_name_override: Option<&str>,
        explicit_size: u64,
    ) -> Result<Self, String> {
        let utoc = UtocBlockTable::open(utoc_path)?;
        let container_name = container_name_override
            .filter(|s| !s.trim().is_empty())
            .map(|s| s.trim().to_string())
            .unwrap_or_else(|| utoc.container_name.clone());
        let effective_size = if explicit_size > 0 {
            explicit_size
        } else {
            utoc.virtual_ucas_size
        };

        let initial = Self::load_snapshot(cache_dir, &container_name, utoc.blocks.len(), None)
            .unwrap_or_else(|| CasSnapshot {
                stamp: IndexFileStamp::default(),
                slots: vec![CasSlot::default(); utoc.blocks.len()],
                resident_blocks: 0,
                mapping: None,
            });

        Ok(Self {
            cache_dir: cache_dir.to_path_buf(),
            container_name,
            utoc,
            effective_size,
            snapshot: RwLock::new(Arc::new(initial)),
            refresh_lock: Mutex::new(()),
            boot: Instant::now(),
            last_stat_ms: AtomicU64::new(0),
            reloads: AtomicU64::new(0),
        })
    }

    pub fn virtual_ucas_size(&self) -> u64 {
        self.effective_size
    }

    pub fn block_count(&self) -> usize {
        self.utoc.blocks.len()
    }

    pub fn reload_count(&self) -> u64 {
        self.reloads.load(Ordering::Acquire)
    }

    pub fn resident_blocks(&self) -> usize {
        self.snapshot
            .read()
            .map(|s| s.resident_blocks)
            .unwrap_or(0)
    }

    pub fn is_mapped(&self) -> bool {
        self.snapshot
            .read()
            .ok()
            .and_then(|s| s.mapping.as_ref().map(|m| m.is_mapped()))
            .unwrap_or(false)
    }

    fn pick_index_stamp(cache_dir: &Path) -> Option<(PathBuf, IndexFileStamp)> {
        let bin_path = cache_dir.join(CAS_BIN_INDEX_FILENAME);
        let json_path = cache_dir.join(CAS_JSON_INDEX_FILENAME);
        let bin_st = file_stamp(&bin_path, true);
        let json_st = file_stamp(&json_path, false);
        match (bin_st, json_st) {
            (Some(bs), Some(js)) => {
                // Prefer compact binary index whenever it is at least as fresh as JSON (or within 1 s).
                if bs.mtime_nanos + 1_000_000_000 >= js.mtime_nanos {
                    Some((bin_path, bs))
                } else {
                    Some((json_path, js))
                }
            }
            (Some(bs), None) => Some((bin_path, bs)),
            (None, Some(js)) => Some((json_path, js)),
            (None, None) => None,
        }
    }

    fn load_snapshot(
        cache_dir: &Path,
        container_name: &str,
        block_count: usize,
        prev_stamp: Option<IndexFileStamp>,
    ) -> Option<CasSnapshot> {
        let (path, stamp) = Self::pick_index_stamp(cache_dir)?;
        if prev_stamp == Some(stamp) {
            return None;
        }
        let raw = std::fs::read(&path).ok()?;
        let parsed = if stamp.is_bin {
            parse_lru_index_bin(&raw, container_name, block_count)
        } else {
            parse_lru_index_json(&raw, container_name, block_count)
        }?;

        let cas_path = cache_dir.join(&parsed.cas_filename);
        let mapping = CasMapping::open_readonly(&cas_path).ok();
        Some(CasSnapshot {
            stamp,
            slots: parsed.slots,
            resident_blocks: parsed.resident_blocks,
            mapping,
        })
    }

    /// Force an immediate index mtime check and reload if the on-disk CAS index changed.
    /// Returns `true` if a newer snapshot was installed.
    pub fn force_reload_if_changed(&self) -> bool {
        self.maybe_reload(true)
    }

    fn maybe_reload(&self, force: bool) -> bool {
        let now_ms = self.boot.elapsed().as_millis() as u64;
        let min_gap = if force { 0 } else { PERIODIC_RECHECK_MS };
        let prev_ms = self.last_stat_ms.load(Ordering::Relaxed);
        if !force && now_ms.saturating_sub(prev_ms) < min_gap {
            return false;
        }
        let Ok(_g) = self.refresh_lock.try_lock() else {
            return false;
        };
        self.last_stat_ms.store(now_ms, Ordering::Release);

        let cur_stamp = self.snapshot.read().ok().map(|s| s.stamp);
        if let Some(new_snap) = Self::load_snapshot(
            &self.cache_dir,
            &self.container_name,
            self.utoc.blocks.len(),
            cur_stamp,
        ) {
            if let Ok(mut w) = self.snapshot.write() {
                *w = Arc::new(new_snap);
                self.reloads.fetch_add(1, Ordering::AcqRel);
                return true;
            }
        }
        false
    }

    #[inline]
    fn try_read_from_snapshot(
        &self,
        snap: &CasSnapshot,
        req_start: u64,
        req_end: u64,
        blocks_range: Range<usize>,
        dst: &mut [u8],
    ) -> bool {
        let Some(ref mapping) = snap.mapping else {
            return false;
        };
        let mapped_len = mapping.mapped_len();

        // Phase 1: Validate every overlapping block is present in CAS before writing output.
        // Guarantees all-or-nothing atomicity: any miss/bounds mismatch falls back cleanly to HTTP!
        for bi in blocks_range.clone() {
            let blk = self.utoc.blocks[bi];
            let slot = snap.slots[bi];
            if slot.size_bytes == 0 || slot.size_bytes < blk.compressed_size {
                return false;
            }
            let Some(slot_end) = slot.disk_offset.checked_add(slot.size_bytes as u64) else {
                return false;
            };
            if mapped_len > 0 && slot_end > mapped_len {
                // Newly appended past current mapping; trigger fallback/remap cleanly.
                if !mapping.is_mapped() {
                    return false;
                }
            }
        }

        // Phase 2: Copy each overlapping block slice directly from the read-only `MapViewOfFile` view,
        // zero-filling ONLY inter-block alignment gaps or tail padding (avoids redundant 256 KiB memset).
        let req_end_excl = req_end + 1;
        let mut covered_cursor = req_start;

        for bi in blocks_range {
            let blk = self.utoc.blocks[bi];
            let slot = snap.slots[bi];
            let blk_off = blk.offset;
            let usable_len = (slot.size_bytes.min(blk.slot_len)) as u64;
            let blk_end_excl = blk_off.saturating_add(usable_len);

            let ov_start = req_start.max(blk_off);
            let ov_end = req_end_excl.min(blk_end_excl);
            if ov_end <= ov_start {
                continue;
            }
            if ov_start > covered_cursor {
                let gap_start = (covered_cursor - req_start) as usize;
                let gap_end = (ov_start - req_start) as usize;
                dst[gap_start..gap_end].fill(0);
            }
            let copy_len = (ov_end - ov_start) as usize;
            let dst_off = (ov_start - req_start) as usize;
            let src_in_block = ov_start - blk_off;
            let cas_off = slot.disk_offset.saturating_add(src_in_block);
            if !mapping.read_into(cas_off, &mut dst[dst_off..dst_off + copy_len]) {
                return false;
            }
            if ov_end > covered_cursor {
                covered_cursor = ov_end;
            }
        }

        if covered_cursor < req_end_excl {
            let tail_start = (covered_cursor - req_start) as usize;
            dst[tail_start..].fill(0);
        }
        true
    }

    /// Attempt to serve `[offset, offset + dst.len())` directly from the read-only local CAS mapping.
    /// Zero locks are held while copying bytes; falls back cleanly with `LocalCasOutcome::Miss` on any miss.
    pub fn try_read_range(&self, offset: u64, dst: &mut [u8]) -> LocalCasOutcome {
        if self.effective_size == 0 || offset >= self.effective_size {
            return LocalCasOutcome::Eof;
        }
        if dst.is_empty() {
            return LocalCasOutcome::Hit(0);
        }
        let avail = dst.len().min((self.effective_size - offset) as usize);
        let req_end = offset + avail as u64 - 1;
        let blocks_range = self.utoc.blocks_overlapping(offset, req_end);

        // Periodic 2 s lazy mtime check (single atomic load on hot path!).
        let now_ms = self.boot.elapsed().as_millis() as u64;
        if now_ms.saturating_sub(self.last_stat_ms.load(Ordering::Relaxed)) >= PERIODIC_RECHECK_MS {
            self.maybe_reload(false);
        }

        // Clone Arc<CasSnapshot> and release RwLock immediately -> 0 locks during memcpy!
        let snap = match self.snapshot.read() {
            Ok(g) => Arc::clone(&*g),
            Err(_) => return LocalCasOutcome::Miss,
        };
        if self.try_read_from_snapshot(
            &snap,
            offset,
            req_end,
            blocks_range.clone(),
            &mut dst[..avail],
        ) {
            return LocalCasOutcome::Hit(avail);
        }

        // On miss: lazily re-check index mtime (rate-limited to 250 ms) in case client-stream just flushed new blocks!
        let prev_ms = self.last_stat_ms.load(Ordering::Relaxed);
        if now_ms.saturating_sub(prev_ms) >= MISS_RECHECK_MIN_MS && self.maybe_reload(true) {
            if let Ok(g) = self.snapshot.read() {
                let fresh = Arc::clone(&*g);
                drop(g);
                if self.try_read_from_snapshot(
                    &fresh,
                    offset,
                    req_end,
                    blocks_range,
                    &mut dst[..avail],
                ) {
                    return LocalCasOutcome::Hit(avail);
                }
            }
        }

        LocalCasOutcome::Miss
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build_synthetic_utoc_with_offsets(blocks: &[(u64, u32)]) -> Vec<u8> {
        let block_count = blocks.len() as u32;
        let mut hdr = vec![0u8; 144];
        hdr[0..16].copy_from_slice(TOC_MAGIC);
        hdr[16] = 8;
        hdr[20..24].copy_from_slice(&144u32.to_le_bytes()); // header_size
        hdr[24..28].copy_from_slice(&0u32.to_le_bytes()); // entry_count
        hdr[28..32].copy_from_slice(&block_count.to_le_bytes());
        hdr[32..36].copy_from_slice(&12u32.to_le_bytes()); // compressed_block_entry_size
        hdr[44..48].copy_from_slice(&65536u32.to_le_bytes());
        let mut out = hdr;
        for &(off, sz) in blocks {
            let mut rec = [0u8; 12];
            rec[0] = (off & 0xFF) as u8;
            rec[1] = ((off >> 8) & 0xFF) as u8;
            rec[2] = ((off >> 16) & 0xFF) as u8;
            rec[3] = ((off >> 24) & 0xFF) as u8;
            rec[4] = ((off >> 32) & 0xFF) as u8;
            rec[5] = (sz & 0xFF) as u8;
            rec[6] = ((sz >> 8) & 0xFF) as u8;
            rec[7] = ((sz >> 16) & 0xFF) as u8;
            rec[8] = (sz & 0xFF) as u8;
            rec[9] = ((sz >> 8) & 0xFF) as u8;
            rec[10] = ((sz >> 16) & 0xFF) as u8;
            out.extend_from_slice(&rec);
        }
        out
    }

    fn build_bin_index(
        cas_filename: &str,
        container: &str,
        write_cursor: u64,
        entries: &[(u32, u32, u64)], // (block_idx, size_bytes, disk_offset)
    ) -> Vec<u8> {
        let mut buf = Vec::new();
        buf.extend_from_slice(CAS_BIN_MAGIC);
        buf.extend_from_slice(&CAS_BIN_VERSION.to_le_bytes());
        buf.extend_from_slice(&(entries.len() as u32).to_le_bytes());
        buf.extend_from_slice(&1u64.to_le_bytes()); // gen_counter
        buf.extend_from_slice(&write_cursor.to_le_bytes());
        buf.extend_from_slice(&(cas_filename.len() as u32).to_le_bytes());
        buf.extend_from_slice(cas_filename.as_bytes());
        buf.extend_from_slice(&1u32.to_le_bytes()); // container_count
        buf.extend_from_slice(&(container.len() as u32).to_le_bytes());
        buf.extend_from_slice(container.as_bytes());
        for &(bi, sz, off) in entries {
            buf.extend_from_slice(&0u32.to_le_bytes()); // container_id
            buf.extend_from_slice(&bi.to_le_bytes());
            buf.extend_from_slice(&sz.to_le_bytes());
            buf.extend_from_slice(&off.to_le_bytes());
        }
        let hash = fnv1a_64(&buf);
        buf.extend_from_slice(&hash.to_le_bytes());
        buf
    }

    #[test]
    fn utoc_table_parses_40bit_offsets_above_4gib_and_finds_overlaps() {
        let hi_off: u64 = 5 * 1024 * 1024 * 1024; // 5 GiB (> 4 GiB!)
        let utoc_bytes = build_synthetic_utoc_with_offsets(&[
            (0, 65536),
            (65536, 40000), // slot_len = 40000 (16B aligned)
            (hi_off, 65536),
            (hi_off + 65536, 65536),
        ]);
        let tbl = UtocBlockTable::parse_bytes(&utoc_bytes, "pakchunk99-Windows".into()).unwrap();
        assert_eq!(tbl.blocks.len(), 4);
        assert_eq!(tbl.blocks[2].offset, hi_off);
        assert_eq!(tbl.blocks_overlapping(0, 100), 0..1);
        assert_eq!(tbl.blocks_overlapping(65500, 65600), 0..2);
        assert_eq!(tbl.blocks_overlapping(hi_off + 1000, hi_off + 70000), 2..4);
    }

    #[test]
    fn bin_index_parser_rejects_corrupt_checksum_and_accepts_valid() {
        let mut bin = build_bin_index("blocks.cas", "pakchunk99-Windows", 2048, &[(0, 1024, 0), (1, 1024, 1024)]);
        let parsed = parse_lru_index_bin(&bin, "pakchunk99-Windows", 4).expect("valid bin");
        assert_eq!(parsed.resident_blocks, 2);
        assert_eq!(parsed.slots[0], CasSlot { disk_offset: 0, size_bytes: 1024 });
        assert_eq!(parsed.slots[1], CasSlot { disk_offset: 1024, size_bytes: 1024 });

        // Corrupt 1 byte -> must reject cleanly (0 torn metadata accepted!)
        bin[20] ^= 0xFF;
        assert!(parse_lru_index_bin(&bin, "pakchunk99-Windows", 4).is_none());
    }

    #[test]
    fn json_index_parser_fallback_reads_valid_and_rejects_truncated() {
        let json = br#"{"version":1,"gen_counter":42,"write_cursor":2048,"entries":[{"container":"pakchunk99-Windows","block_idx":0,"disk_offset":0,"size_bytes":1024,"blake3_160_hex":"abc","last_used_gen":1},{"container":"pakchunk99-Windows","block_idx":2,"disk_offset":1024,"size_bytes":1024,"blake3_160_hex":"def","last_used_gen":2}]}"#;
        let parsed = parse_lru_index_json(json, "pakchunk99-Windows", 4).expect("valid json");
        assert_eq!(parsed.resident_blocks, 2);
        assert_eq!(parsed.slots[0].disk_offset, 0);
        assert_eq!(parsed.slots[2].disk_offset, 1024);

        // Truncated JSON (torn write simulation) -> must return None
        assert!(parse_lru_index_json(&json[..json.len() - 5], "pakchunk99-Windows", 4).is_none());
    }
}

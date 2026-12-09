// index.rs — Persistent zero-copy mmap binary index (.asaindex) for ArkAscendedServer.exe & ArkAscended.exe:
// .pdata functions, ASCII+UTF-16LE string table, inverted string<->fn xrefs, direct CALL/JMP CSR call graph, and UE5 CVars.

use std::collections::BTreeSet;
use std::env;
use std::io::Write;
use std::mem::{align_of, size_of};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::Instant;

use crate::mmap::{read_pe_quick_meta, write_atomic_file, BackingBytes, MmapFile, PeQuickMeta};
use crate::pe::{Pe64, RuntimeFn};

pub const DEFAULT_SERVER_EXE: &str =
    r"C:\Users\Jk101\asa-server\server\ShooterGame\Binaries\Win64\ArkAscendedServer.exe";
pub const DEFAULT_CLIENT_EXE: &str =
    r"C:\Program Files (x86)\Steam\steamapps\common\ARK Survival Ascended\ShooterGame\Binaries\Win64\ArkAscended.exe";

pub const INDEX_MAGIC: [u8; 8] = *b"ASAIDX01";
pub const INDEX_VERSION: u32 = 1;

pub const STR_FLAG_WIDE: u16 = 1;

/// Resolve `server` / `client` aliases (or env overrides `ASA_SERVER_EXE` / `ASA_CLIENT_EXE`) or pass through explicit path.
pub fn resolve_target(arg: &str) -> PathBuf {
    if arg.eq_ignore_ascii_case("server") {
        if let Ok(v) = env::var("ASA_SERVER_EXE") {
            if !v.trim().is_empty() {
                return PathBuf::from(v);
            }
        }
        PathBuf::from(DEFAULT_SERVER_EXE)
    } else if arg.eq_ignore_ascii_case("client") {
        if let Ok(v) = env::var("ASA_CLIENT_EXE") {
            if !v.trim().is_empty() {
                return PathBuf::from(v);
            }
        }
        PathBuf::from(DEFAULT_CLIENT_EXE)
    } else {
        PathBuf::from(arg)
    }
}

/// Locate `target/asatool-index/` reliably regardless of working directory.
pub fn resolve_index_dir() -> PathBuf {
    if let Ok(v) = env::var("ASATOOL_INDEX_DIR") {
        if !v.trim().is_empty() {
            return PathBuf::from(v);
        }
    }
    let cwd_target = PathBuf::from("target");
    if cwd_target.is_dir() {
        return cwd_target.join("asatool-index");
    }
    if let Ok(exe) = env::current_exe() {
        let mut cur = exe.parent();
        while let Some(dir) = cur {
            if dir.file_name().and_then(|n| n.to_str()) == Some("target") {
                return dir.join("asatool-index");
            }
            cur = dir.parent();
        }
    }
    PathBuf::from("target").join("asatool-index")
}

pub fn index_path_for(exe_path: &Path, timestamp: u32) -> PathBuf {
    let stem = exe_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("binary");
    let clean: String = stem
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    resolve_index_dir().join(format!("{clean}-{timestamp:08x}.asaindex"))
}

#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IndexHeader {
    pub magic: [u8; 8],
    pub version: u32,
    pub timestamp: u32,
    pub size_of_image: u32,
    pub entry_point_rva: u32,
    pub image_base: u64,
    pub exe_file_size: u64,
    pub num_fns: u32,
    pub num_strings: u32,
    pub str_blob_len: u32,
    pub num_str_to_fn_edges: u32,
    pub num_fn_to_str_edges: u32,
    pub num_call_edges: u32,
    pub num_caller_edges: u32,
    pub num_cvars: u32,
    pub num_cvar_fns: u32,
    pub num_cvar_globals: u32,
    pub fns_off: u64,
    pub strings_off: u64,
    pub str_blob_off: u64,
    pub str_to_fn_off: u64,
    pub str_to_fn_edges_off: u64,
    pub fn_to_str_off: u64,
    pub fn_to_str_edges_off: u64,
    pub calls_off: u64,
    pub calls_edges_off: u64,
    pub callers_off: u64,
    pub callers_edges_off: u64,
    pub cvars_off: u64,
    pub cvar_fns_off: u64,
    pub cvar_globals_off: u64,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FnEntry {
    pub begin_rva: u32,
    pub end_rva: u32,
}

impl FnEntry {
    #[inline]
    pub fn size(&self) -> u32 {
        self.end_rva.saturating_sub(self.begin_rva)
    }
}

#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StrEntry {
    pub rva: u32,
    pub blob_off: u32,
    pub len: u16,
    pub flags: u16,
}

impl StrEntry {
    #[inline]
    pub fn is_wide(&self) -> bool {
        (self.flags & STR_FLAG_WIDE) != 0
    }
}

#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CvarEntry {
    pub str_idx: u32,
    pub fn_start: u32,
    pub fn_count: u32,
    pub global_start: u32,
    pub global_count: u32,
}

const _: () = {
    assert!(size_of::<IndexHeader>() == 192);
    assert!(align_of::<IndexHeader>() == 8);
    assert!(size_of::<FnEntry>() == 8);
    assert!(size_of::<StrEntry>() == 12);
    assert!(size_of::<CvarEntry>() == 20);
};

fn align8(v: u64) -> u64 {
    (v + 7) & !7
}

fn slice_as_bytes<T>(s: &[T]) -> &[u8] {
    unsafe { std::slice::from_raw_parts(s.as_ptr() as *const u8, s.len() * size_of::<T>()) }
}

fn cast_slice<T: Copy>(buf: &[u8], off: u64, count: usize) -> Result<&[T], String> {
    let off = usize::try_from(off).map_err(|_| "offset overflow")?;
    let byte_len = count
        .checked_mul(size_of::<T>())
        .ok_or("section byte length overflow")?;
    let end = off.checked_add(byte_len).ok_or("section end overflow")?;
    if end > buf.len() {
        return Err(format!(
            "corrupt index: section [0x{off:X}..0x{end:X}] exceeds file len 0x{:X}",
            buf.len()
        ));
    }
    let slice = &buf[off..end];
    if count == 0 {
        return Ok(&[]);
    }
    if (slice.as_ptr() as usize) % align_of::<T>() != 0 {
        return Err(format!(
            "misaligned section at 0x{off:X} (need align {})",
            align_of::<T>()
        ));
    }
    Ok(unsafe { std::slice::from_raw_parts(slice.as_ptr() as *const T, count) })
}

/// Zero-copy mmap-backed index reader.
pub struct AsaIndex {
    backing: BackingBytes,
    pub header: IndexHeader,
}

impl AsaIndex {
    pub fn open(path: &Path) -> Result<Self, String> {
        let mmap = MmapFile::open(path)?;
        Self::from_backing(BackingBytes::Mmap(mmap))
    }

    #[cfg(test)]
    pub fn from_bytes(bytes: Vec<u8>) -> Result<Self, String> {
        // Ensure 8-byte alignment for Owned buffers in tests
        if !bytes.is_empty() && (bytes.as_ptr() as usize) % 8 != 0 {
            let mut aligned: Vec<u64> = vec![0; (bytes.len() + 7) / 8];
            unsafe {
                std::ptr::copy_nonoverlapping(
                    bytes.as_ptr(),
                    aligned.as_mut_ptr() as *mut u8,
                    bytes.len(),
                );
            }
            let ptr = aligned.as_mut_ptr() as *mut u8;
            let cap = aligned.capacity() * 8;
            std::mem::forget(aligned);
            let v = unsafe { Vec::from_raw_parts(ptr, bytes.len(), cap) };
            return Self::from_backing(BackingBytes::Owned(v));
        }
        Self::from_backing(BackingBytes::Owned(bytes))
    }

    pub fn from_backing(backing: BackingBytes) -> Result<Self, String> {
        let buf = backing.as_slice();
        if buf.len() < size_of::<IndexHeader>() {
            return Err("index file too small for header".into());
        }
        let header = unsafe { std::ptr::read_unaligned(buf.as_ptr() as *const IndexHeader) };
        if header.magic != INDEX_MAGIC {
            return Err("bad index magic".into());
        }
        if header.version != INDEX_VERSION {
            return Err(format!(
                "unsupported index version {} (expected {})",
                header.version, INDEX_VERSION
            ));
        }
        // Validate every table bounds & alignment up front so accessors are infallible & zero-cost.
        let _ = cast_slice::<FnEntry>(buf, header.fns_off, header.num_fns as usize)?;
        let _ = cast_slice::<StrEntry>(buf, header.strings_off, header.num_strings as usize)?;
        let _ = cast_slice::<u8>(buf, header.str_blob_off, header.str_blob_len as usize)?;
        let _ = cast_slice::<u32>(buf, header.str_to_fn_off, header.num_strings as usize + 1)?;
        let _ = cast_slice::<u32>(
            buf,
            header.str_to_fn_edges_off,
            header.num_str_to_fn_edges as usize,
        )?;
        let _ = cast_slice::<u32>(buf, header.fn_to_str_off, header.num_fns as usize + 1)?;
        let _ = cast_slice::<u32>(
            buf,
            header.fn_to_str_edges_off,
            header.num_fn_to_str_edges as usize,
        )?;
        let _ = cast_slice::<u32>(buf, header.calls_off, header.num_fns as usize + 1)?;
        let _ = cast_slice::<u32>(buf, header.calls_edges_off, header.num_call_edges as usize)?;
        let _ = cast_slice::<u32>(buf, header.callers_off, header.num_fns as usize + 1)?;
        let _ = cast_slice::<u32>(
            buf,
            header.callers_edges_off,
            header.num_caller_edges as usize,
        )?;
        let _ = cast_slice::<CvarEntry>(buf, header.cvars_off, header.num_cvars as usize)?;
        let _ = cast_slice::<u32>(buf, header.cvar_fns_off, header.num_cvar_fns as usize)?;
        let _ = cast_slice::<u32>(buf, header.cvar_globals_off, header.num_cvar_globals as usize)?;
        Ok(Self { backing, header })
    }

    pub fn matches_meta(&self, meta: &PeQuickMeta) -> bool {
        self.header.timestamp == meta.timestamp
            && self.header.size_of_image == meta.size_of_image
            && self.header.exe_file_size == meta.file_size
    }

    #[inline]
    pub fn file_size(&self) -> usize {
        self.backing.as_slice().len()
    }

    #[inline]
    pub fn fns(&self) -> &[FnEntry] {
        cast_slice(self.backing.as_slice(), self.header.fns_off, self.header.num_fns as usize)
            .unwrap()
    }

    #[inline]
    pub fn strings(&self) -> &[StrEntry] {
        cast_slice(
            self.backing.as_slice(),
            self.header.strings_off,
            self.header.num_strings as usize,
        )
        .unwrap()
    }

    #[inline]
    pub fn str_blob(&self) -> &[u8] {
        cast_slice(
            self.backing.as_slice(),
            self.header.str_blob_off,
            self.header.str_blob_len as usize,
        )
        .unwrap()
    }

    #[inline]
    pub fn str_bytes(&self, str_idx: u32) -> &[u8] {
        let e = &self.strings()[str_idx as usize];
        let s = e.blob_off as usize;
        let len = e.len as usize;
        &self.str_blob()[s..s + len]
    }

    #[inline]
    pub fn str_text(&self, str_idx: u32) -> &str {
        std::str::from_utf8(self.str_bytes(str_idx)).unwrap_or("")
    }

    #[inline]
    fn str_to_fn_off(&self) -> &[u32] {
        cast_slice(
            self.backing.as_slice(),
            self.header.str_to_fn_off,
            self.header.num_strings as usize + 1,
        )
        .unwrap()
    }

    #[inline]
    fn str_to_fn_edges(&self) -> &[u32] {
        cast_slice(
            self.backing.as_slice(),
            self.header.str_to_fn_edges_off,
            self.header.num_str_to_fn_edges as usize,
        )
        .unwrap()
    }

    #[inline]
    pub fn str_refs(&self, str_idx: u32) -> &[u32] {
        let offs = self.str_to_fn_off();
        let a = offs[str_idx as usize] as usize;
        let b = offs[str_idx as usize + 1] as usize;
        &self.str_to_fn_edges()[a..b]
    }

    #[inline]
    fn fn_to_str_off(&self) -> &[u32] {
        cast_slice(
            self.backing.as_slice(),
            self.header.fn_to_str_off,
            self.header.num_fns as usize + 1,
        )
        .unwrap()
    }

    #[inline]
    fn fn_to_str_edges(&self) -> &[u32] {
        cast_slice(
            self.backing.as_slice(),
            self.header.fn_to_str_edges_off,
            self.header.num_fn_to_str_edges as usize,
        )
        .unwrap()
    }

    #[inline]
    pub fn fn_strings(&self, fn_idx: u32) -> &[u32] {
        let offs = self.fn_to_str_off();
        let a = offs[fn_idx as usize] as usize;
        let b = offs[fn_idx as usize + 1] as usize;
        &self.fn_to_str_edges()[a..b]
    }

    #[inline]
    fn calls_off(&self) -> &[u32] {
        cast_slice(
            self.backing.as_slice(),
            self.header.calls_off,
            self.header.num_fns as usize + 1,
        )
        .unwrap()
    }

    #[inline]
    fn calls_edges(&self) -> &[u32] {
        cast_slice(
            self.backing.as_slice(),
            self.header.calls_edges_off,
            self.header.num_call_edges as usize,
        )
        .unwrap()
    }

    #[inline]
    pub fn fn_calls(&self, fn_idx: u32) -> &[u32] {
        let offs = self.calls_off();
        let a = offs[fn_idx as usize] as usize;
        let b = offs[fn_idx as usize + 1] as usize;
        &self.calls_edges()[a..b]
    }

    #[inline]
    fn callers_off(&self) -> &[u32] {
        cast_slice(
            self.backing.as_slice(),
            self.header.callers_off,
            self.header.num_fns as usize + 1,
        )
        .unwrap()
    }

    #[inline]
    fn callers_edges(&self) -> &[u32] {
        cast_slice(
            self.backing.as_slice(),
            self.header.callers_edges_off,
            self.header.num_caller_edges as usize,
        )
        .unwrap()
    }

    #[inline]
    pub fn fn_callers(&self, fn_idx: u32) -> &[u32] {
        let offs = self.callers_off();
        let a = offs[fn_idx as usize] as usize;
        let b = offs[fn_idx as usize + 1] as usize;
        &self.callers_edges()[a..b]
    }

    #[inline]
    pub fn cvars(&self) -> &[CvarEntry] {
        cast_slice(
            self.backing.as_slice(),
            self.header.cvars_off,
            self.header.num_cvars as usize,
        )
        .unwrap()
    }

    #[inline]
    pub fn cvar_fns(&self, entry: &CvarEntry) -> &[u32] {
        let all: &[u32] = cast_slice(
            self.backing.as_slice(),
            self.header.cvar_fns_off,
            self.header.num_cvar_fns as usize,
        )
        .unwrap();
        let s = entry.fn_start as usize;
        &all[s..s + entry.fn_count as usize]
    }

    #[inline]
    pub fn cvar_globals(&self, entry: &CvarEntry) -> &[u32] {
        let all: &[u32] = cast_slice(
            self.backing.as_slice(),
            self.header.cvar_globals_off,
            self.header.num_cvar_globals as usize,
        )
        .unwrap();
        let s = entry.global_start as usize;
        &all[s..s + entry.global_count as usize]
    }

    /// Find enclosing function index for `rva` via binary search on `.pdata`.
    pub fn find_fn_idx(&self, rva: u32) -> Option<u32> {
        let fns = self.fns();
        let pos = fns.partition_point(|f| f.begin_rva <= rva);
        if pos == 0 {
            return None;
        }
        let idx = pos - 1;
        if rva < fns[idx].end_rva {
            Some(idx as u32)
        } else {
            None
        }
    }

    /// Find string index by exact `rva` via binary search.
    pub fn find_str_by_rva(&self, rva: u32) -> Option<u32> {
        self.strings()
            .binary_search_by_key(&rva, |s| s.rva)
            .ok()
            .map(|i| i as u32)
    }

    /// Find string index containing `blob_pos` via binary search on monotonically increasing `blob_off`.
    pub fn find_str_by_blob_pos(&self, blob_pos: u32) -> Option<u32> {
        let strs = self.strings();
        let pos = strs.partition_point(|s| s.blob_off <= blob_pos);
        if pos == 0 {
            return None;
        }
        let idx = pos - 1;
        let e = &strs[idx];
        if blob_pos < e.blob_off + e.len as u32 {
            Some(idx as u32)
        } else {
            None
        }
    }

    /// Return up to `max` short preview strings referenced by `fn_idx`.
    pub fn fn_hint_strings(&self, fn_idx: u32, max: usize) -> Vec<String> {
        let mut out = Vec::new();
        for &sidx in self.fn_strings(fn_idx).iter().take(max) {
            let e = &self.strings()[sidx as usize];
            let txt = self.str_text(sidx);
            let clipped = if txt.len() > 64 { &txt[..64] } else { txt };
            if e.is_wide() {
                out.push(format!("L\"{clipped}\""));
            } else {
                out.push(format!("\"{clipped}\""));
            }
        }
        out
    }
}

/// Fast open-addressed u32 -> u32 hash table (u32::MAX sentinel).
struct U32Map {
    keys: Vec<u32>,
    vals: Vec<u32>,
    mask: usize,
}

impl U32Map {
    const EMPTY: u32 = u32::MAX;

    fn with_capacity(count: usize) -> Self {
        let cap = (count.saturating_mul(2).max(16)).next_power_of_two();
        Self {
            keys: vec![Self::EMPTY; cap],
            vals: vec![0; cap],
            mask: cap - 1,
        }
    }

    #[inline]
    fn hash(k: u32) -> usize {
        // Murmur3 fmix32
        let mut h = k;
        h ^= h >> 16;
        h = h.wrapping_mul(0x85EB_CA6B);
        h ^= h >> 13;
        h = h.wrapping_mul(0xC2B2_AE35);
        h ^= h >> 16;
        h as usize
    }

    #[inline]
    fn insert(&mut self, k: u32, v: u32) {
        if k == Self::EMPTY {
            return;
        }
        let mut slot = Self::hash(k) & self.mask;
        loop {
            let existing = self.keys[slot];
            if existing == Self::EMPTY || existing == k {
                self.keys[slot] = k;
                self.vals[slot] = v;
                return;
            }
            slot = (slot + 1) & self.mask;
        }
    }

    #[inline]
    fn get(&self, k: u32) -> Option<u32> {
        let mut slot = Self::hash(k) & self.mask;
        loop {
            let existing = self.keys[slot];
            if existing == k {
                return Some(self.vals[slot]);
            }
            if existing == Self::EMPTY {
                return None;
            }
            slot = (slot + 1) & self.mask;
        }
    }
}

#[derive(Debug, Clone)]
pub struct BuildStats {
    pub index_path: PathBuf,
    pub index_bytes: u64,
    pub build_ms: f64,
    pub num_fns: u32,
    pub num_strings: u32,
    pub str_blob_len: u32,
    pub num_str_xrefs: u32,
    pub num_call_edges: u32,
    pub num_cvars: u32,
    pub cached: bool,
}

struct RawString {
    rva: u32,
    is_wide: bool,
    bytes: Vec<u8>,
}

#[inline]
fn is_printable_ascii(b: u8) -> bool {
    (0x20..=0x7E).contains(&b)
}

#[inline]
fn is_string_body_byte(b: u8) -> bool {
    (0x20..=0x7E).contains(&b) || b == b'\t' || b == b'\n' || b == b'\r'
}

#[inline]
fn is_ident_or_path_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-' | b'/' | b':' | b'\\')
}

fn clean_str_bytes(raw: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(raw.len());
    for &b in raw {
        if b == b'\t' || b == b'\n' || b == b'\r' {
            out.push(b' ');
        } else {
            out.push(b);
        }
    }
    out
}

/// Extract UTF-16LE and ASCII strings (>= 4 chars, NUL-terminated) from one slice of a non-code section.
fn scan_section_chunk(
    data: &[u8],
    sec_raw_ptr: usize,
    sec_va: u32,
    chunk_start: usize,
    chunk_end: usize,
    sec_end: usize,
) -> Vec<RawString> {
    let mut out = Vec::new();
    const MAX_LEN: usize = 256;

    // 1) UTF-16LE pass (2-byte aligned)
    let mut p = if chunk_start > sec_raw_ptr {
        // Advance past any string that started in the previous chunk
        let mut s = chunk_start + ((chunk_start - sec_raw_ptr) & 1);
        while s + 2 <= sec_end {
            let ch = u16::from_le_bytes([data[s], data[s + 1]]);
            if ch == 0 || ch > 0x7E || !is_string_body_byte(ch as u8) {
                s += 2;
                break;
            }
            s += 2;
        }
        s
    } else {
        sec_raw_ptr
    };

    let mut tmp = Vec::with_capacity(MAX_LEN);
    while p + 10 <= chunk_end.min(sec_end) {
        let ch0 = u16::from_le_bytes([data[p], data[p + 1]]);
        if ch0 < 0x20 || ch0 > 0x7E {
            p += 2;
            continue;
        }
        // Quick 4-char check before allocating
        let ch1 = u16::from_le_bytes([data[p + 2], data[p + 3]]);
        let ch2 = u16::from_le_bytes([data[p + 4], data[p + 5]]);
        let ch3 = u16::from_le_bytes([data[p + 6], data[p + 7]]);
        if ch1 > 0x7E
            || ch2 > 0x7E
            || ch3 > 0x7E
            || !is_string_body_byte(ch1 as u8)
            || !is_string_body_byte(ch2 as u8)
            || !is_string_body_byte(ch3 as u8)
        {
            p += 2;
            continue;
        }
        let start_p = p;
        tmp.clear();
        let mut alnum = 0usize;
        let mut nul_terminated = false;
        while p + 2 <= sec_end && tmp.len() < MAX_LEN {
            let ch = u16::from_le_bytes([data[p], data[p + 1]]);
            if ch == 0 {
                nul_terminated = true;
                p += 2;
                break;
            }
            if ch <= 0x7E && is_string_body_byte(ch as u8) {
                let b = ch as u8;
                if b.is_ascii_alphanumeric() {
                    alnum += 1;
                }
                tmp.push(if b < 0x20 { b' ' } else { b });
                p += 2;
            } else {
                p += 2;
                break;
            }
        }
        // Advance past overflow tail if string exceeded MAX_LEN
        if !nul_terminated && tmp.len() == MAX_LEN {
            while p + 2 <= sec_end {
                let ch = u16::from_le_bytes([data[p], data[p + 1]]);
                p += 2;
                if ch == 0 || ch > 0x7E || !is_string_body_byte(ch as u8) {
                    if ch == 0 {
                        nul_terminated = true;
                    }
                    break;
                }
            }
        }
        let len = tmp.len();
        if nul_terminated && len >= 4 && alnum >= 2 {
            let ok = if len == 4 {
                alnum >= 3 && tmp.iter().all(|&b| is_ident_or_path_byte(b))
            } else {
                true
            };
            if ok {
                let rva = sec_va + (start_p - sec_raw_ptr) as u32;
                out.push(RawString {
                    rva,
                    is_wide: true,
                    bytes: tmp.clone(),
                });
            }
        }
    }

    // 2) ASCII pass
    let mut a = if chunk_start > sec_raw_ptr {
        let mut s = chunk_start;
        while s < sec_end && is_string_body_byte(data[s]) {
            s += 1;
        }
        s
    } else {
        sec_raw_ptr
    };

    while a + 5 <= chunk_end.min(sec_end) {
        let b0 = data[a];
        if !is_printable_ascii(b0) {
            a += 1;
            continue;
        }
        // Must start at section start or right after a non-body byte (usually NUL)
        if a > sec_raw_ptr && is_string_body_byte(data[a - 1]) {
            a += 1;
            continue;
        }
        if !is_string_body_byte(data[a + 1])
            || !is_string_body_byte(data[a + 2])
            || !is_string_body_byte(data[a + 3])
        {
            a += 1;
            continue;
        }
        let start_a = a;
        let mut alnum = 0usize;
        let mut good = 0usize;
        let mut end_a = a;
        let mut nul_terminated = false;
        while end_a < sec_end && end_a - start_a < MAX_LEN {
            let b = data[end_a];
            if b == 0 {
                nul_terminated = true;
                break;
            }
            if is_string_body_byte(b) {
                if b.is_ascii_alphanumeric() {
                    alnum += 1;
                }
                if is_ident_or_path_byte(b) || b == b' ' {
                    good += 1;
                }
                end_a += 1;
            } else {
                break;
            }
        }
        let len = end_a - start_a;
        a = end_a + 1;
        if !nul_terminated && len == MAX_LEN {
            while a < sec_end {
                let b = data[a];
                a += 1;
                if b == 0 {
                    nul_terminated = true;
                    break;
                }
                if !is_string_body_byte(b) {
                    break;
                }
            }
        }
        if nul_terminated && len >= 4 && alnum >= 2 {
            let slice = &data[start_a..end_a];
            let ok = if len == 4 {
                alnum >= 3 && slice.iter().all(|&b| is_ident_or_path_byte(b))
            } else {
                good * 2 >= len
            };
            if ok {
                let rva = sec_va + (start_a - sec_raw_ptr) as u32;
                out.push(RawString {
                    rva,
                    is_wide: false,
                    bytes: clean_str_bytes(slice),
                });
            }
        }
    }

    out
}

fn extract_all_strings(pe: &Pe64<'_>) -> Vec<RawString> {
    let mut jobs: Vec<(usize, u32, usize, usize, usize)> = Vec::new();
    const CHUNK_BYTES: usize = 2 * 1024 * 1024;

    for sec in &pe.sections {
        if sec.name == ".text"
            || sec.name == ".pdata"
            || sec.name == ".reloc"
            || sec.name == ".rsrc"
            || (sec.characteristics & 0x2000_0000) != 0
        {
            continue;
        }
        let start = sec.raw_ptr as usize;
        let end = (start + sec.raw_size as usize).min(pe.data.len());
        if end <= start + 8 {
            continue;
        }
        let mut c = start;
        while c < end {
            let ce = (c + CHUNK_BYTES).min(end);
            jobs.push((start, sec.virtual_addr, c, ce, end));
            c = ce;
        }
    }

    let n_threads = thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .min(jobs.len().max(1));

    let mut all: Vec<RawString> = if n_threads <= 1 || jobs.len() <= 1 {
        let mut v = Vec::new();
        for &(sec_start, sec_va, c, ce, sec_end) in &jobs {
            v.extend(scan_section_chunk(pe.data, sec_start, sec_va, c, ce, sec_end));
        }
        v
    } else {
        let chunk_sz = (jobs.len() + n_threads - 1) / n_threads;
        thread::scope(|s| {
            let mut handles = Vec::new();
            for group in jobs.chunks(chunk_sz) {
                handles.push(s.spawn(move || {
                    let mut local = Vec::new();
                    for &(sec_start, sec_va, c, ce, sec_end) in group {
                        local.extend(scan_section_chunk(
                            pe.data, sec_start, sec_va, c, ce, sec_end,
                        ));
                    }
                    local
                }));
            }
            let mut merged = Vec::new();
            for h in handles {
                merged.extend(h.join().unwrap());
            }
            merged
        })
    };

    // Sort by (rva, !is_wide) so UTF-16LE wins on any identical RVA, then dedup by rva.
    all.sort_unstable_by(|a, b| a.rva.cmp(&b.rva).then_with(|| b.is_wide.cmp(&a.is_wide)));
    all.dedup_by_key(|s| s.rva);
    all
}

/// Known UE5 / ARK Console Variable namespace prefixes (case-insensitive before first `.`).
pub fn is_cvar_name(s: &str) -> bool {
    if s.len() < 4 || s.len() > 96 {
        return false;
    }
    let Some(dot) = s.find('.') else {
        return false;
    };
    if dot == 0 || dot + 1 >= s.len() || s.ends_with('.') || s.contains("..") {
        return false;
    }
    if !s
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'_' || b == b'-')
    {
        return false;
    }
    // Exclude file names / shader / asset extensions
    let low = s.to_ascii_lowercase();
    for bad_ext in [
        ".uasset", ".umap", ".ini", ".cpp", ".hpp", ".h", ".c", ".dll", ".exe", ".pak", ".ucas",
        ".utoc", ".png", ".jpg", ".jpeg", ".tga", ".bmp", ".wav", ".ogg", ".mp4", ".json", ".xml",
        ".txt", ".log", ".ush", ".usf", ".hlsl", ".pdb", ".lib", ".obj", ".bin", ".csv", ".html",
        ".js", ".css", ".py", ".bat", ".cmd", ".ps1", ".so", ".dylib", ".ark", ".sav", ".zip",
        ".gz", ".7z", ".ttf", ".otf", ".ico", ".cur", ".svg", ".webp", ".dds", ".exr", ".fbx",
    ] {
        if low.ends_with(bad_ext) {
            return false;
        }
    }
    let prefix = &low[..dot];
    matches!(
        prefix,
        "r" | "a"
            | "wp"
            | "ias"
            | "s"
            | "t"
            | "gc"
            | "net"
            | "p"
            | "fx"
            | "foliage"
            | "ark"
            | "sg"
            | "au"
            | "niagara"
            | "chaos"
            | "tick"
            | "slate"
            | "stat"
            | "csv"
            | "d3d12"
            | "d3d11"
            | "rhi"
            | "vk"
            | "gpu"
            | "grass"
            | "landscape"
            | "nanite"
            | "lumen"
            | "vsm"
            | "tsr"
            | "dlss"
            | "fsr"
            | "xess"
            | "nis"
            | "streamline"
            | "worldpartition"
            | "lod"
            | "hlod"
            | "skelmesh"
            | "skeletalmesh"
            | "staticmesh"
            | "texture"
            | "streaming"
            | "pak"
            | "iostore"
            | "zen"
            | "async"
            | "taskgraph"
            | "memory"
            | "malloc"
            | "llm"
            | "phys"
            | "collision"
            | "nav"
            | "ai"
            | "anim"
            | "cloth"
            | "hair"
            | "water"
            | "volumetric"
            | "cloud"
            | "sky"
            | "fog"
            | "shadow"
            | "light"
            | "postprocess"
            | "audio"
            | "voice"
            | "online"
            | "eos"
            | "http"
            | "rpc"
            | "rep"
            | "iris"
            | "server"
            | "client"
            | "game"
            | "player"
            | "dino"
            | "npc"
            | "hibernation"
            | "structurehibernation"
            | "stasis"
            | "save"
            | "scalability"
            | "showflag"
            | "world"
            | "ui"
            | "hud"
            | "umg"
            | "widget"
            | "input"
            | "camera"
            | "console"
            | "log"
            | "debug"
            | "profile"
            | "perf"
            | "trace"
            | "obj"
            | "uobject"
            | "core"
            | "engine"
            | "cook"
            | "ddc"
            | "shader"
            | "pso"
            | "material"
            | "mesh"
            | "pcg"
            | "mass"
            | "mover"
            | "geometry"
            | "vr"
            | "xr"
            | "cvar"
            | "cvars"
            | "b"
            | "g"
    )
}

#[inline]
fn is_rip_str_opcode(op: u8) -> bool {
    matches!(
        op,
        0x8D | 0x8B | 0x89 | 0x8A | 0x88 | 0x3B | 0x39 | 0x38 | 0x80 | 0x81 | 0x83 | 0xC6 | 0xC7
    )
}

/// Scan a CVar-registering function for nearby `.data`/`.bss` RIP-rel LEA/MOV global RVAs.
fn scan_cvar_globals(
    pe: &Pe64<'_>,
    f: FnEntry,
    cvar_str_rva: u32,
    writable_ranges: &[(u32, u32)],
) -> Vec<u32> {
    let Some(off) = pe.rva_to_off(f.begin_rva) else {
        return Vec::new();
    };
    let len = (f.size() as usize).min(pe.data.len().saturating_sub(off));
    if len < 7 {
        return Vec::new();
    }
    let code = &pe.data[off..off + len];

    // First find where cvar_str_rva is referenced inside this function
    let mut ref_offsets = Vec::new();
    for i in 1..len.saturating_sub(5) {
        if (code[i] & 0xC7) == 0x05 && matches!(code[i - 1], 0x8D | 0x8B) {
            let disp = i32::from_le_bytes([code[i + 1], code[i + 2], code[i + 3], code[i + 4]]);
            let tgt = (f.begin_rva + i as u32 + 5).wrapping_add(disp as u32);
            if tgt == cvar_str_rva {
                ref_offsets.push(i);
            }
        }
    }

    let in_writable = |rva: u32| writable_ranges.iter().any(|&(a, b)| rva >= a && rva < b);
    let mut out = BTreeSet::new();

    // Search a ±0xC0 window around each string reference (or full fn if small <= 512B)
    let windows: Vec<(usize, usize)> = if len <= 512 || ref_offsets.is_empty() {
        vec![(1, len.saturating_sub(5))]
    } else {
        ref_offsets
            .iter()
            .map(|&pos| (pos.saturating_sub(0xC0).max(1), (pos + 0xC0).min(len.saturating_sub(5))))
            .collect()
    };

    for (lo, hi) in windows {
        for i in lo..hi {
            if (code[i] & 0xC7) == 0x05
                && matches!(code[i - 1], 0x8D | 0x8B | 0x89 | 0x39 | 0x3B | 0xC7)
            {
                let disp =
                    i32::from_le_bytes([code[i + 1], code[i + 2], code[i + 3], code[i + 4]]);
                let base_next = f.begin_rva + i as u32 + 5;
                let extra = if code[i - 1] == 0xC7 { 4 } else { 0 };
                let tgt = base_next.wrapping_add(extra).wrapping_add(disp as u32);
                if in_writable(tgt) {
                    out.insert(tgt);
                    if out.len() >= 8 {
                        break;
                    }
                }
            }
        }
    }
    out.into_iter().collect()
}

/// Build an in-memory binary `.asaindex` blob from a parsed PE64 image (shared by disk builder & unit tests).
pub fn build_index_bytes(pe: &Pe64<'_>, exe_file_size: u64) -> Result<(Vec<u8>, IndexHeader), String> {
    // 1) Runtime functions (.pdata), sorted and deduped by begin_rva
    let mut raw_fns: Vec<RuntimeFn> = pe.runtime_functions();
    raw_fns.dedup_by_key(|f| f.begin_rva);
    let fns: Vec<FnEntry> = raw_fns
        .into_iter()
        .map(|f| FnEntry {
            begin_rva: f.begin_rva,
            end_rva: f.end_rva,
        })
        .collect();
    let num_fns = fns.len();

    // 2) Full .rdata/.data string table (ASCII + UTF-16LE, deduped, sorted by RVA)
    let raw_strings = extract_all_strings(pe);
    let num_strings = raw_strings.len();
    let mut strings: Vec<StrEntry> = Vec::with_capacity(num_strings);
    let mut str_blob: Vec<u8> = Vec::with_capacity(num_strings * 24);
    for rs in &raw_strings {
        let blob_off = str_blob.len() as u32;
        str_blob.extend_from_slice(&rs.bytes);
        str_blob.push(0); // NUL separator
        strings.push(StrEntry {
            rva: rs.rva,
            blob_off,
            len: rs.bytes.len() as u16,
            flags: if rs.is_wide { STR_FLAG_WIDE } else { 0 },
        });
    }
    drop(raw_strings);

    // 3) Flat O(1) lookup tables for single-pass .text scan
    let mut fn_map = U32Map::with_capacity(num_fns);
    for (i, f) in fns.iter().enumerate() {
        fn_map.insert(f.begin_rva, i as u32);
    }
    let mut str_map = U32Map::with_capacity(num_strings);
    let mut str_min_rva = u32::MAX;
    let mut str_max_rva = 0u32;
    for (i, s) in strings.iter().enumerate() {
        str_map.insert(s.rva, i as u32);
        if s.rva < str_min_rva {
            str_min_rva = s.rva;
        }
        if s.rva > str_max_rva {
            str_max_rva = s.rva;
        }
    }

    let text_ranges: Vec<(u32, u32, usize)> = pe
        .sections
        .iter()
        .filter(|s| s.name == ".text" || (s.characteristics & 0x2000_0000) != 0)
        .map(|s| {
            let end = s.virtual_addr.saturating_add(s.raw_size.min(s.virtual_size.max(s.raw_size)));
            (s.virtual_addr, end, s.raw_ptr as usize)
        })
        .collect();
    let text_min_rva = text_ranges.iter().map(|r| r.0).min().unwrap_or(0);
    let text_max_rva = text_ranges.iter().map(|r| r.1).max().unwrap_or(0);

    // 4) Single parallel pass over .text functions for BOTH call graph (0xE8/0xE9) AND string RIP-rel xrefs!
    let n_threads = thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .min(num_fns.max(1));
    let chunk_sz = (num_fns + n_threads - 1) / n_threads.max(1);

    struct ChunkOut {
        call_counts: Vec<u32>,
        call_edges: Vec<u32>,
        str_counts: Vec<u32>,
        str_edges: Vec<u32>,
    }

    let scan_chunk = |start_idx: usize, end_idx: usize| -> ChunkOut {
        let cnt = end_idx - start_idx;
        let mut call_counts = Vec::with_capacity(cnt);
        let mut call_edges = Vec::with_capacity(cnt * 4);
        let mut str_counts = Vec::with_capacity(cnt);
        let mut str_edges = Vec::with_capacity(cnt);
        let mut tmp_calls: Vec<u32> = Vec::with_capacity(32);
        let mut tmp_strs: Vec<u32> = Vec::with_capacity(16);

        for idx in start_idx..end_idx {
            let f = fns[idx];
            tmp_calls.clear();
            tmp_strs.clear();

            // Fast section lookup (almost always text_ranges[0])
            let code_opt = text_ranges.iter().find_map(|&(va, va_end, raw_ptr)| {
                if f.begin_rva >= va && f.begin_rva < va_end {
                    let off = raw_ptr + (f.begin_rva - va) as usize;
                    let len = (f.size() as usize).min(pe.data.len().saturating_sub(off));
                    Some(&pe.data[off..off + len])
                } else {
                    None
                }
            });

            if let Some(code) = code_opt {
                let clen = code.len();
                let begin_rva = f.begin_rva;
                let end_scan = clen.saturating_sub(4);
                let mut i = 0usize;
                while i < end_scan {
                    let b = code[i];
                    // Direct CALL rel32 (0xE8) or tail-call JMP rel32 (0xE9)
                    if (b == 0xE8 || b == 0xE9) && i + 5 <= clen {
                        let disp = i32::from_le_bytes([
                            code[i + 1],
                            code[i + 2],
                            code[i + 3],
                            code[i + 4],
                        ]);
                        let dest = (begin_rva + i as u32 + 5).wrapping_add(disp as u32);
                        if dest >= text_min_rva && dest < text_max_rva {
                            if let Some(callee) = fn_map.get(dest) {
                                if callee != idx as u32 {
                                    tmp_calls.push(callee);
                                }
                            }
                        }
                    }
                    // RIP-relative ModRM (mod=00, rm=101 => (b & 0xC7) == 0x05)
                    if (b & 0xC7) == 0x05 && i >= 1 && i + 5 <= clen {
                        let op = code[i - 1];
                        if is_rip_str_opcode(op) {
                            let disp = i32::from_le_bytes([
                                code[i + 1],
                                code[i + 2],
                                code[i + 3],
                                code[i + 4],
                            ]);
                            let base_next = begin_rva + i as u32 + 5;
                            let target = base_next.wrapping_add(disp as u32);
                            if target >= str_min_rva && target <= str_max_rva {
                                if let Some(sidx) = str_map.get(target) {
                                    tmp_strs.push(sidx);
                                }
                            } else if matches!(op, 0x80 | 0x83 | 0xC6) {
                                let t1 = base_next.wrapping_add(1).wrapping_add(disp as u32);
                                if t1 >= str_min_rva && t1 <= str_max_rva {
                                    if let Some(sidx) = str_map.get(t1) {
                                        tmp_strs.push(sidx);
                                    }
                                }
                            } else if matches!(op, 0x81 | 0xC7) {
                                let t4 = base_next.wrapping_add(4).wrapping_add(disp as u32);
                                if t4 >= str_min_rva && t4 <= str_max_rva {
                                    if let Some(sidx) = str_map.get(t4) {
                                        tmp_strs.push(sidx);
                                    }
                                }
                            }
                        }
                    }
                    i += 1;
                }
            }

            if tmp_calls.len() > 1 {
                tmp_calls.sort_unstable();
                tmp_calls.dedup();
            }
            if tmp_strs.len() > 1 {
                tmp_strs.sort_unstable();
                tmp_strs.dedup();
            }
            call_counts.push(tmp_calls.len() as u32);
            call_edges.extend_from_slice(&tmp_calls);
            str_counts.push(tmp_strs.len() as u32);
            str_edges.extend_from_slice(&tmp_strs);
        }

        ChunkOut {
            call_counts,
            call_edges,
            str_counts,
            str_edges,
        }
    };

    let chunks: Vec<ChunkOut> = if n_threads <= 1 || num_fns < 4096 {
        vec![scan_chunk(0, num_fns)]
    } else {
        thread::scope(|s| {
            let mut handles = Vec::new();
            let mut start = 0usize;
            while start < num_fns {
                let end = (start + chunk_sz).min(num_fns);
                handles.push(s.spawn(move || scan_chunk(start, end)));
                start = end;
            }
            handles.into_iter().map(|h| h.join().unwrap()).collect()
        })
    };

    // 5) Assemble forward CSRs (calls, fn_to_str) in linear time
    let total_calls: usize = chunks.iter().map(|c| c.call_edges.len()).sum();
    let total_fn_strs: usize = chunks.iter().map(|c| c.str_edges.len()).sum();

    let mut calls_off: Vec<u32> = Vec::with_capacity(num_fns + 1);
    let mut calls_edges: Vec<u32> = Vec::with_capacity(total_calls);
    let mut fn_to_str_off: Vec<u32> = Vec::with_capacity(num_fns + 1);
    let mut fn_to_str_edges: Vec<u32> = Vec::with_capacity(total_fn_strs);

    let mut c_acc = 0u32;
    let mut s_acc = 0u32;
    calls_off.push(0);
    fn_to_str_off.push(0);
    for ch in chunks {
        for cnt in ch.call_counts {
            c_acc += cnt;
            calls_off.push(c_acc);
        }
        calls_edges.extend_from_slice(&ch.call_edges);
        for cnt in ch.str_counts {
            s_acc += cnt;
            fn_to_str_off.push(s_acc);
        }
        fn_to_str_edges.extend_from_slice(&ch.str_edges);
    }

    // 6) Transpose forward CSRs -> reverse CSRs (callers, str_to_fn) via O(V + E) counting sort
    let (callers_off, callers_edges) = transpose_csr(num_fns, num_fns, &calls_off, &calls_edges);
    let (str_to_fn_off, str_to_fn_edges) =
        transpose_csr(num_fns, num_strings, &fn_to_str_off, &fn_to_str_edges);

    // 7) UE5 CVar index: filter referenced strings + discover nearby writable .data global RVAs
    let writable_ranges: Vec<(u32, u32)> = pe
        .sections
        .iter()
        .filter(|s| (s.characteristics & 0x8000_0000) != 0)
        .map(|s| {
            (
                s.virtual_addr,
                s.virtual_addr.saturating_add(s.virtual_size.max(s.raw_size)),
            )
        })
        .collect();

    let mut cvars: Vec<CvarEntry> = Vec::new();
    let mut cvar_fns: Vec<u32> = Vec::new();
    let mut cvar_globals: Vec<u32> = Vec::new();

    for (sidx, se) in strings.iter().enumerate() {
        let a = str_to_fn_off[sidx] as usize;
        let b = str_to_fn_off[sidx + 1] as usize;
        if a == b {
            continue;
        }
        let sbytes = &str_blob[se.blob_off as usize..se.blob_off as usize + se.len as usize];
        let Ok(stxt) = std::str::from_utf8(sbytes) else {
            continue;
        };
        if !is_cvar_name(stxt) {
            continue;
        }
        let ref_fns = &str_to_fn_edges[a..b];
        let fn_start = cvar_fns.len() as u32;
        cvar_fns.extend_from_slice(ref_fns);
        let fn_count = ref_fns.len() as u32;

        // Sort a small slice of referencing fns by size ascending (TAutoConsoleVariable static initializers are tiny!)
        let mut candidates: Vec<u32> = ref_fns.to_vec();
        candidates.sort_unstable_by_key(|&fi| fns[fi as usize].size());
        let mut globals_set = BTreeSet::new();
        for &fi in candidates.iter().take(6) {
            for g in scan_cvar_globals(pe, fns[fi as usize], se.rva, &writable_ranges) {
                globals_set.insert(g);
                if globals_set.len() >= 12 {
                    break;
                }
            }
            if globals_set.len() >= 12 {
                break;
            }
        }
        let global_start = cvar_globals.len() as u32;
        for g in globals_set {
            cvar_globals.push(g);
        }
        let global_count = cvar_globals.len() as u32 - global_start;
        cvars.push(CvarEntry {
            str_idx: sidx as u32,
            fn_start,
            fn_count,
            global_start,
            global_count,
        });
    }

    // 8) Compute 8-byte aligned layout and serialize into byte buffer
    let mut cur = align8(size_of::<IndexHeader>() as u64);
    let fns_off = cur;
    cur = align8(cur + (fns.len() * size_of::<FnEntry>()) as u64);
    let strings_off = cur;
    cur = align8(cur + (strings.len() * size_of::<StrEntry>()) as u64);
    let str_blob_off = cur;
    cur = align8(cur + str_blob.len() as u64);
    let str_to_fn_off_pos = cur;
    cur = align8(cur + (str_to_fn_off.len() * 4) as u64);
    let str_to_fn_edges_off = cur;
    cur = align8(cur + (str_to_fn_edges.len() * 4) as u64);
    let fn_to_str_off_pos = cur;
    cur = align8(cur + (fn_to_str_off.len() * 4) as u64);
    let fn_to_str_edges_off = cur;
    cur = align8(cur + (fn_to_str_edges.len() * 4) as u64);
    let calls_off_pos = cur;
    cur = align8(cur + (calls_off.len() * 4) as u64);
    let calls_edges_off = cur;
    cur = align8(cur + (calls_edges.len() * 4) as u64);
    let callers_off_pos = cur;
    cur = align8(cur + (callers_off.len() * 4) as u64);
    let callers_edges_off = cur;
    cur = align8(cur + (callers_edges.len() * 4) as u64);
    let cvars_off = cur;
    cur = align8(cur + (cvars.len() * size_of::<CvarEntry>()) as u64);
    let cvar_fns_off = cur;
    cur = align8(cur + (cvar_fns.len() * 4) as u64);
    let cvar_globals_off = cur;
    let total_bytes = align8(cur + (cvar_globals.len() * 4) as u64);

    let header = IndexHeader {
        magic: INDEX_MAGIC,
        version: INDEX_VERSION,
        timestamp: pe.timestamp,
        size_of_image: pe.size_of_image,
        entry_point_rva: pe.entry_point_rva,
        image_base: pe.image_base,
        exe_file_size,
        num_fns: fns.len() as u32,
        num_strings: strings.len() as u32,
        str_blob_len: str_blob.len() as u32,
        num_str_to_fn_edges: str_to_fn_edges.len() as u32,
        num_fn_to_str_edges: fn_to_str_edges.len() as u32,
        num_call_edges: calls_edges.len() as u32,
        num_caller_edges: callers_edges.len() as u32,
        num_cvars: cvars.len() as u32,
        num_cvar_fns: cvar_fns.len() as u32,
        num_cvar_globals: cvar_globals.len() as u32,
        fns_off,
        strings_off,
        str_blob_off,
        str_to_fn_off: str_to_fn_off_pos,
        str_to_fn_edges_off,
        fn_to_str_off: fn_to_str_off_pos,
        fn_to_str_edges_off,
        calls_off: calls_off_pos,
        calls_edges_off,
        callers_off: callers_off_pos,
        callers_edges_off,
        cvars_off,
        cvar_fns_off,
        cvar_globals_off,
    };

    let mut out = Vec::with_capacity(total_bytes as usize);
    let push_aligned = |buf: &mut Vec<u8>, target_off: u64, data: &[u8]| {
        debug_assert!(buf.len() <= target_off as usize);
        buf.resize(target_off as usize, 0);
        buf.extend_from_slice(data);
    };

    out.extend_from_slice(slice_as_bytes(std::slice::from_ref(&header)));
    push_aligned(&mut out, fns_off, slice_as_bytes(&fns));
    push_aligned(&mut out, strings_off, slice_as_bytes(&strings));
    push_aligned(&mut out, str_blob_off, &str_blob);
    push_aligned(&mut out, str_to_fn_off_pos, slice_as_bytes(&str_to_fn_off));
    push_aligned(&mut out, str_to_fn_edges_off, slice_as_bytes(&str_to_fn_edges));
    push_aligned(&mut out, fn_to_str_off_pos, slice_as_bytes(&fn_to_str_off));
    push_aligned(&mut out, fn_to_str_edges_off, slice_as_bytes(&fn_to_str_edges));
    push_aligned(&mut out, calls_off_pos, slice_as_bytes(&calls_off));
    push_aligned(&mut out, calls_edges_off, slice_as_bytes(&calls_edges));
    push_aligned(&mut out, callers_off_pos, slice_as_bytes(&callers_off));
    push_aligned(&mut out, callers_edges_off, slice_as_bytes(&callers_edges));
    push_aligned(&mut out, cvars_off, slice_as_bytes(&cvars));
    push_aligned(&mut out, cvar_fns_off, slice_as_bytes(&cvar_fns));
    push_aligned(&mut out, cvar_globals_off, slice_as_bytes(&cvar_globals));
    out.resize(total_bytes as usize, 0);

    Ok((out, header))
}

/// O(V + E) CSR transpose: converts `src -> [dst...]` into `dst -> [src...]` (sorted by `src`).
fn transpose_csr(
    num_src: usize,
    num_dst: usize,
    src_off: &[u32],
    src_edges: &[u32],
) -> (Vec<u32>, Vec<u32>) {
    let mut counts = vec![0u32; num_dst];
    for &dst in src_edges {
        counts[dst as usize] += 1;
    }
    let mut dst_off = Vec::with_capacity(num_dst + 1);
    let mut acc = 0u32;
    dst_off.push(0);
    for &c in &counts {
        acc += c;
        dst_off.push(acc);
    }
    let mut cursor = dst_off[..num_dst].to_vec();
    let mut dst_edges = vec![0u32; src_edges.len()];
    for src in 0..num_src {
        let a = src_off[src] as usize;
        let b = src_off[src + 1] as usize;
        for &dst in &src_edges[a..b] {
            let pos = cursor[dst as usize] as usize;
            dst_edges[pos] = src as u32;
            cursor[dst as usize] = (pos + 1) as u32;
        }
    }
    (dst_off, dst_edges)
}

/// Build and atomically save the index for `exe_path`, or return cached stats if fresh & `!force`.
pub fn build_or_refresh_index(exe_path: &Path, force: bool) -> Result<BuildStats, String> {
    let t0 = Instant::now();
    let meta = read_pe_quick_meta(exe_path)?;
    let out_path = index_path_for(exe_path, meta.timestamp);

    if !force && out_path.exists() {
        if let Ok(idx) = AsaIndex::open(&out_path) {
            if idx.matches_meta(&meta) {
                return Ok(BuildStats {
                    index_path: out_path,
                    index_bytes: idx.file_size() as u64,
                    build_ms: t0.elapsed().as_secs_f64() * 1000.0,
                    num_fns: idx.header.num_fns,
                    num_strings: idx.header.num_strings,
                    str_blob_len: idx.header.str_blob_len,
                    num_str_xrefs: idx.header.num_str_to_fn_edges,
                    num_call_edges: idx.header.num_call_edges,
                    num_cvars: idx.header.num_cvars,
                    cached: true,
                });
            }
        }
    }

    let mmap = MmapFile::open(exe_path)?;
    let pe = Pe64::parse(mmap.as_slice())?;
    let (bytes, hdr) = build_index_bytes(&pe, meta.file_size)?;
    let written = write_atomic_file(&out_path, |w| {
        w.write_all(&bytes)
            .map_err(|e| format!("write {}: {e}", out_path.display()))
    })?;

    Ok(BuildStats {
        index_path: out_path,
        index_bytes: written,
        build_ms: t0.elapsed().as_secs_f64() * 1000.0,
        num_fns: hdr.num_fns,
        num_strings: hdr.num_strings,
        str_blob_len: hdr.str_blob_len,
        num_str_xrefs: hdr.num_str_to_fn_edges,
        num_call_edges: hdr.num_call_edges,
        num_cvars: hdr.num_cvars,
        cached: false,
    })
}

/// Fast zero-copy index loader: reads 4 KB PE header (< 0.1 ms), mmaps cached `.asaindex`, or lazily builds if missing/stale.
pub fn load_or_build_index(exe_path: &Path) -> Result<AsaIndex, String> {
    let meta = read_pe_quick_meta(exe_path)?;
    let out_path = index_path_for(exe_path, meta.timestamp);
    if out_path.exists() {
        if let Ok(idx) = AsaIndex::open(&out_path) {
            if idx.matches_meta(&meta) {
                return Ok(idx);
            }
        }
    }
    eprintln!(
        "[asatool] building index for {} (ts=0x{:08X})...",
        exe_path.file_name().and_then(|s| s.to_str()).unwrap_or("exe"),
        meta.timestamp
    );
    let stats = build_or_refresh_index(exe_path, true)?;
    eprintln!(
        "[asatool] indexed {} fns, {} strings, {} xrefs, {} calls, {} cvars in {:.2}s ({:.1} MB)",
        stats.num_fns,
        stats.num_strings,
        stats.num_str_xrefs,
        stats.num_call_edges,
        stats.num_cvars,
        stats.build_ms / 1000.0,
        stats.index_bytes as f64 / (1024.0 * 1024.0)
    );
    AsaIndex::open(&stats.index_path)
}

// utoc.rs — Fast (<100 ms) zero-copy UE 5.8.3 IoStore (.utoc v8) inspector: `asatool utoc <server|client|path> [summary|find <pat>]`.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::env;
use std::path::{Path, PathBuf};
use std::time::Instant;

use crate::mmap::MmapFile;

pub const DEFAULT_SERVER_UTOC_PRIMARY: &str =
    r"C:\Users\Jk101\asa-server\server\ShooterGame\Content\Paks\pakchunk0-WindowsServer.utoc";
pub const DEFAULT_SERVER_UTOC_FALLBACK: &str =
    r"C:\Users\Jk101\asa-server\server\ShooterGame\Content\Paks\pakchunk0-Windows.utoc";
pub const DEFAULT_CLIENT_UTOC: &str =
    r"C:\Program Files (x86)\Steam\steamapps\common\ARK Survival Ascended\ShooterGame\Content\Paks\pakchunk0-Windows.utoc";

const UTOC_MAGIC: [u8; 16] = *b"-==--==--==--==-";
const UTOC_HEADER_SIZE: usize = 144;
const CONTAINER_FLAG_COMPRESSED: u8 = 1 << 0;
const CONTAINER_FLAG_ENCRYPTED: u8 = 1 << 1;
const CONTAINER_FLAG_SIGNED: u8 = 1 << 2;
const CONTAINER_FLAG_INDEXED: u8 = 1 << 3;

/// Resolve `server`, `client`, or explicit `.utoc` path.
pub fn resolve_utoc_target(arg: &str) -> PathBuf {
    if arg.eq_ignore_ascii_case("server") {
        if let Ok(v) = env::var("ASA_SERVER_UTOC") {
            if !v.trim().is_empty() {
                return PathBuf::from(v);
            }
        }
        let primary = PathBuf::from(DEFAULT_SERVER_UTOC_PRIMARY);
        if primary.exists() {
            primary
        } else {
            PathBuf::from(DEFAULT_SERVER_UTOC_FALLBACK)
        }
    } else if arg.eq_ignore_ascii_case("client") {
        if let Ok(v) = env::var("ASA_CLIENT_UTOC") {
            if !v.trim().is_empty() {
                return PathBuf::from(v);
            }
        }
        PathBuf::from(DEFAULT_CLIENT_UTOC)
    } else {
        PathBuf::from(arg)
    }
}

#[derive(Debug, Clone, Copy)]
pub struct IoChunkId {
    pub raw: [u8; 12],
}

impl IoChunkId {
    #[inline]
    pub fn id_u64(&self) -> u64 {
        u64::from_le_bytes(self.raw[0..8].try_into().unwrap())
    }

    pub fn type_name(&self) -> &'static str {
        match self.raw[11] {
            0 => "Invalid",
            1 => "ExportBundleData",
            2 => "BulkData",
            3 => "OptionalBulkData",
            4 => "MemoryMappedBulkData",
            5 => "ScriptObjects",
            6 => "ContainerHeader",
            7 => "ExternalFile",
            8 => "ShaderCodeLibrary",
            9 => "ShaderCode",
            10 => "PackageStoreEntry",
            11 => "DerivedData",
            12 => "EditorDerivedData",
            13 => "PackageResource",
            _ => "Other",
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct OffsetAndLength {
    pub offset: u64,
    pub length: u64,
}

impl OffsetAndLength {
    #[inline]
    fn decode(b: &[u8]) -> Self {
        let offset = ((b[0] as u64) << 32)
            | ((b[1] as u64) << 24)
            | ((b[2] as u64) << 16)
            | ((b[3] as u64) << 8)
            | (b[4] as u64);
        let length = ((b[5] as u64) << 32)
            | ((b[6] as u64) << 24)
            | ((b[7] as u64) << 16)
            | ((b[8] as u64) << 8)
            | (b[9] as u64);
        Self { offset, length }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct CompressedBlockEntry {
    pub offset: u64,
    pub compressed_size: u32,
    pub uncompressed_size: u32,
    pub compression_method_index: u8,
}

impl CompressedBlockEntry {
    #[inline]
    fn decode(b: &[u8]) -> Self {
        let offset = (b[0] as u64)
            | ((b[1] as u64) << 8)
            | ((b[2] as u64) << 16)
            | ((b[3] as u64) << 24)
            | ((b[4] as u64) << 32);
        let compressed_size = (b[5] as u32) | ((b[6] as u32) << 8) | ((b[7] as u32) << 16);
        let uncompressed_size = (b[8] as u32) | ((b[9] as u32) << 8) | ((b[10] as u32) << 16);
        Self {
            offset,
            compressed_size,
            uncompressed_size,
            compression_method_index: b[11],
        }
    }
}

#[derive(Debug, Clone)]
pub struct UtocHeader {
    pub version: u8,
    pub header_size: u32,
    pub entry_count: u32,
    pub compressed_block_count: u32,
    pub compressed_block_entry_size: u32,
    pub compression_method_count: u32,
    pub compression_method_name_len: u32,
    pub compression_block_size: u32,
    pub directory_index_size: u32,
    pub partition_count: u32,
    pub container_id: u64,
    pub container_flags: u8,
    pub perfect_hash_seeds_count: u32,
    pub partition_size: u64,
    pub overflow_count: u32,
}

impl UtocHeader {
    pub fn parse(buf: &[u8]) -> Result<Self, String> {
        if buf.len() < UTOC_HEADER_SIZE {
            return Err(format!(
                "utoc too small ({} bytes < {})",
                buf.len(),
                UTOC_HEADER_SIZE
            ));
        }
        if buf[0..16] != UTOC_MAGIC {
            return Err("invalid .utoc magic header".into());
        }
        let rd32 = |o: usize| u32::from_le_bytes(buf[o..o + 4].try_into().unwrap());
        let rd64 = |o: usize| u64::from_le_bytes(buf[o..o + 8].try_into().unwrap());
        Ok(Self {
            version: buf[0x10],
            header_size: rd32(0x14),
            entry_count: rd32(0x18),
            compressed_block_count: rd32(0x1C),
            compressed_block_entry_size: rd32(0x20),
            compression_method_count: rd32(0x24),
            compression_method_name_len: rd32(0x28),
            compression_block_size: rd32(0x2C),
            directory_index_size: rd32(0x30),
            partition_count: rd32(0x34),
            container_id: rd64(0x38),
            container_flags: buf[0x50],
            perfect_hash_seeds_count: rd32(0x54),
            partition_size: rd64(0x58),
            overflow_count: rd32(0x60),
        })
    }

    pub fn is_compressed(&self) -> bool {
        (self.container_flags & CONTAINER_FLAG_COMPRESSED) != 0
    }
    pub fn is_encrypted(&self) -> bool {
        (self.container_flags & CONTAINER_FLAG_ENCRYPTED) != 0
    }
    pub fn is_signed(&self) -> bool {
        (self.container_flags & CONTAINER_FLAG_SIGNED) != 0
    }
    pub fn is_indexed(&self) -> bool {
        (self.container_flags & CONTAINER_FLAG_INDEXED) != 0
    }
}

#[derive(Clone, Copy)]
struct DirNode {
    name: u32,
    first_child: u32,
    next_sibling: u32,
    first_file: u32,
}

#[derive(Clone, Copy)]
struct FileNode {
    name: u32,
    next_file: u32,
    user_data: u32,
}

/// Zero-copy borrowed view over a `.utoc` v8 buffer.
pub struct UtocView<'a> {
    pub header: UtocHeader,
    chunk_ids_raw: &'a [u8],
    offset_lengths_raw: &'a [u8],
    blocks_raw: &'a [u8],
    block_stride: usize,
    pub compression_methods: Vec<String>,
    dir_index_raw: &'a [u8],
    /// Prefix sum of compressed bytes per block (len = block_count + 1) for O(1) chunk compressed-size queries.
    block_comp_prefix: Vec<u64>,
    pub total_compressed_bytes: u64,
    pub total_uncompressed_bytes: u64,
    pub codec_block_counts: Vec<u64>,
}

impl<'a> UtocView<'a> {
    pub fn parse(buf: &'a [u8]) -> Result<Self, String> {
        Self::parse_with_prefix(buf, true)
    }

    /// Zero-copy parse without scanning all compression blocks for prefix sums (<1 ms even on 90 MB .utoc).
    pub fn parse_shallow(buf: &'a [u8]) -> Result<Self, String> {
        Self::parse_with_prefix(buf, false)
    }

    fn parse_with_prefix(buf: &'a [u8], compute_prefix: bool) -> Result<Self, String> {
        let header = UtocHeader::parse(buf)?;
        let mut off = header.header_size as usize;
        if off > buf.len() {
            return Err(format!("header_size {off} exceeds file size {}", buf.len()));
        }

        let n = header.entry_count as usize;
        let ids_bytes = n.checked_mul(12).ok_or("entry_count overflow")?;
        let chunk_ids_raw = buf
            .get(off..off + ids_bytes)
            .ok_or("EOF reading ChunkIds")?;
        off += ids_bytes;

        let ol_bytes = n.checked_mul(10).ok_or("offset_lengths overflow")?;
        let offset_lengths_raw = buf
            .get(off..off + ol_bytes)
            .ok_or("EOF reading ChunkOffsetLengths")?;
        off += ol_bytes;

        // Perfect hash seeds + overflow indices (v6+)
        if header.version >= 6 {
            let seeds_bytes = (header.perfect_hash_seeds_count as usize)
                .checked_mul(4)
                .ok_or("seeds overflow")?;
            let ov_bytes = (header.overflow_count as usize)
                .checked_mul(4)
                .ok_or("overflow_count overflow")?;
            off = off
                .checked_add(seeds_bytes)
                .and_then(|v| v.checked_add(ov_bytes))
                .ok_or("hash table offset overflow")?;
            if off > buf.len() {
                return Err("EOF skipping perfect hash tables".into());
            }
        }

        let b_count = header.compressed_block_count as usize;
        let block_stride = header.compressed_block_entry_size as usize;
        if block_stride < 12 {
            return Err(format!("invalid compressed_block_entry_size {block_stride}"));
        }
        let blocks_bytes = b_count
            .checked_mul(block_stride)
            .ok_or("blocks size overflow")?;
        let blocks_raw = buf
            .get(off..off + blocks_bytes)
            .ok_or("EOF reading CompressionBlocks")?;
        off += blocks_bytes;

        let m_count = header.compression_method_count as usize;
        let m_len = header.compression_method_name_len as usize;
        let mut compression_methods = Vec::with_capacity(m_count);
        for _ in 0..m_count {
            let slice = buf
                .get(off..off + m_len)
                .ok_or("EOF reading CompressionMethods")?;
            let z = slice.iter().position(|&b| b == 0).unwrap_or(slice.len());
            compression_methods.push(String::from_utf8_lossy(&slice[..z]).into_owned());
            off += m_len;
        }

        if header.is_signed() {
            let hs_slice = buf
                .get(off..off + 4)
                .ok_or("EOF reading signature hash size")?;
            let hash_size = u32::from_le_bytes(hs_slice.try_into().unwrap()) as usize;
            let sig_skip = 4usize
                .saturating_add(hash_size.saturating_mul(2))
                .saturating_add(b_count.saturating_mul(20));
            off = off
                .checked_add(sig_skip)
                .ok_or("signature section overflow")?;
            if off > buf.len() {
                return Err("EOF skipping signature section".into());
            }
        }

        let dir_size = header.directory_index_size as usize;
        let dir_index_raw = if dir_size > 0 && !header.is_encrypted() {
            let s = buf
                .get(off..off + dir_size)
                .ok_or("EOF reading DirectoryIndex")?;
            s
        } else {
            &[]
        };

        // Single linear pass over compression blocks for totals + O(1) prefix sums (skipped in shallow mode)
        let mut block_comp_prefix = if compute_prefix {
            let mut v = Vec::with_capacity(b_count + 1);
            v.push(0u64);
            v
        } else {
            Vec::new()
        };
        let mut total_compressed_bytes = 0u64;
        let mut total_uncompressed_bytes = 0u64;
        // Method 0 is "None" (uncompressed), 1..=m_count index into compression_methods
        let mut codec_block_counts = vec![0u64; m_count + 1];

        if compute_prefix {
            for i in 0..b_count {
                let b = CompressedBlockEntry::decode(&blocks_raw[i * block_stride..]);
                total_compressed_bytes += b.compressed_size as u64;
                total_uncompressed_bytes += b.uncompressed_size as u64;
                block_comp_prefix.push(total_compressed_bytes);
                let mi = b.compression_method_index as usize;
                if mi < codec_block_counts.len() {
                    codec_block_counts[mi] += 1;
                }
            }
        }

        Ok(Self {
            header,
            chunk_ids_raw,
            offset_lengths_raw,
            blocks_raw,
            block_stride,
            compression_methods,
            dir_index_raw,
            block_comp_prefix,
            total_compressed_bytes,
            total_uncompressed_bytes,
            codec_block_counts,
        })
    }

    #[inline]
    pub fn chunk_id(&self, idx: usize) -> Option<IoChunkId> {
        let o = idx.checked_mul(12)?;
        let s = self.chunk_ids_raw.get(o..o + 12)?;
        let mut raw = [0u8; 12];
        raw.copy_from_slice(s);
        Some(IoChunkId { raw })
    }

    #[inline]
    pub fn offset_length(&self, idx: usize) -> Option<OffsetAndLength> {
        let o = idx.checked_mul(10)?;
        let s = self.offset_lengths_raw.get(o..o + 10)?;
        Some(OffsetAndLength::decode(s))
    }

    #[inline]
    pub fn block(&self, idx: usize) -> Option<CompressedBlockEntry> {
        let o = idx.checked_mul(self.block_stride)?;
        let s = self.blocks_raw.get(o..o + 12)?;
        Some(CompressedBlockEntry::decode(s))
    }

    /// Estimate exact compressed bytes for a chunk in O(1) using compression block prefix sums.
    pub fn chunk_compressed_bytes(&self, ol: OffsetAndLength) -> u64 {
        let bs = self.header.compression_block_size as u64;
        if ol.length == 0 || bs == 0 || self.block_comp_prefix.len() <= 1 {
            return ol.length;
        }
        let max_blk = self.block_comp_prefix.len() - 2;
        let b0 = ((ol.offset / bs) as usize).min(max_blk);
        let b1 = (((ol.offset + ol.length - 1) / bs) as usize).min(max_blk);

        if b0 == b1 {
            let blk = self.block(b0).unwrap();
            if blk.uncompressed_size == 0 || ol.length >= blk.uncompressed_size as u64 {
                return blk.compressed_size as u64;
            }
            return ((ol.length as u128 * blk.compressed_size as u128)
                / (blk.uncompressed_size as u128)) as u64;
        }

        let mut total = 0u64;
        // First boundary block
        let blk0 = self.block(b0).unwrap();
        let off_in_b0 = ol.offset % bs;
        if off_in_b0 == 0 || blk0.uncompressed_size == 0 {
            total += blk0.compressed_size as u64;
        } else {
            let part = (blk0.uncompressed_size as u64).saturating_sub(off_in_b0);
            total += ((part as u128 * blk0.compressed_size as u128)
                / (blk0.uncompressed_size as u128)) as u64;
        }
        // Full interior blocks in O(1)
        if b1 > b0 + 1 {
            total += self.block_comp_prefix[b1] - self.block_comp_prefix[b0 + 1];
        }
        // Last boundary block
        let blk1 = self.block(b1).unwrap();
        let end_in_b1 = ((ol.offset + ol.length - 1) % bs) + 1;
        if blk1.uncompressed_size == 0 || end_in_b1 >= blk1.uncompressed_size as u64 {
            total += blk1.compressed_size as u64;
        } else {
            total += ((end_in_b1 as u128 * blk1.compressed_size as u128)
                / (blk1.uncompressed_size as u128)) as u64;
        }
        total
    }

    pub fn parse_directory(&self) -> Result<DirectoryIndex<'a>, String> {
        parse_directory_index(self.dir_index_raw)
    }
}

pub struct DirectoryIndex<'a> {
    pub mount_point: Cow<'a, str>,
    dirs: Vec<DirNode>,
    files: Vec<FileNode>,
    strings: Vec<Cow<'a, str>>,
}

fn read_fstring_cow<'a>(buf: &'a [u8], off: &mut usize) -> Result<Cow<'a, str>, String> {
    if *off + 4 > buf.len() {
        return Err("EOF reading FString len".into());
    }
    let len = i32::from_le_bytes(buf[*off..*off + 4].try_into().unwrap());
    *off += 4;
    if len == 0 {
        return Ok(Cow::Borrowed(""));
    }
    if len > 0 {
        let bl = len as usize;
        let slice = buf.get(*off..*off + bl).ok_or("EOF reading ASCII FString")?;
        *off += bl;
        let trimmed = if slice.last() == Some(&0) {
            &slice[..slice.len() - 1]
        } else {
            slice
        };
        Ok(String::from_utf8_lossy(trimmed))
    } else {
        let chars = (-len) as usize;
        let bl = chars.checked_mul(2).ok_or("UTF-16 FString overflow")?;
        let slice = buf
            .get(*off..*off + bl)
            .ok_or("EOF reading UTF-16 FString")?;
        *off += bl;
        let mut u16s = Vec::with_capacity(chars);
        for c in slice.chunks_exact(2) {
            u16s.push(u16::from_le_bytes([c[0], c[1]]));
        }
        if u16s.last() == Some(&0) {
            u16s.pop();
        }
        Ok(Cow::Owned(String::from_utf16_lossy(&u16s)))
    }
}

fn parse_directory_index<'a>(buf: &'a [u8]) -> Result<DirectoryIndex<'a>, String> {
    if buf.is_empty() {
        return Ok(DirectoryIndex {
            mount_point: Cow::Borrowed(""),
            dirs: Vec::new(),
            files: Vec::new(),
            strings: Vec::new(),
        });
    }
    let mut off = 0usize;
    let mount_point = read_fstring_cow(buf, &mut off)?;
    if off + 4 > buf.len() {
        return Err("EOF reading dir_count".into());
    }
    let dir_count = u32::from_le_bytes(buf[off..off + 4].try_into().unwrap()) as usize;
    off += 4;
    let dirs_bytes = dir_count.checked_mul(16).ok_or("dir_count overflow")?;
    if off + dirs_bytes > buf.len() {
        return Err("EOF reading dir nodes".into());
    }
    let mut dirs = Vec::with_capacity(dir_count);
    for _ in 0..dir_count {
        dirs.push(DirNode {
            name: u32::from_le_bytes(buf[off..off + 4].try_into().unwrap()),
            first_child: u32::from_le_bytes(buf[off + 4..off + 8].try_into().unwrap()),
            next_sibling: u32::from_le_bytes(buf[off + 8..off + 12].try_into().unwrap()),
            first_file: u32::from_le_bytes(buf[off + 12..off + 16].try_into().unwrap()),
        });
        off += 16;
    }

    if off + 4 > buf.len() {
        return Err("EOF reading file_count".into());
    }
    let file_count = u32::from_le_bytes(buf[off..off + 4].try_into().unwrap()) as usize;
    off += 4;
    let files_bytes = file_count.checked_mul(12).ok_or("file_count overflow")?;
    if off + files_bytes > buf.len() {
        return Err("EOF reading file nodes".into());
    }
    let mut files = Vec::with_capacity(file_count);
    for _ in 0..file_count {
        files.push(FileNode {
            name: u32::from_le_bytes(buf[off..off + 4].try_into().unwrap()),
            next_file: u32::from_le_bytes(buf[off + 4..off + 8].try_into().unwrap()),
            user_data: u32::from_le_bytes(buf[off + 8..off + 12].try_into().unwrap()),
        });
        off += 12;
    }

    if off + 4 > buf.len() {
        return Err("EOF reading string_count".into());
    }
    let str_count = u32::from_le_bytes(buf[off..off + 4].try_into().unwrap()) as usize;
    off += 4;
    let mut strings = Vec::with_capacity(str_count);
    for _ in 0..str_count {
        strings.push(read_fstring_cow(buf, &mut off)?);
    }

    Ok(DirectoryIndex {
        mount_point,
        dirs,
        files,
        strings,
    })
}

impl<'a> DirectoryIndex<'a> {
    pub fn file_count(&self) -> usize {
        self.files.len()
    }

    /// Walk every file in the directory tree using a single reusable path buffer (0 allocs per file).
    pub fn for_each_file<F>(&self, mut cb: F)
    where
        F: FnMut(&str, u32),
    {
        if self.dirs.is_empty() {
            return;
        }
        let mut path_buf = String::with_capacity(256);
        // Iterative DFS stack: (dir_idx, saved_len_before_dir, entering)
        let mut stack: Vec<(usize, usize, bool)> = Vec::with_capacity(64);
        stack.push((0, 0, true));

        while let Some((dir_idx, saved_len, entering)) = stack.pop() {
            if !entering {
                path_buf.truncate(saved_len);
                continue;
            }
            let Some(&d) = self.dirs.get(dir_idx) else {
                continue;
            };
            let prev_len = path_buf.len();
            if d.name != u32::MAX {
                if let Some(seg) = self.strings.get(d.name as usize) {
                    path_buf.push_str(seg);
                    path_buf.push('/');
                }
            }
            // Push exit marker before children
            stack.push((dir_idx, prev_len, false));

            // Emit files in this directory
            let dir_len = path_buf.len();
            let mut fi = d.first_file;
            let mut guard = 0usize;
            while fi != u32::MAX && guard <= self.files.len() {
                guard += 1;
                let Some(&fe) = self.files.get(fi as usize) else {
                    break;
                };
                if let Some(fname) = self.strings.get(fe.name as usize) {
                    path_buf.push_str(fname);
                    cb(&path_buf, fe.user_data);
                    path_buf.truncate(dir_len);
                }
                fi = fe.next_file;
            }

            // Collect children and push in reverse so DFS visits them in natural order
            let mut children = Vec::new();
            let mut ci = d.first_child;
            let mut cguard = 0usize;
            while ci != u32::MAX && cguard <= self.dirs.len() {
                cguard += 1;
                children.push(ci as usize);
                ci = match self.dirs.get(ci as usize) {
                    Some(cd) => cd.next_sibling,
                    None => u32::MAX,
                };
            }
            for &c in children.iter().rev() {
                stack.push((c, dir_len, true));
            }
        }
    }
}

#[derive(Debug, Default, Clone)]
pub struct DirStats {
    pub files: u64,
    pub compressed_bytes: u64,
    pub uncompressed_bytes: u64,
}

#[derive(Debug, Clone)]
pub struct FindMatch {
    pub path: String,
    pub toc_index: u32,
    pub chunk_id_u64: u64,
    pub chunk_type: &'static str,
    pub offset: u64,
    pub compressed_bytes: u64,
    pub uncompressed_bytes: u64,
}

#[inline]
fn contains_ascii_ci(hay: &str, needle_lower: &[u8]) -> bool {
    if needle_lower.is_empty() {
        return true;
    }
    let hb = hay.as_bytes();
    let nlen = needle_lower.len();
    if nlen > hb.len() {
        return false;
    }
    let first = needle_lower[0];
    let last = needle_lower[nlen - 1];
    let end = hb.len() - nlen + 1;
    for i in 0..end {
        if hb[i].to_ascii_lowercase() == first && hb[i + nlen - 1].to_ascii_lowercase() == last {
            let mut ok = true;
            for j in 1..nlen - 1 {
                if hb[i + j].to_ascii_lowercase() != needle_lower[j] {
                    ok = false;
                    break;
                }
            }
            if ok {
                return true;
            }
        }
    }
    false
}

/// Top-level breakdown key: 3 segments under `ShooterGame/Content/` or `Engine/Content/`
/// (e.g. `ShooterGame/Content/Maps`, `ShooterGame/Content/PrimalEarth`), otherwise first 2 segments.
fn top_dir_bucket(p: &str) -> &str {
    let target_slashes = if p.starts_with("ShooterGame/Content/") || p.starts_with("Engine/Content/") {
        3
    } else {
        2
    };
    let mut slashes = 0usize;
    let mut last_slash = None;
    for (idx, b) in p.bytes().enumerate() {
        if b == b'/' {
            slashes += 1;
            last_slash = Some(idx);
            if slashes == target_slashes {
                return &p[..idx];
            }
        }
    }
    if let Some(s) = last_slash {
        &p[..s]
    } else {
        "<root>"
    }
}

pub fn search_utoc(view: &UtocView<'_>, patterns: &[String], limit: usize) -> Result<(usize, Vec<FindMatch>), String> {
    if view.header.is_encrypted() {
        return Err("directory index is encrypted; cannot search paths".into());
    }
    let dir = view.parse_directory()?;
    let lowered: Vec<Vec<u8>> = patterns
        .iter()
        .map(|p| p.as_bytes().iter().map(|b| b.to_ascii_lowercase()).collect())
        .collect();

    let mut total_matches = 0usize;
    let mut results = Vec::new();
    dir.for_each_file(|full_path, toc_idx| {
        if lowered.iter().all(|pat| contains_ascii_ci(full_path, pat)) {
            total_matches += 1;
            if results.len() < limit {
                let id = view.chunk_id(toc_idx as usize);
                let ol = view.offset_length(toc_idx as usize);
                let (chunk_id_u64, chunk_type) = match id {
                    Some(cid) => (cid.id_u64(), cid.type_name()),
                    None => (0, "Unknown"),
                };
                let (offset, uncomp, comp) = match ol {
                    Some(o) => (o.offset, o.length, view.chunk_compressed_bytes(o)),
                    None => (0, 0, 0),
                };
                results.push(FindMatch {
                    path: full_path.to_string(),
                    toc_index: toc_idx,
                    chunk_id_u64,
                    chunk_type,
                    offset,
                    compressed_bytes: comp,
                    uncompressed_bytes: uncomp,
                });
            }
        }
    });
    Ok((total_matches, results))
}

fn fmt_bytes_human(b: u64) -> String {
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    const KIB: f64 = 1024.0;
    if b as f64 >= GIB {
        format!("{:.2} GB", b as f64 / GIB)
    } else if b as f64 >= MIB {
        format!("{:.2} MB", b as f64 / MIB)
    } else if b as f64 >= KIB {
        format!("{:.1} KB", b as f64 / KIB)
    } else {
        format!("{b} B")
    }
}

pub fn run_utoc_summary(path: &Path) -> Result<(), String> {
    let t0 = Instant::now();
    let mmap = MmapFile::open(path)?;
    let view = UtocView::parse(mmap.as_slice())?;
    let h = &view.header;

    let mut type_counts: BTreeMap<&'static str, u64> = BTreeMap::new();
    for i in 0..(h.entry_count as usize) {
        if let Some(cid) = view.chunk_id(i) {
            *type_counts.entry(cid.type_name()).or_insert(0) += 1;
        }
    }

    let mut dir_buckets: BTreeMap<String, DirStats> = BTreeMap::new();
    let mut indexed_files = 0usize;
    let mut mount_point = String::new();
    if !h.is_encrypted() && h.directory_index_size > 0 {
        let dir = view.parse_directory()?;
        indexed_files = dir.file_count();
        mount_point = dir.mount_point.to_string();
        dir.for_each_file(|full_path, toc_idx| {
            let bucket = top_dir_bucket(full_path);
            let entry = if let Some(e) = dir_buckets.get_mut(bucket) {
                e
            } else {
                dir_buckets.entry(bucket.to_string()).or_default()
            };
            entry.files += 1;
            if let Some(ol) = view.offset_length(toc_idx as usize) {
                entry.uncompressed_bytes += ol.length;
                entry.compressed_bytes += view.chunk_compressed_bytes(ol);
            }
        });
    }

    let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
    let ratio = if view.total_uncompressed_bytes > 0 {
        (view.total_compressed_bytes as f64 / view.total_uncompressed_bytes as f64) * 100.0
    } else {
        0.0
    };

    let mut codec_parts = Vec::new();
    if let Some(&none_cnt) = view.codec_block_counts.first() {
        if none_cnt > 0 {
            codec_parts.push(format!("None({none_cnt})"));
        }
    }
    for (i, m) in view.compression_methods.iter().enumerate() {
        let cnt = view.codec_block_counts.get(i + 1).copied().unwrap_or(0);
        codec_parts.push(format!("{m}({cnt})"));
    }
    if codec_parts.is_empty() {
        codec_parts.push("None".into());
    }

    let part_sz_str = if h.partition_size >= (1u64 << 60) {
        "unbounded".into()
    } else {
        fmt_bytes_human(h.partition_size)
    };
    println!("=== UTOC SUMMARY: {} ({:.1} ms) ===", path.display(), elapsed_ms);
    println!(
        "  version=v{}  container_id=0x{:016X}  toc_size={}  partitions={} (part_sz={})",
        h.version,
        h.container_id,
        fmt_bytes_human(mmap.as_slice().len() as u64),
        h.partition_count,
        part_sz_str
    );
    println!(
        "  chunks={}  blocks={} (blk_sz={} KB)  indexed_files={}  mount=\"{}\"",
        h.entry_count,
        h.compressed_block_count,
        h.compression_block_size / 1024,
        indexed_files,
        mount_point
    );
    println!(
        "  flags: compressed={} encrypted={} signed={} indexed={} (0x{:02X})",
        h.is_compressed(),
        h.is_encrypted(),
        h.is_signed(),
        h.is_indexed(),
        h.container_flags
    );
    println!("  codecs: {}", codec_parts.join(", "));
    println!(
        "  payload: compressed={} ({:.3} GB)  uncompressed={} ({:.3} GB)  ratio={:.1}%",
        fmt_bytes_human(view.total_compressed_bytes),
        view.total_compressed_bytes as f64 / (1024.0 * 1024.0 * 1024.0),
        fmt_bytes_human(view.total_uncompressed_bytes),
        view.total_uncompressed_bytes as f64 / (1024.0 * 1024.0 * 1024.0),
        ratio
    );

    let mut types_sorted: Vec<(&'static str, u64)> = type_counts.into_iter().collect();
    types_sorted.sort_by(|a, b| b.1.cmp(&a.1));
    let type_line: Vec<String> = types_sorted
        .iter()
        .map(|(t, c)| format!("{t}={c}"))
        .collect();
    println!("  chunk_types: {}", type_line.join("  "));

    if !dir_buckets.is_empty() {
        let mut dirs_sorted: Vec<(String, DirStats)> = dir_buckets.into_iter().collect();
        dirs_sorted.sort_by(|a, b| b.1.compressed_bytes.cmp(&a.1.compressed_bytes));
        println!("  top_dirs ({} buckets, top 15 by compressed size):", dirs_sorted.len());
        for (name, st) in dirs_sorted.iter().take(15) {
            println!(
                "    {:<38} files={:<7} comp={:<10} uncomp={}",
                name,
                st.files,
                fmt_bytes_human(st.compressed_bytes),
                fmt_bytes_human(st.uncompressed_bytes)
            );
        }
    } else if h.is_encrypted() {
        println!("  top_dirs: (directory index encrypted)");
    }

    Ok(())
}

pub fn run_utoc_find(path: &Path, patterns: &[String], limit: usize) -> Result<(), String> {
    let t0 = Instant::now();
    let mmap = MmapFile::open(path)?;
    let view = UtocView::parse(mmap.as_slice())?;
    let (total, matches) = search_utoc(&view, patterns, limit)?;
    let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;

    println!(
        "=== UTOC FIND [{}] in {} ({} matches, showing {}, {:.1} ms) ===",
        patterns.join(" "),
        path.file_name().and_then(|s| s.to_str()).unwrap_or("utoc"),
        total,
        matches.len(),
        elapsed_ms
    );
    for m in &matches {
        println!(
            "  id=0x{:016X} idx={:<6} off=0x{:010X} comp={:<10} uncomp={:<10} {:<16} {}",
            m.chunk_id_u64,
            m.toc_index,
            m.offset,
            m.compressed_bytes,
            m.uncompressed_bytes,
            m.chunk_type,
            m.path
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_fstring(out: &mut Vec<u8>, s: &str) {
        if s.is_empty() {
            out.extend_from_slice(&0i32.to_le_bytes());
            return;
        }
        out.extend_from_slice(&((s.len() + 1) as i32).to_le_bytes());
        out.extend_from_slice(s.as_bytes());
        out.push(0);
    }

    fn build_synthetic_utoc() -> Vec<u8> {
        // 2 chunks, 2 compression blocks (64 KiB each), 1 codec ("Oodle"), 2 directory files.
        let mut dir = Vec::new();
        write_fstring(&mut dir, "../../../");
        // 3 dirs: 0=root(None), 1="ShooterGame", 2="Content"
        dir.extend_from_slice(&3u32.to_le_bytes());
        // dir 0: name=MAX, first_child=1, next_sibling=MAX, first_file=MAX
        for v in [u32::MAX, 1, u32::MAX, u32::MAX] {
            dir.extend_from_slice(&v.to_le_bytes());
        }
        // dir 1 ("ShooterGame"): name=0, first_child=2, next_sibling=MAX, first_file=MAX
        for v in [0u32, 2, u32::MAX, u32::MAX] {
            dir.extend_from_slice(&v.to_le_bytes());
        }
        // dir 2 ("Content"): name=1, first_child=MAX, next_sibling=MAX, first_file=0
        for v in [1u32, u32::MAX, u32::MAX, 0] {
            dir.extend_from_slice(&v.to_le_bytes());
        }
        // 2 files: file 0 ("TheIsland_WP.umap" -> toc 0), file 1 ("Rex.uasset" -> toc 1)
        dir.extend_from_slice(&2u32.to_le_bytes());
        for v in [2u32, 1, 0] {
            dir.extend_from_slice(&v.to_le_bytes());
        }
        for v in [3u32, u32::MAX, 1] {
            dir.extend_from_slice(&v.to_le_bytes());
        }
        // 4 strings
        dir.extend_from_slice(&4u32.to_le_bytes());
        write_fstring(&mut dir, "ShooterGame");
        write_fstring(&mut dir, "Content");
        write_fstring(&mut dir, "TheIsland_WP.umap");
        write_fstring(&mut dir, "Rex.uasset");

        let mut hdr = [0u8; 144];
        hdr[0..16].copy_from_slice(&UTOC_MAGIC);
        hdr[0x10] = 8; // version v8
        hdr[0x14..0x18].copy_from_slice(&144u32.to_le_bytes());
        hdr[0x18..0x1C].copy_from_slice(&2u32.to_le_bytes()); // entry_count
        hdr[0x1C..0x20].copy_from_slice(&2u32.to_le_bytes()); // compressed_block_count
        hdr[0x20..0x24].copy_from_slice(&12u32.to_le_bytes()); // block_entry_size
        hdr[0x24..0x28].copy_from_slice(&1u32.to_le_bytes()); // compression_method_count
        hdr[0x28..0x2C].copy_from_slice(&32u32.to_le_bytes()); // method_name_len
        hdr[0x2C..0x30].copy_from_slice(&65536u32.to_le_bytes()); // compression_block_size
        hdr[0x30..0x34].copy_from_slice(&(dir.len() as u32).to_le_bytes());
        hdr[0x34..0x38].copy_from_slice(&1u32.to_le_bytes()); // partition_count
        hdr[0x38..0x40].copy_from_slice(&0x1122334455667788u64.to_le_bytes());
        hdr[0x50] = CONTAINER_FLAG_COMPRESSED | CONTAINER_FLAG_INDEXED;
        hdr[0x54..0x58].copy_from_slice(&1u32.to_le_bytes()); // perfect_hash_seeds_count
        hdr[0x58..0x60].copy_from_slice(&1_000_000u64.to_le_bytes()); // partition_size
        hdr[0x60..0x64].copy_from_slice(&0u32.to_le_bytes()); // overflow_count

        let mut out = Vec::new();
        out.extend_from_slice(&hdr);

        // 2 ChunkIds (12B each)
        let mut id0 = [0u8; 12];
        id0[0..8].copy_from_slice(&0xAAAABBBBCCCCDDDDu64.to_le_bytes());
        id0[11] = 1; // ExportBundleData
        let mut id1 = [0u8; 12];
        id1[0..8].copy_from_slice(&0x1111222233334444u64.to_le_bytes());
        id1[11] = 2; // BulkData
        out.extend_from_slice(&id0);
        out.extend_from_slice(&id1);

        // 2 OffsetAndLength (10B each, big-endian 5B + 5B)
        let enc_ol = |off: u64, len: u64| -> [u8; 10] {
            [
                ((off >> 32) & 0xff) as u8,
                ((off >> 24) & 0xff) as u8,
                ((off >> 16) & 0xff) as u8,
                ((off >> 8) & 0xff) as u8,
                (off & 0xff) as u8,
                ((len >> 32) & 0xff) as u8,
                ((len >> 24) & 0xff) as u8,
                ((len >> 16) & 0xff) as u8,
                ((len >> 8) & 0xff) as u8,
                (len & 0xff) as u8,
            ]
        };
        out.extend_from_slice(&enc_ol(0, 65536));
        out.extend_from_slice(&enc_ol(65536, 40000));

        // 1 perfect hash seed
        out.extend_from_slice(&0i32.to_le_bytes());

        // 2 CompressedBlockEntry (12B each)
        let enc_blk = |off: u64, comp: u32, uncomp: u32, m: u8| -> [u8; 12] {
            [
                (off & 0xff) as u8,
                ((off >> 8) & 0xff) as u8,
                ((off >> 16) & 0xff) as u8,
                ((off >> 24) & 0xff) as u8,
                ((off >> 32) & 0xff) as u8,
                (comp & 0xff) as u8,
                ((comp >> 8) & 0xff) as u8,
                ((comp >> 16) & 0xff) as u8,
                (uncomp & 0xff) as u8,
                ((uncomp >> 8) & 0xff) as u8,
                ((uncomp >> 16) & 0xff) as u8,
                m,
            ]
        };
        out.extend_from_slice(&enc_blk(0, 20000, 65536, 1));
        out.extend_from_slice(&enc_blk(20000, 15000, 40000, 1));

        // 1 Compression method name (32B)
        let mut mname = [0u8; 32];
        mname[..5].copy_from_slice(b"Oodle");
        out.extend_from_slice(&mname);

        // Directory index
        out.extend_from_slice(&dir);
        out
    }

    #[test]
    fn parses_utoc_v8_and_searches_directory() {
        let raw = build_synthetic_utoc();
        let view = UtocView::parse(&raw).expect("parse utoc");
        assert_eq!(view.header.version, 8);
        assert_eq!(view.header.entry_count, 2);
        assert_eq!(view.header.compressed_block_count, 2);
        assert_eq!(view.compression_methods, vec!["Oodle"]);
        assert_eq!(view.total_compressed_bytes, 35_000);
        assert_eq!(view.total_uncompressed_bytes, 105_536);

        let (total, hits) = search_utoc(&view, &["theisland".into()], 10).expect("search");
        assert_eq!(total, 1);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].path, "ShooterGame/Content/TheIsland_WP.umap");
        assert_eq!(hits[0].chunk_id_u64, 0xAAAABBBBCCCCDDDD);
        assert_eq!(hits[0].chunk_type, "ExportBundleData");
        assert_eq!(hits[0].compressed_bytes, 20_000);
        assert_eq!(hits[0].uncompressed_bytes, 65_536);
    }
}

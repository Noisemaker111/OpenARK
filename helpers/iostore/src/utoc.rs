//! Full UE 5.8.3 IoStore v8 (`.utoc`) parser + perfect-hash chunk lookup.
//!
//! Adapted from `asa-iostore/src/utoc.rs` (the full-featured original) merged
//! with the fail-closed validation of the `ark-ue-bridge` copy: every section
//! read is bounds-checked (the ASA original panicked on truncated input), the
//! header rejects a zero/oversized compression block size and encrypted
//! containers, and lookup falls back to a linear scan when a legacy TOC omits
//! perfect-hash seeds. Valid-input offsets, hash math and section layout are
//! identical to both originals.

use std::fmt;
use std::path::Path;

pub use crate::hash::build_perfect_hash_reordered;

pub const UTOC_MAGIC: [u8; 16] = *b"-==--==--==--==-";
pub const UTOC_HEADER_SIZE: u32 = 144;
/// First `.utoc` version carrying `PerfectHashSeeds` + `OverflowIndices`.
pub const UTOC_VERSION_PERFECT_HASH: u8 = 6;
pub const UTOC_VERSION_V8: u8 = 8; // EIoStoreTocVersion::ReplaceIoChunkHashWithIoHash
pub const COMPRESSED_BLOCK_ENTRY_SIZE: u32 = 12;
pub const COMPRESSION_METHOD_NAME_LEN: u32 = 32;
pub const DEFAULT_COMPRESSION_BLOCK_SIZE: u32 = 65_536;

pub const CONTAINER_FLAG_COMPRESSED: u8 = 1 << 0;
pub const CONTAINER_FLAG_ENCRYPTED: u8 = 1 << 1;
pub const CONTAINER_FLAG_SIGNED: u8 = 1 << 2;
pub const CONTAINER_FLAG_INDEXED: u8 = 1 << 3;

/// Exact UE 5.8.3 `FIoStoreTocResource::HashChunkIdWithSeed` FNV-1a 64-bit basis/prime.
pub const FNV1A_64_OFFSET_BASIS: u64 = 0xCBF2_9CE4_8422_2325;
pub const FNV1A_64_PRIME: u64 = 0x0000_0100_0000_01B3;

/// Hard safety cap for a single decompressed IoStore block (16 MiB).
pub const MAX_SAFE_DECOMPRESSED_BLOCK_BYTES: usize = 16 * 1024 * 1024;

/// Fail-closed TOC parse errors (hand-written `Display`/`Error`, zero deps).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    Truncated(&'static str),
    InvalidHeader(&'static str),
    Encrypted,
    InvalidCompressionBlockSize(u32),
    UnsupportedCompressionMethod(String),
    Io(String),
    Message(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Truncated(s) => write!(f, "truncated .utoc section: {s}"),
            Self::InvalidHeader(m) => write!(f, "invalid .utoc header: {m}"),
            Self::Encrypted => write!(f, "encrypted IoStore container is not supported without AES key"),
            Self::InvalidCompressionBlockSize(n) => write!(f, "invalid .utoc compression block size: {n}"),
            Self::UnsupportedCompressionMethod(m) => {
                write!(f, "unsupported IoStore compression method (no decompressor): {m:?}")
            }
            Self::Io(m) => write!(f, "IoStore I/O error: {m}"),
            Self::Message(m) => write!(f, "{m}"),
        }
    }
}

impl std::error::Error for Error {}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ChunkType {
    Invalid,
    ExportBundleData,
    BulkData,
    OptionalBulkData,
    MemoryMappedBulkData,
    ScriptObjects,
    ContainerHeader,
    ExternalFile,
    ShaderCodeLibrary,
    ShaderCode,
    PackageStoreEntry,
    DerivedData,
    EditorDerivedData,
    PackageResource,
    Unknown(u8),
}

/// Bridge-era name for [`ChunkType`].
pub type IoChunkType = ChunkType;

impl ChunkType {
    #[inline]
    pub const fn from_u8(v: u8) -> Self {
        match v {
            0 => Self::Invalid,
            1 => Self::ExportBundleData,
            2 => Self::BulkData,
            3 => Self::OptionalBulkData,
            4 => Self::MemoryMappedBulkData,
            5 => Self::ScriptObjects,
            6 => Self::ContainerHeader,
            7 => Self::ExternalFile,
            8 => Self::ShaderCodeLibrary,
            9 => Self::ShaderCode,
            10 => Self::PackageStoreEntry,
            11 => Self::DerivedData,
            12 => Self::EditorDerivedData,
            13 => Self::PackageResource,
            other => Self::Unknown(other),
        }
    }

    #[inline]
    pub const fn to_u8(self) -> u8 {
        match self {
            Self::Invalid => 0,
            Self::ExportBundleData => 1,
            Self::BulkData => 2,
            Self::OptionalBulkData => 3,
            Self::MemoryMappedBulkData => 4,
            Self::ScriptObjects => 5,
            Self::ContainerHeader => 6,
            Self::ExternalFile => 7,
            Self::ShaderCodeLibrary => 8,
            Self::ShaderCode => 9,
            Self::PackageStoreEntry => 10,
            Self::DerivedData => 11,
            Self::EditorDerivedData => 12,
            Self::PackageResource => 13,
            Self::Unknown(v) => v,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Invalid => "Invalid",
            Self::ExportBundleData => "ExportBundleData",
            Self::BulkData => "BulkData",
            Self::OptionalBulkData => "OptionalBulkData",
            Self::MemoryMappedBulkData => "MemoryMappedBulkData",
            Self::ScriptObjects => "ScriptObjects",
            Self::ContainerHeader => "ContainerHeader",
            Self::ExternalFile => "ExternalFile",
            Self::ShaderCodeLibrary => "ShaderCodeLibrary",
            Self::ShaderCode => "ShaderCode",
            Self::PackageStoreEntry => "PackageStoreEntry",
            Self::DerivedData => "DerivedData",
            Self::EditorDerivedData => "EditorDerivedData",
            Self::PackageResource => "PackageResource",
            Self::Unknown(_) => "Unknown",
        }
    }

    /// True if this chunk carries UE5 bulk payloads (`.ubulk`, `.uptnl`, or memory-mapped bulk).
    #[inline]
    pub const fn is_bulk_data(self) -> bool {
        matches!(
            self,
            Self::BulkData | Self::OptionalBulkData | Self::MemoryMappedBulkData
        )
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct IoChunkId {
    pub raw: [u8; 12],
}

impl IoChunkId {
    /// Zeroed `FIoChunkId::InvalidChunkId`.
    pub const INVALID: Self = Self { raw: [0u8; 12] };

    /// Constructs a UE 5.8.3 `FIoChunkId` (`CreateIoChunkId`).
    #[inline]
    pub fn new(chunk_id: u64, chunk_index: u16, chunk_type: ChunkType) -> Self {
        let mut raw = [0u8; 12];
        raw[0..8].copy_from_slice(&chunk_id.to_le_bytes());
        raw[8..10].copy_from_slice(&chunk_index.to_le_bytes());
        raw[11] = chunk_type.to_u8();
        Self { raw }
    }

    #[inline]
    pub const fn from_raw(raw: [u8; 12]) -> Self {
        Self { raw }
    }

    #[inline]
    pub fn is_valid(&self) -> bool {
        self.raw != [0u8; 12] && self.chunk_type() != ChunkType::Invalid
    }

    #[inline]
    pub fn chunk_id(&self) -> u64 {
        u64::from_le_bytes(self.raw[0..8].try_into().unwrap())
    }

    /// Fork-era alias for [`Self::chunk_id`] (asatool `crate::utoc` surface).
    #[inline]
    pub fn id_u64(&self) -> u64 {
        self.chunk_id()
    }

    /// Fork-era alias for `chunk_type().name()` (unknown types read `"Unknown"`).
    #[inline]
    pub fn type_name(&self) -> &'static str {
        self.chunk_type().name()
    }

    #[inline]
    pub fn chunk_index(&self) -> u16 {
        u16::from_le_bytes(self.raw[8..10].try_into().unwrap())
    }

    #[inline]
    pub const fn chunk_type_raw(&self) -> u8 {
        self.raw[11]
    }

    #[inline]
    pub const fn chunk_type(&self) -> ChunkType {
        ChunkType::from_u8(self.raw[11])
    }

    /// Returns a copy with byte 11 replaced by `chunk_type` (e.g. `BulkData` <-> `OptionalBulkData`).
    #[inline]
    pub const fn with_chunk_type(mut self, chunk_type: ChunkType) -> Self {
        self.raw[11] = chunk_type.to_u8();
        self
    }
}

impl fmt::Debug for IoChunkId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "IoChunkId(id={:#018x}, idx={}, type={:?})",
            self.chunk_id(),
            self.chunk_index(),
            self.chunk_type()
        )
    }
}

impl fmt::Display for IoChunkId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{:016x}:{}:{:?}",
            self.chunk_id(),
            self.chunk_index(),
            self.chunk_type()
        )
    }
}

/// Exact UE 5.8.3 `FIoStoreTocResource::HashChunkIdWithSeed` (verified 1152/1152 against pakchunk11-WindowsServer.utoc).
#[inline]
pub fn hash_chunk_id_with_seed(id: &IoChunkId, seed: i32) -> u64 {
    let mut hash: u64 = if seed == 0 { FNV1A_64_OFFSET_BASIS } else { seed as u64 };
    for &byte in &id.raw {
        hash = hash.wrapping_mul(FNV1A_64_PRIME) ^ u64::from(byte);
    }
    hash
}

/// O(1) perfect-hash + overflow lookup matching UE 5.8.3 `FindChunkIndex`, with a
/// linear fallback when a legacy/synthetic TOC omits perfect-hash seeds. Overflow
/// indices are bounds-checked (fail-closed instead of the ASA original's panic).
pub fn lookup_chunk_index(
    chunk_ids: &[IoChunkId],
    perfect_hash_seeds: &[i32],
    overflow_indices: &[u32],
    id: &IoChunkId,
) -> Option<usize> {
    let entry_count = chunk_ids.len();
    if entry_count == 0 {
        return None;
    }
    if !perfect_hash_seeds.is_empty() {
        let bucket = (hash_chunk_id_with_seed(id, 0) % (perfect_hash_seeds.len() as u64)) as usize;
        let seed = perfect_hash_seeds[bucket];
        if seed != 0 {
            // Single-entry bucket: negative seed encodes -(slot + 1) without i32 overflow.
            let slot = if seed < 0 {
                usize::try_from(-i64::from(seed) - 1).ok()
            } else {
                Some((hash_chunk_id_with_seed(id, seed) % (entry_count as u64)) as usize)
            };
            if let Some(slot) = slot {
                if slot < entry_count && chunk_ids[slot] == *id {
                    return Some(slot);
                }
            }
        }
        for &ov in overflow_indices {
            let idx = ov as usize;
            if idx < entry_count && chunk_ids[idx] == *id {
                return Some(idx);
            }
        }
        None
    } else {
        chunk_ids.iter().position(|c| c == id)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OffsetAndLength {
    pub offset: u64,
    pub length: u64,
}

impl OffsetAndLength {
    pub fn decode(b: &[u8]) -> Self {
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

    #[inline]
    pub const fn encode(self) -> [u8; 10] {
        [
            ((self.offset >> 32) & 0xff) as u8,
            ((self.offset >> 24) & 0xff) as u8,
            ((self.offset >> 16) & 0xff) as u8,
            ((self.offset >> 8) & 0xff) as u8,
            (self.offset & 0xff) as u8,
            ((self.length >> 32) & 0xff) as u8,
            ((self.length >> 24) & 0xff) as u8,
            ((self.length >> 16) & 0xff) as u8,
            ((self.length >> 8) & 0xff) as u8,
            (self.length & 0xff) as u8,
        ]
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompressedBlockEntry {
    pub offset: u64,
    pub compressed_size: u32,
    pub uncompressed_size: u32,
    pub compression_method_index: u8,
}

impl CompressedBlockEntry {
    pub fn decode(b: &[u8]) -> Self {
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

    #[inline]
    pub const fn encode(self) -> [u8; 12] {
        [
            (self.offset & 0xff) as u8,
            ((self.offset >> 8) & 0xff) as u8,
            ((self.offset >> 16) & 0xff) as u8,
            ((self.offset >> 24) & 0xff) as u8,
            ((self.offset >> 32) & 0xff) as u8,
            (self.compressed_size & 0xff) as u8,
            ((self.compressed_size >> 8) & 0xff) as u8,
            ((self.compressed_size >> 16) & 0xff) as u8,
            (self.uncompressed_size & 0xff) as u8,
            ((self.uncompressed_size >> 8) & 0xff) as u8,
            ((self.uncompressed_size >> 16) & 0xff) as u8,
            self.compression_method_index,
        ]
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TocEntryMeta {
    pub io_hash: [u8; 20],
    pub flags: u8,
}

#[derive(Debug, Clone, PartialEq, Eq)]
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
    pub encryption_key_guid: [u8; 16],
    pub container_flags: u8,
    pub perfect_hash_seeds_count: u32,
    pub partition_size: u64,
    pub overflow_count: u32,
}

impl UtocHeader {
    #[inline]
    pub const fn is_compressed(&self) -> bool {
        (self.container_flags & CONTAINER_FLAG_COMPRESSED) != 0
    }
    #[inline]
    pub const fn is_encrypted(&self) -> bool {
        (self.container_flags & CONTAINER_FLAG_ENCRYPTED) != 0
    }
    #[inline]
    pub const fn is_signed(&self) -> bool {
        (self.container_flags & CONTAINER_FLAG_SIGNED) != 0
    }
    #[inline]
    pub const fn is_indexed(&self) -> bool {
        (self.container_flags & CONTAINER_FLAG_INDEXED) != 0
    }

    pub fn parse(buf: &[u8]) -> Result<Self, Error> {
        if buf.len() < UTOC_HEADER_SIZE as usize {
            return Err(Error::Truncated("FIoStoreTocHeader"));
        }
        if buf[0..16] != UTOC_MAGIC {
            return Err(Error::InvalidHeader("bad .utoc magic"));
        }
        let rd32 = |o: usize| u32::from_le_bytes([buf[o], buf[o + 1], buf[o + 2], buf[o + 3]]);
        let rd64 = |o: usize| {
            u64::from_le_bytes([
                buf[o],
                buf[o + 1],
                buf[o + 2],
                buf[o + 3],
                buf[o + 4],
                buf[o + 5],
                buf[o + 6],
                buf[o + 7],
            ])
        };
        let header_size = rd32(0x14);
        if (header_size as usize) < UTOC_HEADER_SIZE as usize || header_size as usize > buf.len() {
            return Err(Error::InvalidHeader("invalid header_size"));
        }
        let compression_block_size = rd32(0x2C);
        if compression_block_size == 0 || compression_block_size as usize > MAX_SAFE_DECOMPRESSED_BLOCK_BYTES {
            return Err(Error::InvalidCompressionBlockSize(compression_block_size));
        }
        let mut encryption_key_guid = [0u8; 16];
        encryption_key_guid.copy_from_slice(&buf[0x40..0x50]);
        let hdr = Self {
            version: buf[0x10],
            header_size,
            entry_count: rd32(0x18),
            compressed_block_count: rd32(0x1C),
            compressed_block_entry_size: rd32(0x20),
            compression_method_count: rd32(0x24),
            compression_method_name_len: rd32(0x28),
            compression_block_size,
            directory_index_size: rd32(0x30),
            partition_count: rd32(0x34),
            container_id: rd64(0x38),
            encryption_key_guid,
            container_flags: buf[0x50],
            perfect_hash_seeds_count: rd32(0x54),
            partition_size: rd64(0x58),
            overflow_count: rd32(0x60),
        };
        if hdr.is_encrypted() {
            return Err(Error::Encrypted);
        }
        Ok(hdr)
    }

    pub fn encode(&self) -> [u8; 144] {
        let mut b = [0u8; 144];
        b[0..16].copy_from_slice(&UTOC_MAGIC);
        b[0x10] = self.version;
        b[0x14..0x18].copy_from_slice(&self.header_size.to_le_bytes());
        b[0x18..0x1C].copy_from_slice(&self.entry_count.to_le_bytes());
        b[0x1C..0x20].copy_from_slice(&self.compressed_block_count.to_le_bytes());
        b[0x20..0x24].copy_from_slice(&self.compressed_block_entry_size.to_le_bytes());
        b[0x24..0x28].copy_from_slice(&self.compression_method_count.to_le_bytes());
        b[0x28..0x2C].copy_from_slice(&self.compression_method_name_len.to_le_bytes());
        b[0x2C..0x30].copy_from_slice(&self.compression_block_size.to_le_bytes());
        b[0x30..0x34].copy_from_slice(&self.directory_index_size.to_le_bytes());
        b[0x34..0x38].copy_from_slice(&self.partition_count.to_le_bytes());
        b[0x38..0x40].copy_from_slice(&self.container_id.to_le_bytes());
        b[0x40..0x50].copy_from_slice(&self.encryption_key_guid);
        b[0x50] = self.container_flags;
        b[0x54..0x58].copy_from_slice(&self.perfect_hash_seeds_count.to_le_bytes());
        b[0x58..0x60].copy_from_slice(&self.partition_size.to_le_bytes());
        b[0x60..0x64].copy_from_slice(&self.overflow_count.to_le_bytes());
        b
    }
}

#[derive(Debug, Clone)]
pub struct DirectoryFile {
    pub path: String,
    pub toc_entry_index: u32,
}

#[derive(Debug, Clone)]
pub struct Utoc {
    pub header: UtocHeader,
    pub chunk_ids: Vec<IoChunkId>,
    pub offset_lengths: Vec<OffsetAndLength>,
    pub perfect_hash_seeds: Vec<i32>,
    pub overflow_indices: Vec<u32>,
    pub compression_blocks: Vec<CompressedBlockEntry>,
    pub compression_methods: Vec<String>,
    pub mount_point: String,
    pub files: Vec<DirectoryFile>,
    pub metas: Vec<TocEntryMeta>,
}

fn section_len(count: usize, stride: usize, name: &'static str) -> Result<usize, Error> {
    count.checked_mul(stride).ok_or(Error::Truncated(name))
}

fn section<'a>(buf: &'a [u8], off: &mut usize, len: usize, name: &'static str) -> Result<&'a [u8], Error> {
    let end = off.checked_add(len).ok_or(Error::Truncated(name))?;
    let s = buf.get(*off..end).ok_or(Error::Truncated(name))?;
    *off = end;
    Ok(s)
}

impl Utoc {
    pub fn from_file(path: &Path) -> Result<Self, Error> {
        let buf = std::fs::read(path).map_err(|e| Error::Io(format!("read {}: {e}", path.display())))?;
        Self::parse(&buf)
    }

    pub fn parse(buf: &[u8]) -> Result<Self, Error> {
        let header = UtocHeader::parse(buf)?;
        let mut off = header.header_size as usize;
        let n = header.entry_count as usize;

        let ids = section(buf, &mut off, section_len(n, 12, "ChunkIds")?, "ChunkIds")?;
        let mut chunk_ids = Vec::with_capacity(n);
        for &raw in ids.as_chunks::<12>().0 {
            chunk_ids.push(IoChunkId { raw });
        }

        let ols = section(
            buf,
            &mut off,
            section_len(n, 10, "ChunkOffsetLengths")?,
            "ChunkOffsetLengths",
        )?;
        let mut offset_lengths = Vec::with_capacity(n);
        for arr in ols.as_chunks::<10>().0 {
            offset_lengths.push(OffsetAndLength::decode(arr));
        }

        let (perfect_hash_seeds, overflow_indices) = if header.version >= UTOC_VERSION_PERFECT_HASH {
            let seed_count = header.perfect_hash_seeds_count as usize;
            let seeds_s = section(
                buf,
                &mut off,
                section_len(seed_count, 4, "PerfectHashSeeds")?,
                "PerfectHashSeeds",
            )?;
            let mut seeds = Vec::with_capacity(seed_count);
            for &c in seeds_s.as_chunks::<4>().0 {
                seeds.push(i32::from_le_bytes(c));
            }
            let ov_count = header.overflow_count as usize;
            let ov_s = section(
                buf,
                &mut off,
                section_len(ov_count, 4, "OverflowIndices")?,
                "OverflowIndices",
            )?;
            let mut ovs = Vec::with_capacity(ov_count);
            for &c in ov_s.as_chunks::<4>().0 {
                ovs.push(u32::from_le_bytes(c));
            }
            (seeds, ovs)
        } else {
            (Vec::new(), Vec::new())
        };

        let b_count = header.compressed_block_count as usize;
        let b_stride = header.compressed_block_entry_size as usize;
        if b_count > 0 && b_stride < COMPRESSED_BLOCK_ENTRY_SIZE as usize {
            return Err(Error::InvalidHeader("compressed_block_entry_size < 12"));
        }
        let blocks_s = section(
            buf,
            &mut off,
            section_len(b_count, b_stride, "CompressionBlocks")?,
            "CompressionBlocks",
        )?;
        let mut compression_blocks = Vec::with_capacity(b_count);
        for i in 0..b_count {
            compression_blocks.push(CompressedBlockEntry::decode(&blocks_s[i * b_stride..i * b_stride + 12]));
        }

        let m_count = header.compression_method_count as usize;
        let m_len = header.compression_method_name_len as usize;
        let methods_s = section(
            buf,
            &mut off,
            section_len(m_count, m_len, "CompressionMethods")?,
            "CompressionMethods",
        )?;
        let mut compression_methods = Vec::with_capacity(m_count);
        for i in 0..m_count {
            let slot = &methods_s[i * m_len..(i + 1) * m_len];
            let z = slot.iter().position(|&b| b == 0).unwrap_or(slot.len());
            compression_methods.push(String::from_utf8_lossy(&slot[..z]).to_string());
        }

        // Skip optional signature block if Signed flag set (ASA is unsigned, flags=0x09).
        if header.is_signed() {
            let hash_size = u32::from_le_bytes(section(buf, &mut off, 4, "Signature")?.try_into().unwrap()) as usize;
            let sig_bytes = section_len(b_count, 20, "Signature")?;
            let rest = hash_size
                .checked_mul(2)
                .and_then(|h| h.checked_add(sig_bytes))
                .ok_or(Error::Truncated("Signature"))?;
            section(buf, &mut off, rest, "Signature")?;
        }

        let dir_size = header.directory_index_size as usize;
        let (mount_point, files) = if dir_size > 0 {
            let res = crate::directory::parse_directory_index(section(buf, &mut off, dir_size, "DirectoryIndex")?)?;
            res
        } else {
            (String::new(), Vec::new())
        };

        // Entry metas: v8 uses 24 bytes (20-byte FIoHash + 1 byte flags + 3 bytes padding).
        let mut metas = Vec::with_capacity(n);
        let remaining = buf.len().saturating_sub(off);
        if remaining >= section_len(n, 24, "EntryMetas")? && header.version >= UTOC_VERSION_V8 {
            for _ in 0..n {
                let mut io_hash = [0u8; 20];
                io_hash.copy_from_slice(&buf[off..off + 20]);
                metas.push(TocEntryMeta {
                    io_hash,
                    flags: buf[off + 20],
                });
                off += 24;
            }
        } else if remaining >= section_len(n, 33, "EntryMetas")? {
            for _ in 0..n {
                let mut io_hash = [0u8; 20];
                io_hash.copy_from_slice(&buf[off..off + 20]);
                metas.push(TocEntryMeta {
                    io_hash,
                    flags: buf[off + 32],
                });
                off += 33;
            }
        }

        Ok(Self {
            header,
            chunk_ids,
            offset_lengths,
            perfect_hash_seeds,
            overflow_indices,
            compression_blocks,
            compression_methods,
            mount_point,
            files,
            metas,
        })
    }

    pub fn lookup_chunk_index(&self, id: &IoChunkId) -> Option<usize> {
        lookup_chunk_index(&self.chunk_ids, &self.perfect_hash_seeds, &self.overflow_indices, id)
    }

    /// Compression method name for a block index (`0` = `"None"`, `1..=N` = methods[idx-1]).
    pub fn method_name(&self, idx: u8) -> Option<&str> {
        if idx == 0 {
            return Some("None");
        }
        self.compression_methods.get((idx - 1) as usize).map(String::as_str)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn synthetic_utoc(ids: &[IoChunkId]) -> Vec<u8> {
        let (perm, seeds, overflow) = build_perfect_hash_reordered(ids);
        let reordered: Vec<IoChunkId> = perm.iter().map(|&i| ids[i]).collect();
        let hdr = UtocHeader {
            version: UTOC_VERSION_V8,
            header_size: UTOC_HEADER_SIZE,
            entry_count: reordered.len() as u32,
            compressed_block_count: 0,
            compressed_block_entry_size: COMPRESSED_BLOCK_ENTRY_SIZE,
            compression_method_count: 0,
            compression_method_name_len: COMPRESSION_METHOD_NAME_LEN,
            compression_block_size: DEFAULT_COMPRESSION_BLOCK_SIZE,
            directory_index_size: 0,
            partition_count: 1,
            container_id: 42,
            encryption_key_guid: [0u8; 16],
            container_flags: 0,
            perfect_hash_seeds_count: seeds.len() as u32,
            partition_size: u64::MAX,
            overflow_count: overflow.len() as u32,
        };
        let mut out = hdr.encode().to_vec();
        for id in &reordered {
            out.extend_from_slice(&id.raw);
        }
        for i in 0..reordered.len() {
            out.extend_from_slice(
                &OffsetAndLength {
                    offset: (i * 64) as u64,
                    length: 64,
                }
                .encode(),
            );
        }
        for s in &seeds {
            out.extend_from_slice(&s.to_le_bytes());
        }
        for ov in &overflow {
            out.extend_from_slice(&ov.to_le_bytes());
        }
        for _ in 0..reordered.len() {
            out.extend_from_slice(&[0u8; 24]);
        }
        out
    }

    fn sample_ids(n: u64) -> Vec<IoChunkId> {
        (0..n)
            .map(|i| {
                IoChunkId::new(
                    i.wrapping_mul(0x9E37_79B9_7F4A_7C15).wrapping_add(1),
                    0,
                    ChunkType::BulkData,
                )
            })
            .collect()
    }

    #[test]
    fn parses_magic_header() {
        let ids = sample_ids(4);
        let bytes = synthetic_utoc(&ids);
        let utoc = Utoc::parse(&bytes).expect("parse synthetic utoc");
        assert_eq!(utoc.header.version, UTOC_VERSION_V8);
        assert_eq!(utoc.header.header_size, UTOC_HEADER_SIZE);
        assert_eq!(utoc.header.entry_count, 4);
        assert_eq!(utoc.header.container_id, 42);
        assert_eq!(utoc.chunk_ids.len(), 4);
        assert_eq!(utoc.offset_lengths[0].length, 64);
        assert!(!utoc.header.is_indexed());
    }

    #[test]
    fn perfect_hash_lookup_hit_and_miss() {
        let ids = sample_ids(128);
        let utoc = Utoc::parse(&synthetic_utoc(&ids)).expect("parse");
        for id in &utoc.chunk_ids {
            assert_eq!(utoc.lookup_chunk_index(id), utoc.chunk_ids.iter().position(|c| c == id));
        }
        let missing = IoChunkId::new(0xDEAD_BEEF_CAFE_BABE, 0, ChunkType::BulkData);
        assert_eq!(utoc.lookup_chunk_index(&missing), None);
        // Legacy TOC without seeds falls back to linear scan.
        assert_eq!(lookup_chunk_index(&ids, &[], &[], &ids[3]), Some(3));
    }

    #[test]
    fn corrupt_and_truncated_fail_closed() {
        assert_eq!(
            Utoc::parse(&[0u8; 32]).unwrap_err(),
            Error::Truncated("FIoStoreTocHeader")
        );
        assert_eq!(
            Utoc::parse(&[0u8; 144]).unwrap_err(),
            Error::InvalidHeader("bad .utoc magic")
        );
        let bytes = synthetic_utoc(&sample_ids(8));
        let cut = bytes.len() / 2;
        assert!(matches!(Utoc::parse(&bytes[..cut]).unwrap_err(), Error::Truncated(_)));
        let mut enc = bytes.clone();
        enc[0x50] = CONTAINER_FLAG_ENCRYPTED;
        assert_eq!(Utoc::parse(&enc).unwrap_err(), Error::Encrypted);
        let mut bad = bytes;
        bad[0x2C..0x30].copy_from_slice(&0u32.to_le_bytes());
        assert_eq!(Utoc::parse(&bad).unwrap_err(), Error::InvalidCompressionBlockSize(0));
    }

    #[test]
    fn perfect_hash_reordered_resolves_100_percent() {
        let ids = sample_ids(500);
        let (perm, seeds, overflow) = build_perfect_hash_reordered(&ids);
        let reordered: Vec<IoChunkId> = perm.iter().map(|&i| ids[i]).collect();
        for (idx, id) in reordered.iter().enumerate() {
            assert_eq!(lookup_chunk_index(&reordered, &seeds, &overflow, id), Some(idx));
        }
    }
}

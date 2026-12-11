//! `.utoc` container header, perfect-hash chunk lookup and chunk-id types.

use std::fmt;

use crate::live_mesh::nanite::NaniteDecodeError;

/// Binary-verified UE 5.8.3 `.utoc` v8 and `FByteBulkData` (`FBulkDataBase`) format constants.
pub mod format {
    /// 16-byte `.utoc` magic header (`FIoStoreTocHeader::TocMagic`).
    pub const UTOC_MAGIC: [u8; 16] = *b"-==--==--==--==-";
    /// Fixed `.utoc` header size in bytes (`sizeof(FIoStoreTocHeader)`).
    pub const UTOC_HEADER_SIZE: usize = 144;
    /// First `.utoc` version carrying `PerfectHashSeeds` + `OverflowIndices`.
    pub const UTOC_VERSION_PERFECT_HASH: u8 = 6;
    /// UE 5.8.3 `.utoc` version (`EIoStoreTocVersion::ReplaceIoChunkHashWithIoHash`).
    pub const UTOC_VERSION_V8: u8 = 8;
    /// Minimum size of one `FIoStoreTocCompressedBlockEntry` (12 bytes).
    pub const COMPRESSED_BLOCK_ENTRY_SIZE: usize = 12;
    /// Fixed ASCII compression method slot length in `.utoc` (32 bytes).
    pub const COMPRESSION_METHOD_NAME_LEN: usize = 32;
    /// Default UE5 compression block size (64 KiB).
    pub const DEFAULT_COMPRESSION_BLOCK_SIZE: u32 = 65_536;

    pub const CONTAINER_FLAG_COMPRESSED: u8 = 1 << 0;
    pub const CONTAINER_FLAG_ENCRYPTED: u8 = 1 << 1;
    pub const CONTAINER_FLAG_SIGNED: u8 = 1 << 2;
    pub const CONTAINER_FLAG_INDEXED: u8 = 1 << 3;

    /// Exact UE 5.8.3 `FIoStoreTocResource::HashChunkIdWithSeed` FNV-1a 64-bit basis/prime
    /// (verified 1152/1152 against `pakchunk11-WindowsServer.utoc`).
    pub const FNV1A_64_OFFSET_BASIS: u64 = 0xCBF2_9CE4_8422_2325;
    pub const FNV1A_64_PRIME: u64 = 0x0000_0100_0000_01B3;

    /// `sizeof(FBulkDataBase)` / `FByteBulkData` in UE 5.8.3 (`ArkAscended.exe`).
    pub const FBULKDATA_SIZEOF: usize = 0x28;
    /// `FBulkDataBase::BulkChunkId` (`FIoChunkId`, 12 bytes at `+0x18..+0x24`).
    /// Verified @ `0x017EC100` (`FBulkDataBase::GetCopy`) and `0x017ECFB8` (`LoadDataDirectly`).
    pub const FBULKDATA_CHUNK_ID: u64 = 0x0018;
    /// 40-bit `INDEX_NONE` sentinel for `FBulkDataBase::BulkDataOffset` (`+0x0D..+0x11`).
    /// Verified @ `0x017EBD72` & `0x017ECF68`: `cmp reg, 0x000000FFFFFFFFFE; cmova reg, -1`.
    pub const FBULKDATA_OFFSET_INVALID: u64 = 0x0000_00FF_FFFF_FFFF;

    /// `BULKDATA_PayloadInSeperateFile` (payload stored in `.ubulk` chunk).
    pub const BULKDATA_PAYLOAD_IN_SEPARATE_FILE: u32 = 0x0000_0100;
    /// `BULKDATA_OptionalPayload` (payload stored in `.uptnl` `OptionalBulkData` chunk).
    pub const BULKDATA_OPTIONAL_PAYLOAD: u32 = 0x0000_0800;
    /// `BULKDATA_Unused` (no backing payload).
    pub const BULKDATA_UNUSED: u32 = 0x0002_0000;
    /// `BULKDATA_MemoryMapped` / `FOwnedBulkDataPtr` indirection bit (`0x4000_0000`).
    pub const BULKDATA_MEMORY_MAPPED: u32 = 0x4000_0000;

    /// UE5 `EVirtualTextureCodec::RawGPU` byte value (`FVirtualTextureDataChunk::CodecType[layer]`).
    pub const VT_CODEC_RAW_GPU: u8 = 4;

    /// Hard safety cap for a single bulk slice read (64 MiB).
    pub const MAX_SAFE_BULK_SLICE_BYTES: usize = 64 * 1024 * 1024;
    /// Hard safety cap for a single decompressed IoStore block (16 MiB).
    pub const MAX_SAFE_DECOMPRESSED_BLOCK_BYTES: usize = 16 * 1024 * 1024;
    /// Default bounded LRU cache capacity (128 MiB).
    pub const DEFAULT_CACHE_CAPACITY_BYTES: usize = 128 * 1024 * 1024;
}

/// Fail-closed error type for IoStore TOC indexing, bulk slicing, caching, and Nanite/VT decoding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IoStoreBulkError {
    Io(String),
    InvalidUtocHeader(&'static str),
    EncryptedContainer,
    TruncatedUtoc(&'static str),
    InvalidCompressionBlockSize(u32),
    ChunkNotFound(IoChunkId),
    InvalidChunkId,
    InvalidBulkDescriptor(&'static str),
    UnsupportedCompressionMethod(String),
    DecompressionFailed {
        method: String,
        detail: String,
    },
    BlockOutOfBounds {
        block_index: usize,
        block_count: usize,
    },
    TruncatedBlock {
        block_index: usize,
        expected: usize,
        actual: usize,
    },
    SliceOutOfBounds {
        offset: u64,
        length: usize,
        chunk_length: u64,
    },
    SliceTooLarge {
        requested: usize,
        limit: usize,
    },
    NaniteDecode(NaniteDecodeError),
    VirtualTextureDecode(&'static str),
}

impl fmt::Display for IoStoreBulkError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(msg) => write!(f, "IoStore I/O error: {msg}"),
            Self::InvalidUtocHeader(msg) => write!(f, "invalid .utoc header: {msg}"),
            Self::EncryptedContainer => {
                write!(f, "encrypted IoStore container is not supported without AES key")
            }
            Self::TruncatedUtoc(section) => write!(f, "truncated .utoc section: {section}"),
            Self::InvalidCompressionBlockSize(bs) => {
                write!(f, "invalid .utoc compression block size: {bs}")
            }
            Self::ChunkNotFound(id) => write!(f, "IoStore chunk not found: {id}"),
            Self::InvalidChunkId => write!(f, "invalid/zero FIoChunkId"),
            Self::InvalidBulkDescriptor(reason) => {
                write!(f, "invalid FByteBulkData descriptor: {reason}")
            }
            Self::UnsupportedCompressionMethod(m) => {
                write!(f, "unsupported IoStore compression method (no decompressor): {m:?}")
            }
            Self::DecompressionFailed { method, detail } => {
                write!(f, "IoStore block decompression failed ({method}): {detail}")
            }
            Self::BlockOutOfBounds {
                block_index,
                block_count,
            } => write!(
                f,
                "IoStore block index {block_index} out of bounds (total {block_count})"
            ),
            Self::TruncatedBlock {
                block_index,
                expected,
                actual,
            } => write!(
                f,
                "IoStore block {block_index} truncated (expected {expected} B, got {actual} B)"
            ),
            Self::SliceOutOfBounds {
                offset,
                length,
                chunk_length,
            } => write!(
                f,
                "IoStore bulk slice [{offset}..+{length}] exceeds chunk length {chunk_length}"
            ),
            Self::SliceTooLarge { requested, limit } => {
                write!(f, "IoStore bulk slice {requested} B exceeds safety cap {limit} B")
            }
            Self::NaniteDecode(e) => write!(f, "Nanite leaf page decode error: {e}"),
            Self::VirtualTextureDecode(msg) => write!(f, "Virtual Texture decode error: {msg}"),
        }
    }
}

impl std::error::Error for IoStoreBulkError {}

impl From<NaniteDecodeError> for IoStoreBulkError {
    fn from(err: NaniteDecodeError) -> Self {
        Self::NaniteDecode(err)
    }
}

// ---------------------------------------------------------------------------
// UE 5.8.3 EIoChunkType, FIoChunkId, FIoOffsetAndLength, CompressionBlock
// ---------------------------------------------------------------------------

/// UE 5.8.3 `EIoChunkType` (byte 11 of `FIoChunkId`), matching `asa-iostore::utoc::ChunkType`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum IoChunkType {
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

impl IoChunkType {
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

    /// True if this chunk carries UE5 bulk payloads (`.ubulk`, `.uptnl`, or memory-mapped bulk).
    #[inline]
    pub const fn is_bulk_data(self) -> bool {
        matches!(
            self,
            Self::BulkData | Self::OptionalBulkData | Self::MemoryMappedBulkData
        )
    }
}

/// 12-byte UE 5.8.3 `FIoChunkId` (`[0..8]` = `ChunkId` LE, `[8..10]` = `ChunkIndex` LE, `[11]` = `EIoChunkType`).
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct IoChunkId {
    pub raw: [u8; 12],
}

impl IoChunkId {
    /// Zeroed `FIoChunkId::InvalidChunkId`.
    pub const INVALID: Self = Self { raw: [0u8; 12] };

    /// Constructs a UE 5.8.3 `FIoChunkId` (`CreateIoChunkId`).
    #[inline]
    pub fn new(chunk_id: u64, chunk_index: u16, chunk_type: IoChunkType) -> Self {
        let mut raw = [0u8; 12];
        raw[0..8].copy_from_slice(&chunk_id.to_le_bytes());
        raw[8..10].copy_from_slice(&chunk_index.to_le_bytes());
        raw[10] = 0;
        raw[11] = chunk_type.to_u8();
        Self { raw }
    }

    #[inline]
    pub const fn from_raw(raw: [u8; 12]) -> Self {
        Self { raw }
    }

    #[inline]
    pub fn is_valid(&self) -> bool {
        self.raw != [0u8; 12] && self.chunk_type() != IoChunkType::Invalid
    }

    #[inline]
    pub fn chunk_id(&self) -> u64 {
        u64::from_le_bytes([
            self.raw[0],
            self.raw[1],
            self.raw[2],
            self.raw[3],
            self.raw[4],
            self.raw[5],
            self.raw[6],
            self.raw[7],
        ])
    }

    #[inline]
    pub fn chunk_index(&self) -> u16 {
        u16::from_le_bytes([self.raw[8], self.raw[9]])
    }

    #[inline]
    pub const fn chunk_type_raw(&self) -> u8 {
        self.raw[11]
    }

    #[inline]
    pub const fn chunk_type(&self) -> IoChunkType {
        IoChunkType::from_u8(self.raw[11])
    }

    /// Returns a copy with byte 11 replaced by `chunk_type` (e.g. `BulkData` <-> `OptionalBulkData`).
    #[inline]
    pub const fn with_chunk_type(mut self, chunk_type: IoChunkType) -> Self {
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

/// Exact UE 5.8.3 `FIoStoreTocResource::HashChunkIdWithSeed` (matches `asa-iostore/src/utoc.rs`).
#[inline]
pub fn hash_chunk_id_with_seed(id: &IoChunkId, seed: i32) -> u64 {
    let mut hash: u64 = if seed == 0 {
        format::FNV1A_64_OFFSET_BASIS
    } else {
        seed as u64
    };
    for &byte in &id.raw {
        hash = hash.wrapping_mul(format::FNV1A_64_PRIME) ^ u64::from(byte);
    }
    hash
}

/// 10-byte big-endian 40-bit `FIoOffsetAndLength` (offset in logical uncompressed container stream + byte length).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OffsetAndLength {
    pub offset: u64,
    pub length: u64,
}

impl OffsetAndLength {
    #[inline]
    pub fn decode(b: &[u8; 10]) -> Self {
        let offset = (u64::from(b[0]) << 32)
            | (u64::from(b[1]) << 24)
            | (u64::from(b[2]) << 16)
            | (u64::from(b[3]) << 8)
            | u64::from(b[4]);
        let length = (u64::from(b[5]) << 32)
            | (u64::from(b[6]) << 24)
            | (u64::from(b[7]) << 16)
            | (u64::from(b[8]) << 8)
            | u64::from(b[9]);
        Self { offset, length }
    }

    #[inline]
    pub const fn encode(self) -> [u8; 10] {
        [
            ((self.offset >> 32) & 0xFF) as u8,
            ((self.offset >> 24) & 0xFF) as u8,
            ((self.offset >> 16) & 0xFF) as u8,
            ((self.offset >> 8) & 0xFF) as u8,
            (self.offset & 0xFF) as u8,
            ((self.length >> 32) & 0xFF) as u8,
            ((self.length >> 24) & 0xFF) as u8,
            ((self.length >> 16) & 0xFF) as u8,
            ((self.length >> 8) & 0xFF) as u8,
            (self.length & 0xFF) as u8,
        ]
    }
}

/// 12-byte little-endian `FIoStoreTocCompressedBlockEntry`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompressedBlockEntry {
    pub offset: u64,
    pub compressed_size: u32,
    pub uncompressed_size: u32,
    pub compression_method_index: u8,
}

impl CompressedBlockEntry {
    #[inline]
    pub fn decode(b: &[u8; 12]) -> Self {
        let offset = u64::from(b[0])
            | (u64::from(b[1]) << 8)
            | (u64::from(b[2]) << 16)
            | (u64::from(b[3]) << 24)
            | (u64::from(b[4]) << 32);
        let compressed_size = u32::from(b[5]) | (u32::from(b[6]) << 8) | (u32::from(b[7]) << 16);
        let uncompressed_size = u32::from(b[8]) | (u32::from(b[9]) << 8) | (u32::from(b[10]) << 16);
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
            (self.offset & 0xFF) as u8,
            ((self.offset >> 8) & 0xFF) as u8,
            ((self.offset >> 16) & 0xFF) as u8,
            ((self.offset >> 24) & 0xFF) as u8,
            ((self.offset >> 32) & 0xFF) as u8,
            (self.compressed_size & 0xFF) as u8,
            ((self.compressed_size >> 8) & 0xFF) as u8,
            ((self.compressed_size >> 16) & 0xFF) as u8,
            (self.uncompressed_size & 0xFF) as u8,
            ((self.uncompressed_size >> 8) & 0xFF) as u8,
            ((self.uncompressed_size >> 16) & 0xFF) as u8,
            self.compression_method_index,
        ]
    }
}

/// Parsed 144-byte `FIoStoreTocHeader`.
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
    pub container_flags: u8,
    pub perfect_hash_seeds_count: u32,
    pub partition_size: u64,
    pub overflow_count: u32,
}

impl UtocHeader {
    #[inline]
    pub const fn is_compressed(&self) -> bool {
        (self.container_flags & format::CONTAINER_FLAG_COMPRESSED) != 0
    }

    #[inline]
    pub const fn is_encrypted(&self) -> bool {
        (self.container_flags & format::CONTAINER_FLAG_ENCRYPTED) != 0
    }

    #[inline]
    pub const fn is_signed(&self) -> bool {
        (self.container_flags & format::CONTAINER_FLAG_SIGNED) != 0
    }

    #[inline]
    pub const fn is_indexed(&self) -> bool {
        (self.container_flags & format::CONTAINER_FLAG_INDEXED) != 0
    }

    pub fn parse(buf: &[u8]) -> Result<Self, IoStoreBulkError> {
        if buf.len() < format::UTOC_HEADER_SIZE {
            return Err(IoStoreBulkError::TruncatedUtoc("FIoStoreTocHeader"));
        }
        if buf[0..16] != format::UTOC_MAGIC {
            return Err(IoStoreBulkError::InvalidUtocHeader("bad .utoc magic"));
        }
        let rd32 = |o: usize| -> u32 { u32::from_le_bytes([buf[o], buf[o + 1], buf[o + 2], buf[o + 3]]) };
        let rd64 = |o: usize| -> u64 {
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
        if (header_size as usize) < format::UTOC_HEADER_SIZE || (header_size as usize) > buf.len() {
            return Err(IoStoreBulkError::InvalidUtocHeader("invalid header_size"));
        }
        let compression_block_size = rd32(0x2C);
        if compression_block_size == 0 || (compression_block_size as usize) > format::MAX_SAFE_DECOMPRESSED_BLOCK_BYTES
        {
            return Err(IoStoreBulkError::InvalidCompressionBlockSize(compression_block_size));
        }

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
            container_flags: buf[0x50],
            perfect_hash_seeds_count: rd32(0x54),
            partition_size: rd64(0x58),
            overflow_count: rd32(0x60),
        };
        if hdr.is_encrypted() {
            return Err(IoStoreBulkError::EncryptedContainer);
        }
        Ok(hdr)
    }
}

/// Read-only parsed `.utoc` table-of-contents index supporting O(1) UE 5.8.3 perfect-hash lookups.
#[derive(Debug, Clone)]
pub struct UtocIndex {
    pub header: UtocHeader,
    pub chunk_ids: Vec<IoChunkId>,
    pub offset_lengths: Vec<OffsetAndLength>,
    pub perfect_hash_seeds: Vec<i32>,
    pub overflow_indices: Vec<u32>,
    pub compression_blocks: Vec<CompressedBlockEntry>,
    pub compression_methods: Vec<String>,
}

impl UtocIndex {
    /// Parses a `.utoc` byte buffer fail-closed with strict bounds checking on every section.
    pub fn parse(buf: &[u8]) -> Result<Self, IoStoreBulkError> {
        let header = UtocHeader::parse(buf)?;
        let mut off = header.header_size as usize;

        let n = header.entry_count as usize;
        let ids_bytes = n
            .checked_mul(12)
            .ok_or(IoStoreBulkError::TruncatedUtoc("ChunkIds overflow"))?;
        let ids_slice = buf
            .get(
                off..off
                    .checked_add(ids_bytes)
                    .ok_or(IoStoreBulkError::TruncatedUtoc("ChunkIds"))?,
            )
            .ok_or(IoStoreBulkError::TruncatedUtoc("ChunkIds"))?;
        off += ids_bytes;

        let mut chunk_ids = Vec::with_capacity(n);
        for &raw in ids_slice.as_chunks::<12>().0 {
            chunk_ids.push(IoChunkId { raw });
        }

        let ol_bytes = n
            .checked_mul(10)
            .ok_or(IoStoreBulkError::TruncatedUtoc("ChunkOffsetLengths overflow"))?;
        let ol_slice = buf
            .get(
                off..off
                    .checked_add(ol_bytes)
                    .ok_or(IoStoreBulkError::TruncatedUtoc("ChunkOffsetLengths"))?,
            )
            .ok_or(IoStoreBulkError::TruncatedUtoc("ChunkOffsetLengths"))?;
        off += ol_bytes;

        let mut offset_lengths = Vec::with_capacity(n);
        for arr in ol_slice.as_chunks::<10>().0 {
            offset_lengths.push(OffsetAndLength::decode(arr));
        }

        let (perfect_hash_seeds, overflow_indices) = if header.version >= format::UTOC_VERSION_PERFECT_HASH {
            let seed_count = header.perfect_hash_seeds_count as usize;
            let seeds_bytes = seed_count
                .checked_mul(4)
                .ok_or(IoStoreBulkError::TruncatedUtoc("PerfectHashSeeds overflow"))?;
            let seeds_slice = buf
                .get(
                    off..off
                        .checked_add(seeds_bytes)
                        .ok_or(IoStoreBulkError::TruncatedUtoc("PerfectHashSeeds"))?,
                )
                .ok_or(IoStoreBulkError::TruncatedUtoc("PerfectHashSeeds"))?;
            off += seeds_bytes;
            let mut seeds = Vec::with_capacity(seed_count);
            for &c in seeds_slice.as_chunks::<4>().0 {
                seeds.push(i32::from_le_bytes(c));
            }

            let ov_count = header.overflow_count as usize;
            let ov_bytes = ov_count
                .checked_mul(4)
                .ok_or(IoStoreBulkError::TruncatedUtoc("OverflowIndices overflow"))?;
            let ov_slice = buf
                .get(
                    off..off
                        .checked_add(ov_bytes)
                        .ok_or(IoStoreBulkError::TruncatedUtoc("OverflowIndices"))?,
                )
                .ok_or(IoStoreBulkError::TruncatedUtoc("OverflowIndices"))?;
            off += ov_bytes;
            let mut ovs = Vec::with_capacity(ov_count);
            for &c in ov_slice.as_chunks::<4>().0 {
                ovs.push(u32::from_le_bytes(c));
            }
            (seeds, ovs)
        } else {
            (Vec::new(), Vec::new())
        };

        let b_count = header.compressed_block_count as usize;
        let b_stride = header.compressed_block_entry_size as usize;
        if b_count > 0 && b_stride < format::COMPRESSED_BLOCK_ENTRY_SIZE {
            return Err(IoStoreBulkError::InvalidUtocHeader("compressed_block_entry_size < 12"));
        }
        let blocks_bytes = b_count
            .checked_mul(b_stride)
            .ok_or(IoStoreBulkError::TruncatedUtoc("CompressionBlocks overflow"))?;
        let blocks_slice = buf
            .get(
                off..off
                    .checked_add(blocks_bytes)
                    .ok_or(IoStoreBulkError::TruncatedUtoc("CompressionBlocks"))?,
            )
            .ok_or(IoStoreBulkError::TruncatedUtoc("CompressionBlocks"))?;
        off += blocks_bytes;

        let mut compression_blocks = Vec::with_capacity(b_count);
        for i in 0..b_count {
            let start = i * b_stride;
            let arr: &[u8; 12] = blocks_slice[start..start + 12]
                .try_into()
                .map_err(|_| IoStoreBulkError::TruncatedUtoc("CompressionBlocks"))?;
            compression_blocks.push(CompressedBlockEntry::decode(arr));
        }

        let m_count = header.compression_method_count as usize;
        let m_len = header.compression_method_name_len as usize;
        let methods_bytes = m_count
            .checked_mul(m_len)
            .ok_or(IoStoreBulkError::TruncatedUtoc("CompressionMethods overflow"))?;
        let methods_slice = buf
            .get(
                off..off
                    .checked_add(methods_bytes)
                    .ok_or(IoStoreBulkError::TruncatedUtoc("CompressionMethods"))?,
            )
            .ok_or(IoStoreBulkError::TruncatedUtoc("CompressionMethods"))?;

        let mut compression_methods = Vec::with_capacity(m_count);
        for i in 0..m_count {
            let slot = &methods_slice[i * m_len..(i + 1) * m_len];
            let nul = slot.iter().position(|&b| b == 0).unwrap_or(slot.len());
            compression_methods.push(String::from_utf8_lossy(&slot[..nul]).into_owned());
        }

        Ok(Self {
            header,
            chunk_ids,
            offset_lengths,
            perfect_hash_seeds,
            overflow_indices,
            compression_blocks,
            compression_methods,
        })
    }

    /// O(1) lookup matching UE 5.8.3 `FIoStoreTocResource::FindChunkIndex` (perfect hash + overflow),
    /// with linear fallback when a legacy/synthetic `.utoc` omits perfect-hash seeds.
    pub fn lookup_chunk_index(&self, id: &IoChunkId) -> Option<usize> {
        let entry_count = self.chunk_ids.len();
        if entry_count == 0 {
            return None;
        }
        let seed_count = self.perfect_hash_seeds.len();
        if seed_count > 0 {
            let bucket = (hash_chunk_id_with_seed(id, 0) % (seed_count as u64)) as usize;
            let seed = self.perfect_hash_seeds[bucket];
            if seed != 0 {
                let slot = if seed < 0 {
                    // Single-entry bucket: negative seed encodes -(slot + 1) without i32 overflow.
                    seed.checked_neg().and_then(|v| v.checked_sub(1))? as usize
                } else {
                    (hash_chunk_id_with_seed(id, seed) % (entry_count as u64)) as usize
                };
                if slot < entry_count && self.chunk_ids[slot] == *id {
                    return Some(slot);
                }
            }
            for &ov in &self.overflow_indices {
                let idx = ov as usize;
                if idx < entry_count && self.chunk_ids[idx] == *id {
                    return Some(idx);
                }
            }
            None
        } else {
            self.chunk_ids.iter().position(|c| c == id)
        }
    }

    /// Returns the compression method name for a block's `compression_method_index`
    /// (`0` = uncompressed `"None"`, `1..=N` = `compression_methods[idx - 1]`).
    pub fn method_name(&self, idx: u8) -> Result<&str, IoStoreBulkError> {
        if idx == 0 {
            return Ok("None");
        }
        self.compression_methods
            .get((idx - 1) as usize)
            .map(String::as_str)
            .ok_or_else(|| IoStoreBulkError::UnsupportedCompressionMethod(format!("index#{idx}")))
    }
}

// ---------------------------------------------------------------------------
// Binary-verified UE 5.8.3 FByteBulkData (FBulkDataBase, sizeof = 0x28)
// ---------------------------------------------------------------------------

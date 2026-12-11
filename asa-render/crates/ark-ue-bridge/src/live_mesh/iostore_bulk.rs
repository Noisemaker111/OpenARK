//! Pure-Rust, `#![forbid(unsafe_code)]` offline-verified UE 5.8.3 IoStore (`.utoc`/`.ucas`)
//! bulk reader for full leaf-detail Nanite `StreamablePages` and `512px`–`2048px` Virtual Texture
//! (`FVirtualTextureBuiltData`) chunks.
//!
//! Eliminates the CPU-resident ceiling where `nanite.rs` stops at coarse `RootData` (`E001`) and
//! `material_vt.rs` stops at low-res mip-tails (`E003`) whenever UE5 keeps bulk payloads out of
//! CPU RAM. Every `.utoc` v8 layout, `FIoStoreTocResource::HashChunkIdWithSeed` hash constant,
//! and `FBulkDataBase` (`FByteBulkData`) field offset matches `client/crates/asa-iostore` and
//! `ArkAscended.exe` (`TS=0x8B49AECB`, verified at `0x017EC050`, `0x017EBD28`, `0x017ECEF0`).

#![forbid(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use crate::extract::{is_valid_user_range, MemoryReader, TArrayHeader};

use super::material_vt::{
    self, decode_mip_to_rgba8, decode_normal_mip_to_rgba8, morton_encode_2d,
    read_virtual_texture_info, vt_get_tile_offset, VirtualTextureInfo, MIP_BULK_DATA,
    PLATFORM_DATA_VT_DATA, TEX2D_PLATFORM_DATA, VT_BASE_OFFSET_PER_MIP, VT_CHUNKS,
    VT_CHUNK_CODEC_TYPE, VT_CHUNK_INDEX_PER_MIP, VT_CHUNK_SIZE_IN_BYTES, VT_CHUNK_STRIDE,
    VT_TILE_DATA_OFFSET_PER_LAYER, VT_TILE_INDEX_PER_CHUNK, VT_TILE_INDEX_PER_MIP,
    VT_TILE_OFFSET_ADDRESSES, VT_TILE_OFFSET_DATA, VT_TILE_OFFSET_DATA_STRIDE,
    VT_TILE_OFFSET_IN_CHUNK, VT_TILE_OFFSET_OFFSETS,
};
use super::nanite::{
    self, decode_nanite_page, merge_clusters_to_mesh, read_nanite_page_streaming_states,
    read_nanite_root_page_bytes, read_nanite_streamable_page_bytes,
    read_static_mesh_nanite_header, read_streaming_manager_staged_pages, resolve_byte_bulk_data,
    DecodedNaniteCluster, DecodedNaniteMesh, NaniteDecodeError, PageStreamingState,
};
use super::{PixelFormatKind, ReaderExt, TextureMipData};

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
        let compressed_size =
            u32::from(b[5]) | (u32::from(b[6]) << 8) | (u32::from(b[7]) << 16);
        let uncompressed_size =
            u32::from(b[8]) | (u32::from(b[9]) << 8) | (u32::from(b[10]) << 16);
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
        let rd32 = |o: usize| -> u32 {
            u32::from_le_bytes([buf[o], buf[o + 1], buf[o + 2], buf[o + 3]])
        };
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
        if compression_block_size == 0
            || (compression_block_size as usize) > format::MAX_SAFE_DECOMPRESSED_BLOCK_BYTES
        {
            return Err(IoStoreBulkError::InvalidCompressionBlockSize(
                compression_block_size,
            ));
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
            .get(off..off.checked_add(ids_bytes).ok_or(IoStoreBulkError::TruncatedUtoc("ChunkIds"))?)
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
            .get(off..off.checked_add(ol_bytes).ok_or(IoStoreBulkError::TruncatedUtoc("ChunkOffsetLengths"))?)
            .ok_or(IoStoreBulkError::TruncatedUtoc("ChunkOffsetLengths"))?;
        off += ol_bytes;

        let mut offset_lengths = Vec::with_capacity(n);
        for arr in ol_slice.as_chunks::<10>().0 {
            offset_lengths.push(OffsetAndLength::decode(arr));
        }

        let (perfect_hash_seeds, overflow_indices) =
            if header.version >= format::UTOC_VERSION_PERFECT_HASH {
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
            return Err(IoStoreBulkError::InvalidUtocHeader(
                "compressed_block_entry_size < 12",
            ));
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

/// Snapshot of UE 5.8.3 `FByteBulkData` (`FBulkDataBase`, `0x28` bytes), used identically by
/// `Nanite::FResources::StreamablePages` (`+0x10`), `FVirtualTextureDataChunk::BulkData` (`+0x20`),
/// and `FTexture2DMipMap::BulkData` (`+0x20`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BulkDataDescriptor {
    pub raw_data_ptr: u64,
    pub resolved_cpu_ptr: u64,
    pub bulk_size: u64,
    pub bulk_offset: Option<u64>,
    pub lock_status: u8,
    pub flags: u32,
    pub chunk_id: IoChunkId,
}

impl BulkDataDescriptor {
    /// Constructs a descriptor directly from offline/synthetic IoStore bulk coordinates.
    #[inline]
    pub const fn from_iostore(
        chunk_id: IoChunkId,
        bulk_offset: u64,
        bulk_size: u64,
        flags: u32,
    ) -> Self {
        Self {
            raw_data_ptr: 0,
            resolved_cpu_ptr: 0,
            bulk_size,
            bulk_offset: Some(bulk_offset),
            lock_status: 0,
            flags,
            chunk_id,
        }
    }

    /// Reads and validates a UE 5.8.3 `FBulkDataBase` (`0x28` bytes) from live process memory,
    /// reusing [`nanite::resolve_byte_bulk_data`] for CPU/mapped pointer resolution.
    pub fn read_from_memory(reader: &impl MemoryReader, bulk_addr: u64) -> Option<Self> {
        let (raw_data_ptr, resolved_cpu_ptr, bulk_size, flags) =
            resolve_byte_bulk_data(reader, bulk_addr)?;

        let mut off_bytes = [0u8; 5];
        if !reader.read_bytes(bulk_addr + nanite::offsets::FBULKDATA_OFFSET_5B, &mut off_bytes) {
            return None;
        }
        let raw_offset = u64::from(off_bytes[0])
            | (u64::from(off_bytes[1]) << 8)
            | (u64::from(off_bytes[2]) << 16)
            | (u64::from(off_bytes[3]) << 24)
            | (u64::from(off_bytes[4]) << 32);
        let bulk_offset = (raw_offset < format::FBULKDATA_OFFSET_INVALID).then_some(raw_offset);

        let lock_status = reader
            .read_u8(bulk_addr + nanite::offsets::FBULKDATA_LOCK_STATUS)
            .unwrap_or(0);

        let mut cid_raw = [0u8; 12];
        if !reader.read_bytes(bulk_addr + format::FBULKDATA_CHUNK_ID, &mut cid_raw) {
            return None;
        }

        Some(Self {
            raw_data_ptr,
            resolved_cpu_ptr,
            bulk_size,
            bulk_offset,
            lock_status,
            flags,
            chunk_id: IoChunkId::from_raw(cid_raw),
        })
    }

    #[inline]
    pub const fn is_unused(&self) -> bool {
        (self.flags & format::BULKDATA_UNUSED) != 0
    }

    #[inline]
    pub const fn is_optional_payload(&self) -> bool {
        (self.flags & format::BULKDATA_OPTIONAL_PAYLOAD) != 0
            || matches!(self.chunk_id.chunk_type(), IoChunkType::OptionalBulkData)
    }

    #[inline]
    pub fn has_iostore_location(&self) -> bool {
        !self.is_unused()
            && self.bulk_size > 0
            && self.bulk_offset.is_some()
            && self.chunk_id.is_valid()
    }
}

/// Reads `Nanite::FResources::StreamablePages` (`FByteBulkData` at `resources_ptr + 0x10`).
pub fn read_nanite_streamable_bulk_descriptor(
    reader: &impl MemoryReader,
    resources_ptr: u64,
) -> Option<BulkDataDescriptor> {
    let addr = resources_ptr.checked_add(nanite::offsets::FRESOURCES_STREAMABLE_PAGES)?;
    BulkDataDescriptor::read_from_memory(reader, addr)
}

/// Reads `FVirtualTextureDataChunk::BulkData` (`FByteBulkData` at `chunk_addr + 0x20`).
pub fn read_vt_chunk_bulk_descriptor(
    reader: &impl MemoryReader,
    chunk_addr: u64,
) -> Option<BulkDataDescriptor> {
    let addr = chunk_addr.checked_add(MIP_BULK_DATA)?;
    BulkDataDescriptor::read_from_memory(reader, addr)
}

// ---------------------------------------------------------------------------
// Bounded Byte-Budget LRU Cache (Zero-Unsafe, Exact O(log N) Eviction)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct BulkSliceKey {
    chunk_id: IoChunkId,
    offset: u64,
    length: usize,
}

/// Telemetry counters for [`IoStoreBulkReader`]'s bounded LRU cache and disk I/O.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct IoStoreCacheStats {
    pub hits: u64,
    pub misses: u64,
    pub evictions: u64,
    pub disk_block_reads: u64,
    pub cached_entries: usize,
    pub cached_bytes: usize,
    pub max_cache_bytes: usize,
}

struct BoundedSliceLru {
    max_bytes: usize,
    current_bytes: usize,
    next_tick: u64,
    entries: HashMap<BulkSliceKey, (u64, Vec<u8>)>,
    lru_order: BTreeMap<u64, BulkSliceKey>,
    hits: u64,
    misses: u64,
    evictions: u64,
}

impl BoundedSliceLru {
    fn new(max_bytes: usize) -> Self {
        Self {
            max_bytes,
            current_bytes: 0,
            next_tick: 1,
            entries: HashMap::new(),
            lru_order: BTreeMap::new(),
            hits: 0,
            misses: 0,
            evictions: 0,
        }
    }

    fn alloc_tick(&mut self) -> u64 {
        let t = self.next_tick;
        self.next_tick = self.next_tick.wrapping_add(1).max(1);
        t
    }

    fn get(&mut self, key: &BulkSliceKey) -> Option<Vec<u8>> {
        let tick = self.alloc_tick();
        if let Some((old_tick, data)) = self.entries.get_mut(key) {
            let prev = *old_tick;
            *old_tick = tick;
            let cloned = data.clone();
            self.lru_order.remove(&prev);
            self.lru_order.insert(tick, *key);
            self.hits = self.hits.saturating_add(1);
            Some(cloned)
        } else {
            self.misses = self.misses.saturating_add(1);
            None
        }
    }

    fn insert(&mut self, key: BulkSliceKey, data: Vec<u8>) {
        let size = data.len();
        if self.max_bytes == 0 || size == 0 || size > self.max_bytes {
            return;
        }
        if let Some((old_tick, old_data)) = self.entries.remove(&key) {
            self.lru_order.remove(&old_tick);
            self.current_bytes = self.current_bytes.saturating_sub(old_data.len());
        }
        while self.current_bytes.saturating_add(size) > self.max_bytes {
            let Some((_, victim_key)) = self.lru_order.pop_first() else {
                break;
            };
            if let Some((_, victim_data)) = self.entries.remove(&victim_key) {
                self.current_bytes = self.current_bytes.saturating_sub(victim_data.len());
                self.evictions = self.evictions.saturating_add(1);
            }
        }
        if self.current_bytes.saturating_add(size) <= self.max_bytes {
            let tick = self.alloc_tick();
            self.current_bytes += size;
            self.entries.insert(key, (tick, data));
            self.lru_order.insert(tick, key);
        }
    }

    fn clear(&mut self) {
        self.entries.clear();
        self.lru_order.clear();
        self.current_bytes = 0;
    }
}

// ---------------------------------------------------------------------------
// Mounted Container Storage & Pluggable Block Decompressor
// ---------------------------------------------------------------------------

/// Optional block decompressor callback `(method_name, compressed_bytes, expected_uncompressed_len)`.
///
/// Uncompressed blocks (`compression_method_index == 0` / `"None"`) are read natively without
/// calling this callback. Live callers (e.g. `ark-renderer-host`) can supply Oodle Kraken or Zstd
/// decompression here while keeping `ark-ue-bridge` dependency-clean and offline-testable.
pub type BlockDecompressor =
    Box<dyn Fn(&str, &[u8], usize) -> Result<Vec<u8>, String> + Send + Sync>;

enum ContainerBacking {
    /// Read-only `.ucas` file paths (`[0]` = `<stem>.ucas`, `[k]` = `<stem>_s{k}.ucas`).
    FilePartitions(Vec<PathBuf>),
    /// In-memory `.ucas` bytes for zero-disk-IO offline unit tests.
    Memory(Vec<u8>),
}

struct MountedContainer {
    #[allow(dead_code)]
    name: String,
    index: UtocIndex,
    backing: ContainerBacking,
}

impl MountedContainer {
    fn read_raw_block(
        &self,
        block_index: usize,
        blk: &CompressedBlockEntry,
    ) -> Result<Vec<u8>, IoStoreBulkError> {
        let comp_len = blk.compressed_size as usize;
        if comp_len > format::MAX_SAFE_DECOMPRESSED_BLOCK_BYTES {
            return Err(IoStoreBulkError::SliceTooLarge {
                requested: comp_len,
                limit: format::MAX_SAFE_DECOMPRESSED_BLOCK_BYTES,
            });
        }
        match &self.backing {
            ContainerBacking::Memory(buf) => {
                let start = usize::try_from(blk.offset).map_err(|_| {
                    IoStoreBulkError::TruncatedBlock {
                        block_index,
                        expected: comp_len,
                        actual: 0,
                    }
                })?;
                let end = start.checked_add(comp_len).ok_or(IoStoreBulkError::TruncatedBlock {
                    block_index,
                    expected: comp_len,
                    actual: 0,
                })?;
                let slice = buf.get(start..end).ok_or_else(|| {
                    let avail = buf.len().saturating_sub(start);
                    IoStoreBulkError::TruncatedBlock {
                        block_index,
                        expected: comp_len,
                        actual: avail,
                    }
                })?;
                Ok(slice.to_vec())
            }
            ContainerBacking::FilePartitions(paths) => {
                let (part_idx, part_off) = if self.index.header.partition_count > 1
                    && self.index.header.partition_size > 0
                    && self.index.header.partition_size != u64::MAX
                {
                    let p = (blk.offset / self.index.header.partition_size) as usize;
                    let o = blk.offset % self.index.header.partition_size;
                    (p, o)
                } else {
                    (0usize, blk.offset)
                };
                let path = paths.get(part_idx).ok_or_else(|| {
                    IoStoreBulkError::Io(format!(
                        "missing .ucas partition {part_idx} for container {}",
                        self.name
                    ))
                })?;
                let mut file = File::open(path)
                    .map_err(|e| IoStoreBulkError::Io(format!("open {}: {e}", path.display())))?;
                file.seek(SeekFrom::Start(part_off)).map_err(|e| {
                    IoStoreBulkError::Io(format!("seek {}+{part_off}: {e}", path.display()))
                })?;
                let mut raw = vec![0u8; comp_len];
                if let Err(e) = file.read_exact(&mut raw) {
                    if e.kind() == std::io::ErrorKind::UnexpectedEof {
                        return Err(IoStoreBulkError::TruncatedBlock {
                            block_index,
                            expected: comp_len,
                            actual: 0,
                        });
                    }
                    return Err(IoStoreBulkError::Io(format!(
                        "read {}+{part_off} ({comp_len} B): {e}",
                        path.display()
                    )));
                }
                Ok(raw)
            }
        }
    }
}

/// Summary returned by [`IoStoreBulkReader::mount_paks_dir`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MountDirReport {
    pub containers_mounted: usize,
    pub containers_skipped: usize,
    pub total_chunks_indexed: usize,
}

// ---------------------------------------------------------------------------
// Virtual Texture Chunk Slicing & High-Res Stitching Descriptors
// ---------------------------------------------------------------------------

/// Offline or live descriptor for a single `FVirtualTextureDataChunk` slice inside IoStore.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VtChunkRequest {
    pub chunk_id: IoChunkId,
    /// Byte offset inside the IoStore `.ubulk`/`.uptnl` chunk (`BulkDataOffset`).
    pub chunk_offset: u64,
    /// Byte size of the VT chunk (`ChunkSize` / `BulkDataSize` / `SizeInBytes`).
    pub chunk_size: u32,
    /// UE5 `EVirtualTextureCodec` byte for the target layer (`4` = `RawGPU`).
    pub codec_type: u8,
}

/// Metadata required to stitch a single mip level (`v_level`) and layer (`layer_index`) from a
/// raw `FVirtualTextureDataChunk` byte buffer using [`material_vt::vt_get_tile_offset`].
pub struct VtMipLayout<'a> {
    pub info: VirtualTextureInfo,
    pub v_level: u32,
    pub layer_index: u32,
    pub chunk_size_in_bytes: u32,
    pub tile_offset_in_chunk: &'a [u32],
    pub tile_index_per_mip: &'a [u32],
    pub tile_index_per_chunk: &'a [u32],
    pub chunk_index_per_mip: &'a [u32],
    pub base_offset_per_mip: &'a [u32],
    pub tile_data_offset_per_layer: &'a [u32],
    pub v2_addresses: &'a [u32],
    pub v2_offsets: &'a [u32],
}

/// Stitched + CPU-decoded high-res Virtual Texture mip (`512px`–`2048px`) ready for GPU upload
/// or offline pixel verification.
pub struct DecodedVtMip {
    /// Contiguous native-format mip (`BC1`/`BC3`/`BC4`/`BC5`/`BC7`/`RGBA8`/`BGRA8`).
    pub mip: TextureMipData,
    /// Full `RGBA8` (`width * height * 4` bytes) produced by `material_vt`'s BC1/BC3/BC4/BC5/BC7 decoders.
    pub rgba8: Vec<u8>,
    pub v_level: u32,
    pub layer_index: u32,
    pub tiles_decoded: u32,
    pub tiles_total: u32,
}

impl fmt::Debug for DecodedVtMip {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DecodedVtMip")
            .field("width", &self.mip.width)
            .field("height", &self.mip.height)
            .field("format", &self.mip.format)
            .field("mip_bytes_len", &self.mip.bytes.len())
            .field("rgba8_len", &self.rgba8.len())
            .field("v_level", &self.v_level)
            .field("layer_index", &self.layer_index)
            .field("tiles_decoded", &self.tiles_decoded)
            .field("tiles_total", &self.tiles_total)
            .finish()
    }
}

// ---------------------------------------------------------------------------
// IoStoreBulkReader
// ---------------------------------------------------------------------------

/// Read-only UE 5.8.3 `.utoc`/`.ucas` bulk reader with bounded LRU slice caching, direct Nanite
/// `StreamablePages` leaf-page decoding, and high-res (`512px`–`2048px`) Virtual Texture chunk
/// stitching + BC1/BC3/BC4/BC5/BC7 decoding.
pub struct IoStoreBulkReader {
    containers: Vec<MountedContainer>,
    decompressor: Option<BlockDecompressor>,
    cache: BoundedSliceLru,
    disk_block_reads: u64,
}

impl Default for IoStoreBulkReader {
    fn default() -> Self {
        Self::new(format::DEFAULT_CACHE_CAPACITY_BYTES)
    }
}

impl IoStoreBulkReader {
    /// Creates an empty reader with a bounded LRU cache (`max_cache_bytes` RAM ceiling).
    pub fn new(max_cache_bytes: usize) -> Self {
        Self {
            containers: Vec::new(),
            decompressor: None,
            cache: BoundedSliceLru::new(max_cache_bytes),
            disk_block_reads: 0,
        }
    }

    /// Creates an empty reader with a custom block decompressor callback (e.g. Oodle Kraken / Zstd).
    pub fn with_decompressor(max_cache_bytes: usize, decompressor: BlockDecompressor) -> Self {
        Self {
            containers: Vec::new(),
            decompressor: Some(decompressor),
            cache: BoundedSliceLru::new(max_cache_bytes),
            disk_block_reads: 0,
        }
    }

    /// Installs or replaces the block decompressor callback used for compressed `.ucas` blocks.
    pub fn set_decompressor(&mut self, decompressor: BlockDecompressor) {
        self.decompressor = Some(decompressor);
    }

    /// Mounts a read-only `.utoc` file and automatically pairs `<stem>.ucas` (plus `<stem>_s{k}.ucas`
    /// for multi-partition containers). Returns the number of chunks indexed in the mounted container.
    pub fn mount_utoc_file(&mut self, utoc_path: impl AsRef<Path>) -> Result<usize, IoStoreBulkError> {
        let utoc_path = utoc_path.as_ref();
        let bytes = std::fs::read(utoc_path).map_err(|e| {
            IoStoreBulkError::Io(format!("read {}: {e}", utoc_path.display()))
        })?;
        let index = UtocIndex::parse(&bytes)?;
        let part_count = index.header.partition_count.max(1) as usize;
        let stem = utoc_path
            .file_stem()
            .and_then(|s| s.to_str())
            .ok_or_else(|| IoStoreBulkError::Io(format!("invalid utoc path {}", utoc_path.display())))?;
        let parent = utoc_path.parent().unwrap_or_else(|| Path::new("."));

        let mut ucas_paths = Vec::with_capacity(part_count);
        for p in 0..part_count {
            let fname = if p == 0 {
                format!("{stem}.ucas")
            } else {
                format!("{stem}_s{p}.ucas")
            };
            ucas_paths.push(parent.join(fname));
        }

        let count = index.chunk_ids.len();
        self.containers.push(MountedContainer {
            name: stem.to_string(),
            index,
            backing: ContainerBacking::FilePartitions(ucas_paths),
        });
        Ok(count)
    }

    /// Mounts an explicit `.utoc` + single-partition `.ucas` file pair read-only.
    pub fn mount_utoc_and_ucas(
        &mut self,
        utoc_path: impl AsRef<Path>,
        ucas_path: impl AsRef<Path>,
    ) -> Result<usize, IoStoreBulkError> {
        let utoc_path = utoc_path.as_ref();
        let bytes = std::fs::read(utoc_path).map_err(|e| {
            IoStoreBulkError::Io(format!("read {}: {e}", utoc_path.display()))
        })?;
        let index = UtocIndex::parse(&bytes)?;
        let count = index.chunk_ids.len();
        let name = utoc_path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("utoc")
            .to_string();
        self.containers.push(MountedContainer {
            name,
            index,
            backing: ContainerBacking::FilePartitions(vec![ucas_path.as_ref().to_path_buf()]),
        });
        Ok(count)
    }

    /// Scans a UE5 `Content/Paks/` directory read-only and mounts every non-encrypted `*.utoc`
    /// container in deterministic filename order (skipping encrypted or unreadable files cleanly).
    pub fn mount_paks_dir(&mut self, paks_dir: impl AsRef<Path>) -> Result<MountDirReport, IoStoreBulkError> {
        let dir = paks_dir.as_ref();
        let entries = std::fs::read_dir(dir)
            .map_err(|e| IoStoreBulkError::Io(format!("read_dir {}: {e}", dir.display())))?;
        let mut utocs: Vec<PathBuf> = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            if path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("utoc"))
            {
                utocs.push(path);
            }
        }
        utocs.sort();

        let mut report = MountDirReport::default();
        for utoc in utocs {
            match self.mount_utoc_file(&utoc) {
                Ok(chunks) => {
                    report.containers_mounted += 1;
                    report.total_chunks_indexed += chunks;
                }
                Err(_) => {
                    report.containers_skipped += 1;
                }
            }
        }
        Ok(report)
    }

    /// Mounts an in-memory `.utoc`/`.ucas` container pair (zero filesystem I/O, ideal for offline tests).
    pub fn mount_memory_container(
        &mut self,
        name: impl Into<String>,
        utoc_bytes: &[u8],
        ucas_bytes: Vec<u8>,
    ) -> Result<usize, IoStoreBulkError> {
        let index = UtocIndex::parse(utoc_bytes)?;
        let count = index.chunk_ids.len();
        self.containers.push(MountedContainer {
            name: name.into(),
            index,
            backing: ContainerBacking::Memory(ucas_bytes),
        });
        Ok(count)
    }

    #[inline]
    pub fn container_count(&self) -> usize {
        self.containers.len()
    }

    pub fn total_indexed_chunks(&self) -> usize {
        self.containers
            .iter()
            .map(|c| c.index.chunk_ids.len())
            .sum()
    }

    /// Returns a snapshot of bounded LRU cache hit/miss/eviction and block I/O telemetry.
    pub fn stats(&self) -> IoStoreCacheStats {
        IoStoreCacheStats {
            hits: self.cache.hits,
            misses: self.cache.misses,
            evictions: self.cache.evictions,
            disk_block_reads: self.disk_block_reads,
            cached_entries: self.cache.entries.len(),
            cached_bytes: self.cache.current_bytes,
            max_cache_bytes: self.cache.max_bytes,
        }
    }

    /// Clears all cached bulk slices without unmounting containers.
    pub fn clear_cache(&mut self) {
        self.cache.clear();
    }

    /// Finds `(container_index, toc_entry_index)` for `chunk_id` across all mounted `.utoc` indices.
    /// Searches in reverse mount order so newer patch containers override base containers (UE5 rule).
    fn locate_chunk(&self, chunk_id: &IoChunkId) -> Option<(usize, usize)> {
        if !chunk_id.is_valid() {
            return None;
        }
        for (ci, container) in self.containers.iter().enumerate().rev() {
            if let Some(entry_idx) = container.index.lookup_chunk_index(chunk_id) {
                return Some((ci, entry_idx));
            }
        }
        None
    }

    /// True if `chunk_id` is present in any mounted `.utoc` index.
    pub fn contains_chunk(&self, chunk_id: &IoChunkId) -> bool {
        self.locate_chunk(chunk_id).is_some()
    }

    /// Returns the uncompressed byte length of `chunk_id` if present in any mounted container.
    pub fn chunk_length(&self, chunk_id: &IoChunkId) -> Option<u64> {
        let (ci, entry_idx) = self.locate_chunk(chunk_id)?;
        self.containers[ci]
            .index
            .offset_lengths
            .get(entry_idx)
            .map(|ol| ol.length)
    }

    /// Reads an exact uncompressed byte slice `[offset .. offset + length]` from `chunk_id`,
    /// decompressing ONLY the compression blocks that overlap the requested byte range and
    /// caching the result in the bounded LRU cache.
    pub fn read_chunk_slice(
        &mut self,
        chunk_id: IoChunkId,
        offset: u64,
        length: usize,
    ) -> Result<Vec<u8>, IoStoreBulkError> {
        if !chunk_id.is_valid() {
            return Err(IoStoreBulkError::InvalidChunkId);
        }
        if length > format::MAX_SAFE_BULK_SLICE_BYTES {
            return Err(IoStoreBulkError::SliceTooLarge {
                requested: length,
                limit: format::MAX_SAFE_BULK_SLICE_BYTES,
            });
        }
        if length == 0 {
            return Ok(Vec::new());
        }

        let cache_key = BulkSliceKey {
            chunk_id,
            offset,
            length,
        };
        if let Some(hit) = self.cache.get(&cache_key) {
            return Ok(hit);
        }

        let (container_idx, entry_idx) = self
            .locate_chunk(&chunk_id)
            .ok_or(IoStoreBulkError::ChunkNotFound(chunk_id))?;

        let container = &self.containers[container_idx];
        let ol = *container
            .index
            .offset_lengths
            .get(entry_idx)
            .ok_or(IoStoreBulkError::ChunkNotFound(chunk_id))?;

        let slice_end = offset
            .checked_add(length as u64)
            .ok_or(IoStoreBulkError::SliceOutOfBounds {
                offset,
                length,
                chunk_length: ol.length,
            })?;
        if slice_end > ol.length {
            return Err(IoStoreBulkError::SliceOutOfBounds {
                offset,
                length,
                chunk_length: ol.length,
            });
        }

        let block_size = u64::from(container.index.header.compression_block_size);
        let abs_start = ol
            .offset
            .checked_add(offset)
            .ok_or(IoStoreBulkError::SliceOutOfBounds {
                offset,
                length,
                chunk_length: ol.length,
            })?;
        let abs_end = abs_start
            .checked_add(length as u64)
            .ok_or(IoStoreBulkError::SliceOutOfBounds {
                offset,
                length,
                chunk_length: ol.length,
            })?;

        let first_block = usize::try_from(abs_start / block_size).map_err(|_| {
            IoStoreBulkError::BlockOutOfBounds {
                block_index: usize::MAX,
                block_count: container.index.compression_blocks.len(),
            }
        })?;
        let last_block = usize::try_from((abs_end - 1) / block_size).map_err(|_| {
            IoStoreBulkError::BlockOutOfBounds {
                block_index: usize::MAX,
                block_count: container.index.compression_blocks.len(),
            }
        })?;

        let mut out = Vec::with_capacity(length);
        let mut offset_in_block = (abs_start % block_size) as usize;
        let mut remaining = length;
        let mut blocks_read = 0u64;

        for bi in first_block..=last_block {
            if remaining == 0 {
                break;
            }
            let blk = container
                .index
                .compression_blocks
                .get(bi)
                .ok_or(IoStoreBulkError::BlockOutOfBounds {
                    block_index: bi,
                    block_count: container.index.compression_blocks.len(),
                })?;

            let expected_uncomp = blk.uncompressed_size as usize;
            if expected_uncomp == 0 || expected_uncomp > format::MAX_SAFE_DECOMPRESSED_BLOCK_BYTES {
                return Err(IoStoreBulkError::TruncatedBlock {
                    block_index: bi,
                    expected: expected_uncomp,
                    actual: 0,
                });
            }

            let raw = container.read_raw_block(bi, blk)?;
            blocks_read = blocks_read.saturating_add(1);

            let method = container.index.method_name(blk.compression_method_index)?;
            let decoded = if blk.compression_method_index == 0
                || method.is_empty()
                || method.eq_ignore_ascii_case("none")
            {
                if raw.len() != expected_uncomp {
                    return Err(IoStoreBulkError::TruncatedBlock {
                        block_index: bi,
                        expected: expected_uncomp,
                        actual: raw.len(),
                    });
                }
                raw
            } else {
                let decomp = self.decompressor.as_ref().ok_or_else(|| {
                    IoStoreBulkError::UnsupportedCompressionMethod(method.to_string())
                })?;
                let dec = decomp(method, &raw, expected_uncomp).map_err(|detail| {
                    IoStoreBulkError::DecompressionFailed {
                        method: method.to_string(),
                        detail,
                    }
                })?;
                if dec.len() != expected_uncomp {
                    return Err(IoStoreBulkError::DecompressionFailed {
                        method: method.to_string(),
                        detail: format!(
                            "decoded {} bytes, expected {}",
                            dec.len(),
                            expected_uncomp
                        ),
                    });
                }
                dec
            };

            if offset_in_block >= decoded.len() {
                return Err(IoStoreBulkError::TruncatedBlock {
                    block_index: bi,
                    expected: offset_in_block + 1,
                    actual: decoded.len(),
                });
            }
            let take = remaining.min(decoded.len() - offset_in_block);
            out.extend_from_slice(&decoded[offset_in_block..offset_in_block + take]);
            remaining -= take;
            offset_in_block = 0;
        }

        self.disk_block_reads = self.disk_block_reads.saturating_add(blocks_read);

        if out.len() != length {
            return Err(IoStoreBulkError::TruncatedBlock {
                block_index: last_block,
                expected: length,
                actual: out.len(),
            });
        }

        self.cache.insert(cache_key, out.clone());
        Ok(out)
    }

    /// Reads `[relative_offset .. relative_offset + length]` from a UE 5.8.3 [`BulkDataDescriptor`],
    /// validating `BulkDataOffset`, `BulkDataSize`, and `BulkChunkId` (handling both
    /// `EIoChunkType::BulkData` and `OptionalBulkData`).
    pub fn read_bulk_descriptor_slice(
        &mut self,
        desc: &BulkDataDescriptor,
        relative_offset: u64,
        length: usize,
    ) -> Result<Vec<u8>, IoStoreBulkError> {
        if desc.is_unused() {
            return Err(IoStoreBulkError::InvalidBulkDescriptor(
                "BULKDATA_Unused flag is set",
            ));
        }
        if !desc.chunk_id.is_valid() {
            return Err(IoStoreBulkError::InvalidChunkId);
        }
        let base_offset = desc.bulk_offset.ok_or(IoStoreBulkError::InvalidBulkDescriptor(
            "BulkDataOffset is INDEX_NONE (0xFFFFFFFFFF)",
        ))?;
        let rel_end = relative_offset
            .checked_add(length as u64)
            .ok_or(IoStoreBulkError::SliceOutOfBounds {
                offset: relative_offset,
                length,
                chunk_length: desc.bulk_size,
            })?;
        if rel_end > desc.bulk_size {
            return Err(IoStoreBulkError::SliceOutOfBounds {
                offset: relative_offset,
                length,
                chunk_length: desc.bulk_size,
            });
        }
        let chunk_offset =
            base_offset
                .checked_add(relative_offset)
                .ok_or(IoStoreBulkError::SliceOutOfBounds {
                    offset: relative_offset,
                    length,
                    chunk_length: desc.bulk_size,
                })?;

        // Resolve exact chunk id first; if OptionalPayload flag is set on a BulkData id, fall back
        // to the paired OptionalBulkData (.uptnl) chunk cleanly.
        let resolved_id = if self.contains_chunk(&desc.chunk_id) {
            desc.chunk_id
        } else if desc.is_optional_payload() {
            let opt_id = desc.chunk_id.with_chunk_type(IoChunkType::OptionalBulkData);
            if self.contains_chunk(&opt_id) {
                opt_id
            } else {
                return Err(IoStoreBulkError::ChunkNotFound(desc.chunk_id));
            }
        } else {
            return Err(IoStoreBulkError::ChunkNotFound(desc.chunk_id));
        };

        self.read_chunk_slice(resolved_id, chunk_offset, length)
    }

    // -----------------------------------------------------------------------
    // Nanite StreamablePages Leaf-Page Resolution & Decoding (Closes E001)
    // -----------------------------------------------------------------------

    /// Fetches the raw bytes (`FFixupChunk` + `PageDiskData`) of one streaming leaf page from
    /// `Nanite::FResources::StreamablePages` using `FPageStreamingState::{bulk_offset, bulk_size}`.
    pub fn read_nanite_streamable_page_bytes(
        &mut self,
        streamable_pages: &BulkDataDescriptor,
        page_state: &PageStreamingState,
    ) -> Result<Vec<u8>, IoStoreBulkError> {
        let bulk_size = page_state.bulk_size as usize;
        if bulk_size == 0 {
            return Err(IoStoreBulkError::InvalidBulkDescriptor(
                "FPageStreamingState::bulk_size is 0",
            ));
        }
        if bulk_size > nanite::offsets::MAX_SAFE_PAGE_BYTES {
            return Err(IoStoreBulkError::SliceTooLarge {
                requested: bulk_size,
                limit: nanite::offsets::MAX_SAFE_PAGE_BYTES,
            });
        }
        self.read_bulk_descriptor_slice(streamable_pages, u64::from(page_state.bulk_offset), bulk_size)
    }

    /// Resolves one Nanite streaming leaf page from `.utoc`/`.ucas` by
    /// `FPageStreamingState::{bulk_offset, bulk_size}` and feeds it directly into
    /// [`nanite::decode_nanite_page`].
    pub fn decode_nanite_leaf_page(
        &mut self,
        streamable_pages: &BulkDataDescriptor,
        page_state: &PageStreamingState,
        position_precision: i32,
        normal_precision: i32,
        target_lod_error: f32,
    ) -> Result<Vec<DecodedNaniteCluster>, IoStoreBulkError> {
        let page_bytes = self.read_nanite_streamable_page_bytes(streamable_pages, page_state)?;
        let clusters = decode_nanite_page(
            &page_bytes,
            position_precision,
            normal_precision,
            target_lod_error,
        )?;
        Ok(clusters)
    }

    /// End-to-end live-memory + IoStore Nanite decoder ready for `ark-renderer-host/src/live/cache_mesh.rs`.
    ///
    /// Resolution order for every streaming leaf page (`num_root_pages..states.len()`):
    /// 1. CPU-resident `StreamablePages` (`nanite::read_nanite_streamable_page_bytes`, zero disk I/O),
    /// 2. CPU-staged `Nanite::GStreamingManager::PendingPages` (when `exe_base != 0`),
    /// 3. Direct `.utoc`/`.ucas` bulk read via `StreamablePages` `BulkDataDescriptor` + bounded LRU cache.
    ///
    /// When streaming leaf pages decode at `target_lod_error <= 0.0`, `FULL_LEAF` / `STREAMING_LEAF`
    /// clusters supersede coarse `ROOT_LEAF` parents so triangles are never double-drawn.
    pub fn decode_static_mesh_nanite_with_iostore(
        &mut self,
        reader: &impl MemoryReader,
        exe_base: u64,
        static_mesh_ptr: u64,
        target_lod_error: f32,
    ) -> Result<DecodedNaniteMesh, IoStoreBulkError> {
        let meta = read_static_mesh_nanite_header(reader, static_mesh_ptr)
            .filter(|m| m.has_nanite_data())
            .ok_or(IoStoreBulkError::InvalidBulkDescriptor(
                "UStaticMesh has no valid Nanite::FResources",
            ))?;

        let states = read_nanite_page_streaming_states(reader, &meta)
            .filter(|s| !s.is_empty())
            .ok_or(IoStoreBulkError::InvalidBulkDescriptor(
                "Nanite::FResources::PageStreamingStates unreadable or empty",
            ))?;

        let streamable_desc = read_nanite_streamable_bulk_descriptor(reader, meta.resources_ptr);
        let root_count = meta.num_root_pages.min(states.len() as u32);

        let mut staged_pages = if exe_base != 0
            && meta.is_registered_in_streaming_manager()
            && (states.len() as u32) > root_count
        {
            read_streaming_manager_staged_pages(reader, exe_base, &meta, &states)
        } else {
            BTreeMap::new()
        };

        let mut streaming_clusters: Vec<DecodedNaniteCluster> = Vec::new();
        let mut streaming_groups: BTreeSet<u32> = BTreeSet::new();
        let mut streamable_pages_decoded = 0usize;
        let total_streaming_pages = (states.len() as u32).saturating_sub(root_count) as usize;

        for page_idx in root_count..(states.len() as u32) {
            let state = &states[page_idx as usize];
            let page_bytes = read_nanite_streamable_page_bytes(reader, &meta, &states, page_idx)
                .or_else(|| staged_pages.remove(&page_idx))
                .or_else(|| {
                    let desc = streamable_desc.as_ref()?;
                    if !desc.has_iostore_location() {
                        return None;
                    }
                    self.read_nanite_streamable_page_bytes(desc, state).ok()
                });

            let Some(bytes) = page_bytes else {
                continue;
            };
            if let Ok(decoded) = decode_nanite_page(
                &bytes,
                meta.position_precision,
                meta.normal_precision,
                target_lod_error,
            ) {
                if !decoded.is_empty() {
                    for c in &decoded {
                        streaming_groups.insert(c.group_index);
                    }
                    streaming_clusters.extend(decoded);
                    streamable_pages_decoded += 1;
                }
            }
        }

        let mut root_clusters: Vec<DecodedNaniteCluster> = Vec::new();
        let mut root_pages_decoded = 0usize;
        if meta.has_resident_root_data() {
            for root_idx in 0..root_count {
                let Some(bytes) = read_nanite_root_page_bytes(reader, &meta, &states, root_idx)
                else {
                    continue;
                };
                if let Ok(decoded) = decode_nanite_page(
                    &bytes,
                    meta.position_precision,
                    meta.normal_precision,
                    target_lod_error,
                ) {
                    if !decoded.is_empty() {
                        root_clusters.extend(decoded);
                        root_pages_decoded += 1;
                    }
                }
            }
        }

        let source_cluster_count = streaming_clusters.len() + root_clusters.len();
        if source_cluster_count == 0 {
            return Err(IoStoreBulkError::InvalidBulkDescriptor(
                "no Nanite root or streamable leaf pages could be decoded",
            ));
        }

        let selected: Vec<DecodedNaniteCluster> = if streamable_pages_decoded > 0 {
            let all_streaming_loaded =
                total_streaming_pages > 0 && streamable_pages_decoded == total_streaming_pages;
            let mut combined = Vec::with_capacity(source_cluster_count);
            for c in streaming_clusters {
                combined.push(c);
            }
            if target_lod_error <= 0.0 {
                for c in root_clusters {
                    let is_full_leaf =
                        (c.flags & nanite::offsets::NANITE_CLUSTER_FLAG_FULL_LEAF) != 0;
                    let superseded = streaming_groups.contains(&c.group_index);
                    // Retain root FULL_LEAF clusters (no finer children) and uncovered root shells
                    // under partial streaming; never double-draw coarse ROOT_LEAF parents!
                    if is_full_leaf || (!all_streaming_loaded && !superseded) {
                        combined.push(c);
                    }
                }
            }
            combined
        } else {
            root_clusters
        };

        let selected_cluster_count = selected.len();
        let mut mesh = merge_clusters_to_mesh(&selected);
        mesh.source_cluster_count = source_cluster_count;
        mesh.selected_cluster_count = selected_cluster_count;
        mesh.root_pages_decoded = root_pages_decoded;
        mesh.streamable_pages_decoded = streamable_pages_decoded;

        if mesh.positions.is_empty() || mesh.indices.is_empty() {
            return Err(IoStoreBulkError::InvalidBulkDescriptor(
                "merged Nanite clusters produced zero triangles",
            ));
        }
        Ok(mesh)
    }

    // -----------------------------------------------------------------------
    // Virtual Texture High-Res (512px-2048px) Chunk Slicing & Decoding (Closes E003)
    // -----------------------------------------------------------------------

    /// Reads raw bytes of one `FVirtualTextureDataChunk` from `.utoc`/`.ucas` by
    /// `ChunkOffset` / `ChunkSize`, enforcing `EVirtualTextureCodec::RawGPU` (`4`) and LRU caching.
    pub fn read_vt_chunk_bytes(&mut self, req: &VtChunkRequest) -> Result<Vec<u8>, IoStoreBulkError> {
        if req.codec_type != format::VT_CODEC_RAW_GPU {
            return Err(IoStoreBulkError::VirtualTextureDecode(
                "VT chunk codec is not RawGPU (4)",
            ));
        }
        if req.chunk_size == 0 {
            return Err(IoStoreBulkError::VirtualTextureDecode(
                "VT chunk_size is 0",
            ));
        }
        self.read_chunk_slice(req.chunk_id, req.chunk_offset, req.chunk_size as usize)
    }

    /// Fetches a high-res VT chunk (`512px`–`2048px`) from IoStore and stitches all Morton-ordered
    /// tiles for `(layout.v_level, layout.layer_index)` with exact gutter stripping into a
    /// contiguous GPU-ready [`TextureMipData`] (`BC1`/`BC3`/`BC4`/`BC5`/`BC7`/`RGBA8`/`BGRA8`).
    pub fn decode_vt_chunk_mip(
        &mut self,
        req: &VtChunkRequest,
        layout: &VtMipLayout<'_>,
    ) -> Result<TextureMipData, IoStoreBulkError> {
        let chunk_bytes = self.read_vt_chunk_bytes(req)?;
        let (mip, _, _) = stitch_vt_mip_from_chunk_bytes(layout, &chunk_bytes)?;
        Ok(mip)
    }

    /// Fetches a high-res VT chunk (`512px`–`2048px`) from IoStore, stitches it, and decodes it
    /// directly through [`material_vt`]'s BC1/BC3/BC4/BC5/BC7 CPU decoders (`decode_normal_mip_to_rgba8`
    /// for `BC5`, `decode_mip_to_rgba8` for all other formats).
    pub fn decode_vt_chunk_mip_rgba8(
        &mut self,
        req: &VtChunkRequest,
        layout: &VtMipLayout<'_>,
    ) -> Result<DecodedVtMip, IoStoreBulkError> {
        let chunk_bytes = self.read_vt_chunk_bytes(req)?;
        let (mip, tiles_decoded, tiles_total) = stitch_vt_mip_from_chunk_bytes(layout, &chunk_bytes)?;
        let rgba8 = if mip.format == PixelFormatKind::Bc5 {
            decode_normal_mip_to_rgba8(&mip)
        } else {
            decode_mip_to_rgba8(&mip)
        }
        .ok_or(IoStoreBulkError::VirtualTextureDecode(
            "material_vt BC/RGBA decoder rejected stitched VT mip",
        ))?;

        Ok(DecodedVtMip {
            mip,
            rgba8,
            v_level: layout.v_level,
            layer_index: layout.layer_index,
            tiles_decoded,
            tiles_total,
        })
    }

    /// Live-memory + IoStore high-res Virtual Texture layer extractor ready for
    /// `ark-renderer-host/src/live/cache_tex.rs`.
    ///
    /// Walks `v_level = 0..info.num_mips` up to `max_dim` (e.g. `1024` or `2048`). For each mip's
    /// `FVirtualTextureDataChunk`, uses CPU-resident RAM when mapped, otherwise fetches the chunk
    /// directly from `.utoc`/`.ucas` via `BulkDataDescriptor` (`BulkChunkId`, `BulkDataOffset`,
    /// `BulkDataSize`) + bounded LRU cache — never stopping at coarse resident mip-tails!
    pub fn read_virtual_texture_layer_mip_with_iostore(
        &mut self,
        reader: &impl MemoryReader,
        exe_base: u64,
        vt_ptr: u64,
        layer_index: u32,
        max_dim: u32,
    ) -> Result<TextureMipData, IoStoreBulkError> {
        let info = read_virtual_texture_info(reader, exe_base, vt_ptr)
            .ok_or(IoStoreBulkError::VirtualTextureDecode("unreadable FVirtualTextureBuiltData"))?;
        if layer_index >= info.num_layers || layer_index >= 8 {
            return Err(IoStoreBulkError::VirtualTextureDecode(
                "VT layer_index out of range",
            ));
        }
        let format = info.layer_formats[layer_index as usize].ok_or(
            IoStoreBulkError::VirtualTextureDecode("unknown VT layer pixel format"),
        )?;
        let (block_dim, _) = pixel_format_block_layout(format).ok_or(
            IoStoreBulkError::VirtualTextureDecode("unsupported VT pixel format"),
        )?;
        let padded_tile = info
            .tile_size
            .checked_add(info.tile_border.checked_mul(2).ok_or(
                IoStoreBulkError::VirtualTextureDecode("VT tile_border overflow"),
            )?)
            .ok_or(IoStoreBulkError::VirtualTextureDecode("VT padded_tile overflow"))?;
        if padded_tile == 0 || !padded_tile.is_multiple_of(block_dim) {
            return Err(IoStoreBulkError::VirtualTextureDecode(
                "VT padded_tile not block-aligned",
            ));
        }

        let chunks_hdr = reader
            .read_tarray_header(vt_ptr + VT_CHUNKS)
            .filter(|h| (1..=64).contains(&h.num))
            .ok_or(IoStoreBulkError::VirtualTextureDecode("invalid VT Chunks TArray"))?;

        let chunk_index_per_mip = read_u32_tarray(reader, vt_ptr + VT_CHUNK_INDEX_PER_MIP, 32)
            .ok_or(IoStoreBulkError::VirtualTextureDecode("unreadable ChunkIndexPerMip"))?;
        let tile_offset_in_chunk =
            read_u32_tarray(reader, vt_ptr + VT_TILE_OFFSET_IN_CHUNK, 1 << 18).unwrap_or_default();
        let tile_index_per_mip = if !tile_offset_in_chunk.is_empty() {
            read_u32_tarray(reader, vt_ptr + VT_TILE_INDEX_PER_MIP, 32)
                .ok_or(IoStoreBulkError::VirtualTextureDecode("unreadable TileIndexPerMip"))?
        } else {
            Vec::new()
        };
        let tile_index_per_chunk = if !tile_offset_in_chunk.is_empty() {
            read_u32_tarray(reader, vt_ptr + VT_TILE_INDEX_PER_CHUNK, 128)
                .ok_or(IoStoreBulkError::VirtualTextureDecode("unreadable TileIndexPerChunk"))?
        } else {
            Vec::new()
        };
        let base_offset_per_mip = if tile_offset_in_chunk.is_empty() {
            read_u32_tarray(reader, vt_ptr + VT_BASE_OFFSET_PER_MIP, 32)
                .ok_or(IoStoreBulkError::VirtualTextureDecode("unreadable BaseOffsetPerMip"))?
        } else {
            Vec::new()
        };
        let tile_data_offset_per_layer = if tile_offset_in_chunk.is_empty() {
            read_u32_tarray(reader, vt_ptr + VT_TILE_DATA_OFFSET_PER_LAYER, 16)
                .ok_or(IoStoreBulkError::VirtualTextureDecode("unreadable TileDataOffsetPerLayer"))?
        } else {
            Vec::new()
        };
        let tile_offset_data_hdr = if tile_offset_in_chunk.is_empty() {
            reader
                .read_tarray_header(vt_ptr + VT_TILE_OFFSET_DATA)
                .ok_or(IoStoreBulkError::VirtualTextureDecode("unreadable TileOffsetData"))?
        } else {
            TArrayHeader::default()
        };

        let mut last_err =
            IoStoreBulkError::VirtualTextureDecode("no readable VT mip within max_dim");

        for v_level in 0..info.num_mips {
            let mip_w = (info.block_width >> v_level).max(1);
            let mip_h = (info.block_height >> v_level).max(1);
            if mip_w > max_dim || mip_h > max_dim {
                continue;
            }
            let Some(&chunk_idx) = chunk_index_per_mip.get(v_level as usize) else {
                continue;
            };
            if chunk_idx >= chunks_hdr.num {
                continue;
            }
            let chunk_addr = chunks_hdr.data + u64::from(chunk_idx) * VT_CHUNK_STRIDE;
            if !is_valid_user_range(chunk_addr, VT_CHUNK_STRIDE as usize) {
                continue;
            }
            let Some(chunk_size_in_bytes) = reader.read_u32_le(chunk_addr + VT_CHUNK_SIZE_IN_BYTES)
            else {
                continue;
            };
            let codec = reader
                .read_u8(chunk_addr + VT_CHUNK_CODEC_TYPE + u64::from(layer_index))
                .unwrap_or(format::VT_CODEC_RAW_GPU);
            if codec != format::VT_CODEC_RAW_GPU {
                continue;
            }

            let Some(desc) = read_vt_chunk_bulk_descriptor(reader, chunk_addr) else {
                continue;
            };

            let read_len = usize::try_from(desc.bulk_size)
                .ok()
                .filter(|&n| n > 0 && n <= format::MAX_SAFE_BULK_SLICE_BYTES)
                .or_else(|| {
                    (chunk_size_in_bytes > 0
                        && (chunk_size_in_bytes as usize) <= format::MAX_SAFE_BULK_SLICE_BYTES)
                        .then_some(chunk_size_in_bytes as usize)
                });
            let Some(read_len) = read_len else {
                continue;
            };

            // 1. Prefer CPU-resident mapped RAM when already present; 2. Else read from IoStore!
            let chunk_bytes = if desc.resolved_cpu_ptr != 0
                && is_valid_user_range(desc.resolved_cpu_ptr, read_len)
            {
                let mut buf = vec![0u8; read_len];
                if reader.read_bytes(desc.resolved_cpu_ptr, &mut buf) {
                    Ok(buf)
                } else {
                    self.read_bulk_descriptor_slice(&desc, 0, read_len)
                }
            } else {
                self.read_bulk_descriptor_slice(&desc, 0, read_len)
            };

            let chunk_bytes = match chunk_bytes {
                Ok(b) => b,
                Err(e) => {
                    last_err = e;
                    continue;
                }
            };

            let (v2_addresses, v2_offsets) = if tile_offset_in_chunk.is_empty() {
                if v_level >= tile_offset_data_hdr.num {
                    continue;
                }
                let tod =
                    tile_offset_data_hdr.data + u64::from(v_level) * VT_TILE_OFFSET_DATA_STRIDE;
                let Some(addrs) = read_u32_tarray(reader, tod + VT_TILE_OFFSET_ADDRESSES, 1 << 16)
                else {
                    continue;
                };
                let Some(offs) = read_u32_tarray(reader, tod + VT_TILE_OFFSET_OFFSETS, 1 << 16)
                else {
                    continue;
                };
                (addrs, offs)
            } else {
                (Vec::new(), Vec::new())
            };

            let layout = VtMipLayout {
                info,
                v_level,
                layer_index,
                chunk_size_in_bytes,
                tile_offset_in_chunk: &tile_offset_in_chunk,
                tile_index_per_mip: &tile_index_per_mip,
                tile_index_per_chunk: &tile_index_per_chunk,
                chunk_index_per_mip: &chunk_index_per_mip,
                base_offset_per_mip: &base_offset_per_mip,
                tile_data_offset_per_layer: &tile_data_offset_per_layer,
                v2_addresses: &v2_addresses,
                v2_offsets: &v2_offsets,
            };

            match stitch_vt_mip_from_chunk_bytes(&layout, &chunk_bytes) {
                Ok((mip, decoded, total)) if decoded == total && decoded > 0 => return Ok(mip),
                Ok((mip, decoded, _)) if decoded > 0 => return Ok(mip),
                Ok(_) => {}
                Err(e) => last_err = e,
            }
        }

        Err(last_err)
    }

    /// Convenience wrapper taking a `UTexture2D*`, chasing `PlatformData` (`+0x160`) -> `VTData`
    /// (`+0x28`), and decoding the highest crisp VT mip up to `max_dim` (`512`–`2048`) via IoStore.
    pub fn read_texture2d_vt_mip_with_iostore(
        &mut self,
        reader: &impl MemoryReader,
        exe_base: u64,
        tex_ptr: u64,
        layer_index: u32,
        max_dim: u32,
    ) -> Result<TextureMipData, IoStoreBulkError> {
        if !is_valid_user_range(tex_ptr, 0x168) {
            return Err(IoStoreBulkError::VirtualTextureDecode(
                "invalid UTexture2D pointer",
            ));
        }
        let platform = reader
            .read_u64(tex_ptr + TEX2D_PLATFORM_DATA)
            .filter(|&p| is_valid_user_range(p, 0x38))
            .ok_or(IoStoreBulkError::VirtualTextureDecode(
                "invalid FTexturePlatformData pointer",
            ))?;
        let vt_ptr = reader
            .read_u64(platform + PLATFORM_DATA_VT_DATA)
            .filter(|&p| p != 0)
            .ok_or(IoStoreBulkError::VirtualTextureDecode(
                "UTexture2D has no FVirtualTextureBuiltData",
            ))?;
        self.read_virtual_texture_layer_mip_with_iostore(reader, exe_base, vt_ptr, layer_index, max_dim)
    }
}

// ---------------------------------------------------------------------------
// Pure Offline VT Tile Stitcher (reuses material_vt::vt_get_tile_offset & BC decoders)
// ---------------------------------------------------------------------------

#[inline]
fn pixel_format_block_layout(format: PixelFormatKind) -> Option<(u32, usize)> {
    match format {
        PixelFormatKind::Bc1 | PixelFormatKind::Bc4 => Some((4, 8)),
        PixelFormatKind::Bc2
        | PixelFormatKind::Bc3
        | PixelFormatKind::Bc5
        | PixelFormatKind::Bc7 => Some((4, 16)),
        PixelFormatKind::Bgra8 | PixelFormatKind::Rgba8 => Some((1, 4)),
        PixelFormatKind::G8 => Some((1, 1)),
        PixelFormatKind::G16 => Some((1, 2)),
    }
}

fn read_u32_tarray(reader: &impl MemoryReader, addr: u64, max_elems: usize) -> Option<Vec<u32>> {
    let hdr = reader.read_tarray_header(addr)?;
    let count = hdr.num as usize;
    if count == 0 {
        return Some(Vec::new());
    }
    if count > max_elems || !is_valid_user_range(hdr.data, count * 4) {
        return None;
    }
    let mut raw = vec![0u8; count * 4];
    if !reader.read_bytes(hdr.data, &mut raw) {
        return None;
    }
    Some(
        raw.as_chunks::<4>()
            .0
            .iter()
            .map(|&c| u32::from_le_bytes(c))
            .collect(),
    )
}

/// Stitches Morton-ordered, border-padded tiles from `chunk_bytes` for one Virtual Texture mip
/// level and layer into a contiguous [`TextureMipData`], returning `(mip, valid_tiles, total_tiles)`.
pub fn stitch_vt_mip_from_chunk_bytes(
    layout: &VtMipLayout<'_>,
    chunk_bytes: &[u8],
) -> Result<(TextureMipData, u32, u32), IoStoreBulkError> {
    let info = layout.info;
    if layout.layer_index >= info.num_layers || layout.layer_index >= 8 {
        return Err(IoStoreBulkError::VirtualTextureDecode(
            "layer_index out of bounds",
        ));
    }
    if layout.v_level >= info.num_mips {
        return Err(IoStoreBulkError::VirtualTextureDecode(
            "v_level out of bounds",
        ));
    }
    let format = info.layer_formats[layout.layer_index as usize].ok_or(
        IoStoreBulkError::VirtualTextureDecode("missing layer pixel format"),
    )?;
    let (block_dim, block_bytes) = pixel_format_block_layout(format).ok_or(
        IoStoreBulkError::VirtualTextureDecode("unsupported layer pixel format"),
    )?;

    let mip_w = (info.block_width >> layout.v_level).max(1);
    let mip_h = (info.block_height >> layout.v_level).max(1);
    let padded_tile = info
        .tile_size
        .checked_add(
            info.tile_border
                .checked_mul(2)
                .ok_or(IoStoreBulkError::VirtualTextureDecode("tile_border overflow"))?,
        )
        .ok_or(IoStoreBulkError::VirtualTextureDecode("padded_tile overflow"))?;
    if info.tile_size == 0 || padded_tile == 0 || !padded_tile.is_multiple_of(block_dim) {
        return Err(IoStoreBulkError::VirtualTextureDecode(
            "invalid VT tile dimensions",
        ));
    }

    let block_aligned_gutter = info.tile_size.is_multiple_of(block_dim)
        && info.tile_border.is_multiple_of(block_dim)
        && mip_w >= block_dim
        && mip_h >= block_dim
        && mip_w.is_multiple_of(block_dim)
        && mip_h.is_multiple_of(block_dim);

    let tile_blocks = (padded_tile / block_dim) as usize;
    let src_row_bytes = tile_blocks
        .checked_mul(block_bytes)
        .ok_or(IoStoreBulkError::VirtualTextureDecode("tile row overflow"))?;
    let one_tile_bytes = tile_blocks
        .checked_mul(src_row_bytes)
        .ok_or(IoStoreBulkError::VirtualTextureDecode("tile bytes overflow"))?;
    let border_blocks = (info.tile_border / block_dim) as usize;

    let tiles_x = mip_w.div_ceil(info.tile_size);
    let tiles_y = mip_h.div_ceil(info.tile_size);
    let total_tiles = tiles_x
        .checked_mul(tiles_y)
        .ok_or(IoStoreBulkError::VirtualTextureDecode("tile grid overflow"))?;
    let mut valid_tiles = 0u32;

    if block_aligned_gutter {
        let dst_blocks_x = (mip_w / block_dim) as usize;
        let dst_blocks_y = (mip_h / block_dim) as usize;
        let dst_row_bytes = dst_blocks_x
            .checked_mul(block_bytes)
            .ok_or(IoStoreBulkError::VirtualTextureDecode("dst row overflow"))?;
        let total_out_bytes = dst_blocks_y
            .checked_mul(dst_row_bytes)
            .ok_or(IoStoreBulkError::VirtualTextureDecode("dst image overflow"))?;
        if total_out_bytes > format::MAX_SAFE_BULK_SLICE_BYTES {
            return Err(IoStoreBulkError::SliceTooLarge {
                requested: total_out_bytes,
                limit: format::MAX_SAFE_BULK_SLICE_BYTES,
            });
        }
        let mut out_bytes = vec![0u8; total_out_bytes];

        for ty in 0..tiles_y {
            for tx in 0..tiles_x {
                let v_addr = morton_encode_2d(tx, ty);
                let Some(tile_off) = vt_get_tile_offset(
                    info.num_layers,
                    layout.v_level,
                    v_addr,
                    layout.layer_index,
                    layout.chunk_size_in_bytes,
                    layout.tile_offset_in_chunk,
                    layout.tile_index_per_mip,
                    layout.tile_index_per_chunk,
                    layout.chunk_index_per_mip,
                    layout.base_offset_per_mip,
                    layout.tile_data_offset_per_layer,
                    layout.v2_addresses,
                    layout.v2_offsets,
                ) else {
                    continue;
                };
                let tile_off = tile_off as usize;
                let Some(tile_end) = tile_off.checked_add(one_tile_bytes) else {
                    return Err(IoStoreBulkError::VirtualTextureDecode(
                        "VT tile offset overflow",
                    ));
                };
                if tile_end > chunk_bytes.len() {
                    return Err(IoStoreBulkError::VirtualTextureDecode(
                        "VT tile truncated beyond chunk bytes",
                    ));
                }

                let copy_w = (mip_w - tx * info.tile_size).min(info.tile_size);
                let copy_h = (mip_h - ty * info.tile_size).min(info.tile_size);
                let copy_bx = (copy_w / block_dim) as usize;
                let copy_by = (copy_h / block_dim) as usize;
                let copy_row_bytes = copy_bx * block_bytes;
                let dst_bx0 = ((tx * info.tile_size) / block_dim) as usize;
                let dst_by0 = ((ty * info.tile_size) / block_dim) as usize;

                for by in 0..copy_by {
                    let src_off = tile_off
                        + (border_blocks + by) * src_row_bytes
                        + border_blocks * block_bytes;
                    let dst_off = (dst_by0 + by) * dst_row_bytes + dst_bx0 * block_bytes;
                    out_bytes[dst_off..dst_off + copy_row_bytes]
                        .copy_from_slice(&chunk_bytes[src_off..src_off + copy_row_bytes]);
                }
                valid_tiles += 1;
            }
        }

        if valid_tiles == 0 {
            return Err(IoStoreBulkError::VirtualTextureDecode(
                "no valid tiles decoded from VT chunk",
            ));
        }

        Ok((
            TextureMipData {
                width: mip_w,
                height: mip_h,
                format,
                bytes: out_bytes,
            },
            valid_tiles,
            total_tiles,
        ))
    } else {
        // Unaligned gutter border: decode each padded tile via material_vt BC/RGBA decoder, then pixel-crop.
        let dst_row_bytes = (mip_w as usize)
            .checked_mul(4)
            .ok_or(IoStoreBulkError::VirtualTextureDecode("rgba row overflow"))?;
        let total_out_bytes = (mip_h as usize)
            .checked_mul(dst_row_bytes)
            .ok_or(IoStoreBulkError::VirtualTextureDecode("rgba image overflow"))?;
        if total_out_bytes > format::MAX_SAFE_BULK_SLICE_BYTES {
            return Err(IoStoreBulkError::SliceTooLarge {
                requested: total_out_bytes,
                limit: format::MAX_SAFE_BULK_SLICE_BYTES,
            });
        }
        let mut out_bytes = vec![0u8; total_out_bytes];
        let pad_stride = (padded_tile as usize) * 4;
        let b_px = info.tile_border as usize;

        for ty in 0..tiles_y {
            for tx in 0..tiles_x {
                let v_addr = morton_encode_2d(tx, ty);
                let Some(tile_off) = vt_get_tile_offset(
                    info.num_layers,
                    layout.v_level,
                    v_addr,
                    layout.layer_index,
                    layout.chunk_size_in_bytes,
                    layout.tile_offset_in_chunk,
                    layout.tile_index_per_mip,
                    layout.tile_index_per_chunk,
                    layout.chunk_index_per_mip,
                    layout.base_offset_per_mip,
                    layout.tile_data_offset_per_layer,
                    layout.v2_addresses,
                    layout.v2_offsets,
                ) else {
                    continue;
                };
                let tile_off = tile_off as usize;
                let Some(tile_end) = tile_off.checked_add(one_tile_bytes) else {
                    return Err(IoStoreBulkError::VirtualTextureDecode(
                        "VT tile offset overflow",
                    ));
                };
                if tile_end > chunk_bytes.len() {
                    return Err(IoStoreBulkError::VirtualTextureDecode(
                        "VT tile truncated beyond chunk bytes",
                    ));
                }
                let tile_mip = TextureMipData {
                    width: padded_tile,
                    height: padded_tile,
                    format,
                    bytes: chunk_bytes[tile_off..tile_end].to_vec(),
                };
                let rgba = if format == PixelFormatKind::Bc5 {
                    decode_normal_mip_to_rgba8(&tile_mip)
                } else {
                    decode_mip_to_rgba8(&tile_mip)
                }
                .ok_or(IoStoreBulkError::VirtualTextureDecode(
                    "material_vt failed to decode unaligned VT tile",
                ))?;
                let copy_w = (mip_w - tx * info.tile_size).min(info.tile_size) as usize;
                let copy_h = (mip_h - ty * info.tile_size).min(info.tile_size) as usize;
                let dst_x0 = (tx * info.tile_size) as usize;
                let dst_y0 = (ty * info.tile_size) as usize;
                for py in 0..copy_h {
                    let src_off = (b_px + py) * pad_stride + b_px * 4;
                    let dst_off = (dst_y0 + py) * dst_row_bytes + dst_x0 * 4;
                    out_bytes[dst_off..dst_off + copy_w * 4]
                        .copy_from_slice(&rgba[src_off..src_off + copy_w * 4]);
                }
                valid_tiles += 1;
            }
        }

        if valid_tiles == 0 {
            return Err(IoStoreBulkError::VirtualTextureDecode(
                "no valid tiles decoded from VT chunk",
            ));
        }

        Ok((
            TextureMipData {
                width: mip_w,
                height: mip_h,
                format: PixelFormatKind::Rgba8,
                bytes: out_bytes,
            },
            valid_tiles,
            total_tiles,
        ))
    }
}

/// Re-export [`material_vt::VT_CODEC_RAW_GPU`] reference check helper for callers verifying
/// whether a chunk's layer codec is GPU-decodable (`4`).
#[inline]
pub const fn is_raw_gpu_vt_codec(codec_byte: u8) -> bool {
    codec_byte == format::VT_CODEC_RAW_GPU
}

/// Keeps `material_vt` module symbols referenced cleanly when only unit-tested or wired selectively.
#[inline]
pub const fn vt_bulk_data_field_offset() -> u64 {
    material_vt::MIP_BULK_DATA
}

// ===========================================================================
// Offline Unit Tests (.utoc lookup, Nanite leaf pages, VT 512-2048px, errors, LRU)
// ===========================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SliceMemory;

    /// Minimal UE 5.8.3 v8 `.utoc` + `.ucas` builder for deterministic offline tests.
    struct SyntheticContainerBuilder {
        block_size: u32,
        compression_methods: Vec<String>,
        entries: Vec<(IoChunkId, Vec<u8>, u8)>,
        use_perfect_hash: bool,
    }

    impl SyntheticContainerBuilder {
        fn new(block_size: u32) -> Self {
            Self {
                block_size,
                compression_methods: Vec::new(),
                entries: Vec::new(),
                use_perfect_hash: true,
            }
        }

        fn add_method(&mut self, name: &str) -> u8 {
            self.compression_methods.push(name.to_string());
            self.compression_methods.len() as u8
        }

        fn add_chunk(&mut self, id: IoChunkId, data: Vec<u8>, method_index: u8) {
            self.entries.push((id, data, method_index));
        }

        /// Builds `(utoc_bytes, ucas_bytes)` using `encode_block` for compressed methods (`method_idx > 0`).
        fn build_with_encoder<F>(&self, mut encode_block: F) -> (Vec<u8>, Vec<u8>)
        where
            F: FnMut(&str, &[u8]) -> Vec<u8>,
        {
            let n = self.entries.len();
            let raw_ids: Vec<IoChunkId> = self.entries.iter().map(|(id, _, _)| *id).collect();
            let (perm, seeds, overflow) = if self.use_perfect_hash && n > 0 {
                build_perfect_hash_reordered(&raw_ids)
            } else {
                ((0..n).collect(), Vec::new(), Vec::new())
            };

            let mut chunk_ids = Vec::with_capacity(n);
            let mut offset_lengths = Vec::with_capacity(n);
            let mut compression_blocks = Vec::new();
            let mut ucas = Vec::new();
            let mut logical_offset = 0u64;
            let bs = self.block_size as usize;

            for &orig_idx in &perm {
                let (id, ref payload, method_idx) = self.entries[orig_idx];
                chunk_ids.push(id);
                offset_lengths.push(OffsetAndLength {
                    offset: logical_offset,
                    length: payload.len() as u64,
                });

                let mut pos = 0usize;
                while pos < payload.len() {
                    let end = (pos + bs).min(payload.len());
                    let slice = &payload[pos..end];
                    let encoded = if method_idx == 0 {
                        slice.to_vec()
                    } else {
                        let mname = &self.compression_methods[(method_idx - 1) as usize];
                        encode_block(mname, slice)
                    };
                    compression_blocks.push(CompressedBlockEntry {
                        offset: ucas.len() as u64,
                        compressed_size: encoded.len() as u32,
                        uncompressed_size: slice.len() as u32,
                        compression_method_index: method_idx,
                    });
                    ucas.extend_from_slice(&encoded);
                    // Pad logical stream to compression_block_size boundary so next chunk starts on block boundary.
                    logical_offset += bs as u64;
                    pos = end;
                }
            }

            let mut hdr = [0u8; format::UTOC_HEADER_SIZE];
            hdr[0..16].copy_from_slice(&format::UTOC_MAGIC);
            hdr[0x10] = format::UTOC_VERSION_V8;
            hdr[0x14..0x18].copy_from_slice(&(format::UTOC_HEADER_SIZE as u32).to_le_bytes());
            hdr[0x18..0x1C].copy_from_slice(&(chunk_ids.len() as u32).to_le_bytes());
            hdr[0x1C..0x20].copy_from_slice(&(compression_blocks.len() as u32).to_le_bytes());
            hdr[0x20..0x24]
                .copy_from_slice(&(format::COMPRESSED_BLOCK_ENTRY_SIZE as u32).to_le_bytes());
            hdr[0x24..0x28].copy_from_slice(&(self.compression_methods.len() as u32).to_le_bytes());
            hdr[0x28..0x2C]
                .copy_from_slice(&(format::COMPRESSION_METHOD_NAME_LEN as u32).to_le_bytes());
            hdr[0x2C..0x30].copy_from_slice(&self.block_size.to_le_bytes());
            hdr[0x34..0x38].copy_from_slice(&1u32.to_le_bytes()); // partition_count = 1
            hdr[0x38..0x40].copy_from_slice(&0x1234_5678_9ABC_DEF0u64.to_le_bytes());
            let flags = if self.compression_methods.is_empty() {
                0
            } else {
                format::CONTAINER_FLAG_COMPRESSED
            };
            hdr[0x50] = flags;
            hdr[0x54..0x58].copy_from_slice(&(seeds.len() as u32).to_le_bytes());
            hdr[0x58..0x60].copy_from_slice(&u64::MAX.to_le_bytes());
            hdr[0x60..0x64].copy_from_slice(&(overflow.len() as u32).to_le_bytes());

            let mut utoc = Vec::new();
            utoc.extend_from_slice(&hdr);
            for id in &chunk_ids {
                utoc.extend_from_slice(&id.raw);
            }
            for ol in &offset_lengths {
                utoc.extend_from_slice(&ol.encode());
            }
            for &s in &seeds {
                utoc.extend_from_slice(&s.to_le_bytes());
            }
            for &ov in &overflow {
                utoc.extend_from_slice(&ov.to_le_bytes());
            }
            for blk in &compression_blocks {
                utoc.extend_from_slice(&blk.encode());
            }
            for m in &self.compression_methods {
                let mut slot = [0u8; format::COMPRESSION_METHOD_NAME_LEN];
                let mb = m.as_bytes();
                let copy_len = mb.len().min(slot.len() - 1);
                slot[..copy_len].copy_from_slice(&mb[..copy_len]);
                utoc.extend_from_slice(&slot);
            }
            // v8 entry metas (24 B each)
            for _ in 0..chunk_ids.len() {
                utoc.extend_from_slice(&[0u8; 24]);
            }

            (utoc, ucas)
        }
    }

    fn build_perfect_hash_reordered(chunk_ids: &[IoChunkId]) -> (Vec<usize>, Vec<i32>, Vec<u32>) {
        let n = chunk_ids.len();
        let seed_count = (n / 2).max(1);
        let mut buckets: Vec<Vec<usize>> = vec![Vec::new(); seed_count];
        for (idx, id) in chunk_ids.iter().enumerate() {
            let b = (hash_chunk_id_with_seed(id, 0) % (seed_count as u64)) as usize;
            buckets[b].push(idx);
        }
        let mut order: Vec<usize> = (0..seed_count).collect();
        order.sort_by(|&a, &b| buckets[b].len().cmp(&buckets[a].len()));

        let mut seeds = vec![0i32; seed_count];
        let mut slot_to_orig: Vec<Option<usize>> = vec![None; n];
        let mut overflow_orig = Vec::new();
        let mut single_buckets = Vec::new();
        let mut trial = Vec::new();

        for &b_idx in &order {
            let bucket = &buckets[b_idx];
            if bucket.is_empty() {
                continue;
            }
            if bucket.len() == 1 {
                single_buckets.push((b_idx, bucket[0]));
                continue;
            }
            let mut placed = false;
            for seed in 1i32..=10_000 {
                trial.clear();
                let mut ok = true;
                for &orig_i in bucket {
                    let s = (hash_chunk_id_with_seed(&chunk_ids[orig_i], seed) % (n as u64)) as usize;
                    if slot_to_orig[s].is_some() || trial.contains(&s) {
                        ok = false;
                        break;
                    }
                    trial.push(s);
                }
                if ok {
                    seeds[b_idx] = seed;
                    for (&orig_i, &s) in bucket.iter().zip(trial.iter()) {
                        slot_to_orig[s] = Some(orig_i);
                    }
                    placed = true;
                    break;
                }
            }
            if !placed {
                for &orig_i in bucket {
                    overflow_orig.push(orig_i);
                }
            }
        }

        let free_slots: Vec<usize> = slot_to_orig
            .iter()
            .enumerate()
            .filter_map(|(s, v)| v.is_none().then_some(s))
            .collect();
        let mut cursor = 0usize;
        for (b_idx, orig_i) in single_buckets {
            let s = free_slots[cursor];
            cursor += 1;
            slot_to_orig[s] = Some(orig_i);
            seeds[b_idx] = -((s as i32) + 1);
        }
        let mut overflow_new = Vec::with_capacity(overflow_orig.len());
        for orig_i in overflow_orig {
            let s = free_slots[cursor];
            cursor += 1;
            slot_to_orig[s] = Some(orig_i);
            overflow_new.push(s as u32);
        }
        let perm = slot_to_orig.into_iter().map(|v| v.unwrap()).collect();
        (perm, seeds, overflow_new)
    }

    struct BitWriter {
        bytes: Vec<u8>,
        bit_pos: usize,
    }

    impl BitWriter {
        fn new() -> Self {
            Self {
                bytes: Vec::new(),
                bit_pos: 0,
            }
        }

        fn write_bits(&mut self, val: u32, count: u32) {
            for b in 0..count {
                let byte_idx = self.bit_pos >> 3;
                let bit_idx = self.bit_pos & 7;
                if byte_idx >= self.bytes.len() {
                    self.bytes.push(0);
                }
                if ((val >> b) & 1) != 0 {
                    self.bytes[byte_idx] |= 1u8 << bit_idx;
                }
                self.bit_pos += 1;
            }
        }
    }

    fn f32_to_f16(v: f32) -> u16 {
        let bits = v.to_bits();
        let sign = ((bits >> 31) & 1) as u16;
        let exp = ((bits >> 23) & 0xFF) as i32 - 127 + 15;
        let mant = (bits & 0x007F_FFFF) >> 13;
        if exp <= 0 {
            sign << 15
        } else if exp >= 31 {
            (sign << 15) | (31 << 10)
        } else {
            (sign << 15) | ((exp as u16) << 10) | (mant as u16)
        }
    }

    /// Synthesizes a valid UE 5.8.3 Nanite page (`FFixupChunk` + `FPageDiskHeader` + `FClusterDiskHeader`
    /// + SOA `FPackedCluster` + quantized positions/indices/attributes) with `tri_count` triangles.
    fn build_synthetic_nanite_page(
        tri_count: u32,
        lod_error: f32,
        cluster_flags: u32,
        group_index: u32,
        material_slot: u32,
    ) -> Vec<u8> {
        let num_verts = tri_count + 2;
        let mut pos_bw = BitWriter::new();
        for vi in 0..num_verts {
            let x = (vi % 16) * 4;
            let y = (vi / 16) * 4;
            let z = (vi % 3) * 2;
            pos_bw.write_bits(x, 8);
            pos_bw.write_bits(y, 8);
            pos_bw.write_bits(z, 8);
        }

        let mut idx_bw = BitWriter::new();
        for t in 0..tri_count {
            let v0 = t;
            let v1 = t + 1;
            let v2 = t + 2;
            idx_bw.write_bits(v0, 8);
            idx_bw.write_bits(nanite::zigzag_encode((v1 as i32) - (v0 as i32)), 8);
            idx_bw.write_bits(nanite::zigzag_encode((v2 as i32) - (v0 as i32)), 8);
        }

        // Encode octahedral normal (8 bits each, pointing +Z => (128, 128)) + UV0 (8 bits each).
        let mut attr_bw = BitWriter::new();
        for vi in 0..num_verts {
            attr_bw.write_bits(128, 8);
            attr_bw.write_bits(128, 8);
            attr_bw.write_bits((vi * 13) & 0xFF, 8);
            attr_bw.write_bits((vi * 7) & 0xFF, 8);
        }

        let mut uv_range = [0u8; 32];
        uv_range[0x18..0x1C].copy_from_slice(&8i32.to_le_bytes()); // precision = 8 (scale 1/256)
        uv_range[0x1C..0x20].copy_from_slice(&(8u32 | (8u32 << 8)).to_le_bytes());

        // Layout of PageDiskData:
        // [0..28) FPageDiskHeader
        // [28..72) FClusterDiskHeader (1 cluster)
        // [72..136) FPackedCluster (4 x uint4 = 64 B)
        // [136..168) DecodeInfo (1 FUVRange = 32 B)
        // [168..) PositionData, IndexData, AttributeData
        let decode_info_offset = 136u32;
        let pos_off = decode_info_offset + 32;
        let idx_off = pos_off + pos_bw.bytes.len() as u32;
        let attr_off = idx_off + idx_bw.bytes.len() as u32;

        let mut disk = Vec::new();
        // FPageDiskHeader (28 B)
        disk.extend_from_slice(&1u32.to_le_bytes()); // num_clusters
        disk.extend_from_slice(&4u32.to_le_bytes()); // num_raw_float4s
        disk.extend_from_slice(&1u32.to_le_bytes()); // num_tex_coords
        disk.extend_from_slice(&0u32.to_le_bytes()); // num_vertex_refs
        disk.extend_from_slice(&decode_info_offset.to_le_bytes());
        disk.extend_from_slice(&0u32.to_le_bytes()); // strip_bitmask_offset
        disk.extend_from_slice(&0u32.to_le_bytes()); // vertex_ref_bitmask_offset

        // FClusterDiskHeader (44 B)
        disk.extend_from_slice(&idx_off.to_le_bytes());
        disk.extend_from_slice(&0u32.to_le_bytes());
        disk.extend_from_slice(&0u32.to_le_bytes());
        disk.extend_from_slice(&0u32.to_le_bytes());
        disk.extend_from_slice(&0u32.to_le_bytes());
        disk.extend_from_slice(&0u32.to_le_bytes());
        disk.extend_from_slice(&pos_off.to_le_bytes());
        disk.extend_from_slice(&attr_off.to_le_bytes());
        disk.extend_from_slice(&0u32.to_le_bytes());
        disk.extend_from_slice(&0u32.to_le_bytes());
        disk.extend_from_slice(&0u32.to_le_bytes());

        // FPackedCluster (16 dwords, 1 cluster => SOA == AOS)
        let mut w = [0u32; 16];
        w[0] = num_verts;
        w[1] = tri_count;
        w[3] = group_index << 16;
        // bits_per_index_raw = 7 => 8 bits; pos_prec_raw = 0 => default; pos_bits = [8, 8, 8]; norm_prec = 8
        w[7] = 7 | (8 << 9) | (8 << 14) | (8 << 19) | (8 << 24);
        w[11] = 100.0f32.to_bits();
        w[12] = u32::from(f32_to_f16(lod_error)) | (u32::from(f32_to_f16(1.0)) << 16);
        w[13] = (cluster_flags & 0xFFFF) | (1 << 18); // num_uvs = 1, packed indices
        w[14] = 32; // bits_per_attribute = 32
        w[15] = material_slot & 0x3F;
        for word in w {
            disk.extend_from_slice(&word.to_le_bytes());
        }
        disk.extend_from_slice(&uv_range);
        disk.extend_from_slice(&pos_bw.bytes);
        disk.extend_from_slice(&idx_bw.bytes);
        disk.extend_from_slice(&attr_bw.bytes);

        // Prepend 24-byte FFixupChunk header (Magic = 0x464E, NumClusters = 1)
        let mut page = Vec::with_capacity(24 + disk.len());
        page.extend_from_slice(&nanite::offsets::NANITE_FIXUP_MAGIC.to_le_bytes());
        page.extend_from_slice(&0u16.to_le_bytes()); // num_group_fixups
        page.extend_from_slice(&0u16.to_le_bytes()); // num_part_fixups
        page.extend_from_slice(&1u16.to_le_bytes()); // num_clusters
        page.extend_from_slice(&0u16.to_le_bytes()); // num_reconsider_pages
        page.extend_from_slice(&0u16.to_le_bytes()); // padding
        page.extend_from_slice(&0u32.to_le_bytes()); // num_parent_fixups
        page.extend_from_slice(&0u32.to_le_bytes()); // num_hierarchy_locations
        page.extend_from_slice(&0u32.to_le_bytes()); // num_cluster_indices
        page.extend_from_slice(&disk);
        page
    }

    fn write_bytes_at(mem: &mut [u8], base: u64, addr: u64, data: &[u8]) {
        let off = (addr - base) as usize;
        mem[off..off + data.len()].copy_from_slice(data);
    }

    fn write_tarray(mem: &mut [u8], base: u64, addr: u64, data_ptr: u64, num: u32) {
        write_bytes_at(mem, base, addr, &data_ptr.to_le_bytes());
        write_bytes_at(mem, base, addr + 8, &(num as i32).to_le_bytes());
        write_bytes_at(mem, base, addr + 12, &(num as i32).to_le_bytes());
    }

    fn write_5b_le(mem: &mut [u8], base: u64, addr: u64, val: u64) {
        let b = [
            (val & 0xFF) as u8,
            ((val >> 8) & 0xFF) as u8,
            ((val >> 16) & 0xFF) as u8,
            ((val >> 24) & 0xFF) as u8,
            ((val >> 32) & 0xFF) as u8,
        ];
        write_bytes_at(mem, base, addr, &b);
    }

    fn make_solid_bc1_block(r5: u16, g6: u16, b5: u16) -> [u8; 8] {
        let c0 = (r5 << 11) | (g6 << 5) | b5;
        let c1 = c0.saturating_sub(1);
        let mut blk = [0u8; 8];
        blk[0..2].copy_from_slice(&c0.to_le_bytes());
        blk[2..4].copy_from_slice(&c1.to_le_bytes());
        // All 16 texels pick index 0 -> c0
        blk
    }

    fn make_solid_bc3_block(r5: u16, g6: u16, b5: u16, alpha: u8) -> [u8; 16] {
        let mut blk = [0u8; 16];
        blk[0] = alpha;
        blk[1] = alpha.saturating_sub(1);
        // Alpha indices all 0 -> alpha
        blk[8..16].copy_from_slice(&make_solid_bc1_block(r5, g6, b5));
        blk
    }

    fn make_solid_bc4_block(val: u8) -> [u8; 8] {
        [val, val.saturating_sub(1), 0, 0, 0, 0, 0, 0]
    }

    fn make_solid_bc5_block(nx: u8, ny: u8) -> [u8; 16] {
        let mut blk = [0u8; 16];
        blk[0..8].copy_from_slice(&make_solid_bc4_block(nx));
        blk[8..16].copy_from_slice(&make_solid_bc4_block(ny));
        blk
    }

    /// Valid BC7 Mode 6 block (1 subset, 7-bit RGBA + 1-bit p-bit, all indices = 0).
    fn make_solid_bc7_mode6_block(r7: u8, g7: u8, b7: u8, a7: u8) -> [u8; 16] {
        let mut v: u128 = 0;
        let mut pos = 0u32;
        let mut push = |bits: u32, n: u32| {
            v |= u128::from(bits) << pos;
            pos += n;
        };
        push(0b100_0000, 7); // Mode 6: 6 zero bits then 1
        push(u32::from(r7 & 0x7F), 7);
        push(u32::from(r7 & 0x7F), 7);
        push(u32::from(g7 & 0x7F), 7);
        push(u32::from(g7 & 0x7F), 7);
        push(u32::from(b7 & 0x7F), 7);
        push(u32::from(b7 & 0x7F), 7);
        push(u32::from(a7 & 0x7F), 7);
        push(u32::from(a7 & 0x7F), 7);
        push(1, 1); // ep0 p-bit
        push(1, 1); // ep1 p-bit
        // Remaining 63 index bits all 0 -> endpoint 0
        v.to_le_bytes()
    }

    /// Builds a Morton-ordered, border-padded single-mip VT chunk for `dim x dim` with `tile_size`
    /// and `tile_border`, painting interior blocks with `interior_block` and border gutter blocks
    /// with `gutter_block` so tests prove exact gutter cropping!
    fn build_synthetic_vt_chunk(
        dim: u32,
        tile_size: u32,
        tile_border: u32,
        interior_block: &[u8],
        gutter_block: &[u8],
    ) -> (Vec<u8>, Vec<u32>, Vec<u32>, Vec<u32>) {
        let block_dim = 4u32;
        let block_bytes = interior_block.len();
        assert_eq!(block_bytes, gutter_block.len());
        let padded = tile_size + tile_border * 2;
        let pad_blocks = (padded / block_dim) as usize;
        let border_blocks = (tile_border / block_dim) as usize;
        let inner_blocks = (tile_size / block_dim) as usize;

        let tiles_x = dim / tile_size;
        let tiles_y = dim / tile_size;
        let total_tiles = (tiles_x * tiles_y) as usize;
        let one_tile_bytes = pad_blocks * pad_blocks * block_bytes;

        let mut chunk = vec![0u8; total_tiles * one_tile_bytes];
        let mut tile_offsets = Vec::with_capacity(total_tiles + 1);

        // Construct one reusable tile with distinct gutter vs interior blocks.
        let mut single_tile = vec![0u8; one_tile_bytes];
        for by in 0..pad_blocks {
            for bx in 0..pad_blocks {
                let is_gutter = bx < border_blocks
                    || by < border_blocks
                    || bx >= border_blocks + inner_blocks
                    || by >= border_blocks + inner_blocks;
                let src = if is_gutter { gutter_block } else { interior_block };
                let dst = (by * pad_blocks + bx) * block_bytes;
                single_tile[dst..dst + block_bytes].copy_from_slice(src);
            }
        }

        // Store tiles in Morton Z-order slots so vt_get_tile_offset finds every (tx, ty).
        for m in 0..total_tiles {
            let off = m * one_tile_bytes;
            tile_offsets.push(off as u32);
            chunk[off..off + one_tile_bytes].copy_from_slice(&single_tile);
        }
        tile_offsets.push(chunk.len() as u32);

        let tile_index_per_mip = vec![0u32, total_tiles as u32];
        let tile_index_per_chunk = vec![0u32, total_tiles as u32];
        (chunk, tile_offsets, tile_index_per_mip, tile_index_per_chunk)
    }

    #[test]
    fn utoc_perfect_hash_and_overflow_chunk_lookup() {
        let mut builder = SyntheticContainerBuilder::new(4096);
        let mut expected = Vec::new();
        for i in 0u64..128 {
            let ty = if i % 2 == 0 {
                IoChunkType::BulkData
            } else {
                IoChunkType::OptionalBulkData
            };
            let id = IoChunkId::new(i.wrapping_mul(0x9E37_79B9_7F4A_7C15).wrapping_add(1), 0, ty);
            let payload: Vec<u8> = (0..64).map(|k| (i as u8).wrapping_add(k)).collect();
            expected.push((id, payload.clone()));
            builder.add_chunk(id, payload, 0);
        }

        let (utoc, ucas) = builder.build_with_encoder(|_, s| s.to_vec());
        let mut reader = IoStoreBulkReader::new(1024 * 1024);
        let count = reader
            .mount_memory_container("synth_v8", &utoc, ucas)
            .expect("mount v8 container");
        assert_eq!(count, 128);
        assert_eq!(reader.total_indexed_chunks(), 128);

        for (id, payload) in &expected {
            assert!(reader.contains_chunk(id));
            assert_eq!(reader.chunk_length(id), Some(payload.len() as u64));
            let got = reader
                .read_chunk_slice(*id, 0, payload.len())
                .expect("read chunk");
            assert_eq!(&got, payload);
        }

        let missing = IoChunkId::new(0xDEAD_BEEF_CAFE_BABEu64, 0, IoChunkType::BulkData);
        assert!(!reader.contains_chunk(&missing));
        assert_eq!(
            reader.read_chunk_slice(missing, 0, 16),
            Err(IoStoreBulkError::ChunkNotFound(missing))
        );
    }

    #[test]
    fn multi_block_slice_and_decompressor_callback_reads_only_overlapping_blocks() {
        let mut builder = SyntheticContainerBuilder::new(1024);
        let oodle_idx = builder.add_method("Oodle");
        let chunk_id = IoChunkId::new(0xABCD_0001, 0, IoChunkType::BulkData);
        // 5 blocks = 5120 bytes
        let payload: Vec<u8> = (0..5120).map(|i| ((i * 31 + 7) & 0xFF) as u8).collect();
        builder.add_chunk(chunk_id, payload.clone(), oodle_idx);

        // Reversible synthetic codec: XOR each byte with 0xA5 and prepend a 4-byte tag.
        let (utoc, ucas) = builder.build_with_encoder(|method, src| {
            assert_eq!(method, "Oodle");
            let mut out = Vec::with_capacity(4 + src.len());
            out.extend_from_slice(b"ODL!");
            out.extend(src.iter().map(|b| b ^ 0xA5));
            out
        });

        let mut reader = IoStoreBulkReader::with_decompressor(
            64 * 1024,
            Box::new(|method, src, expected| {
                if method != "Oodle" || src.get(0..4) != Some(b"ODL!") {
                    return Err("bad synthetic Oodle frame".into());
                }
                let dec: Vec<u8> = src[4..].iter().map(|b| b ^ 0xA5).collect();
                if dec.len() != expected {
                    return Err("size mismatch".into());
                }
                Ok(dec)
            }),
        );
        reader
            .mount_memory_container("oodle_synth", &utoc, ucas)
            .expect("mount");

        // Request slice spanning blocks 1 and 2 only ([1500..2600], 1100 B)
        let slice = reader
            .read_chunk_slice(chunk_id, 1500, 1100)
            .expect("slice across blocks 1..=2");
        assert_eq!(slice, payload[1500..2600]);
        assert_eq!(reader.stats().disk_block_reads, 2);

        // Second identical read must hit LRU cache with zero additional block reads.
        let slice2 = reader
            .read_chunk_slice(chunk_id, 1500, 1100)
            .expect("cached slice");
        assert_eq!(slice2, slice);
        assert_eq!(reader.stats().disk_block_reads, 2);
        assert_eq!(reader.stats().hits, 1);
    }

    #[test]
    fn bulk_data_descriptor_reads_ue583_layout_and_handles_invalid_offset() {
        const BASE: u64 = 0x0000_0001_0000_0000;
        let mut mem = vec![0u8; 0x100];
        let bulk_addr = BASE + 0x20;
        let cid = IoChunkId::new(0x1122_3344_5566_7788, 0, IoChunkType::OptionalBulkData);

        write_5b_le(&mut mem, BASE, bulk_addr + nanite::offsets::FBULKDATA_SIZE_5B, 0x0001_2345);
        write_5b_le(
            &mut mem,
            BASE,
            bulk_addr + nanite::offsets::FBULKDATA_OFFSET_5B,
            0x0000_8000,
        );
        write_bytes_at(
            &mut mem,
            BASE,
            bulk_addr + nanite::offsets::FBULKDATA_LOCK_STATUS,
            &[1],
        );
        write_bytes_at(
            &mut mem,
            BASE,
            bulk_addr + nanite::offsets::FBULKDATA_FLAGS,
            &(format::BULKDATA_PAYLOAD_IN_SEPARATE_FILE | format::BULKDATA_OPTIONAL_PAYLOAD)
                .to_le_bytes(),
        );
        write_bytes_at(&mut mem, BASE, bulk_addr + format::FBULKDATA_CHUNK_ID, &cid.raw);

        let reader = SliceMemory::new(BASE, &mem);
        let desc = BulkDataDescriptor::read_from_memory(&reader, bulk_addr).expect("parse bulk");
        assert_eq!(desc.bulk_size, 0x0001_2345);
        assert_eq!(desc.bulk_offset, Some(0x0000_8000));
        assert_eq!(desc.lock_status, 1);
        assert!(desc.is_optional_payload());
        assert!(desc.has_iostore_location());
        assert_eq!(desc.chunk_id, cid);

        // Verify 40-bit INDEX_NONE (0xFF_FFFF_FFFF) decodes as None and fails has_iostore_location().
        write_5b_le(
            &mut mem,
            BASE,
            bulk_addr + nanite::offsets::FBULKDATA_OFFSET_5B,
            format::FBULKDATA_OFFSET_INVALID,
        );
        let reader2 = SliceMemory::new(BASE, &mem);
        let desc2 = BulkDataDescriptor::read_from_memory(&reader2, bulk_addr).expect("parse bulk2");
        assert_eq!(desc2.bulk_offset, None);
        assert!(!desc2.has_iostore_location());
    }

    #[test]
    fn nanite_streamable_leaf_page_slicing_and_decode() {
        let leaf_page = build_synthetic_nanite_page(
            24,
            0.05,
            nanite::offsets::NANITE_CLUSTER_FLAG_FULL_LEAF
                | nanite::offsets::NANITE_CLUSTER_FLAG_STREAMING_LEAF,
            7,
            2,
        );
        let leaf_size = leaf_page.len() as u32;

        // Place leaf_page inside a larger .ubulk chunk at BulkDataOffset(512) + PageBulkOffset(256)
        let mut ubulk_payload = vec![0xCCu8; 512 + 256 + leaf_page.len() + 128];
        ubulk_payload[768..768 + leaf_page.len()].copy_from_slice(&leaf_page);

        let chunk_id = IoChunkId::new(0xBEEF_0042, 0, IoChunkType::BulkData);
        let mut builder = SyntheticContainerBuilder::new(4096);
        builder.add_chunk(chunk_id, ubulk_payload, 0);
        let (utoc, ucas) = builder.build_with_encoder(|_, s| s.to_vec());

        let mut io = IoStoreBulkReader::new(4 * 1024 * 1024);
        io.mount_memory_container("nanite_ubulk", &utoc, ucas)
            .expect("mount");

        let desc = BulkDataDescriptor::from_iostore(
            chunk_id,
            512,
            (256 + leaf_page.len()) as u64,
            format::BULKDATA_PAYLOAD_IN_SEPARATE_FILE,
        );
        let page_state = PageStreamingState {
            bulk_offset: 256,
            bulk_size: leaf_size,
            page_size: leaf_size - 24,
            dependencies_start: 0,
            dependencies_num: 0,
            max_hierarchy_depth: 1,
            flags: 0,
        };

        let clusters = io
            .decode_nanite_leaf_page(&desc, &page_state, 4, 8, 0.0)
            .expect("decode leaf page from IoStore");
        assert_eq!(clusters.len(), 1);
        assert_eq!(clusters[0].positions.len(), 26);
        assert_eq!(clusters[0].indices.len(), 24 * 3);
        assert_eq!(clusters[0].material_ranges[0].material_slot, 2);

        let mesh = merge_clusters_to_mesh(&clusters);
        assert_eq!(mesh.sections.len(), 1);
        assert_eq!(mesh.sections[0].material_index, 2);
        assert_eq!(mesh.sections[0].num_triangles, 24);
    }

    #[test]
    fn nanite_live_memory_plus_iostore_leaf_page_supersedes_coarse_root() {
        const BASE: u64 = 0x0000_0002_0000_0000;
        let root_page = build_synthetic_nanite_page(
            4,
            4.0,
            nanite::offsets::NANITE_CLUSTER_FLAG_ROOT_LEAF,
            1,
            0,
        );
        let leaf_page = build_synthetic_nanite_page(
            32,
            0.05,
            nanite::offsets::NANITE_CLUSTER_FLAG_FULL_LEAF
                | nanite::offsets::NANITE_CLUSTER_FLAG_STREAMING_LEAF,
            1,
            0,
        );

        let chunk_id = IoChunkId::new(0xCAFE_1001, 0, IoChunkType::BulkData);
        let mut ubulk = vec![0x55u8; 128 + leaf_page.len()];
        ubulk[128..].copy_from_slice(&leaf_page);

        let mut builder = SyntheticContainerBuilder::new(4096);
        builder.add_chunk(chunk_id, ubulk, 0);
        let (utoc, ucas) = builder.build_with_encoder(|_, s| s.to_vec());

        let mut io = IoStoreBulkReader::new(4 * 1024 * 1024);
        io.mount_memory_container("nanite_live", &utoc, ucas)
            .expect("mount");

        // Build synthetic UStaticMesh -> FStaticMeshRenderData -> Nanite::FResources in SliceMemory
        // where RootData is CPU-resident (4 tris) and StreamablePages has Data == 0 (only in IoStore!).
        let mut mem = vec![0u8; 0x4000];
        let mesh_ptr = BASE + 0x100;
        let rd_ptr = BASE + 0x400;
        let res_ptr = BASE + 0x600;
        let root_buf_ptr = BASE + 0x1000;
        let states_ptr = BASE + 0x2000;

        write_bytes_at(
            &mut mem,
            BASE,
            mesh_ptr + nanite::offsets::USTATIC_MESH_RENDER_DATA,
            &rd_ptr.to_le_bytes(),
        );
        write_bytes_at(
            &mut mem,
            BASE,
            rd_ptr + nanite::offsets::FSTATIC_MESH_RENDER_DATA_NANITE_RESOURCES_PTR,
            &res_ptr.to_le_bytes(),
        );

        // RootData TArray
        write_bytes_at(&mut mem, BASE, root_buf_ptr, &root_page);
        write_tarray(
            &mut mem,
            BASE,
            res_ptr + nanite::offsets::FRESOURCES_ROOT_DATA,
            root_buf_ptr,
            root_page.len() as u32,
        );

        // StreamablePages FByteBulkData (Data == 0, only BulkOffset/BulkSize/BulkChunkId set)
        let sp_addr = res_ptr + nanite::offsets::FRESOURCES_STREAMABLE_PAGES;
        write_5b_le(
            &mut mem,
            BASE,
            sp_addr + nanite::offsets::FBULKDATA_SIZE_5B,
            leaf_page.len() as u64,
        );
        write_5b_le(&mut mem, BASE, sp_addr + nanite::offsets::FBULKDATA_OFFSET_5B, 128);
        write_bytes_at(
            &mut mem,
            BASE,
            sp_addr + nanite::offsets::FBULKDATA_FLAGS,
            &format::BULKDATA_PAYLOAD_IN_SEPARATE_FILE.to_le_bytes(),
        );
        write_bytes_at(&mut mem, BASE, sp_addr + format::FBULKDATA_CHUNK_ID, &chunk_id.raw);

        // PageStreamingStates[2]: [0] = root, [1] = streaming leaf
        write_tarray(
            &mut mem,
            BASE,
            res_ptr + nanite::offsets::FRESOURCES_PAGE_STREAMING_STATES,
            states_ptr,
            2,
        );
        let write_state = |mem: &mut [u8], idx: u64, off: u32, sz: u32| {
            let a = states_ptr + idx * (nanite::offsets::FPAGE_STREAMING_STATE_STRIDE as u64);
            write_bytes_at(mem, BASE, a, &off.to_le_bytes());
            write_bytes_at(mem, BASE, a + 4, &sz.to_le_bytes());
            write_bytes_at(mem, BASE, a + 8, &(sz - 24).to_le_bytes());
        };
        write_state(&mut mem, 0, 0, root_page.len() as u32);
        write_state(&mut mem, 1, 0, leaf_page.len() as u32);

        // NumRootPages = 1, PositionPrecision = 4, NormalPrecision = 8, RuntimeResourceID = u32::MAX
        write_bytes_at(
            &mut mem,
            BASE,
            res_ptr + nanite::offsets::FRESOURCES_NUM_ROOT_PAGES,
            &1u32.to_le_bytes(),
        );
        write_bytes_at(
            &mut mem,
            BASE,
            res_ptr + nanite::offsets::FRESOURCES_POSITION_PRECISION,
            &4i32.to_le_bytes(),
        );
        write_bytes_at(
            &mut mem,
            BASE,
            res_ptr + nanite::offsets::FRESOURCES_NORMAL_PRECISION,
            &8i32.to_le_bytes(),
        );
        write_bytes_at(
            &mut mem,
            BASE,
            res_ptr + nanite::offsets::FRESOURCES_RUNTIME_RESOURCE_ID,
            &u32::MAX.to_le_bytes(),
        );

        let mem_reader = SliceMemory::new(BASE, &mem);
        let decoded = io
            .decode_static_mesh_nanite_with_iostore(&mem_reader, 0, mesh_ptr, 0.0)
            .expect("decode Nanite with IoStore leaf pages");

        assert_eq!(decoded.root_pages_decoded, 1);
        assert_eq!(decoded.streamable_pages_decoded, 1);
        // Must select ONLY the 32-tri streaming leaf cluster (not 32 + 4 double-drawn!)
        assert_eq!(decoded.indices.len() / 3, 32);
        assert_eq!(decoded.selected_cluster_count, 1);
    }

    #[test]
    fn vt_high_res_512_to_2048_chunk_slicing_and_bc1_bc3_bc4_bc5_bc7_decoders() {
        struct VtCase {
            label: &'static str,
            dim: u32,
            fmt: PixelFormatKind,
            interior: Vec<u8>,
            gutter: Vec<u8>,
            expected_px: [u8; 4],
            ctype: IoChunkType,
        }
        let cases = [
            VtCase {
                label: "bc1_512",
                dim: 512,
                fmt: PixelFormatKind::Bc1,
                interior: make_solid_bc1_block(31, 0, 0).to_vec(), // pure red interior
                gutter: make_solid_bc1_block(0, 0, 31).to_vec(),   // blue gutter (must be cropped!)
                expected_px: [255, 0, 0, 255],
                ctype: IoChunkType::BulkData,
            },
            VtCase {
                label: "bc3_1024",
                dim: 1024,
                fmt: PixelFormatKind::Bc3,
                interior: make_solid_bc3_block(0, 63, 0, 180).to_vec(), // green + alpha=180
                gutter: make_solid_bc3_block(31, 0, 0, 0).to_vec(),
                expected_px: [0, 255, 0, 180],
                ctype: IoChunkType::BulkData,
            },
            VtCase {
                label: "bc4_1024",
                dim: 1024,
                fmt: PixelFormatKind::Bc4,
                interior: make_solid_bc4_block(200).to_vec(),
                gutter: make_solid_bc4_block(10).to_vec(),
                expected_px: [200, 200, 200, 255],
                ctype: IoChunkType::OptionalBulkData,
            },
            VtCase {
                label: "bc5_1024_normal",
                dim: 1024,
                fmt: PixelFormatKind::Bc5,
                interior: make_solid_bc5_block(128, 128).to_vec(), // flat +Z tangent normal
                gutter: make_solid_bc5_block(0, 0).to_vec(),
                expected_px: [128, 128, 255, 255],
                ctype: IoChunkType::BulkData,
            },
            VtCase {
                label: "bc7_2048",
                dim: 2048,
                fmt: PixelFormatKind::Bc7,
                interior: make_solid_bc7_mode6_block(100, 50, 25, 127).to_vec(),
                gutter: make_solid_bc7_mode6_block(0, 0, 0, 0).to_vec(),
                expected_px: [201, 101, 51, 255], // (x << 1) | 1 with p-bit=1
                ctype: IoChunkType::OptionalBulkData,
            },
        ];

        let mut builder = SyntheticContainerBuilder::new(65_536);
        let mut prepared = Vec::new();
        for (i, case) in cases.iter().enumerate() {
            let tile_size = 256u32;
            let tile_border = 4u32;
            let (chunk, tile_offsets, tipm, tipc) = build_synthetic_vt_chunk(
                case.dim,
                tile_size,
                tile_border,
                &case.interior,
                &case.gutter,
            );
            let prefix_pad = 64u64;
            let mut full = vec![0xEEu8; prefix_pad as usize + chunk.len()];
            full[prefix_pad as usize..].copy_from_slice(&chunk);

            let cid = IoChunkId::new(0x7700 + i as u64, 0, case.ctype);
            builder.add_chunk(cid, full, 0);
            prepared.push((
                case.label,
                case.dim,
                case.fmt,
                case.expected_px,
                cid,
                prefix_pad,
                chunk.len() as u32,
                tile_size,
                tile_border,
                tile_offsets,
                tipm,
                tipc,
            ));
        }

        let (utoc, ucas) = builder.build_with_encoder(|_, s| s.to_vec());
        let mut io = IoStoreBulkReader::new(32 * 1024 * 1024);
        io.mount_memory_container("vt_highres", &utoc, ucas)
            .expect("mount VT container");

        for (
            label,
            dim,
            fmt,
            expected_px,
            cid,
            chunk_off,
            chunk_sz,
            tile_size,
            tile_border,
            tile_offsets,
            tipm,
            tipc,
        ) in prepared
        {
            let mut layer_formats = [None; 8];
            layer_formats[0] = Some(fmt);
            let info = VirtualTextureInfo {
                num_layers: 1,
                num_mips: 1,
                width: dim,
                height: dim,
                block_width: dim,
                block_height: dim,
                tile_size,
                tile_border,
                layer_formats,
            };
            let chunk_index_per_mip = [0u32];
            let layout = VtMipLayout {
                info,
                v_level: 0,
                layer_index: 0,
                chunk_size_in_bytes: chunk_sz,
                tile_offset_in_chunk: &tile_offsets,
                tile_index_per_mip: &tipm,
                tile_index_per_chunk: &tipc,
                chunk_index_per_mip: &chunk_index_per_mip,
                base_offset_per_mip: &[],
                tile_data_offset_per_layer: &[],
                v2_addresses: &[],
                v2_offsets: &[],
            };
            let req = VtChunkRequest {
                chunk_id: cid,
                chunk_offset: chunk_off,
                chunk_size: chunk_sz,
                codec_type: format::VT_CODEC_RAW_GPU,
            };

            let decoded = io
                .decode_vt_chunk_mip_rgba8(&req, &layout)
                .unwrap_or_else(|e| panic!("{label} decode failed: {e}"));
            assert_eq!(decoded.mip.width, dim, "{label} width");
            assert_eq!(decoded.mip.height, dim, "{label} height");
            assert_eq!(decoded.mip.format, fmt, "{label} format");
            assert_eq!(decoded.tiles_decoded, (dim / tile_size) * (dim / tile_size));
            assert_eq!(decoded.rgba8.len(), (dim as usize) * (dim as usize) * 4);

            // Check corner (0,0), tile seam (256, 256), and far corner (dim-1, dim-1) to verify
            // border gutters were cleanly cropped across the entire high-res image!
            for (px, py) in [(0usize, 0usize), (256, 256), ((dim - 1) as usize, (dim - 1) as usize)]
            {
                let o = (py * dim as usize + px) * 4;
                assert_eq!(
                    &decoded.rgba8[o..o + 4],
                    &expected_px,
                    "{label} pixel mismatch at ({px},{py})"
                );
            }
        }
    }

    #[test]
    fn vt_live_memory_reads_1024px_mip_from_iostore_when_cpu_ptr_is_null() {
        const BASE: u64 = 0x0000_0003_0000_0000;
        let dim = 1024u32;
        let tile_size = 256u32;
        let tile_border = 4u32;
        let (chunk, tile_offsets, tipm, tipc) = build_synthetic_vt_chunk(
            dim,
            tile_size,
            tile_border,
            &make_solid_bc1_block(0, 63, 31), // cyan
            &make_solid_bc1_block(31, 0, 0),  // red gutter
        );

        let cid = IoChunkId::new(0x9988_7766, 0, IoChunkType::BulkData);
        let mut builder = SyntheticContainerBuilder::new(65_536);
        builder.add_chunk(cid, chunk.clone(), 0);
        let (utoc, ucas) = builder.build_with_encoder(|_, s| s.to_vec());

        let mut io = IoStoreBulkReader::new(16 * 1024 * 1024);
        io.mount_memory_container("vt_live_1024", &utoc, ucas)
            .expect("mount");

        let mut mem = vec![0u8; 0x8000];
        let tex_ptr = BASE + 0x100;
        let plat_ptr = BASE + 0x400;
        let vt_ptr = BASE + 0x600;
        let chunks_ptr = BASE + 0x900;
        let cipm_ptr = BASE + 0xB00;
        let toic_ptr = BASE + 0xC00;
        let tipm_ptr = BASE + 0xE00;
        let tipc_ptr = BASE + 0xF00;

        write_bytes_at(&mut mem, BASE, tex_ptr + TEX2D_PLATFORM_DATA, &plat_ptr.to_le_bytes());
        write_bytes_at(&mut mem, BASE, plat_ptr + PLATFORM_DATA_VT_DATA, &vt_ptr.to_le_bytes());
        write_bytes_at(&mut mem, BASE, vt_ptr + material_vt::VT_NUM_LAYERS, &1u32.to_le_bytes());
        write_bytes_at(&mut mem, BASE, vt_ptr + material_vt::VT_NUM_MIPS, &1u32.to_le_bytes());
        write_bytes_at(&mut mem, BASE, vt_ptr + material_vt::VT_WIDTH, &dim.to_le_bytes());
        write_bytes_at(&mut mem, BASE, vt_ptr + material_vt::VT_HEIGHT, &dim.to_le_bytes());
        write_bytes_at(&mut mem, BASE, vt_ptr + material_vt::VT_WIDTH_IN_BLOCKS, &1u32.to_le_bytes());
        write_bytes_at(&mut mem, BASE, vt_ptr + material_vt::VT_HEIGHT_IN_BLOCKS, &1u32.to_le_bytes());
        write_bytes_at(&mut mem, BASE, vt_ptr + material_vt::VT_TILE_SIZE, &tile_size.to_le_bytes());
        write_bytes_at(&mut mem, BASE, vt_ptr + material_vt::VT_TILE_BORDER_SIZE, &tile_border.to_le_bytes());
        // EPixelFormat 5 = PF_DXT1 (BC1)
        write_bytes_at(&mut mem, BASE, vt_ptr + material_vt::VT_LAYER_TYPES, &[5u8]);

        write_tarray(&mut mem, BASE, vt_ptr + VT_CHUNKS, chunks_ptr, 1);
        write_tarray(&mut mem, BASE, vt_ptr + VT_CHUNK_INDEX_PER_MIP, cipm_ptr, 1);
        write_tarray(&mut mem, BASE, vt_ptr + VT_TILE_OFFSET_IN_CHUNK, toic_ptr, tile_offsets.len() as u32);
        write_tarray(&mut mem, BASE, vt_ptr + VT_TILE_INDEX_PER_MIP, tipm_ptr, tipm.len() as u32);
        write_tarray(&mut mem, BASE, vt_ptr + VT_TILE_INDEX_PER_CHUNK, tipc_ptr, tipc.len() as u32);

        write_bytes_at(&mut mem, BASE, cipm_ptr, &0u32.to_le_bytes());
        for (i, &v) in tile_offsets.iter().enumerate() {
            write_bytes_at(&mut mem, BASE, toic_ptr + (i as u64) * 4, &v.to_le_bytes());
        }
        for (i, &v) in tipm.iter().enumerate() {
            write_bytes_at(&mut mem, BASE, tipm_ptr + (i as u64) * 4, &v.to_le_bytes());
        }
        for (i, &v) in tipc.iter().enumerate() {
            write_bytes_at(&mut mem, BASE, tipc_ptr + (i as u64) * 4, &v.to_le_bytes());
        }

        // FVirtualTextureDataChunk[0]: BulkData at +0x20 has Data == 0 (GPU-only!), points to IoStore
        let bulk_addr = chunks_ptr + MIP_BULK_DATA;
        write_5b_le(&mut mem, BASE, bulk_addr + nanite::offsets::FBULKDATA_SIZE_5B, chunk.len() as u64);
        write_5b_le(&mut mem, BASE, bulk_addr + nanite::offsets::FBULKDATA_OFFSET_5B, 0);
        write_bytes_at(
            &mut mem,
            BASE,
            bulk_addr + nanite::offsets::FBULKDATA_FLAGS,
            &format::BULKDATA_PAYLOAD_IN_SEPARATE_FILE.to_le_bytes(),
        );
        write_bytes_at(&mut mem, BASE, bulk_addr + format::FBULKDATA_CHUNK_ID, &cid.raw);
        write_bytes_at(
            &mut mem,
            BASE,
            chunks_ptr + VT_CHUNK_SIZE_IN_BYTES,
            &(chunk.len() as u32).to_le_bytes(),
        );
        write_bytes_at(
            &mut mem,
            BASE,
            chunks_ptr + VT_CHUNK_CODEC_TYPE,
            &[format::VT_CODEC_RAW_GPU],
        );

        let mem_reader = SliceMemory::new(BASE, &mem);
        // Stock RAM-only reader cannot fetch this chunk (exe_base == 0, Data == 0):
        assert!(material_vt::read_texture2d_mip(&mem_reader, 0, tex_ptr, 1024).is_none());

        // IoStore bulk reader recovers full 1024x1024 BC1 mip directly!
        let mip = io
            .read_texture2d_vt_mip_with_iostore(&mem_reader, 0, tex_ptr, 0, 1024)
            .expect("1024px VT mip from IoStore");
        assert_eq!(mip.width, 1024);
        assert_eq!(mip.height, 1024);
        assert_eq!(mip.format, PixelFormatKind::Bc1);
        let rgba = decode_mip_to_rgba8(&mip).expect("BC1 -> RGBA8");
        assert_eq!(&rgba[0..4], &[0, 255, 255, 255]);
    }

    #[test]
    fn truncated_and_corrupt_inputs_fail_closed_without_panicking() {
        // 1. Truncated & invalid .utoc headers
        assert!(matches!(
            UtocIndex::parse(&[0u8; 32]),
            Err(IoStoreBulkError::TruncatedUtoc(_))
        ));
        assert!(matches!(
            UtocIndex::parse(&[0u8; 144]),
            Err(IoStoreBulkError::InvalidUtocHeader(_))
        ));

        // 2. Encrypted .utoc rejected fail-closed
        let mut enc_hdr = [0u8; 144];
        enc_hdr[0..16].copy_from_slice(&format::UTOC_MAGIC);
        enc_hdr[0x10] = format::UTOC_VERSION_V8;
        enc_hdr[0x14..0x18].copy_from_slice(&144u32.to_le_bytes());
        enc_hdr[0x2C..0x30].copy_from_slice(&65536u32.to_le_bytes());
        enc_hdr[0x50] = format::CONTAINER_FLAG_ENCRYPTED;
        assert_eq!(UtocIndex::parse(&enc_hdr).unwrap_err(), IoStoreBulkError::EncryptedContainer);

        // 3. Truncated .ucas backing & out-of-bounds slices
        let cid = IoChunkId::new(0x1234, 0, IoChunkType::BulkData);
        let mut builder = SyntheticContainerBuilder::new(1024);
        let oodle_idx = builder.add_method("Oodle");
        builder.add_chunk(cid, vec![0x42u8; 512], oodle_idx);
        let (utoc, ucas) = builder.build_with_encoder(|_, s| s.to_vec());

        // 3a. Missing decompressor for Oodle block fails closed
        let mut no_decomp = IoStoreBulkReader::new(64 * 1024);
        no_decomp
            .mount_memory_container("no_decomp", &utoc, ucas.clone())
            .expect("mount");
        assert!(matches!(
            no_decomp.read_chunk_slice(cid, 0, 128),
            Err(IoStoreBulkError::UnsupportedCompressionMethod(_))
        ));

        // 3b. Truncated .ucas buffer fails closed
        let mut trunc_io = IoStoreBulkReader::with_decompressor(
            64 * 1024,
            Box::new(|_, s, _| Ok(s.to_vec())),
        );
        trunc_io
            .mount_memory_container("trunc_ucas", &utoc, ucas[..100].to_vec())
            .expect("mount");
        assert!(matches!(
            trunc_io.read_chunk_slice(cid, 0, 512),
            Err(IoStoreBulkError::TruncatedBlock { .. })
        ));

        // 3c. Corrupt decompressor length fails closed
        let mut bad_decomp = IoStoreBulkReader::with_decompressor(
            64 * 1024,
            Box::new(|_, _, _| Ok(vec![0u8; 7])),
        );
        bad_decomp
            .mount_memory_container("bad_decomp", &utoc, ucas.clone())
            .expect("mount");
        assert!(matches!(
            bad_decomp.read_chunk_slice(cid, 0, 128),
            Err(IoStoreBulkError::DecompressionFailed { .. })
        ));

        // 3d. Out-of-bounds Nanite leaf slice & corrupt fixup magic fail closed
        let mut raw_builder = SyntheticContainerBuilder::new(1024);
        raw_builder.add_chunk(cid, vec![0xAAu8; 256], 0);
        let (utoc_raw, ucas_raw) = raw_builder.build_with_encoder(|_, s| s.to_vec());
        let mut io = IoStoreBulkReader::new(64 * 1024);
        io.mount_memory_container("corrupt_payload", &utoc_raw, ucas_raw)
            .expect("mount");

        let desc = BulkDataDescriptor::from_iostore(cid, 0, 256, 0);
        let oob_state = PageStreamingState {
            bulk_offset: 200,
            bulk_size: 100,
            page_size: 76,
            dependencies_start: 0,
            dependencies_num: 0,
            max_hierarchy_depth: 0,
            flags: 0,
        };
        assert!(matches!(
            io.decode_nanite_leaf_page(&desc, &oob_state, 4, 8, 0.0),
            Err(IoStoreBulkError::SliceOutOfBounds { .. })
        ));

        let corrupt_state = PageStreamingState {
            bulk_offset: 0,
            bulk_size: 64,
            page_size: 40,
            dependencies_start: 0,
            dependencies_num: 0,
            max_hierarchy_depth: 0,
            flags: 0,
        };
        assert!(matches!(
            io.decode_nanite_leaf_page(&desc, &corrupt_state, 4, 8, 0.0),
            Err(IoStoreBulkError::NaniteDecode(_))
        ));

        // 3e. Non-RawGPU VT codec fails closed
        let bad_vt_req = VtChunkRequest {
            chunk_id: cid,
            chunk_offset: 0,
            chunk_size: 128,
            codec_type: 2, // solid white, not RawGPU
        };
        assert!(matches!(
            io.read_vt_chunk_bytes(&bad_vt_req),
            Err(IoStoreBulkError::VirtualTextureDecode(_))
        ));
    }

    #[test]
    fn bounded_lru_cache_enforces_byte_budget_and_evicts_least_recently_used() {
        let mut builder = SyntheticContainerBuilder::new(1024);
        let ids: Vec<IoChunkId> = (1u64..=4)
            .map(|i| IoChunkId::new(i, 0, IoChunkType::BulkData))
            .collect();
        for (i, &id) in ids.iter().enumerate() {
            builder.add_chunk(id, vec![(i + 1) as u8; 256], 0);
        }
        let (utoc, ucas) = builder.build_with_encoder(|_, s| s.to_vec());

        // Budget holds exactly 2 entries (512 bytes).
        let mut io = IoStoreBulkReader::new(512);
        io.mount_memory_container("lru_test", &utoc, ucas)
            .expect("mount");

        // Load chunk 0 and chunk 1 -> cache full (512/512), 2 disk reads.
        assert_eq!(io.read_chunk_slice(ids[0], 0, 256).unwrap()[0], 1);
        assert_eq!(io.read_chunk_slice(ids[1], 0, 256).unwrap()[0], 2);
        assert_eq!(io.stats().cached_bytes, 512);
        assert_eq!(io.stats().disk_block_reads, 2);
        assert_eq!(io.stats().evictions, 0);

        // Touch chunk 0 -> cache hit, refreshes chunk 0 so chunk 1 is now LRU!
        assert_eq!(io.read_chunk_slice(ids[0], 0, 256).unwrap()[0], 1);
        assert_eq!(io.stats().hits, 1);
        assert_eq!(io.stats().disk_block_reads, 2);

        // Load chunk 2 -> must evict chunk 1 (not chunk 0!), budget stays <= 512.
        assert_eq!(io.read_chunk_slice(ids[2], 0, 256).unwrap()[0], 3);
        assert_eq!(io.stats().cached_bytes, 512);
        assert_eq!(io.stats().evictions, 1);
        assert_eq!(io.stats().disk_block_reads, 3);

        // Chunk 0 must STILL be cached (hit, zero disk reads).
        assert_eq!(io.read_chunk_slice(ids[0], 0, 256).unwrap()[0], 1);
        assert_eq!(io.stats().hits, 2);
        assert_eq!(io.stats().disk_block_reads, 3);

        // Chunk 1 was evicted -> must re-read from container and evict chunk 2!
        assert_eq!(io.read_chunk_slice(ids[1], 0, 256).unwrap()[0], 2);
        assert_eq!(io.stats().evictions, 2);
        assert_eq!(io.stats().disk_block_reads, 4);
        assert!(io.stats().cached_bytes <= io.stats().max_cache_bytes);
    }

    #[test]
    fn mount_paks_dir_reads_paired_utoc_ucas_files_readonly() {
        let dir = std::env::temp_dir().join(format!(
            "ark_iostore_bulk_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("mkdir temp");

        let cid_a = IoChunkId::new(0xAA01, 0, IoChunkType::BulkData);
        let cid_b = IoChunkId::new(0xBB02, 0, IoChunkType::OptionalBulkData);

        let mut b0 = SyntheticContainerBuilder::new(2048);
        b0.add_chunk(cid_a, b"nanite-leaf-stream-bytes".to_vec(), 0);
        let (utoc0, ucas0) = b0.build_with_encoder(|_, s| s.to_vec());

        let mut b1 = SyntheticContainerBuilder::new(2048);
        b1.add_chunk(cid_b, b"vt-2048px-optional-bytes".to_vec(), 0);
        let (utoc1, ucas1) = b1.build_with_encoder(|_, s| s.to_vec());

        std::fs::write(dir.join("pakchunk0-Windows.utoc"), &utoc0).expect("write utoc0");
        std::fs::write(dir.join("pakchunk0-Windows.ucas"), &ucas0).expect("write ucas0");
        std::fs::write(dir.join("pakchunk1-Windows.utoc"), &utoc1).expect("write utoc1");
        std::fs::write(dir.join("pakchunk1-Windows.ucas"), &ucas1).expect("write ucas1");

        let mut io = IoStoreBulkReader::new(1024 * 1024);
        let report = io.mount_paks_dir(&dir).expect("mount paks dir");
        assert_eq!(report.containers_mounted, 2);
        assert_eq!(report.containers_skipped, 0);
        assert_eq!(report.total_chunks_indexed, 2);

        assert_eq!(
            io.read_chunk_slice(cid_a, 0, 24).expect("read cid_a"),
            b"nanite-leaf-stream-bytes"
        );
        assert_eq!(
            io.read_chunk_slice(cid_b, 0, 24).expect("read cid_b"),
            b"vt-2048px-optional-bytes"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn oversized_slice_bypasses_lru_and_optional_payload_plus_patch_override_resolve() {
        let base_cid = IoChunkId::new(0x5555, 0, IoChunkType::BulkData);
        let opt_cid = IoChunkId::new(0x6666, 0, IoChunkType::OptionalBulkData);

        let mut base_b = SyntheticContainerBuilder::new(2048);
        base_b.add_chunk(base_cid, vec![0x11u8; 256], 0);
        base_b.add_chunk(opt_cid, vec![0x77u8; 600], 0);
        let (base_utoc, base_ucas) = base_b.build_with_encoder(|_, s| s.to_vec());

        // Patch container overrides base_cid with 0x22 bytes
        let mut patch_b = SyntheticContainerBuilder::new(2048);
        patch_b.add_chunk(base_cid, vec![0x22u8; 256], 0);
        let (patch_utoc, patch_ucas) = patch_b.build_with_encoder(|_, s| s.to_vec());

        // Cache budget = 512 bytes (smaller than 600-byte opt_cid slice).
        let mut io = IoStoreBulkReader::new(512);
        io.mount_memory_container("base", &base_utoc, base_ucas)
            .expect("mount base");
        io.mount_memory_container("patch", &patch_utoc, patch_ucas)
            .expect("mount patch");

        // Patch container overrides base container.
        let patched = io.read_chunk_slice(base_cid, 0, 256).expect("read patched");
        assert_eq!(patched[0], 0x22);
        assert_eq!(io.stats().cached_bytes, 256);

        // Descriptor carries BulkData type + BULKDATA_OPTIONAL_PAYLOAD flag -> resolves opt_cid (.uptnl).
        let opt_desc = BulkDataDescriptor::from_iostore(
            IoChunkId::new(0x6666, 0, IoChunkType::BulkData),
            0,
            600,
            format::BULKDATA_OPTIONAL_PAYLOAD,
        );
        let big = io
            .read_bulk_descriptor_slice(&opt_desc, 0, 600)
            .expect("optional payload oversized read");
        assert_eq!(big.len(), 600);
        assert_eq!(big[599], 0x77);
        // Oversized slice must NOT evict existing 256-byte entry or exceed 512-byte budget!
        assert_eq!(io.stats().cached_bytes, 256);
        assert_eq!(io.stats().evictions, 0);
        assert_eq!(io.read_chunk_slice(base_cid, 0, 256).unwrap()[0], 0x22);
        assert_eq!(io.stats().hits, 1);
    }

    #[test]
    fn multi_partition_ucas_reads_across_s1_partition_file() {
        let dir = std::env::temp_dir().join(format!(
            "ark_iostore_multipart_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("mkdir temp");

        // Build a 2-block container where block 0 sits in partition 0 (<stem>.ucas) and
        // block 1 sits in partition 1 (<stem>_s1.ucas) with partition_size = 1024.
        let cid = IoChunkId::new(0xF00D_CAFE, 0, IoChunkType::BulkData);
        let payload: Vec<u8> = (0..1536).map(|i| ((i * 17 + 3) & 0xFF) as u8).collect();
        let part0 = payload[0..1024].to_vec();
        let part1 = payload[1024..1536].to_vec();

        let mut hdr = [0u8; format::UTOC_HEADER_SIZE];
        hdr[0..16].copy_from_slice(&format::UTOC_MAGIC);
        hdr[0x10] = format::UTOC_VERSION_V8;
        hdr[0x14..0x18].copy_from_slice(&(format::UTOC_HEADER_SIZE as u32).to_le_bytes());
        hdr[0x18..0x1C].copy_from_slice(&1u32.to_le_bytes()); // entry_count = 1
        hdr[0x1C..0x20].copy_from_slice(&2u32.to_le_bytes()); // compressed_block_count = 2
        hdr[0x20..0x24]
            .copy_from_slice(&(format::COMPRESSED_BLOCK_ENTRY_SIZE as u32).to_le_bytes());
        hdr[0x24..0x28].copy_from_slice(&0u32.to_le_bytes());
        hdr[0x28..0x2C]
            .copy_from_slice(&(format::COMPRESSION_METHOD_NAME_LEN as u32).to_le_bytes());
        hdr[0x2C..0x30].copy_from_slice(&1024u32.to_le_bytes()); // block_size = 1024
        hdr[0x34..0x38].copy_from_slice(&2u32.to_le_bytes()); // partition_count = 2
        hdr[0x54..0x58].copy_from_slice(&1u32.to_le_bytes()); // seeds = 1
        hdr[0x58..0x60].copy_from_slice(&1024u64.to_le_bytes()); // partition_size = 1024

        let mut utoc = Vec::new();
        utoc.extend_from_slice(&hdr);
        utoc.extend_from_slice(&cid.raw);
        utoc.extend_from_slice(
            &OffsetAndLength {
                offset: 0,
                length: payload.len() as u64,
            }
            .encode(),
        );
        utoc.extend_from_slice(&(-1i32).to_le_bytes()); // single-entry seed -> slot 0
        utoc.extend_from_slice(
            &CompressedBlockEntry {
                offset: 0,
                compressed_size: 1024,
                uncompressed_size: 1024,
                compression_method_index: 0,
            }
            .encode(),
        );
        utoc.extend_from_slice(
            &CompressedBlockEntry {
                offset: 1024, // partition 1 offset 0!
                compressed_size: 512,
                uncompressed_size: 512,
                compression_method_index: 0,
            }
            .encode(),
        );
        utoc.extend_from_slice(&[0u8; 24]); // v8 meta

        let utoc_path = dir.join("pakchunk0-Windows.utoc");
        std::fs::write(&utoc_path, &utoc).expect("write utoc");
        std::fs::write(dir.join("pakchunk0-Windows.ucas"), &part0).expect("write ucas p0");
        std::fs::write(dir.join("pakchunk0-Windows_s1.ucas"), &part1).expect("write ucas p1");

        let mut io = IoStoreBulkReader::new(1024 * 1024);
        io.mount_utoc_file(&utoc_path).expect("mount multi-part");

        let got = io
            .read_chunk_slice(cid, 512, 1024)
            .expect("read spanning p0 and p1");
        assert_eq!(got, payload[512..1536]);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn vt_unaligned_border_pixel_crop_decodes_cleanly_from_iostore() {
        // tile_size=12, tile_border=2 => padded_tile=16 (4x4 BC1 blocks), border not multiple of 4!
        let tile_size = 12u32;
        let tile_border = 2u32;
        let dim = 24u32; // 2x2 tiles
        let block = make_solid_bc1_block(0, 63, 0); // green
        let one_tile = block.repeat(16); // 4x4 BC1 blocks = 16x16 padded tile
        let mut chunk = Vec::new();
        let mut tile_offsets = Vec::new();
        for _ in 0..4 {
            tile_offsets.push(chunk.len() as u32);
            chunk.extend_from_slice(&one_tile);
        }
        tile_offsets.push(chunk.len() as u32);

        let cid = IoChunkId::new(0x4242, 0, IoChunkType::BulkData);
        let mut builder = SyntheticContainerBuilder::new(4096);
        builder.add_chunk(cid, chunk.clone(), 0);
        let (utoc, ucas) = builder.build_with_encoder(|_, s| s.to_vec());

        let mut io = IoStoreBulkReader::new(1024 * 1024);
        io.mount_memory_container("vt_unaligned", &utoc, ucas)
            .expect("mount");

        let mut layer_formats = [None; 8];
        layer_formats[0] = Some(PixelFormatKind::Bc1);
        let info = VirtualTextureInfo {
            num_layers: 1,
            num_mips: 1,
            width: dim,
            height: dim,
            block_width: dim,
            block_height: dim,
            tile_size,
            tile_border,
            layer_formats,
        };
        let layout = VtMipLayout {
            info,
            v_level: 0,
            layer_index: 0,
            chunk_size_in_bytes: chunk.len() as u32,
            tile_offset_in_chunk: &tile_offsets,
            tile_index_per_mip: &[0, 4],
            tile_index_per_chunk: &[0, 4],
            chunk_index_per_mip: &[0],
            base_offset_per_mip: &[],
            tile_data_offset_per_layer: &[],
            v2_addresses: &[],
            v2_offsets: &[],
        };
        let req = VtChunkRequest {
            chunk_id: cid,
            chunk_offset: 0,
            chunk_size: chunk.len() as u32,
            codec_type: format::VT_CODEC_RAW_GPU,
        };

        let decoded = io
            .decode_vt_chunk_mip_rgba8(&req, &layout)
            .expect("decode unaligned border VT");
        assert_eq!(decoded.mip.width, dim);
        assert_eq!(decoded.mip.height, dim);
        assert_eq!(decoded.mip.format, PixelFormatKind::Rgba8);
        assert_eq!(decoded.tiles_decoded, 4);
        assert_eq!(&decoded.rgba8[0..4], &[0, 255, 0, 255]);
    }
}

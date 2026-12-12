//! `.utoc` container header, perfect-hash chunk lookup and chunk-id types.
//! Thin adapter over the canonical `helpers/iostore` parser; every historical public name is preserved.

use std::fmt;

use crate::live_mesh::nanite::NaniteDecodeError;

pub use iostore::utoc::{
    hash_chunk_id_with_seed, CompressedBlockEntry, IoChunkId, IoChunkType, OffsetAndLength, TocEntryMeta,
};

/// Binary-verified UE 5.8.3 `.utoc` v8 and `FByteBulkData` (`FBulkDataBase`) format constants.
pub mod format {
    pub const UTOC_MAGIC: [u8; 16] = iostore::utoc::UTOC_MAGIC;
    pub const UTOC_HEADER_SIZE: usize = iostore::utoc::UTOC_HEADER_SIZE as usize;
    pub const UTOC_VERSION_PERFECT_HASH: u8 = iostore::utoc::UTOC_VERSION_PERFECT_HASH;
    pub const UTOC_VERSION_V8: u8 = iostore::utoc::UTOC_VERSION_V8;
    pub const COMPRESSED_BLOCK_ENTRY_SIZE: usize = iostore::utoc::COMPRESSED_BLOCK_ENTRY_SIZE as usize;
    pub const COMPRESSION_METHOD_NAME_LEN: usize = iostore::utoc::COMPRESSION_METHOD_NAME_LEN as usize;
    pub const DEFAULT_COMPRESSION_BLOCK_SIZE: u32 = iostore::utoc::DEFAULT_COMPRESSION_BLOCK_SIZE;
    pub const CONTAINER_FLAG_COMPRESSED: u8 = iostore::utoc::CONTAINER_FLAG_COMPRESSED;
    pub const CONTAINER_FLAG_ENCRYPTED: u8 = iostore::utoc::CONTAINER_FLAG_ENCRYPTED;
    pub const CONTAINER_FLAG_SIGNED: u8 = iostore::utoc::CONTAINER_FLAG_SIGNED;
    pub const CONTAINER_FLAG_INDEXED: u8 = iostore::utoc::CONTAINER_FLAG_INDEXED;
    pub const FNV1A_64_OFFSET_BASIS: u64 = iostore::utoc::FNV1A_64_OFFSET_BASIS;
    pub const FNV1A_64_PRIME: u64 = iostore::utoc::FNV1A_64_PRIME;
    pub const FBULKDATA_SIZEOF: usize = 0x28;
    pub const FBULKDATA_CHUNK_ID: u64 = 0x0018;
    pub const FBULKDATA_OFFSET_INVALID: u64 = 0x0000_00FF_FFFF_FFFF;
    pub const BULKDATA_PAYLOAD_IN_SEPARATE_FILE: u32 = 0x0000_0100;
    pub const BULKDATA_OPTIONAL_PAYLOAD: u32 = 0x0000_0800;
    pub const BULKDATA_UNUSED: u32 = 0x0002_0000;
    pub const BULKDATA_MEMORY_MAPPED: u32 = 0x4000_0000;
    pub const VT_CODEC_RAW_GPU: u8 = 4;
    pub const MAX_SAFE_BULK_SLICE_BYTES: usize = 64 * 1024 * 1024;
    pub const MAX_SAFE_DECOMPRESSED_BLOCK_BYTES: usize = iostore::utoc::MAX_SAFE_DECOMPRESSED_BLOCK_BYTES;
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
            Self::EncryptedContainer => write!(f, "encrypted IoStore container is not supported without AES key"),
            Self::TruncatedUtoc(section) => write!(f, "truncated .utoc section: {section}"),
            Self::InvalidCompressionBlockSize(bs) => write!(f, "invalid .utoc compression block size: {bs}"),
            Self::ChunkNotFound(id) => write!(f, "IoStore chunk not found: {id}"),
            Self::InvalidChunkId => write!(f, "invalid/zero FIoChunkId"),
            Self::InvalidBulkDescriptor(reason) => write!(f, "invalid FByteBulkData descriptor: {reason}"),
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

impl From<iostore::utoc::Error> for IoStoreBulkError {
    fn from(err: iostore::utoc::Error) -> Self {
        match err {
            iostore::utoc::Error::Truncated(s) => Self::TruncatedUtoc(s),
            iostore::utoc::Error::InvalidHeader(m) => Self::InvalidUtocHeader(m),
            iostore::utoc::Error::Encrypted => Self::EncryptedContainer,
            iostore::utoc::Error::InvalidCompressionBlockSize(n) => Self::InvalidCompressionBlockSize(n),
            iostore::utoc::Error::UnsupportedCompressionMethod(m) => Self::UnsupportedCompressionMethod(m),
            iostore::utoc::Error::Io(m) | iostore::utoc::Error::Message(m) => Self::Io(m),
        }
    }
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
    pub container_flags: u8,
    pub perfect_hash_seeds_count: u32,
    pub partition_size: u64,
    pub overflow_count: u32,
}

impl From<iostore::utoc::UtocHeader> for UtocHeader {
    fn from(h: iostore::utoc::UtocHeader) -> Self {
        Self {
            version: h.version,
            header_size: h.header_size,
            entry_count: h.entry_count,
            compressed_block_count: h.compressed_block_count,
            compressed_block_entry_size: h.compressed_block_entry_size,
            compression_method_count: h.compression_method_count,
            compression_method_name_len: h.compression_method_name_len,
            compression_block_size: h.compression_block_size,
            directory_index_size: h.directory_index_size,
            partition_count: h.partition_count,
            container_id: h.container_id,
            container_flags: h.container_flags,
            perfect_hash_seeds_count: h.perfect_hash_seeds_count,
            partition_size: h.partition_size,
            overflow_count: h.overflow_count,
        }
    }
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
        Ok(iostore::utoc::UtocHeader::parse(buf)?.into())
    }
}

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
    pub fn parse(buf: &[u8]) -> Result<Self, IoStoreBulkError> {
        let u = iostore::utoc::Utoc::parse(buf)?;
        Ok(Self {
            header: u.header.into(),
            chunk_ids: u.chunk_ids,
            offset_lengths: u.offset_lengths,
            perfect_hash_seeds: u.perfect_hash_seeds,
            overflow_indices: u.overflow_indices,
            compression_blocks: u.compression_blocks,
            compression_methods: u.compression_methods,
        })
    }

    pub fn lookup_chunk_index(&self, id: &IoChunkId) -> Option<usize> {
        iostore::utoc::lookup_chunk_index(&self.chunk_ids, &self.perfect_hash_seeds, &self.overflow_indices, id)
    }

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
